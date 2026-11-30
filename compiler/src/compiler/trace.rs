//! Tracing: compiling a query while recording what each name in it refers to, and where each column
//! of its result comes from.
//!
//! Tracing doesn't resolve names itself. It compiles the query as [`Compiler::compile_query`] does
//! (with the same errors), with a [`Recorder`] installed in every [`Scope`], which the compiler
//! tells what it resolved each name to, as it resolves it. Without a recorder (as when a query is
//! only being compiled) all of that does nothing.
//!
//! [`Compiler::compile_query`]: crate::Compiler::compile_query
//!
//! # References
//!
//! A [`Reference`] says that the code at a location refers to a [`RefTarget`]: a table or a column
//! of the database, or a definition. References are deduplicated, and sorted by where they are.
//!
//! A reference is either *written* or *implicit*:
//!
//! - A **written** reference (`implicit: false`) is located at exactly the text of a name, which
//!   resolves to its target under the compiler's identifier resolution. What that text is depends
//!   on the target:
//!
//!   | Target | Text at the location |
//!   | -- | -- |
//!   | `Table` | `#table`: the sigil and the name, with any schema (`#/sales/orders`) and backticks |
//!   | `Column` | the name alone, with its backticks if it's quoted |
//!   | `Definition` of a constant | the expression `@name` (within parentheses, when it's written in them) |
//!   | `Definition` of a function | the call's sigil and name: `\|name`, `@@name` (perhaps with space between) |
//!   | `Definition` of a computed column or custom comparison | the name alone, with its backticks if it's quoted |
//!   | `Definition` of a user-defined table | `#name` |
//!
//! - An **implicit** reference (`implicit: true`) is something the code depends on without naming
//!   it there. It's located at the code that depends on it (which isn't a name of the target), or
//!   nowhere ([`Loc::NONE`]), when that code wasn't parsed from source: e.g. the base table of a
//!   query assembled from sections.
//!
//! See [`Reference`] for what's recorded, and where.
//!
//! # Output columns
//!
//! [`Trace::columns`] describes each column of the query's result: see [`OutputColumn`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use querydown_parser::ast::{
    AggregateSortKey, Call, ColumnGlob, ComparisonSide, ComputedColumn, ConstantDef,
    CustomComparisonDef, Definitions, Expr, ExprKind, FormatStringPart, FunctionBody, FunctionDef,
    FunctionDimension, Loc, PathPart, PathPartKind, Query, TableDef,
};
use querydown_parser::error::Section;

use crate::{
    errors::msg,
    schema::{links::Link, Column as SchemaColumn, ColumnId, Schema, Table, TableId, ValueType},
    Error, Options,
};

use super::{
    expr::{convert_definition, convert_definition_with_env, resolve_computed_column},
    functions::{bind_assignments, bind_params, get_standard_scalar_functions, ScalarFuncMap},
    paths::{clarify_path, ClarifiedPathTail},
    scope::{is_builtin_constant, Expansion, Scope},
    Context, UserTables,
};

// -------------------------------------------------------------------------------------------------
// What a trace holds
// -------------------------------------------------------------------------------------------------

/// What tracing a query finds out about it. See the [module documentation](self).
#[derive(Debug)]
pub(crate) struct Trace {
    /// What the code refers to, deduplicated, in the order of where the references are: the
    /// references located in a whole query first, then those in each section (the prelude, the
    /// definitions, the conditions, the sorting, the display), each in the order of the source;
    /// the references with no location come last.
    pub references: Vec<Reference>,
    /// The columns of the query's result: those of the final stage of its pipeline. Empty when
    /// only definitions were traced.
    pub columns: Vec<OutputColumn>,
    /// The errors found in the definitions that were traced only because they were
    /// [forced](Forced). None of them keeps the query from compiling, since the query doesn't use
    /// what they're in (or uses it in a way that avoids them).
    pub definition_errors: Vec<(DefinitionId, Error)>,
}

/// A part of the source: a range of bytes of the text of a section (or of a whole query).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SourceSpan {
    pub section: Option<Section>,
    /// The offset of the first byte.
    pub start: usize,
    /// The offset after the last byte.
    pub end: usize,
}

impl SourceSpan {
    /// The part of the source that `loc` is, or `None` for [`Loc::NONE`].
    pub fn of(loc: Loc) -> Option<SourceSpan> {
        loc.span().map(|span| SourceSpan {
            section: loc.section(),
            start: span.start.offset,
            end: span.end.offset,
        })
    }

    /// The order of spans: a whole query's first, then each section's, each in source order.
    fn sort_key(&self) -> (u8, usize, usize) {
        let section = match self.section {
            None => 0,
            Some(Section::Prelude) => 1,
            Some(Section::Definitions) => 2,
            Some(Section::Conditions) => 3,
            Some(Section::Sorting) => 4,
            Some(Section::Display) => 5,
        };
        (section, self.start, self.end)
    }
}

/// The kinds of definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum DefinitionKind {
    Constant,
    Function,
    ComputedColumn,
    CustomComparison,
    /// A user-defined table (`#name = #( … )`).
    TableDefinition,
}

/// Identifies a definition written in the code being traced, by its kind and where its name is
/// written (its `name_loc`).
///
/// That tells apart two definitions of the same name: one that redefines another, or one that's
/// local to a subquery or to a user-defined table (`#( @x = 1 … )`), which is a definition of its
/// own. Definitions that weren't parsed from source have no location, so those of one kind all
/// share an id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct DefinitionId {
    pub kind: DefinitionKind,
    /// Where the definition's name is written: no sigil, but with its backticks when it's quoted.
    pub name: Option<SourceSpan>,
}

impl DefinitionId {
    pub fn new(kind: DefinitionKind, name_loc: Loc) -> Self {
        DefinitionId {
            kind,
            name: SourceSpan::of(name_loc),
        }
    }

    pub fn constant(def: &ConstantDef) -> Self {
        Self::new(DefinitionKind::Constant, def.name_loc)
    }

    pub fn function(def: &FunctionDef) -> Self {
        Self::new(DefinitionKind::Function, def.name_loc)
    }

    pub fn computed_column(def: &ComputedColumn) -> Self {
        Self::new(DefinitionKind::ComputedColumn, def.name_loc)
    }

    pub fn custom_comparison(def: &CustomComparisonDef) -> Self {
        Self::new(DefinitionKind::CustomComparison, def.name_loc)
    }

    pub fn table_definition(def: &TableDef) -> Self {
        Self::new(DefinitionKind::TableDefinition, def.name_loc)
    }
}

