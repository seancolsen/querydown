mod aggregate_sorting;
mod comparisons;
pub mod completion;
mod constants;
mod expr;
mod functions;
mod join_tree;
mod paths;
mod rendering;
mod result_columns;
mod scope;
mod temporal;
pub(crate) mod trace;
mod typing;
mod window;

use std::collections::{HashMap, HashSet};

use querydown_parser::ast::{
    AnnotationValue, ConditionSet, Definitions, Expr, ExprKind, Loc, Query, ResultColumnStatement,
    TableDef, TableName, Transformation, UnionMember,
};
use querydown_parser::parse;
use serde::Serialize;

use crate::{
    error::Error,
    errors::msg,
    schema::{
        edit::SchemaEdit, primitive_schema::PrimitiveSchema, Column as SchemaColumn, Schema, Table,
        ValueType,
    },
    sql::tree::{Column, Cte, Select, SqlExpr},
    Options,
};

use self::{
    constants::PIPELINE_CTE_ALIAS_PREFIX,
    expr::{convert_condition_set, convert_expr},
    rendering::Render,
    result_columns::{convert_result_columns, convert_sort_exprs, ConvertedResultColumns},
    scope::{AggregateBan, ReservedNames, Scope, WindowBan},
    trace::{DefinitionId, Forced, OutputColumn, Recorder, TableTrace},
    window::{extract_window_conditions, SplitConditions, WINDOW_PROJECTION_ALIAS_PREFIX},
};

/// The alias of the CTE that computes the window functions referenced by a stage's conditions (see
/// `compile_stage`).
const WINDOW_SOURCE_CTE_ALIAS: &str = "qdwin_src";

/// The output of compiling Querydown code: the generated SQL plus the annotations written in the
/// query, which are passed through uninterpreted.
///
/// `column_annotations` is positionally aligned with the columns of the result set — one entry per
/// output column, in order, with `null` for any column that has no annotation.
#[derive(Debug, Serialize)]
pub struct CompileResult {
    pub sql: String,
    #[serde(rename = "columnAnnotations")]
    pub column_annotations: Vec<Option<AnnotationValue>>,
    /// The query-level annotation (`\\\{…}`) that ends the query, if any.
    #[serde(rename = "queryAnnotation")]
    pub query_annotation: Option<AnnotationValue>,
}

pub struct Compiler {
    options: Options,
    schema: Schema,
    /// The description of the database that `schema` was built from, from which the schema of the
    /// database with something renamed or removed can be derived (see [`crate::schema::edit`]).
    primitive_schema: PrimitiveSchema,
}

impl Compiler {
    /// Creates a compiler for the database described by `schema_json` (the JSON produced by
    /// running the dialect's [introspection query](crate::Dialect::introspection_sql)).
    ///
    /// # Errors
    ///
    /// Returns an [`ErrorKind::Schema`](crate::ErrorKind::Schema) error if `schema_json` is not
    /// valid JSON, doesn't have the expected structure, or is internally inconsistent (e.g. a link
    /// refers to a table that isn't in the schema).
    pub fn new(schema_json: &str, options: Options) -> Result<Self, Error> {
        let primitive_schema = serde_json::from_str::<PrimitiveSchema>(schema_json)
            .map_err(|e| Error::schema(format!("The schema is not valid: {e}.")))?;
        let schema = Schema::try_from(primitive_schema.clone())?;
        Ok(Self {
            options,
            schema,
            primitive_schema,
        })
    }
}

/// What the analysis and the modification of code are built on (see [`crate::analysis`] and
/// [`crate::codemod`]).
impl Compiler {
    pub(crate) fn options(&self) -> &Options {
        &self.options
    }

    /// The database that queries are compiled against.
    pub(crate) fn schema(&self) -> &Schema {
        &self.schema
    }

    /// The database as it would be with `edit` made to it: something renamed or removed.
    ///
    /// # Errors
    ///
    /// Returns an [`ErrorKind::Schema`](crate::ErrorKind::Schema) error if the edit leaves the
    /// schema inconsistent, as when a column that a link starts from is given the name of another
    /// such column of its table.
    pub(crate) fn edited_schema(&self, edit: SchemaEdit) -> Result<Schema, Error> {
        Schema::try_from(self.primitive_schema.edited(edit))
    }

    /// A compiler for the database as it would be with `edit` made to it, with the given options.
    #[cfg(test)]
    pub(crate) fn with_edited_schema(
        &self,
        edit: SchemaEdit,
        options: Options,
    ) -> Result<Compiler, Error> {
        let primitive_schema = self.primitive_schema.edited(edit);
        let schema = Schema::try_from(primitive_schema.clone())?;
        Ok(Compiler {
            options,
            schema,
            primitive_schema,
        })
    }

    /// Traces `query`: compiles it as [`Compiler::compile_query`] does, and reports what it refers
    /// to and what the columns of its result are. See [`trace::trace`].
    #[cfg(test)]
    pub(crate) fn trace(&self, query: Query, forced: Forced) -> Result<trace::Trace, Error> {
        trace::trace(&self.options, &self.schema, query, forced)
    }

    /// Traces definitions that have no query. See [`trace::trace_definitions`].
    #[cfg(test)]
    pub(crate) fn trace_definitions(
        &self,
        definitions: &Definitions,
        forced: Forced,
    ) -> Result<trace::Trace, Error> {
        trace::trace_definitions(&self.options, &self.schema, definitions, forced)
    }
}