/// Something that code can refer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum RefTarget {
    /// A table of the database.
    Table(TableId),
    /// A column of a table of the database.
    Column(TableId, ColumnId),
    /// A definition written in the code: see [`DefinitionId`].
    Definition(DefinitionId),
}

/// A place in the code that refers to something. See the [module documentation](self) for what is
/// written at `loc`.
///
/// **Tables.** A written reference is recorded for the base table of a query (and of each query
/// of a union), for a `#table` within a path, and — when the definition is used, or
/// [forced](Forced) — for the `#table` that a computed column or a custom comparison is defined
/// on. A base table that names a user-defined table is a reference to that definition instead.
///
/// **Columns.** A written reference is recorded for each column named in a path, for a linking
/// column (the `blocker` of `#blocks(blocker)`), and for a column named among the adjustments of a
/// glob (the `id` of `$*(id \h)`). In a later stage of a pipeline, or in a query whose base table
/// is a user-defined table, a column is one of the result of the stage before (or of the table).
/// It's recorded as a reference to the column of the database (or the computed column) that it
/// takes its name from, when it takes it from one: see [`OutputColumn::inherited`].
///
/// **Definitions.** A written reference is recorded for `@name` naming a constant, for a call
/// naming a user-defined function, for a column in a path naming a computed column, and for the
/// column on the left of a comparison naming a custom comparison. Parameters, local assignments,
/// and built-ins aren't definitions, so nothing is recorded for them.
///
/// **Implicit references** are recorded for what a path needs in order to get from one table to
/// another, located at the part of the path that needs it:
///
/// - Where a path follows a foreign key column to the record it refers to, as `author` does in
///   `author.username`: the column referred to (`users.id`) and its table, at `author`. Nothing is
///   recorded when the column is only read (`$author`).
/// - Where a path leads to the records of a `#table`, as in `#comments`: the columns at both ends
///   of every link of the route, and each table along the route but the one that's named, at the
///   part (`#comments`, or all of `#blocks(blocker)`).
///
/// and for what the compiler finds for itself, rather than by a name written there:
///
/// - The table whose columns a glob lists, and each computed column that takes the place of one of
///   them, at the glob (`author.*`).
/// - The table that a default text search searches, or the custom comparison that configures the
///   search, at the search term.
/// - The custom comparison that compares a linked record (`author:alice`), at the last part of the
///   path to the record.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Reference {
    pub loc: Loc,
    pub target: RefTarget,
    pub implicit: bool,
}

impl Reference {
    /// The part of the source that the reference is located at, if it's located.
    pub fn span(&self) -> Option<SourceSpan> {
        SourceSpan::of(self.loc)
    }
}

/// Which definitions are traced though nothing uses them.
///
/// A definition that the query uses is traced as part of whatever uses it. One that's forced is
/// traced regardless:
///
/// - A computed column or a custom comparison is compiled on its own, against its table, with the
///   custom comparison's parameter bound to a placeholder (a string).
/// - A user-defined table is compiled as it always is. (All of them are, to report the errors that
///   compiling the query would. But a user-defined table of the prelude that nothing uses is
///   compiled without being traced.) One that a later definition of the same name replaces is
///   compiled apart.
/// - A constant or a function that nothing used can't be compiled, since what the paths in it mean
///   depends on where it's used. So its body is read instead: the constants and functions it names
///   are recorded (as the compiler would resolve them: a parameter or a local assignment hides a
///   constant, and a built-in constant can't be hidden), and the subqueries in it are compiled,
///   since they stand alone. Its paths stay unresolved, but for the tables they name (the
///   `#comments` of `#comments.body%list`), which are tables of the database wherever the
///   definition is used.
///
/// An error in a definition traced this way goes in [`Trace::definition_errors`], rather than
/// failing the trace — except in a user-defined table that isn't replaced, which fails the trace
/// as it fails compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Forced {
    /// Only what the query uses is traced.
    Nothing,
    /// Every definition of the code is traced: all but those located in the prelude
    /// ([`Section::Prelude`]).
    Code,
}

impl Forced {
    /// Whether the definition whose name is at `name_loc` is forced.
    pub(super) fn forces(self, name_loc: Loc) -> bool {
        self == Forced::Code && name_loc.section() != Some(Section::Prelude)
    }
}

/// A column of a query's result.
#[derive(Debug, Clone)]
pub(crate) struct OutputColumn {
    /// The type of the column's values, as far as the compiler can tell.
    pub value_type: ValueType,
    /// The database's own name for the type, when the column is a column of the database as it
    /// is: one with a [`lineage`](Self::lineage) that has no functions.
    pub type_name: Option<String>,
    /// The alias that the column is given (`-> name`), as written. For a column of a union, that's
    /// the alias in the query that names the column: the last one, if it names it, and otherwise
    /// the first.
    pub alias: Option<String>,
    /// The column of the database that the values come from, if they come from one. For a column
    /// of a union, every query of the union has to agree on it.
    pub lineage: Option<Lineage>,
    /// The column's expression. For a column that isn't written out (one that a glob stands for,
    /// or one of a query without result columns), that's the path to the column. For a column of a
    /// union, it's the expression in the first query.
    pub expr: Expr,
    /// Where the column comes from in the code. For a column of a union, there's one for each
    /// query of the union, in order; otherwise there's exactly one.
    pub origins: Vec<ColumnOrigin>,
    /// What the column takes its name from, when that's a column of the database or a computed
    /// column: the column has no alias, and is a path ending in that column (as written, or as a
    /// glob or a query without result columns lists it). A column of the result of a stage or a
    /// user-defined table that takes its name from such a column, in turn, inherits this from it.
    ///
    /// A name that had to be changed to tell it apart from another column's (`title_2`) isn't
    /// inherited.
    pub inherited: Option<RefTarget>,
}

/// The column of the database that a value comes from, and the functions applied to it since.
///
/// A value has a lineage when it's a column, perhaps with functions applied to it: a path to a
/// column (of the table, or of related records), a scalar function applied to such a value (the
/// value being its first argument), an aggregate function of it, or a window function of it.
/// User-defined functions, anonymous functions, computed columns, and constants are seen through.
/// Anything else has none: arithmetic, a comparison, a `?` case, a format string, a literal, a
/// count of records (`%count`, `#comments`), a subquery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Lineage {
    pub table: TableId,
    pub column: ColumnId,
    /// The functions applied to the column's value, innermost first.
    pub functions: Vec<LineageFunction>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LineageFunction {
    pub cardinality: Cardinality,
    /// The function's name, as written.
    pub name: String,
}

/// What a function is applied to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cardinality {
    /// One value (`|uppercase`).
    Scalar,
    /// The values of many records (`%max`).
    Aggregate,
    /// A window of records (`%%( … )%lag`).
    Window,
}

/// Where a column of a query's result comes from in the code.
#[derive(Debug, Clone)]
pub(crate) enum ColumnOrigin {
    /// A result column statement (`$title -> name`).
    Spec {
        /// The whole statement, from its `$` ([`ColumnSpec::loc`]).
        ///
        /// [`ColumnSpec::loc`]: querydown_parser::ast::ColumnSpec::loc
        loc: Loc,
        /// Its annotation, from its `@` through its `}`, or [`Loc::NONE`].
        annotation_loc: Loc,
    },
    /// One of the columns that a glob stands for (`$*`, `$author.*`).
    Glob {
        /// The whole statement, from its `$` through its adjustments
        /// ([`ColumnGlob::statement_loc`]).
        statement_loc: Loc,
        /// From the glob's head through its `*` ([`ColumnGlob::loc`]).
        glob_loc: Loc,
        /// The glob's adjustments, from their `(` through their `)`, or [`Loc::NONE`].
        specs_loc: Loc,
        /// The name of the column, as the table spells it.
        column: String,
        /// The adjustment for this column, if the glob has one: where it's written
        /// ([`ColumnSpec::loc`]), and where its annotation is, or [`Loc::NONE`]. When the glob
        /// has several for the column, this is the one whose annotation applies (the last that
        /// has one), or else the last.
        ///
        /// [`ColumnSpec::loc`]: querydown_parser::ast::ColumnSpec::loc
        adjustment: Option<(Loc, Loc)>,
    },
    /// One of the columns of the table, in a query that has no result columns.
    Implicit {
        /// The name of the column, as the table spells it.
        column: String,
    },
}

/// What is known of a table that isn't in the database (the result of a stage of a pipeline, or a
/// user-defined table), while a query is being traced.
#[derive(Debug)]
pub(crate) struct TableTrace {
    /// The definition of a user-defined table. `None` for the result of a stage.
    pub definition: Option<DefinitionId>,
    pub columns: HashMap<ColumnId, ColumnTrace>,
}

/// What is known of a column of a table that isn't in the database: what's kept of the
/// [`OutputColumn`] that it is.
#[derive(Debug, Clone)]
pub(crate) struct ColumnTrace {
    pub value_type: ValueType,
    pub lineage: Option<Lineage>,
    pub inherited: Option<RefTarget>,
}

impl TableTrace {
    /// The trace of the table that holds `columns`, in order, and is defined by `definition` (if
    /// it's a user-defined table).
    pub(super) fn new(definition: Option<DefinitionId>, columns: &[OutputColumn]) -> Rc<Self> {
        let columns = columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let trace = ColumnTrace {
                    value_type: column.value_type.clone(),
                    lineage: column.lineage.clone(),
                    inherited: column.inherited,
                };
                // As `build_pipeline_table` numbers the columns.
                (index + 1, trace)
            })
            .collect();
        Rc::new(TableTrace {
            definition,
            columns,
        })
    }
}

// -------------------------------------------------------------------------------------------------
// The recorder
// -------------------------------------------------------------------------------------------------

/// What the compiler reports its name resolutions to. Every [`Scope`] has one, shared by all the
/// scopes that compile a query. It records nothing unless it's [installed](Recorder::new), which
/// only [tracing](trace) does, so that compiling a query costs (and does) what it otherwise would.
#[derive(Clone, Default)]
pub(crate) struct Recorder(Option<Rc<RefCell<Recording>>>);

#[derive(Default)]
struct Recording {
    /// How many [`MuteGuard`]s are alive. Nothing is recorded meanwhile.
    muted: usize,
    references: Vec<Reference>,
    seen: HashSet<(Option<SourceSpan>, RefTarget, bool)>,
    /// Where the compiler made up a name of a definition of some kind, rather than finding it in
    /// the code. A reference to a definition of that kind located there is implicit.
    synthetic: HashSet<(SourceSpan, DefinitionKind)>,
    /// The constants and functions whose bodies have been compiled (while recording).
    expanded: HashSet<DefinitionId>,
}

/// Keeps a [`Recorder`] from recording, until dropped. See [`Recorder::mute`].
#[must_use]
pub(crate) struct MuteGuard(Option<Rc<RefCell<Recording>>>);

impl Drop for MuteGuard {
    fn drop(&mut self) {
        if let Some(recording) = &self.0 {
            recording.borrow_mut().muted -= 1;
        }
    }
}

impl Recorder {
    /// A recorder that records.
    fn new() -> Self {
        Recorder(Some(Rc::default()))
    }

    /// Whether the query is being traced.
    pub fn is_installed(&self) -> bool {
        self.0.is_some()
    }

    /// Whether what the compiler resolves is being recorded: the query is being traced, and the
    /// recorder isn't muted.
    pub fn is_active(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|recording| recording.borrow().muted == 0)
    }

    /// Stops recording until the guard is dropped. This is for when the compiler resolves names
    /// only to look at what they are (to infer a type, say), which it doesn't always do the way
    /// it does when it compiles them, and for compiling what isn't to be traced.
    pub fn mute(&self) -> MuteGuard {
        if let Some(recording) = &self.0 {
            recording.borrow_mut().muted += 1;
        }
        MuteGuard(self.0.clone())
    }

    /// Records that the code at `loc` refers to `target`. A reference with no location is
    /// implicit, whatever `implicit` says, and so is a reference to a definition whose name the
    /// compiler made up there (see [`Recorder::synthesize`]).
    pub fn record(&self, loc: Loc, target: RefTarget, implicit: bool) {
        let Some(recording) = &self.0 else {
            return;
        };
        let mut recording = recording.borrow_mut();
        if recording.muted > 0 {
            return;
        }
        let span = SourceSpan::of(loc);
        let synthetic = match (span, target) {
            (None, _) => true,
            (Some(span), RefTarget::Definition(id)) => {
                recording.synthetic.contains(&(span, id.kind))
            }
            _ => false,
        };
        let implicit = implicit || synthetic;
        if recording.seen.insert((span, target, implicit)) {
            recording.references.push(Reference {
                loc,
                target,
                implicit,
            });
        }
    }

    /// Records each of `references` (a location, a target, and whether it's implicit).
    pub fn record_all(&self, references: Vec<(Loc, RefTarget, bool)>) {
        for (loc, target, implicit) in references {
            self.record(loc, target, implicit);
        }
    }

    /// Notes that the compiler is about to resolve a name that it made up, of a definition of the
    /// given kind, in a syntax tree node located at `loc`: the name isn't written there, so the
    /// reference will be implicit.
    pub fn synthesize(&self, loc: Loc, kind: DefinitionKind) {
        let (Some(recording), Some(span)) = (&self.0, SourceSpan::of(loc)) else {
            return;
        };
        recording.borrow_mut().synthetic.insert((span, kind));
    }

    /// Notes that the body of the constant or function `id` is being compiled, so that what it
    /// refers to is being recorded.
    pub fn mark_expanded(&self, id: DefinitionId) {
        if let Some(recording) = &self.0 {
            let mut recording = recording.borrow_mut();
            if recording.muted == 0 {
                recording.expanded.insert(id);
            }
        }
    }

    fn is_expanded(&self, id: DefinitionId) -> bool {
        self.0
            .as_ref()
            .is_some_and(|recording| recording.borrow().expanded.contains(&id))
    }

    /// The references recorded, in order (see [`Trace::references`]).
    fn finish(&self) -> Vec<Reference> {
        let Some(recording) = &self.0 else {
            return vec![];
        };
        let mut references = std::mem::take(&mut recording.borrow_mut().references);
        // The sort is stable, so that references at one place stay in the order they were found.
        references.sort_by_key(|reference| match reference.span() {
            Some(span) => (0, span.sort_key(), reference.implicit),
            None => (1, (0, 0, 0), true),
        });
        references
    }
}