impl Compiler {
    /// Compiles Querydown source code into SQL plus its column and query annotations.
    ///
    /// # Errors
    ///
    /// - An [`ErrorKind::Syntax`](crate::ErrorKind::Syntax) error if `input` is not valid
    ///   Querydown. Its [`span`](Error::span) locates the problem within `input`; use
    ///   [`Error::render`] with `input` to display it.
    /// - An [`ErrorKind::Compile`](crate::ErrorKind::Compile) error if `input` is valid Querydown
    ///   that can't be compiled against the schema (e.g. it refers to a column that doesn't exist).
    ///   Its [`span`](Error::span) locates the construct at fault within `input`.
    pub fn compile(&self, input: String) -> Result<CompileResult, Error> {
        self.compile_query(parse(&input)?)
    }

    /// Compiles an already-parsed [`Query`] into SQL plus its column and query annotations.
    ///
    /// This is the lower-level counterpart to [`Compiler::compile`], which parses source code
    /// before compiling it. It exists so that a consumer can parse the sections of a query
    /// independently — via the parser crate's section parsers — reassemble them with
    /// [`Query::from_parts`], and then compile the result, rather than handing over a single string.
    ///
    /// # Errors
    ///
    /// Returns an [`ErrorKind::Compile`](crate::ErrorKind::Compile) error if the query can't be
    /// compiled against the schema. Its [`span`](Error::span) locates the construct at fault, as
    /// recorded in the query's syntax tree: when the query was assembled from sections, the span is
    /// relative to the text of the error's [`section`](Error::section).
    pub fn compile_query(&self, mut query: Query) -> Result<CompileResult, Error> {
        let query_annotation = query.annotation.take();
        let recorder = Recorder::default();
        let (final_stage, _) = compile_whole(&self.options, &self.schema, query, &recorder, None)?;

        // Rendering only needs the dialect (for quoting), so the base table chosen here is
        // irrelevant; any real table works (and the query's own base table may be a user-defined
        // table that does not exist in the schema).
        let any_table = self
            .schema
            .tables
            .values()
            .next()
            .ok_or_else(msg::schema_has_no_tables)?;
        let mut render_scope = Scope::build_with_base_table(&self.options, &self.schema, any_table);

        Ok(CompileResult {
            sql: format!("{};", final_stage.select.render(&mut render_scope)),
            column_annotations: final_stage.column_annotations,
            query_annotation,
        })
    }

    /// The names of the columns that `query` outputs, which are the columns available to a later
    /// pipeline stage (or to a query using it as a user-defined table). Used by autocompletion.
    pub(crate) fn output_column_names(&self, query: Query) -> Result<Vec<String>, Error> {
        let recorder = Recorder::default();
        let user_tables = compile_user_tables(
            &self.options,
            &self.schema,
            &query.definitions.tables,
            Some(&query),
            &recorder,
            None,
        )?;
        let cx = Context {
            options: &self.options,
            schema: &self.schema,
            reserved: &user_tables.reserved,
            recorder: &recorder,
        };
        let stage = compile_pipeline(cx, query, &user_tables.tables, true)?;
        Ok(stage.output_names)
    }
}

pub(crate) use self::scope::is_builtin_constant;

/// Whether `name` is the name of a built-in function that's applied to one value (`|name`): what
/// a user-defined function of that name would take the place of.
pub(crate) fn is_builtin_scalar_function(name: &str) -> bool {
    functions::get_standard_scalar_functions().contains_key(name)
}

/// What every part of a query is compiled with.
#[derive(Clone, Copy)]
struct Context<'a> {
    options: &'a Options,
    schema: &'a Schema,
    /// The names that the compiler's own CTEs must not have (see [`ReservedNames`]).
    reserved: &'a ReservedNames,
    /// What the compiler reports its name resolutions to, when the query is being traced (see
    /// [`trace`]).
    recorder: &'a Recorder,
}

/// Compiles a whole query — its user-defined tables, and then its pipeline — into the
/// [`StageOutput`] of its final stage, whose `SELECT` is the whole query's (but for its rendering).
/// Also returns the user-defined tables.
///
/// With `forced`, the query is being traced, and that says which definitions are traced whether or
/// not the query uses them (see [`Forced`]).
fn compile_whole(
    options: &Options,
    schema: &Schema,
    query: Query,
    recorder: &Recorder,
    forced: Option<Forced>,
) -> Result<(StageOutput, UserTables), Error> {
    let roots = forced.map(|forced| TraceRoots {
        query: Some(&query),
        forced,
    });
    let mut user_tables = compile_user_tables(
        options,
        schema,
        &query.definitions.tables,
        None,
        recorder,
        roots,
    )?;
    let cx = Context {
        options,
        schema,
        reserved: &user_tables.reserved,
        recorder,
    };
    let mut final_stage = compile_pipeline(cx, query, &user_tables.tables, false)?;

    // The user-defined-table CTEs must come before any the main query produced, since the main
    // query references them.
    let mut ctes = std::mem::take(&mut user_tables.ctes);
    ctes.append(&mut final_stage.select.ctes);
    final_stage.select.ctes = ctes;

    // Pagination applies to the result set as a whole, so only the outermost query is limited:
    // never a user-defined table, an earlier pipeline stage, or a subquery.
    final_stage.select.limit = options.limit;
    final_stage.select.offset = options.offset;
    Ok((final_stage, user_tables))
}