/// Records the base table that a query names at `loc`, which resolved to `table`.
pub(super) fn record_base_table(recorder: &Recorder, schema: &Schema, table: &Table, loc: Loc) {
    if !recorder.is_active() {
        return;
    }
    if schema.tables.contains_key(&table.id) {
        recorder.record(loc, RefTarget::Table(table.id), false);
    } else if let Some(definition) = table.trace.as_ref().and_then(|trace| trace.definition) {
        recorder.record(loc, RefTarget::Definition(definition), false);
    }
}

// -------------------------------------------------------------------------------------------------
// Tracing
// -------------------------------------------------------------------------------------------------

/// Traces `query`: compiles it against `schema`, as [`Compiler::compile_query`] does (failing
/// exactly when that fails, with the same error), and reports what it refers to and what the
/// columns of its result are.
///
/// The query's definitions are those of the prelude, if there is one, followed by the code's own.
/// The syntax tree nodes of the prelude are located in [`Section::Prelude`], which is how they're
/// told apart.
///
/// [`Compiler::compile_query`]: crate::Compiler::compile_query
pub(crate) fn trace(
    options: &Options,
    schema: &Schema,
    mut query: Query,
    forced: Forced,
) -> Result<Trace, Error> {
    query.annotation = None;
    let recorder = Recorder::new();
    let definitions = query.definitions.clone();
    let (final_stage, user_tables) =
        super::compile_whole(options, schema, query, &recorder, Some(forced))?;
    // Rendering the SQL needs a table of the schema, so compilation fails without one.
    if schema.tables.is_empty() {
        return Err(msg::schema_has_no_tables());
    }
    let mut definition_errors = Vec::new();
    let cx = Context {
        options,
        schema,
        reserved: &user_tables.reserved,
        recorder: &recorder,
    };
    force_definitions(
        cx,
        &definitions,
        &user_tables,
        forced,
        &mut definition_errors,
    );
    Ok(Trace {
        references: recorder.finish(),
        columns: final_stage.traced.unwrap_or_default(),
        definition_errors,
    })
}

/// Traces definitions that have no query: those of `definitions` that are [forced](Forced), along
/// with what they use.
///
/// This fails as compiling any query with these definitions would: when a user-defined table
/// doesn't compile, or when a computed column or a custom comparison is defined on a table that
/// doesn't exist.
pub(crate) fn trace_definitions(
    options: &Options,
    schema: &Schema,
    definitions: &Definitions,
    forced: Forced,
) -> Result<Trace, Error> {
    let recorder = Recorder::new();
    let roots = super::TraceRoots {
        query: None,
        forced,
    };
    let user_tables = super::compile_user_tables(
        options,
        schema,
        &definitions.tables,
        None,
        &recorder,
        Some(roots),
    )?;
    // In the order that a scope registers them in (see `compile_stage`).
    for def in &definitions.custom_comparisons {
        schema
            .find_table_or(options, &def.table, || {
                msg::custom_comparison_unknown_table(&def.table.to_string())
            })
            .map_err(|err| err.at(def.table_loc))?;
    }
    for def in &definitions.computed_columns {
        schema
            .find_table_or(options, &def.table, || {
                msg::computed_column_unknown_table(&def.table.to_string())
            })
            .map_err(|err| err.at(def.table_loc))?;
    }
    let mut definition_errors = Vec::new();
    let cx = Context {
        options,
        schema,
        reserved: &user_tables.reserved,
        recorder: &recorder,
    };
    force_definitions(
        cx,
        definitions,
        &user_tables,
        forced,
        &mut definition_errors,
    );
    Ok(Trace {
        references: recorder.finish(),
        columns: vec![],
        definition_errors,
    })
}

/// Traces the definitions that are forced, apart from the user-defined tables that count, which
/// were compiled along with the rest. See [`Forced`].
fn force_definitions(
    cx: Context,
    definitions: &Definitions,
    user_tables: &UserTables,
    forced: Forced,
    errors: &mut Vec<(DefinitionId, Error)>,
) {
    if forced == Forced::Nothing {
        return;
    }
    // A user-defined table that a later definition replaces is never compiled otherwise.
    for (index, def) in definitions.tables.iter().enumerate() {
        if !forced.forces(def.name_loc)
            || !super::is_replaced(cx.options, &definitions.tables, index)
        {
            continue;
        }
        let compiled = super::compile_pipeline(cx, def.query.clone(), &user_tables.tables, true);
        if let Err(error) = compiled {
            errors.push((DefinitionId::table_definition(def), error));
        }
    }
    // These go before the constants and functions, which they may turn out to use.
    for def in &definitions.computed_columns {
        if forced.forces(def.name_loc) {
            if let Err(error) = force_computed_column(cx, definitions, def) {
                errors.push((DefinitionId::computed_column(def), error));
            }
        }
    }
    for def in &definitions.custom_comparisons {
        if forced.forces(def.name_loc) {
            if let Err(error) = force_custom_comparison(cx, definitions, def) {
                errors.push((DefinitionId::custom_comparison(def), error));
            }
        }
    }
    let mut reader = Reader::new(cx, definitions);
    for def in &definitions.constants {
        let id = DefinitionId::constant(def);
        if forced.forces(def.name_loc) && !cx.recorder.is_expanded(id) {
            reader.read(&def.expr, &Locals::default());
            errors.extend(reader.errors.drain(..).map(|error| (id, error)));
        }
    }
    for def in &definitions.functions {
        let id = DefinitionId::function(def);
        if forced.forces(def.name_loc) && !cx.recorder.is_expanded(id) {
            let locals = Locals::default().with(&def.params);
            reader.read_body(&def.body, locals);
            errors.extend(reader.errors.drain(..).map(|error| (id, error)));
        }
    }
}