/// Whether two user-defined tables named `a` and `b` have the same name, under the identifier
/// resolution of `options`.
fn same_table_name(options: &Options, a: &str, b: &str) -> bool {
    let lookup = HashMap::from([(a.to_owned(), ())]);
    options.resolve_identifier(&lookup, b).is_some()
}

/// Whether a later definition replaces the user-defined table `defs[index]`: the last definition
/// of a name is the only one that counts.
fn is_replaced(options: &Options, defs: &[TableDef], index: usize) -> bool {
    defs[index + 1..]
        .iter()
        .any(|later| same_table_name(options, &later.name, &defs[index].name))
}

/// Which user-defined tables are traced, when a query is being traced: those that the roots use,
/// directly or through others. The rest are compiled all the same (so that an error in one is
/// reported as it is when the query is compiled), but nothing is recorded of them.
#[derive(Clone, Copy)]
struct TraceRoots<'q> {
    /// The query, whose base tables are roots. `None` when only definitions are being traced.
    query: Option<&'q Query>,
    /// The definitions that are roots whether or not the query uses them.
    forced: Forced,
}

/// Compiles the user-defined tables (`#name = #( ... )`) of a query. Each one becomes a CTE,
/// plus a synthetic `Table` (named after the definition) representing its output columns, which
/// another user-defined table, or the query itself, can use as its base table.
///
/// The tables can be defined in any order: each is compiled (and its CTE emitted) after the
/// tables it uses, and otherwise in the order they're written. When a name is defined more than
/// once, only the last definition counts, everywhere. A table that uses itself, directly or
/// through others, is an error.
///
/// With `needed_by`, only the tables that the query uses (directly or through others) are
/// compiled. That's for autocompletion, which compiles a query whose other definitions may be
/// incomplete.
///
/// When the query is being traced, `trace_roots` says which of the tables are traced.
fn compile_user_tables(
    options: &Options,
    schema: &Schema,
    defs: &[TableDef],
    needed_by: Option<&Query>,
    recorder: &Recorder,
    trace_roots: Option<TraceRoots>,
) -> Result<UserTables, Error> {
    // The last definition of a name is the only one that counts.
    let defs: Vec<&TableDef> = defs
        .iter()
        .enumerate()
        .filter(|(i, _)| !is_replaced(options, defs, *i))
        .map(|(_, def)| def)
        .collect();
    let lookup: HashMap<String, usize> = defs
        .iter()
        .enumerate()
        .map(|(i, def)| (def.name.clone(), i))
        .collect();
    // The user-defined table that a base table refers to, if it refers to one. (A user-defined
    // table is never in a schema.)
    let resolve = |name: &TableName| {
        (!name.has_schema())
            .then(|| options.resolve_identifier(&lookup, &name.name).copied())
            .flatten()
    };
    // The user-defined tables that each one uses as a base table, and where it names them.
    let uses: Vec<Vec<(usize, Loc)>> = defs
        .iter()
        .map(|def| {
            base_tables(&def.query)
                .filter_map(|(name, loc)| resolve(name).map(|i| (i, loc)))
                .collect()
        })
        .collect();
    let roots: Vec<usize> = match needed_by {
        None => (0..defs.len()).collect(),
        Some(query) => base_tables(query)
            .filter_map(|(name, _)| resolve(name))
            .collect(),
    };
    let mut ordering = Ordering {
        uses: &uses,
        done: vec![false; defs.len()],
        stack: vec![],
        order: vec![],
    };
    for root in roots {
        if let Err((cycle, loc)) = ordering.visit(root) {
            let names: Vec<&str> = cycle.iter().map(|&i| defs[i].name.as_str()).collect();
            let mut error = msg::user_table_defined_in_terms_of_itself(&names);
            // Within its own definition, a user-defined table's name refers to itself, even
            // when the schema has a table of that name.
            if let Some(table) = schema.find_table(options, &TableName::new(names[0])) {
                error = error.with_hint(msg::user_table_hides_table_hint(
                    names[0],
                    &table.written_name(),
                ));
            }
            return Err(error.at(loc));
        }
    }

    // When the query is being traced: whether each table is traced, which it is when a root
    // uses it, directly or through others.
    let traced: Option<Vec<bool>> = trace_roots.map(|roots| {
        let mut traced = vec![false; defs.len()];
        let mut pending: Vec<usize> = roots
            .query
            .into_iter()
            .flat_map(base_tables)
            .filter_map(|(name, _)| resolve(name))
            .chain((0..defs.len()).filter(|&i| roots.forced.forces(defs[i].name_loc)))
            .collect();
        while let Some(i) = pending.pop() {
            if !std::mem::replace(&mut traced[i], true) {
                pending.extend(uses[i].iter().map(|(used, _)| *used));
            }
        }
        traced
    });

    let cte_names = user_table_cte_names(schema, &defs);
    let reserved = ReservedNames::new(
        schema
            .namespace
            .tables
            .keys()
            .cloned()
            .chain(cte_names.iter().cloned()),
    );
    let cx = Context {
        options,
        schema,
        reserved: &reserved,
        recorder,
    };
    let mut ctes = Vec::with_capacity(ordering.order.len());
    let mut tables: Vec<Table> = Vec::with_capacity(ordering.order.len());
    for i in ordering.order {
        let def = defs[i];
        let is_traced = traced.as_ref().is_none_or(|traced| traced[i]);
        let mute = (!is_traced).then(|| recorder.mute());
        // The tables that this one uses are compiled already, since they come first.
        let stage = compile_pipeline(cx, def.query.clone(), &tables, true)?;
        drop(mute);
        let mut table =
            build_pipeline_table(def.name.clone(), &stage.output_names, &stage.output_types);
        if cte_names[i] != def.name {
            table.cte_name = Some(cte_names[i].clone());
        }
        if let Some(columns) = &stage.traced {
            table.trace = Some(TableTrace::new(
                Some(DefinitionId::table_definition(def)),
                columns,
            ));
        }
        tables.push(table);
        ctes.push(Cte {
            alias: cte_names[i].clone(),
            select: stage.select,
            // User-defined-table CTEs are used as a base table (via `FROM`), not joined, so this
            // field is never consulted.
            join_column_name: String::new(),
        });
    }
    Ok(UserTables {
        ctes,
        tables,
        reserved,
    })
}

/// The name of each user-defined table's CTE. It's the table's own name, unless a CTE of that
/// name would hide a table of the current schema (which the SQL may refer to, as in a join), or
/// has the name of another user-defined table's CTE. Then it's the name followed by `_1`, `_2`,
/// and so on, whichever is free. Names are compared without regard to case, as DuckDB compares
/// them. (The compiler's own CTEs, such as `cte0`, avoid these names instead: see
/// [`ReservedNames`].)
fn user_table_cte_names(schema: &Schema, defs: &[&TableDef]) -> Vec<String> {
    let real: HashSet<String> = schema
        .namespace
        .tables
        .keys()
        .map(|name| name.to_lowercase())
        .collect();
    let mut taken: HashSet<String> = real
        .iter()
        .cloned()
        .chain(defs.iter().map(|def| def.name.to_lowercase()))
        .collect();
    let mut assigned: HashSet<String> = HashSet::new();
    defs.iter()
        .map(|def| {
            let own = def.name.to_lowercase();
            let name = if real.contains(&own) || assigned.contains(&own) {
                (1..)
                    .map(|n| format!("{}_{n}", def.name))
                    .find(|name| !taken.contains(&name.to_lowercase()))
                    .unwrap()
            } else {
                def.name.clone()
            };
            taken.insert(name.to_lowercase());
            assigned.insert(name.to_lowercase());
            name
        })
        .collect()
}

/// The compiled user-defined tables of a query (see [`compile_user_tables`]).
struct UserTables {
    /// The tables' CTEs, each after those of the tables it uses.
    ctes: Vec<Cte>,
    /// The tables, for use as base tables.
    tables: Vec<Table>,
    /// The names that the compiler's own CTEs must not have, anywhere in the SQL: the tables of
    /// the current schema, and the user-defined tables' CTEs.
    reserved: ReservedNames,
}

/// The base tables of `query`'s first stage (one for each query of its union), and where each is
/// written.
fn base_tables(query: &Query) -> impl Iterator<Item = (&TableName, Loc)> {
    std::iter::once((&query.base_table, query.base_table_loc)).chain(
        query
            .unions
            .iter()
            .map(|member| (&member.base_table, member.base_table_loc)),
    )
}

/// Puts user-defined tables in the order to compile them in: each after the tables that it uses,
/// and otherwise in the order they're visited. It's a depth-first search, which finds a cycle as a
/// table that uses one of the tables being visited.
struct Ordering<'u> {
    /// The tables that each table uses, and where it names them.
    uses: &'u [Vec<(usize, Loc)>],
    done: Vec<bool>,
    /// The tables being visited, each using the next.
    stack: Vec<usize>,
    order: Vec<usize>,
}

impl Ordering<'_> {
    /// Puts table `i` in the order, after the tables it uses. On finding a cycle, returns the
    /// tables of the cycle, starting with the one that's used again, and where it's named.
    fn visit(&mut self, i: usize) -> Result<(), (Vec<usize>, Loc)> {
        if self.done[i] {
            return Ok(());
        }
        self.stack.push(i);
        for &(used, loc) in &self.uses[i] {
            if let Some(start) = self.stack.iter().position(|&j| j == used) {
                return Err((self.stack[start..].to_vec(), loc));
            }
            self.visit(used)?;
        }
        self.stack.pop();
        self.done[i] = true;
        self.order.push(i);
        Ok(())
    }
}