/// A scope for compiling a definition on its own, against `table`, with every definition in scope
/// (as for a stage of the query: see `compile_stage`).
fn definition_scope<'a>(
    cx: Context<'a>,
    definitions: &Definitions,
    table: &'a Table,
) -> Result<Scope<'a, 'a>, Error> {
    let mut scope = Scope::build_with_base_table(cx.options, cx.schema, table);
    scope.reserve_cte_names(cx.reserved.clone());
    scope.set_recorder(cx.recorder.clone());
    scope.register_constants(definitions.constants.to_vec());
    scope.register_functions(definitions.functions.to_vec());
    scope.register_custom_comparisons(definitions.custom_comparisons.to_vec())?;
    scope.register_computed_columns(definitions.computed_columns.to_vec())?;
    Ok(scope)
}

/// Compiles the computed column `def` as a column of its table, to trace it.
fn force_computed_column(
    cx: Context,
    definitions: &Definitions,
    def: &ComputedColumn,
) -> Result<(), Error> {
    let table = cx
        .schema
        .find_table_or(cx.options, &def.table, || {
            msg::computed_column_unknown_table(&def.table.to_string())
        })
        .map_err(|err| err.at(def.table_loc))?;
    let mut scope = definition_scope(cx, definitions, table)?;
    cx.recorder
        .record(def.table_loc, RefTarget::Table(table.id), false);
    // Within the definition that counts, the column's name refers to the definition itself, which
    // is an error. Within one that another replaces, it refers to the other.
    let counts = scope
        .get_computed_column_def(table.id, &def.name)
        .is_some_and(|winner| {
            DefinitionId::computed_column(winner) == DefinitionId::computed_column(def)
        });
    let _guard = match counts {
        true => Some(scope.enter_expansion(Expansion::ComputedColumn {
            table_id: table.id,
            table: table.written_name(),
            column: def.name.clone(),
        })?),
        false => None,
    };
    convert_definition(def.expr.clone(), vec![], &mut scope)?;
    Ok(())
}

/// The value that the parameter of a custom comparison is bound to when the comparison is compiled
/// on its own.
const PLACEHOLDER: &str = "placeholder";

/// Compiles the body of the custom comparison `def` as a condition on its table, with its
/// parameter bound to a placeholder, to trace it.
fn force_custom_comparison(
    cx: Context,
    definitions: &Definitions,
    def: &CustomComparisonDef,
) -> Result<(), Error> {
    let table = cx
        .schema
        .find_table_or(cx.options, &def.table, || {
            msg::custom_comparison_unknown_table(&def.table.to_string())
        })
        .map_err(|err| err.at(def.table_loc))?;
    let mut scope = definition_scope(cx, definitions, table)?;
    cx.recorder
        .record(def.table_loc, RefTarget::Table(table.id), false);
    let counts = scope
        .get_custom_comparison(table.id, &def.name)
        .is_some_and(|winner| {
            DefinitionId::custom_comparison(winner) == DefinitionId::custom_comparison(def)
        });
    let context = scope.context();
    let _guard = match counts {
        true => Some(scope.enter_expansion(Expansion::CustomComparison {
            table_id: table.id,
            table: def.table.to_string(),
            name: def.name.clone(),
        })?),
        false => None,
    };
    let value = Expr::from(ExprKind::String(PLACEHOLDER.to_string()));
    let env = scope.bind(
        &scope.globals(),
        def.param.clone(),
        value,
        scope.env(),
        context,
    );
    convert_definition_with_env(def.body.clone(), vec![], env, &mut scope)?;
    Ok(())
}

/// The names of the parameters and local assignments that an expression can see.
#[derive(Clone, Default)]
struct Locals(Vec<String>);

impl Locals {
    fn with(mut self, names: &[String]) -> Self {
        self.0.extend(names.iter().cloned());
        self
    }

    fn contains(&self, name: &str) -> bool {
        self.0.iter().any(|local| local == name)
    }
}

/// Reads the body of a constant or a function that nothing uses, recording the constants and
/// functions it names, and compiling its subqueries. See [`Forced`].
struct Reader<'a> {
    cx: Context<'a>,
    /// The definition that each name of a constant refers to: the last one of that name.
    constants: HashMap<&'a str, DefinitionId>,
    /// Likewise, for the functions.
    functions: HashMap<&'a str, DefinitionId>,
    builtin_functions: ScalarFuncMap,
    errors: Vec<Error>,
}

impl<'a> Reader<'a> {
    fn new(cx: Context<'a>, definitions: &'a Definitions) -> Self {
        Reader {
            cx,
            constants: definitions
                .constants
                .iter()
                .map(|def| (def.name.as_str(), DefinitionId::constant(def)))
                .collect(),
            functions: definitions
                .functions
                .iter()
                .map(|def| (def.name.as_str(), DefinitionId::function(def)))
                .collect(),
            builtin_functions: get_standard_scalar_functions(),
            errors: Vec::new(),
        }
    }

    fn read_all(&mut self, exprs: &[Expr], locals: &Locals) {
        for expr in exprs {
            self.read(expr, locals);
        }
    }

    /// Reads the body of a function whose parameters are among `locals`.
    fn read_body(&mut self, body: &FunctionBody, mut locals: Locals) {
        // Each assignment sees the parameters and the assignments before it.
        for assignment in &body.assignments {
            self.read(&assignment.expr, &locals);
            locals.0.push(assignment.name.clone());
        }
        self.read(&body.expr, &locals);
    }

    /// Reads a path. What its columns are depends on the table that the definition is used on,
    /// but a `#table` in it names a table of the database wherever it's used, and what's written
    /// in the filter of one can be read.
    fn read_path(&mut self, parts: &[PathPart], locals: &Locals) {
        for part in parts {
            if let PathPartKind::TableWithMany(many) = &part.kind {
                let Context {
                    options, schema, ..
                } = self.cx;
                let table = schema.find_table_or(options, &many.table, || {
                    msg::table_not_found(&many.table.to_string())
                });
                match table {
                    Ok(table) => {
                        let target = RefTarget::Table(table.id);
                        self.cx.recorder.record(many.table_loc, target, false);
                    }
                    Err(error) => self.errors.push(error.at(part.loc)),
                }
                self.read_all(&many.condition_set.entries, locals);
            }
        }
    }