/// Compiles a whole query (which may itself be a multi-stage `~~~` pipeline, beginning with a `+++`
/// union) into a single [`StageOutput`]. `extra_tables` are synthetic base tables — the user-defined
/// tables already in scope — that the query's first stage (each query of its union) may use as its
/// base table in addition to the schema's tables.
///
/// When `final_is_cte` is true, the pipeline's final stage is given explicit column aliases (exactly
/// like a non-final stage), so that the whole result can itself be materialized as a CTE — this is
/// how a user-defined table is compiled.
///
/// The CTEs that the compiler names for itself avoid the reserved names of `cx`.
fn compile_pipeline(
    cx: Context,
    query: Query,
    extra_tables: &[Table],
    final_is_cte: bool,
) -> Result<StageOutput, Error> {
    let reserved = cx.reserved;
    let transformations = if query.transformations.is_empty() {
        vec![Transformation::default()]
    } else {
        query.transformations
    };
    let n_stages = transformations.len();
    let mut unions = query.unions;

    // Each non-final stage of the pipeline is compiled into a CTE. The CTE is also represented as a
    // synthetic `Table` (with the same name as the CTE) whose columns are the stage's output
    // columns, so that the next stage can reference them as if they were real columns.
    let mut synthetic_tables: Vec<Table> = Vec::new();
    let mut pipeline_ctes: Vec<Cte> = Vec::new();
    let mut final_stage: Option<StageOutput> = None;
    let mut pipe_index = 0;

    for (i, transformation) in transformations.into_iter().enumerate() {
        let is_final = i == n_stages - 1;
        // When the whole pipeline's output will itself become a CTE, even the final stage is given
        // explicit column aliases, just like a non-final stage.
        let is_last = is_final && !final_is_cte;
        // A later stage's base table borrows from `synthetic_tables` only within this expression,
        // so that we can push to `synthetic_tables` after.
        let stage = if i == 0 {
            let first = UnionMember {
                base_table: query.base_table.clone(),
                base_table_loc: query.base_table_loc,
                transformation,
            };
            // The union is performed first, so its members all belong to the first stage.
            let members = std::iter::once(first)
                .chain(std::mem::take(&mut unions))
                .collect();
            compile_union(cx, members, &query.definitions, extra_tables, is_last)?
        } else {
            compile_stage(
                cx,
                &synthetic_tables[i - 1],
                transformation,
                &query.definitions,
                is_last,
            )?
        };

        if is_final {
            final_stage = Some(stage);
        } else {
            let cte_alias = loop {
                let name = format!("{PIPELINE_CTE_ALIAS_PREFIX}{pipe_index}");
                pipe_index += 1;
                if !reserved.contains(&name) {
                    break name;
                }
            };
            let mut table =
                build_pipeline_table(cte_alias.clone(), &stage.output_names, &stage.output_types);
            if let Some(columns) = &stage.traced {
                table.trace = Some(TableTrace::new(None, columns));
            }
            synthetic_tables.push(table);
            pipeline_ctes.push(Cte {
                alias: cte_alias,
                select: stage.select,
                // Pipeline CTEs are used as a stage's base table (via `FROM`), not joined, so this
                // field is never consulted.
                join_column_name: String::new(),
            });
        }
    }

    // The unwrap is safe because `n_stages >= 1`, so the final stage is always produced.
    let mut final_stage = final_stage.unwrap();
    // The pipeline CTEs must come before any CTEs the final stage produces for its own joins, since
    // later pipeline stages reference earlier ones.
    pipeline_ctes.append(&mut final_stage.select.ctes);
    final_stage.select.ctes = pipeline_ctes;
    Ok(final_stage)
}

/// Compiles a scalar subquery (`#( ... )`) into a parenthesized `(SELECT ...)` SQL expression, to be
/// inlined wherever the subquery's value is referenced. The inner query is expected to produce a
/// single value.
pub(super) fn convert_subquery(query: Query, scope: &mut Scope) -> Result<SqlExpr, Error> {
    if scope.bans_subqueries() {
        return Err(msg::subquery_in_lambda());
    }
    let reserved = scope.reserved_cte_names().clone();
    let recorder = scope.recorder().clone();
    let cx = Context {
        options: scope.options,
        schema: scope.schema,
        reserved: &reserved,
        recorder: &recorder,
    };
    let stage = compile_pipeline(cx, query, &[], false)?;
    // Rendering only reads the dialect from the scope, so rendering the subquery with the enclosing
    // scope is safe and does not disturb the outer query's compilation state.
    let sql = stage.select.render(scope);
    Ok(SqlExpr::atom(format!("({sql})")))
}

/// Compiles the first stage of a query pipeline: the union of `members`, each of which reads from its
/// own base table (resolved among the schema's tables and the user-defined tables in
/// `extra_tables`). With a single member, this is simply that member's query.
///
/// The union is a `UNION ALL` of the members' selects, so it keeps any duplicate rows. Its columns are named as in the last member
/// (wherever that member names a column, and otherwise as in the first), so the first member's
/// columns — which name the columns of a SQL `UNION` — take those names as aliases. As in
/// [`compile_stage`], a non-final stage's columns are all given explicit, unique aliases.
fn compile_union(
    cx: Context,
    members: Vec<UnionMember>,
    definitions: &Definitions,
    extra_tables: &[Table],
    is_last: bool,
) -> Result<StageOutput, Error> {
    let compile_member = |member: UnionMember, is_last: bool| {
        let base_table =
            resolve_base_table(cx.options, cx.schema, &member.base_table, extra_tables)
                .map_err(|err| err.at(member.base_table_loc))?;
        trace::record_base_table(cx.recorder, cx.schema, base_table, member.base_table_loc);
        compile_stage(cx, base_table, member.transformation, definitions, is_last)
    };
    if members.len() == 1 {
        let member = members.into_iter().next().unwrap();
        return compile_member(member, is_last);
    }

    // A union doesn't preserve the order of its members' rows, so sorting one would be misleading.
    if let Some(loc) = members.iter().find_map(|m| sort_loc(&m.transformation)) {
        return Err(msg::sorting_within_union().at(loc));
    }
    let mut outputs = Vec::with_capacity(members.len());
    for member in members {
        let loc = member.base_table_loc;
        // Each member is compiled as if it were the final stage, so that its columns keep their
        // own aliases; the union's column names are settled below.
        outputs.push((compile_member(member, true)?, loc));
    }
    let width = outputs[0].0.select.columns.len();
    for (output, loc) in &outputs[1..] {
        let actual = output.select.columns.len();
        if actual != width {
            return Err(msg::union_column_count_mismatch(width, actual).at(*loc));
        }
    }

    let mut outputs: Vec<StageOutput> = outputs.into_iter().map(|(output, _)| output).collect();
    // An annotation applies to the union's column, wherever it was written; if several members
    // annotate the same column, the last of them wins, like its name.
    let column_annotations = (0..width)
        .map(|i| {
            outputs
                .iter()
                .rev()
                .find_map(|output| output.column_annotations[i].clone())
        })
        .collect();
    let output_types = (0..width)
        .map(|i| union_type(outputs.iter().map(|output| &output.output_types[i])))
        .collect();
    // When the query is being traced, each member describes its columns.
    let traced: Option<Vec<Vec<OutputColumn>>> = outputs
        .iter_mut()
        .map(|output| output.traced.take())
        .collect();
    let last = outputs.pop().unwrap();
    let mut first = outputs.remove(0);
    // Each column is named by the last member, unless that member leaves it unnamed, in which case
    // the first member's name for it stands (as it would in SQL).
    let named: Vec<bool> = (0..width)
        .map(|i| last.named[i] || first.named[i])
        .collect();
    let names: Vec<String> = (0..width)
        .map(|i| {
            let source = if last.named[i] { &last } else { &first };
            source.output_names[i].clone()
        })
        .collect();
    let mut traced =
        traced.map(|members| trace::union_columns(members, &first.named, &last.named, cx.schema));
    let output_names = if is_last {
        // Only the columns whose names the first member doesn't already give them need aliases.
        for (i, column) in first.select.columns.iter_mut().enumerate() {
            if last.named[i] && !(first.named[i] && first.output_names[i] == names[i]) {
                column.alias = Some(names[i].clone());
            }
        }
        names
    } else {
        let names = match &mut traced {
            Some(traced) => {
                let unique_names = dedupe_names(names.clone());
                trace::forget_changed_names(traced, &names, &unique_names);
                unique_names
            }
            None => dedupe_names(names),
        };
        for (column, name) in first.select.columns.iter_mut().zip(&names) {
            column.alias = Some(name.clone());
        }
        names
    };
    first.select.unions = outputs
        .into_iter()
        .map(|output| output.select)
        .chain(std::iter::once(last.select))
        .collect();
    Ok(StageOutput {
        select: first.select,
        output_names,
        named,
        output_types,
        column_annotations,
        traced,
    })
}

/// The type of a union's column, given the type of that column in each member. It has a type only
/// if every member agrees on it, with one allowance: dates and timestamps unite as the database
/// unites them, into a timestamp (a zoned one if any member's is).
fn union_type<'a>(types: impl Iterator<Item = &'a ValueType> + Clone) -> ValueType {
    let mut rest = types.clone();
    let Some(first) = rest.next() else {
        return ValueType::Unknown;
    };
    if rest.all(|t| t == first) {
        first.clone()
    } else if types.clone().all(ValueType::is_temporal) {
        ValueType::Time {
            has_tz: types.into_iter().any(ValueType::is_zoned),
        }
    } else {
        ValueType::Unknown
    }
}

/// Where `transformation` sorts its result, if it does: its first standalone sort expression, or
/// else the first result column with a sort flag.
fn sort_loc(transformation: &Transformation) -> Option<Loc> {
    if let Some(sort) = transformation.sorting.first() {
        return Some(sort.expr.loc);
    }
    transformation
        .result_columns
        .iter()
        .flat_map(|statement| match statement {
            ResultColumnStatement::Spec(spec) => std::slice::from_ref(spec),
            ResultColumnStatement::Glob(glob) => glob.specs.as_slice(),
        })
        .find(|spec| spec.column_control.sort.is_some())
        .map(|spec| spec.expr.loc)
}