    fn read_side(&mut self, side: &ComparisonSide, locals: &Locals) {
        match side {
            ComparisonSide::Expr(expr) => self.read(expr, locals),
            ComparisonSide::Expansion(set) => self.read_all(&set.entries, locals),
            ComparisonSide::Range(range) => {
                self.read(&range.lower.expr, locals);
                self.read(&range.upper.expr, locals);
            }
        }
    }

    fn read_call(&mut self, call: &Call, locals: &Locals) {
        if call.dimension == FunctionDimension::Scalar {
            // A user-defined function takes the place of a built-in function of the same name.
            if let Some(id) = self.functions.get(call.name.as_str()) {
                let target = RefTarget::Definition(*id);
                self.cx.recorder.record(call.name_loc, target, false);
            } else if !self.builtin_functions.contains_key(&call.name) {
                self.errors
                    .push(msg::unknown_scalar_function(&call.name).at(call.name_loc));
            }
        }
        self.read_all(&call.args, locals);
        for sort in &call.order_by {
            if let AggregateSortKey::Expr(expr) = &sort.key {
                self.read(expr, locals);
            }
        }
    }

    fn read(&mut self, expr: &Expr, locals: &Locals) {
        match &expr.kind {
            ExprKind::Variable(name) => {
                // As `convert_variable` resolves it.
                if is_builtin_constant(name) || locals.contains(name) {
                    return;
                }
                match self.constants.get(name.as_str()) {
                    Some(id) => {
                        let target = RefTarget::Definition(*id);
                        self.cx.recorder.record(expr.loc, target, false);
                    }
                    None => self.errors.push(msg::unknown_variable(name).at(expr.loc)),
                }
            }
            ExprKind::Call(call) => self.read_call(call, locals),
            // A subquery sees nothing of what's around it, so it compiles on its own.
            ExprKind::Subquery(query) => {
                let compiled = super::compile_pipeline(self.cx, (**query).clone(), &[], false);
                if let Err(error) = compiled {
                    self.errors.push(error.or_at(expr.loc));
                }
            }
            ExprKind::Path(parts) => self.read_path(parts, locals),
            ExprKind::HasQuantity(has_quantity) => self.read_path(&has_quantity.path_parts, locals),
            ExprKind::ScopedConditionSet(scoped) => {
                self.read_path(&scoped.path, locals);
                self.read_all(&scoped.condition_set.entries, locals);
            }
            ExprKind::ConditionSet(set) => self.read_all(&set.entries, locals),
            ExprKind::FormatString(parts) => {
                for part in parts {
                    if let FormatStringPart::Expr(expr) = part {
                        self.read(expr, locals);
                    }
                }
            }
            ExprKind::Case(case) => {
                for variant in &case.variants {
                    self.read(&variant.condition, locals);
                    self.read(&variant.value, locals);
                }
                self.read(&case.fallback, locals);
            }
            ExprKind::Product(a, b)
            | ExprKind::Quotient(a, b)
            | ExprKind::Sum(a, b)
            | ExprKind::Difference(a, b) => {
                self.read(a, locals);
                self.read(b, locals);
            }
            ExprKind::Comparison(comparison) => {
                self.read_side(&comparison.left, locals);
                self.read_side(&comparison.right, locals);
            }
            ExprKind::Not(inner) => self.read(inner, locals),
            ExprKind::Window(window) => {
                self.read_all(&window.args, locals);
                self.read_all(&window.partition_by, locals);
                for sort in &window.order_by {
                    self.read(&sort.expr, locals);
                }
            }
            ExprKind::AnonymousFunctionCall(call) => {
                // The arguments belong to the call, not to the function's body.
                self.read_all(&call.args, locals);
                self.read_body(&call.body, locals.clone().with(&call.params));
            }
            ExprKind::FunctionArg(function) => {
                self.read_body(&function.body, locals.clone().with(&function.params));
            }
            ExprKind::Number(_)
            | ExprKind::Date(_)
            | ExprKind::Timestamp(_)
            | ExprKind::Duration(_)
            | ExprKind::String(_) => {}
        }
    }
}

// -------------------------------------------------------------------------------------------------
// Output columns
// -------------------------------------------------------------------------------------------------

/// What a path ends at, when that's a column.
enum PathEnd<'a> {
    /// A column of a table of the database.
    Column(TableId, ColumnId),
    /// A column of a table that isn't in the database.
    Derived(ColumnTrace),
    /// A computed column.
    Computed {
        id: DefinitionId,
        expr: Box<Expr>,
        expansion: Expansion,
        host: Host<'a>,
    },
}

/// The table that a computed column at the end of a path is evaluated for.
enum Host<'a> {
    /// The record that this path leads to, from the scope's base table.
    Record(Vec<PathPart>),
    /// The table at the end of a path to many records.
    Table(&'a Table),
}

impl PathEnd<'_> {
    /// What a result column that is this path, without an alias, takes its name from.
    fn names(&self) -> Option<RefTarget> {
        match self {
            PathEnd::Column(table, column) => Some(RefTarget::Column(*table, *column)),
            PathEnd::Derived(trace) => trace.inherited,
            PathEnd::Computed { id, .. } => Some(RefTarget::Definition(*id)),
        }
    }
}

/// The column of `table` named `name`.
fn column_end<'a>(table: &Table, name: &str, scope: &Scope) -> Option<PathEnd<'a>> {
    let id = *scope
        .options
        .resolve_identifier(&table.column_lookup, name)?;
    if scope.schema.tables.contains_key(&table.id) {
        return Some(PathEnd::Column(table.id, id));
    }
    let trace = table.trace.as_ref()?.columns.get(&id)?;
    Some(PathEnd::Derived(trace.clone()))
}

/// Resolves a path (written within `scope`) to the column it ends at. This mirrors `convert_path`
/// and `infer_path`.
fn path_end<'a>(parts: &[PathPart], scope: &Scope<'a, '_>) -> Option<PathEnd<'a>> {
    let prefixed = scope.prefixed(parts);
    if let Some((head_parts, expr, expansion)) = resolve_computed_column(&prefixed, scope).ok()? {
        let Expansion::ComputedColumn {
            table_id, column, ..
        } = &expansion
        else {
            return None;
        };
        let def = scope.get_computed_column_def(*table_id, column)?;
        return Some(PathEnd::Computed {
            id: DefinitionId::computed_column(def),
            expr: Box::new(expr),
            expansion,
            host: Host::Record(head_parts),
        });
    }
    let clarified = clarify_path(prefixed, scope).ok()?;
    let schema = scope.schema;
    match (clarified.head, clarified.tail) {
        (None, Some(ClarifiedPathTail::Column(name))) => {
            column_end(scope.get_base_table(), &name, scope)
        }
        (Some(chain), Some(ClarifiedPathTail::Column(name))) => {
            let table = schema.tables.get(&chain.get_ending_table_id())?;
            column_end(table, &name, scope)
        }
        // A foreign key column at the end of a path is read as it is.
        (Some(chain), None) => {
            let column = chain.get_links().last()?.get_start();
            Some(PathEnd::Column(column.table_id, column.column_id))
        }
        (_, Some(ClarifiedPathTail::ChainToMany((chain, Some(name), _)))) => {
            let table = schema.tables.get(&chain.get_ending_table_id())?;
            match scope.get_computed_column_def(table.id, &name) {
                Some(def) => Some(PathEnd::Computed {
                    id: DefinitionId::computed_column(def),
                    expr: Box::new(def.expr.clone()),
                    expansion: Expansion::ComputedColumn {
                        table_id: table.id,
                        table: table.written_name(),
                        column: name,
                    },
                    host: Host::Table(table),
                }),
                None => column_end(table, &name, scope),
            }
        }
        _ => None,
    }
}