/// Compiles a single stage of a query pipeline into a [`Select`], using `base_table` as the
/// stage's base table. For a non-final stage, every output column is given an explicit alias so
/// that the resulting CTE has well-defined column names for the next stage to reference.
fn compile_stage(
    cx: Context,
    base_table: &Table,
    transformation: Transformation,
    definitions: &Definitions,
    is_last: bool,
) -> Result<StageOutput, Error> {
    let Context {
        options,
        schema,
        reserved,
        recorder,
    } = cx;
    let Definitions {
        constants,
        functions,
        custom_comparisons,
        computed_columns,
        tables: _,
    } = definitions;
    let mut scope = Scope::build_with_base_table(options, schema, base_table);
    scope.reserve_cte_names(reserved.clone());
    scope.set_recorder(recorder.clone());
    // The query's definitions are in scope for every stage of the pipeline.
    scope.register_constants(constants.to_vec());
    scope.register_functions(functions.to_vec());
    scope.register_custom_comparisons(custom_comparisons.to_vec())?;
    scope.register_computed_columns(computed_columns.to_vec())?;

    // SQL disallows window functions in a `WHERE` clause. When a stage's conditions reference a
    // window function, the conditions that do are split off from the rest. An inner query (a CTE)
    // selects the base table's rows that pass the other conditions, along with the value of each
    // window function, computed over those rows. The stage then reads from that CTE in place of its
    // base table, under the base table's own alias, so that everything else about the stage —
    // result columns, grouping, sorting, related records — compiles exactly as it otherwise would.
    // Its `WHERE` applies the window conditions, referencing the precomputed values.
    let SplitConditions {
        inner: inner_conditions,
        outer: outer_conditions,
        windows,
    } = extract_window_conditions(transformation.conditions);

    let mut select = select_from(base_table);
    let mut window_source_cte = None;
    if windows.is_empty() {
        select.conditions = convert_conditions(inner_conditions, &mut scope)?;
    } else {
        let source_alias = scope.get_cte_name(WINDOW_SOURCE_CTE_ALIAS);
        let mut source_scope = Scope::build_with_base_table(options, schema, base_table);
        source_scope.reserve_cte_names(reserved.clone());
        source_scope.set_recorder(recorder.clone());
        source_scope.register_constants(constants.to_vec());
        source_scope.register_functions(functions.to_vec());
        source_scope.register_custom_comparisons(custom_comparisons.to_vec())?;
        source_scope.register_computed_columns(computed_columns.to_vec())?;
        let mut source = select_from(base_table);
        source.conditions = convert_conditions(inner_conditions, &mut source_scope)?;
        (source.columns, _, _) = expand_base_table_columns(base_table, &source_scope);
        for (index, (window, loc)) in windows.into_iter().enumerate() {
            let alias = format!("{WINDOW_PROJECTION_ALIAS_PREFIX}{index}");
            let expr = Expr::new(ExprKind::Window(window.clone()), loc);
            let sql = convert_expr(expr, &mut source_scope)?;
            source.columns.push(Column::new(sql, Some(alias.clone())));
            let reference = scope.table_column_expr(scope.get_base_alias(), &alias);
            scope.add_window_substitution(window, reference);
        }
        (source.joins, source.ctes) = source_scope.decompose_join_tree();
        select.base_table = TableName::new(source_alias.clone());
        select.base_table_alias = Some(base_table.name.clone());
        window_source_cte = Some(Cte {
            alias: source_alias,
            select: source,
            // This CTE is used as the stage's base table (via `FROM`), not joined, so this field
            // is never consulted.
            join_column_name: String::new(),
        });
        select.conditions = convert_conditions(outer_conditions, &mut scope)?;
    }

    let standalone_sorting = convert_sort_exprs(transformation.sorting, &mut scope)?;
    let ConvertedResultColumns {
        mut columns,
        sorting: column_sorting,
        grouping,
        mut column_annotations,
        mut output_names,
        mut named,
        mut output_types,
        mut traced,
    } = convert_result_columns(transformation.result_columns, &mut scope)?;
    if let Some(window_loc) = scope.compiled_window().filter(|_| !grouping.is_empty()) {
        return Err(msg::window_in_grouped_stage().at(window_loc));
    }
    standalone_sorting.validate_grouped(&grouping)?;
    if columns.is_empty() {
        // With no explicit result columns, the stage emits every column of its base table. We list
        // them explicitly rather than emitting `SELECT *` so that the result set is exactly the
        // set of columns Querydown knows about, in a deterministic order.
        let (expanded, names, types) = expand_base_table_columns(base_table, &scope);
        column_annotations = vec![None; expanded.len()];
        named = vec![true; expanded.len()];
        columns = expanded;
        output_names = names;
        output_types = types;
        if traced.is_some() {
            traced = Some(trace::implicit_columns(base_table, schema));
        }
    }

    select.grouping = grouping;
    // Standalone `\\` sorts take precedence over column `\s` sorts, hence they come first.
    select.sorting = standalone_sorting
        .sorting
        .into_iter()
        .chain(column_sorting)
        .collect();

    let output_names = if is_last {
        output_names
    } else {
        // Force an explicit, unique alias on every column of a non-final stage so that the CTE
        // has deterministic column names matching its synthetic table.
        let names = match &mut traced {
            Some(traced) => {
                let names = dedupe_names(output_names.clone());
                trace::forget_changed_names(traced, &output_names, &names);
                names
            }
            None => dedupe_names(output_names),
        };
        for (column, name) in columns.iter_mut().zip(names.iter()) {
            column.alias = Some(name.clone());
        }
        names
    };

    select.columns = columns;
    (select.joins, select.ctes) = scope.decompose_join_tree();
    if let Some(cte) = window_source_cte {
        select.ctes.insert(0, cte);
    }

    Ok(StageOutput {
        select,
        output_names,
        named,
        output_types,
        column_annotations,
        traced,
    })
}

/// A `SELECT` from `table`, whose rows are addressed by the table's name: a user-defined table's
/// CTE may have another name (see [`Table::cte_name`]).
fn select_from(table: &Table) -> Select {
    match &table.cte_name {
        Some(cte_name) => Select {
            base_table_alias: Some(table.name.clone()),
            ..Select::from(cte_name.clone())
        },
        None => Select::from(table.qualified_name()),
    }
}