/// The lineage of `expr`, written within `scope`. See [`Lineage`].
pub(super) fn lineage(expr: &Expr, scope: &mut Scope) -> Option<Lineage> {
    // Like the inference of types, this resolves names without compiling them.
    let _mute = scope.recorder().mute();
    infer_lineage(expr, scope)
}

/// `lineage` with `function` applied to its value.
fn applied(mut lineage: Lineage, cardinality: Cardinality, name: &str) -> Option<Lineage> {
    lineage.functions.push(LineageFunction {
        cardinality,
        name: name.to_owned(),
    });
    Some(lineage)
}

/// Infers the lineage of `expr`, in the way that `infer_type` infers its type: by following what
/// the compiler would inline.
fn infer_lineage(expr: &Expr, scope: &mut Scope) -> Option<Lineage> {
    match &expr.kind {
        ExprKind::Path(parts) => match path_end(parts, scope)? {
            PathEnd::Column(table, column) => Some(Lineage {
                table,
                column,
                functions: vec![],
            }),
            PathEnd::Derived(trace) => trace.lineage,
            PathEnd::Computed {
                expr,
                expansion,
                host,
                ..
            } => {
                // A computed column defined in terms of itself has no lineage.
                let _guard = scope.enter_expansion(expansion).ok()?;
                // A definition sees the constants, but none of the variables of wherever it's used.
                let globals = scope.globals();
                match host {
                    Host::Record(head_parts) => scope.with_env(globals, |scope| {
                        let saved = std::mem::replace(&mut scope.path_prefix, head_parts);
                        let lineage = infer_lineage(&expr, scope);
                        scope.path_prefix = saved;
                        lineage
                    }),
                    Host::Table(table) => {
                        let mut host_scope = scope.spawn(table);
                        host_scope.with_env(globals, |scope| infer_lineage(&expr, scope))
                    }
                }
            }
        },
        ExprKind::Variable(name) => {
            if is_builtin_constant(name) {
                return None;
            }
            let binding = scope.lookup_variable(name)?;
            // A parameter bound to SQL (an element of an array) isn't a column.
            if binding.sql_type().is_some() {
                return None;
            }
            scope.inspect_binding(&binding, infer_lineage).flatten()
        }
        ExprKind::Call(call) => match call.dimension {
            FunctionDimension::Scalar => {
                // This mirrors `infer_call`.
                if let Some(def) = scope.get_user_function(&call.name).cloned() {
                    let globals = scope.globals();
                    let env = bind_params(&def.name, def.params, call.args.clone(), globals, scope)
                        .ok()?;
                    let _guard = scope
                        .enter_expansion(Expansion::Function(def.name.clone()))
                        .ok()?;
                    let env = bind_assignments(def.body.assignments, env, scope);
                    return scope.with_env(env, |scope| infer_lineage(&def.body.expr, scope));
                }
                scope.get_scalar_function(&call.name)?;
                let value = infer_lineage(call.args.first()?, scope)?;
                applied(value, Cardinality::Scalar, &call.name)
            }
            FunctionDimension::Aggregate => {
                scope.get_aggregate_function(&call.name)?;
                let value = infer_lineage(call.args.first()?, scope)?;
                applied(value, Cardinality::Aggregate, &call.name)
            }
        },
        ExprKind::Window(window) => {
            let value = infer_lineage(window.args.first()?, scope)?;
            applied(value, Cardinality::Window, &window.function)
        }
        ExprKind::AnonymousFunctionCall(call) => {
            // This mirrors `infer_anonymous_function_call`.
            let env = bind_params(
                "(anonymous)",
                call.params.clone(),
                call.args.clone(),
                scope.env(),
                scope,
            )
            .ok()?;
            let env = bind_assignments(call.body.assignments.clone(), env, scope);
            scope.with_env(env, |scope| infer_lineage(&call.body.expr, scope))
        }
        _ => None,
    }
}

/// The database's name for the type of a column with this lineage, when it's the column as it is.
fn type_name(lineage: &Option<Lineage>, schema: &Schema) -> Option<String> {
    let lineage = lineage.as_ref().filter(|l| l.functions.is_empty())?;
    schema
        .column(lineage.table, lineage.column)?
        .type_name
        .clone()
}

/// The path to the column `name` of the record that `head` leads to. It has no location, since
/// it isn't written anywhere.
fn column_path(head: &[PathPart], name: &str) -> Expr {
    let mut parts = head.to_vec();
    parts.push(PathPartKind::Column(name.to_owned()).into());
    ExprKind::Path(parts).into()
}

/// Whether `expr` is a path that ends at many related records, whose value is their count.
fn counts_records(expr: &Expr) -> bool {
    matches!(
        &expr.kind,
        ExprKind::Path(parts)
            if matches!(parts.last().map(|p| &p.kind), Some(PathPartKind::TableWithMany(_)))
    )
}