/// Compiles a stage's conditions, which become a `WHERE` clause. SQL permits neither window
/// functions nor aggregates of the rows being queried there, so each is banned meanwhile.
fn convert_conditions(conditions: ConditionSet, scope: &mut Scope) -> Result<SqlExpr, Error> {
    scope.with_window_ban(WindowBan::Condition, |scope| {
        scope.with_aggregate_ban(AggregateBan::Condition, |scope| {
            convert_condition_set(conditions, scope)
        })
    })
}

/// Builds an explicit, unaliased [`Column`] for every column of `base_table` (in column-id order),
/// returning the columns together with their names and types. Used when a stage has no explicit
/// result columns, so that it lists every known column rather than selecting `*`.
fn expand_base_table_columns(
    base_table: &Table,
    scope: &Scope,
) -> (Vec<Column>, Vec<String>, Vec<ValueType>) {
    let mut entries: Vec<&SchemaColumn> = base_table.columns.values().collect();
    entries.sort_by_key(|column| column.id);
    let mut columns = Vec::with_capacity(entries.len());
    let mut names = Vec::with_capacity(entries.len());
    let mut types = Vec::with_capacity(entries.len());
    for column in entries {
        let expr = scope.table_column_expr(&base_table.name, &column.name);
        columns.push(Column::new(expr, None));
        names.push(column.name.clone());
        types.push(column.r#type.clone());
    }
    (columns, names, types)
}

/// The compiled output of a single pipeline stage.
struct StageOutput {
    select: Select,
    /// The names of the stage's output columns, used to build the synthetic table for the next
    /// stage. Only meaningful for non-final stages.
    output_names: Vec<String>,
    /// Whether each output column has a name of its own, rather than an autogenerated one (see
    /// [`ConvertedResultColumns::named`]).
    named: Vec<bool>,
    /// The inferred type of each output column, used to type the columns of the synthetic table
    /// for the next stage (see [`build_pipeline_table`]).
    output_types: Vec<ValueType>,
    column_annotations: Vec<Option<AnnotationValue>>,
    /// When the query is being traced: a description of each output column (see [`trace`]).
    traced: Option<Vec<OutputColumn>>,
}

/// Resolves the query's base table by name, checking the user-defined tables in `extra_tables` first
/// (unless the name includes a schema, which a user-defined table never has) and then the schema's
/// tables.
fn resolve_base_table<'a>(
    options: &Options,
    schema: &'a Schema,
    name: &TableName,
    extra_tables: &'a [Table],
) -> Result<&'a Table, Error> {
    if !name.has_schema() {
        let extra_lookup: HashMap<String, usize> = extra_tables
            .iter()
            .enumerate()
            .map(|(i, table)| (table.name.clone(), i))
            .collect();
        if let Some(&i) = options.resolve_identifier(&extra_lookup, &name.name) {
            return Ok(&extra_tables[i]);
        }
    }
    schema.find_table_or(options, name, || {
        msg::base_table_not_found(&name.to_string())
    })
}

/// Builds a synthetic [`Table`] representing the output of a pipeline stage. The table's name
/// matches its CTE alias, and its columns are the stage's output columns. It has no links, so the
/// next stage can reference its columns directly but cannot traverse relationships from it.
///
/// Of the columns' types, only the dates, times, and durations are kept. Comparing a date with a
/// duration (`created_at:<1w`) means something that depends on those types, and it compiles to SQL
/// that the database rejects when they aren't known. Every other column is untyped, which (as
/// documented) makes the match operator compare it by exact equality.
fn build_pipeline_table(
    name: String,
    column_names: &[String],
    column_types: &[ValueType],
) -> Table {
    let mut columns = HashMap::new();
    let mut column_lookup = HashMap::new();
    for (index, column_name) in column_names.iter().enumerate() {
        let id = index + 1;
        let r#type = match column_types.get(index) {
            Some(t) if t.is_temporal() || *t == ValueType::Duration => t.clone(),
            _ => ValueType::Unknown,
        };
        columns.insert(
            id,
            SchemaColumn {
                id,
                name: column_name.clone(),
                r#type,
                type_name: None,
            },
        );
        column_lookup.insert(column_name.clone(), id);
    }
    Table {
        // This id is never used for schema lookups (the table is not in the schema), but we keep it
        // distinct from real table ids for clarity.
        id: usize::MAX,
        name,
        schema: vec![],
        cte_name: None,
        columns,
        column_lookup,
        forward_links_to_one: HashMap::new(),
        reverse_links_to_one: HashMap::new(),
        reverse_links_to_many: HashMap::new(),
        trace: None,
    }
}

/// Makes a list of column names unique by appending `_2`, `_3`, … to later duplicates. This keeps a
/// pipeline stage's synthetic-table column lookup unambiguous when two output columns would
/// otherwise share a name.
fn dedupe_names(names: Vec<String>) -> Vec<String> {
    let mut counts = HashMap::<String, usize>::new();
    names
        .into_iter()
        .map(|name| {
            let count = counts.entry(name.clone()).or_insert(0);
            *count += 1;
            if *count == 1 {
                name
            } else {
                format!("{name}_{count}")
            }
        })
        .collect()
}