/// Describes the result column written as `expr` with `alias` (if it has one), whose type the
/// compiler inferred to be `value_type`. `origin` is where it comes from.
pub(super) fn spec_column(
    expr: &Expr,
    alias: &Option<String>,
    origin: ColumnOrigin,
    value_type: &ValueType,
    scope: &mut Scope,
) -> OutputColumn {
    let _mute = scope.recorder().mute();
    let end = match &expr.kind {
        ExprKind::Path(parts) => path_end(parts, scope),
        _ => None,
    };
    // As `output_name_for_spec` names the column.
    let named_by_column = alias.is_none()
        && matches!(
            &expr.kind,
            ExprKind::Path(parts)
                if matches!(parts.last().map(|p| &p.kind), Some(PathPartKind::Column(_)))
        );
    let inherited = match named_by_column {
        true => end.as_ref().and_then(PathEnd::names),
        false => None,
    };
    let lineage = infer_lineage(expr, scope);
    let value_type = match (value_type, &end) {
        // The type of a column of the stage before is known better than the compiler lets on
        // (see `build_pipeline_table`).
        (ValueType::Unknown, Some(PathEnd::Derived(trace))) => trace.value_type.clone(),
        // A path that ends at many related records, as in `$#comments`, counts them.
        (ValueType::Unknown, _) if counts_records(expr) => ValueType::Number,
        // So is that of a column of the database that the compiler had no need to look up, such
        // as a foreign key column at the end of a path.
        (ValueType::Unknown, _) => lineage
            .as_ref()
            .filter(|lineage| lineage.functions.is_empty())
            .and_then(|lineage| scope.schema.column(lineage.table, lineage.column))
            .map_or(ValueType::Unknown, |column| column.r#type.clone()),
        _ => value_type.clone(),
    };
    OutputColumn {
        value_type,
        type_name: type_name(&lineage, scope.schema),
        alias: alias.clone(),
        lineage,
        expr: expr.clone(),
        origins: vec![origin],
        inherited,
    }
}

/// What tells apart a column that a glob stands for, or that a query without result columns
/// lists: the column `column` of `table`.
struct ListedColumn<'a> {
    table: &'a Table,
    column: &'a SchemaColumn,
    /// The parts of the path that lead to the table.
    head: &'a [PathPart],
    alias: Option<String>,
    /// The type that the compiler inferred.
    value_type: ValueType,
    /// The lineage of the computed column that takes the column's place, if one does.
    computed: Option<Option<Lineage>>,
    origin: ColumnOrigin,
}

impl ListedColumn<'_> {
    fn describe(self, schema: &Schema) -> OutputColumn {
        let trace = self
            .table
            .trace
            .as_ref()
            .and_then(|trace| trace.columns.get(&self.column.id));
        let is_real = schema.tables.contains_key(&self.table.id);
        let (lineage, names) = match (self.computed, trace) {
            // The column keeps the name of the column whose place the computed column takes.
            (Some(lineage), _) => (
                lineage,
                Some(RefTarget::Column(self.table.id, self.column.id)),
            ),
            (None, _) if is_real => (
                Some(Lineage {
                    table: self.table.id,
                    column: self.column.id,
                    functions: vec![],
                }),
                Some(RefTarget::Column(self.table.id, self.column.id)),
            ),
            (None, Some(trace)) => (trace.lineage.clone(), trace.inherited),
            (None, None) => (None, None),
        };
        let value_type = match (self.value_type, trace) {
            (ValueType::Unknown, Some(trace)) => trace.value_type.clone(),
            (value_type, _) => value_type,
        };
        OutputColumn {
            value_type,
            type_name: type_name(&lineage, schema),
            // A column that's given another name doesn't pass its own on.
            inherited: names.filter(|_| self.alias.is_none()),
            alias: self.alias,
            lineage,
            expr: column_path(self.head, &self.column.name),
            origins: vec![self.origin],
        }
    }
}

/// What the compiler works out about a column that a glob lists.
pub(super) struct GlobbedColumn {
    /// The alias that an adjustment gives the column.
    pub alias: Option<String>,
    /// The type that the compiler inferred.
    pub value_type: ValueType,
    /// The glob's adjustment for the column (see [`ColumnOrigin::Glob`]).
    pub adjustment: Option<(Loc, Loc)>,
    /// The lineage of the computed column that takes the column's place, if one does.
    pub computed: Option<Option<Lineage>>,
}

/// Describes the result column that `glob` lists for the column `column` of `table`.
pub(super) fn glob_column(
    glob: &ColumnGlob,
    table: &Table,
    column: &SchemaColumn,
    globbed: GlobbedColumn,
    schema: &Schema,
) -> OutputColumn {
    ListedColumn {
        table,
        column,
        head: &glob.head,
        alias: globbed.alias,
        value_type: globbed.value_type,
        computed: globbed.computed,
        origin: ColumnOrigin::Glob {
            statement_loc: glob.statement_loc,
            glob_loc: glob.loc,
            specs_loc: glob.specs_loc,
            column: column.name.clone(),
            adjustment: globbed.adjustment,
        },
    }
    .describe(schema)
}

/// Describes the result columns of a query that has none written, on `base_table`: each of its
/// columns, in order (as `expand_base_table_columns` lists them).
pub(super) fn implicit_columns(base_table: &Table, schema: &Schema) -> Vec<OutputColumn> {
    let mut columns: Vec<&SchemaColumn> = base_table.columns.values().collect();
    columns.sort_by_key(|column| column.id);
    columns
        .into_iter()
        .map(|column| {
            ListedColumn {
                table: base_table,
                column,
                head: &[],
                alias: None,
                value_type: column.r#type.clone(),
                computed: None,
                origin: ColumnOrigin::Implicit {
                    column: column.name.clone(),
                },
            }
            .describe(schema)
        })
        .collect()
}

/// Describes the columns of a union, given those of each of its queries (`members`, in order) and
/// whether the first and the last query name each column (see `compile_union`).
pub(super) fn union_columns(
    members: Vec<Vec<OutputColumn>>,
    first_named: &[bool],
    last_named: &[bool],
    schema: &Schema,
) -> Vec<OutputColumn> {
    let (Some(first), Some(last)) = (members.first(), members.last()) else {
        return vec![];
    };
    (0..first.len())
        .map(|i| {
            // The last query names the column, if it gives it a name, and otherwise the first does.
            let naming = match last_named.get(i) {
                Some(true) => &last[i],
                _ => &first[i],
            };
            let is_named = last_named.get(i) == Some(&true) || first_named.get(i) == Some(&true);
            let agreed = members
                .iter()
                .all(|member| member[i].lineage == first[i].lineage);
            let lineage = first[i].lineage.clone().filter(|_| agreed);
            OutputColumn {
                value_type: super::union_type(members.iter().map(|member| &member[i].value_type)),
                type_name: type_name(&lineage, schema),
                alias: naming.alias.clone(),
                lineage,
                expr: first[i].expr.clone(),
                origins: members
                    .iter()
                    .flat_map(|member| member[i].origins.iter().cloned())
                    .collect(),
                inherited: naming.inherited.filter(|_| is_named),
            }
        })
        .collect()
}

/// Forgets what each column whose name had to be changed takes its name from: `before` and `after`
/// are the columns' names, before and after they were made unique.
pub(super) fn forget_changed_names(
    columns: &mut [OutputColumn],
    before: &[String],
    after: &[String],
) {
    for (column, (before, after)) in columns.iter_mut().zip(before.iter().zip(after)) {
        if before != after {
            column.inherited = None;
        }
    }
}
