//! What every analysis and code mod works on: a piece of code with its prelude, parsed and traced.
//!
//! A [`Workspace`] is opened on a prelude and a piece of [`Code`]. Opening it parses both, puts
//! them together as the compiler is given them, and [traces](crate::compiler::trace) the result,
//! so that it fails just when (and as) compiling the code does. It then answers what analyses and
//! code mods ask:
//!
//! - what a [`Target`] names here ([`Workspace::subject`]), and what a reference that the trace
//!   recorded is a reference to ([`Workspace::target_of`], [`Workspace::describe`]);
//! - what the code looks like once a set of [edits](EditSet) is made to it, in the world as it is
//!   after a modification — the database changed, and the prelude modified in the same way
//!   ([`Workspace::world_after`], [`Workspace::retrace`]) — and whether it still means the same
//!   ([`Workspace::check_same_meaning`]).

use std::collections::{HashMap, HashSet};

use querydown_parser::ast::{
    ConditionSet, Definitions, Loc, Query, ResultColumnStatement, SortExpr, TableName,
};
use querydown_parser::error::{Section, Span};
use querydown_parser::{
    parse, parse_conditions, parse_definitions, parse_display, parse_prelude, parse_sorting,
};

use crate::analysis::DefinedIn;
use crate::compiler::trace::{
    self, DefinitionId, DefinitionKind, Forced, RefTarget, Reference, SourceSpan, Trace,
};
use crate::schema::{edit::SchemaEdit, ColumnId, Schema, TableId};
use crate::{CompileResult, Compiler, Error, Options};

use super::edits::EditSet;
use super::{annotate, msg, rename, Code, ModOutcome, Modification, Target};

// -------------------------------------------------------------------------------------------------
// Parsing and assembling
// -------------------------------------------------------------------------------------------------

/// A piece of code, parsed as the kind of code it is.
#[derive(Debug, Clone)]
pub(crate) enum Parsed {
    /// A whole query, with its own definitions (and not the prelude's).
    Query(Query),
    Definitions(Definitions),
    Section(SectionCode),
}

/// One section of a query on a base table. The other sections are empty.
#[derive(Debug, Clone)]
pub(crate) struct SectionCode {
    pub base_table: TableName,
    pub conditions: ConditionSet,
    pub sorting: Vec<SortExpr>,
    pub display: Vec<ResultColumnStatement>,
}

impl Parsed {
    /// Parses `code`. The locations in the syntax tree, and in any error, name the code's
    /// [section](Code::section).
    pub fn parse(code: Code) -> Result<Parsed, Error> {
        let section = |base_table: &TableName| SectionCode {
            base_table: base_table.clone(),
            conditions: ConditionSet::default(),
            sorting: vec![],
            display: vec![],
        };
        Ok(match code {
            Code::Query(text) => Parsed::Query(parse(text)?),
            Code::Definitions(text) => Parsed::Definitions(parse_definitions(text)?),
            Code::Conditions { base_table, code } => Parsed::Section(SectionCode {
                conditions: parse_conditions(code)?,
                ..section(base_table)
            }),
            Code::Sorting { base_table, code } => Parsed::Section(SectionCode {
                sorting: parse_sorting(code)?,
                ..section(base_table)
            }),
            Code::Display { base_table, code } => Parsed::Section(SectionCode {
                display: parse_display(code)?,
                ..section(base_table)
            }),
        })
    }

    /// The definitions written at the top of the code.
    pub fn definitions(&self) -> Option<&Definitions> {
        match self {
            Parsed::Query(query) => Some(&query.definitions),
            Parsed::Definitions(definitions) => Some(definitions),
            Parsed::Section(_) => None,
        }
    }
}

/// Code put together with its prelude, as the compiler takes it.
pub(crate) enum Assembled {
    Query(Query),
    /// Definitions that have no query.
    Definitions(Definitions),
}

/// The definitions of a prelude, followed by the code's own.
fn join_definitions(mut prelude: Definitions, code: Definitions) -> Definitions {
    prelude.constants.extend(code.constants);
    prelude.functions.extend(code.functions);
    prelude.custom_comparisons.extend(code.custom_comparisons);
    prelude.computed_columns.extend(code.computed_columns);
    prelude.tables.extend(code.tables);
    prelude
}

/// Puts `parsed` together with the definitions of `prelude`, which come before its own. A section
/// becomes a query on its base table, or on `base_table`, if that's given: the name that the base
/// table has in a [`World`] where it's been renamed.
pub(crate) fn assemble(
    prelude: &Definitions,
    parsed: &Parsed,
    base_table: Option<&TableName>,
) -> Assembled {
    match parsed {
        Parsed::Query(query) => {
            let mut query = query.clone();
            let own = std::mem::take(&mut query.definitions);
            query.definitions = join_definitions(prelude.clone(), own);
            Assembled::Query(query)
        }
        Parsed::Definitions(definitions) => {
            Assembled::Definitions(join_definitions(prelude.clone(), definitions.clone()))
        }
        Parsed::Section(section) => Assembled::Query(Query::from_parts(
            base_table.unwrap_or(&section.base_table).clone(),
            prelude.clone(),
            section.conditions.clone(),
            section.sorting.clone(),
            section.display.clone(),
        )),
    }
}

/// Traces assembled code against `schema`, with the definitions of the code (and not those of the
/// prelude) traced whether or not anything uses them.
fn trace_assembled(
    options: &Options,
    schema: &Schema,
    assembled: Assembled,
) -> Result<Trace, Error> {
    match assembled {
        Assembled::Query(query) => trace::trace(options, schema, query, Forced::Code),
        Assembled::Definitions(definitions) => {
            trace::trace_definitions(options, schema, &definitions, Forced::Code)
        }
    }
}

// -------------------------------------------------------------------------------------------------
// The workspace
// -------------------------------------------------------------------------------------------------

/// A definition written at the top of the prelude or of the code (rather than within a subquery
/// or a user-defined table).
#[derive(Debug, Clone)]
pub(crate) struct TopDefinition {
    /// What the trace knows the definition by.
    pub id: DefinitionId,
    pub kind: DefinitionKind,
    /// The name, as the definition spells it.
    pub name: String,
    /// Where the name is written (see [`DefinitionId`]).
    pub name_loc: Loc,
    /// The table that a computed column or a custom comparison is defined on.
    pub table: Option<TableId>,
    pub defined_in: DefinedIn,
}

/// What a [`Target`] names, in a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Subject {
    /// A schema of the database, by its names as the database spells them (outermost first).
    Schema(Vec<String>),
    Table(TableId),
    Column(TableId, ColumnId),
    /// A definition, by its index among the workspace's [`definitions`](Workspace::definitions).
    Definition(usize),
}

/// The table that a section of a query is written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BaseTable {
    /// A table of the database.
    Real(TableId),
    /// A user-defined table of the prelude, by its index among the workspace's definitions.
    Defined(usize),
}

/// What identifies a reference: where it is, what it refers to, and whether it's implicit.
type ReferenceKey = (Option<SourceSpan>, RefTarget, bool);

fn reference_key(reference: &Reference) -> ReferenceKey {
    (reference.span(), reference.target, reference.implicit)
}

/// A piece of code and its prelude, parsed and traced. See the [module documentation](self).
pub(crate) struct Workspace<'a> {
    pub compiler: &'a Compiler,
    pub prelude_text: &'a str,
    pub code: Code<'a>,
    /// What the code is called in a message: "The code", or "The prelude" when the code is a
    /// prelude that's being modified along with the code that it's the prelude of.
    pub called: &'static str,
    /// The prelude's definitions, located in [`Section::Prelude`].
    pub prelude: Definitions,
    /// The code, located in its own [section](Code::section).
    pub parsed: Parsed,
    /// The trace of the code with its prelude, against the compiler's schema.
    pub trace: Trace,
    /// The definitions at the top of the prelude, and then those at the top of the code.
    pub definitions: Vec<TopDefinition>,
    by_id: HashMap<DefinitionId, usize>,
}

/// The edits that a modification makes to the code of a workspace (none, if the modification
/// doesn't concern the code).
#[derive(Debug)]
pub(crate) struct Applied<'a> {
    pub edits: EditSet<'a>,
}

impl Applied<'_> {
    pub fn outcome(&self) -> Result<ModOutcome, Error> {
        match self.edits.is_empty() {
            true => Ok(ModOutcome::Unchanged),
            false => Ok(ModOutcome::Modified(self.edits.apply()?)),
        }
    }
}

/// The world as it is after a modification: what the code is compiled against, once it's
/// modified too.
pub(crate) struct World<'a> {
    /// The database after the modification, or `None` if the modification leaves it as it is.
    pub schema: Option<Schema>,
    /// The prelude after the same modification is made to it, located in [`Section::Prelude`].
    pub prelude: Definitions,
    /// The edits that the modification makes to the prelude's text.
    pub prelude_edits: EditSet<'a>,
    /// For a section of a query: the name of its base table after the modification, if that's
    /// another than the one it was given with.
    pub base_table: Option<TableName>,
}

/// Code with edits made to it, traced in a [`World`].
pub(crate) struct Retraced {
    /// The text of the code, with the edits made.
    #[allow(dead_code)]
    // Until the removal of what code refers to uses it, to repair the code.
    pub code: String,
    /// The trace of the edited code, or why it doesn't compile. The locations in the trace, and
    /// in the error, are within the edited code (and the edited prelude): see
    /// [`Workspace::original_location`].
    pub trace: Result<Trace, Error>,
}

impl<'a> Workspace<'a> {
    /// Parses and traces `code`, with the definitions of `prelude_text` before its own.
    ///
    /// # Errors
    ///
    /// Fails if the prelude or the code doesn't parse, or if the code doesn't compile with the
    /// prelude, with the error that parsing or compiling it gives.
    pub fn open(
        compiler: &'a Compiler,
        prelude_text: &'a str,
        code: Code<'a>,
    ) -> Result<Self, Error> {
        // Most code has no prelude, and there's no need to parse nothing.
        let prelude = match prelude_text.trim().is_empty() {
            true => Definitions::default(),
            false => parse_prelude(prelude_text)?,
        };
        let parsed = Parsed::parse(code)?;
        let trace = trace_assembled(
            compiler.options(),
            compiler.schema(),
            assemble(&prelude, &parsed, None),
        )?;
        let mut definitions = Vec::new();
        index_definitions(compiler, &prelude, DefinedIn::Prelude, &mut definitions);
        if let Some(own) = parsed.definitions() {
            index_definitions(compiler, own, DefinedIn::Code, &mut definitions);
        }
        let by_id = definitions
            .iter()
            .enumerate()
            .map(|(index, definition)| (definition.id, index))
            .collect();
        Ok(Workspace {
            compiler,
            prelude_text,
            code,
            called: "The code",
            prelude,
            parsed,
            trace,
            definitions,
            by_id,
        })
    }

    pub fn options(&self) -> &'a Options {
        self.compiler.options()
    }

    /// The database as the code was written for it.
    pub fn schema(&self) -> &'a Schema {
        self.compiler.schema()
    }

    /// Makes `modification`: works out the edits to make to the code, and checks that the code
    /// they give is sound.
    pub fn apply(&self, modification: &Modification) -> Result<Applied<'a>, Error> {
        match modification {
            Modification::Rename { target, name } => {
                rename::rename(self, modification, target, name)
            }
            // PHASE C2: removal goes here. It can find what refers to the target as renaming
            // does (`Workspace::subject`, and the references of `Workspace::trace`), take
            // entries out with `EditSet::delete_entry`, and check its work in the world after
            // the removal with `Workspace::world_after` and `Workspace::retrace`.
            Modification::Remove { .. } => Err(msg::removal_not_implemented()),
            Modification::SetQueryAnnotation { annotation } => {
                annotate::set_query_annotation(self, annotation.as_ref())
            }
            Modification::SetColumnAnnotation { column, annotation } => {
                annotate::set_column_annotation(self, *column, annotation.as_ref())
            }
        }
    }

    /// No edits to the code.
    pub fn edits(&self) -> EditSet<'a> {
        EditSet::new(self.code.section(), self.code.text())
    }

    /// The outcome of a modification that doesn't concern the code.
    pub fn unchanged(&self) -> Applied<'a> {
        Applied {
            edits: self.edits(),
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Targets
    // ---------------------------------------------------------------------------------------------

    /// What `target` names here, if it names anything: something of the database, or a
    /// definition at the top of the prelude or of the code. Names are matched as the compiler
    /// matches them.
    ///
    /// A definition is the prelude's, when the prelude has one that the target names, and
    /// otherwise the code's. (The code's then hides the prelude's, if it has one too, so nothing
    /// in the code refers to what the target names.)
    pub fn subject(&self, target: &Target) -> Option<Subject> {
        let options = self.options();
        let schema = self.schema();
        let table_id = |schema_names: &[String], table: &str| {
            let name = TableName::in_schema(schema_names.to_vec(), table);
            schema.find_table(options, &name).map(|table| table.id)
        };
        match target {
            Target::Schema { schema: names } => {
                if names.is_empty() {
                    return None;
                }
                schema.find_schema(options, names).map(Subject::Schema)
            }
            Target::Table {
                schema: names,
                table,
            } => table_id(names, table).map(Subject::Table),
            Target::Column {
                schema: names,
                table,
                column,
            } => {
                let table = &schema.tables[&table_id(names, table)?];
                let column = schema.find_column(options, table, column)?;
                Some(Subject::Column(table.id, column.id))
            }
            Target::Constant { name } => self
                .find_definition(DefinitionKind::Constant, name, None)
                .map(Subject::Definition),
            Target::Function { name } => self
                .find_definition(DefinitionKind::Function, name, None)
                .map(Subject::Definition),
            Target::ComputedColumn {
                schema: names,
                table,
                name,
            } => {
                let table = table_id(names, table)?;
                self.find_definition(DefinitionKind::ComputedColumn, name, Some(table))
                    .map(Subject::Definition)
            }
            Target::CustomComparison {
                schema: names,
                table,
                name,
            } => {
                let table = table_id(names, table)?;
                self.find_definition(DefinitionKind::CustomComparison, name, Some(table))
                    .map(Subject::Definition)
            }
            Target::TableDefinition { name } => self
                .find_definition(DefinitionKind::TableDefinition, name, None)
                .map(Subject::Definition),
        }
    }

    /// The definition of the given kind (on `table`, for a computed column or a custom
    /// comparison) that `name` names: the prelude's, if it has one, and otherwise the code's.
    /// Within each, it's the one that the compiler would find by that name.
    fn find_definition(
        &self,
        kind: DefinitionKind,
        name: &str,
        table: Option<TableId>,
    ) -> Option<usize> {
        let options = self.options();
        [DefinedIn::Prelude, DefinedIn::Code]
            .into_iter()
            .find_map(|place| {
                let candidates: Vec<(usize, &TopDefinition)> = self
                    .definitions
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| d.defined_in == place && d.kind == kind && d.table == table)
                    .collect();
                match kind {
                    // The names of constants and functions are matched exactly, and the last
                    // definition of a name counts.
                    DefinitionKind::Constant | DefinitionKind::Function => candidates
                        .iter()
                        .rev()
                        .find(|(_, d)| d.name == name)
                        .map(|(index, _)| *index),
                    // The last definition of a name counts, and a name is looked up among
                    // those that are left with the compiler's identifier resolution.
                    DefinitionKind::ComputedColumn | DefinitionKind::CustomComparison => {
                        let lookup: HashMap<String, usize> = candidates
                            .iter()
                            .map(|(index, d)| (d.name.clone(), *index))
                            .collect();
                        options.resolve_identifier(&lookup, name).copied()
                    }
                    // Likewise, but a later definition replaces any whose name is the same
                    // under the identifier resolution.
                    DefinitionKind::TableDefinition => {
                        let lookup: HashMap<String, usize> = candidates
                            .iter()
                            .enumerate()
                            .filter(|(position, (_, d))| {
                                !candidates[position + 1..]
                                    .iter()
                                    .any(|(_, later)| options.is_same_name(&later.name, &d.name))
                            })
                            .map(|(_, (index, d))| (d.name.clone(), *index))
                            .collect();
                        options.resolve_identifier(&lookup, name).copied()
                    }
                }
            })
    }

    /// The definitions that the definition at `index` replaces: the earlier ones of its kind (and
    /// its table), in the same text, that have its name. None of them counts for anything while
    /// it's there.
    pub fn replaced_by(&self, index: usize) -> Vec<usize> {
        let options = self.options();
        let definition = &self.definitions[index];
        self.definitions[..index]
            .iter()
            .enumerate()
            .filter(|(_, earlier)| {
                earlier.defined_in == definition.defined_in
                    && earlier.kind == definition.kind
                    && earlier.table == definition.table
                    && match definition.kind {
                        DefinitionKind::TableDefinition => {
                            options.is_same_name(&definition.name, &earlier.name)
                        }
                        _ => earlier.name == definition.name,
                    }
            })
            .map(|(earlier, _)| earlier)
            .collect()
    }

    /// The definition at the top of the prelude or of the code that the trace knows as `id`.
    /// (`None` for a definition within a subquery or a user-defined table.)
    pub fn definition(&self, id: DefinitionId) -> Option<&TopDefinition> {
        self.by_id.get(&id).map(|index| &self.definitions[*index])
    }

    /// The target that names the definition `definition`.
    fn definition_target(&self, definition: &TopDefinition) -> Target {
        let name = definition.name.clone();
        let on_table = || {
            let table = definition
                .table
                .and_then(|id| self.schema().tables.get(&id));
            match table {
                Some(table) => (table.schema.clone(), table.name.clone()),
                None => (vec![], String::new()),
            }
        };
        match definition.kind {
            DefinitionKind::Constant => Target::Constant { name },
            DefinitionKind::Function => Target::Function { name },
            DefinitionKind::ComputedColumn => {
                let (schema, table) = on_table();
                Target::ComputedColumn {
                    schema,
                    table,
                    name,
                }
            }
            DefinitionKind::CustomComparison => {
                let (schema, table) = on_table();
                Target::CustomComparison {
                    schema,
                    table,
                    name,
                }
            }
            DefinitionKind::TableDefinition => Target::TableDefinition { name },
        }
    }

    /// What a reference of the trace refers to, as a target, and (for a definition) which text
    /// defines it. `None` for a definition within a subquery or a user-defined table, which no
    /// target names.
    pub fn target_of(&self, target: RefTarget) -> Option<(Target, Option<DefinedIn>)> {
        let schema = self.schema();
        match target {
            RefTarget::Table(id) => {
                let table = schema.tables.get(&id)?;
                let target = Target::Table {
                    schema: table.schema.clone(),
                    table: table.name.clone(),
                };
                Some((target, None))
            }
            RefTarget::Column(table_id, column_id) => {
                let table = schema.tables.get(&table_id)?;
                let column = table.columns.get(&column_id)?;
                let target = Target::Column {
                    schema: table.schema.clone(),
                    table: table.name.clone(),
                    column: column.name.clone(),
                };
                Some((target, None))
            }
            RefTarget::Definition(id) => {
                let definition = self.definition(id)?;
                Some((
                    self.definition_target(definition),
                    Some(definition.defined_in),
                ))
            }
        }
    }

    /// What a reference of the trace refers to, in words, for a message: "the column
    /// `issues.title`".
    pub fn describe(&self, target: RefTarget) -> String {
        let schema = self.schema();
        let table_name = |id: TableId| {
            schema
                .tables
                .get(&id)
                .map_or_else(|| "?".to_string(), |table| table.written_name())
        };
        match target {
            RefTarget::Table(id) => format!("the table `{}`", table_name(id)),
            RefTarget::Column(table_id, column_id) => {
                let column = schema
                    .column(table_id, column_id)
                    .map_or("?", |column| column.name.as_str());
                format!("the column `{}.{column}`", table_name(table_id))
            }
            RefTarget::Definition(id) => {
                let Some(definition) = self.definition(id) else {
                    return "a definition within a subquery".to_string();
                };
                let name = &definition.name;
                let table = definition.table.map(table_name).unwrap_or_default();
                let described = match definition.kind {
                    DefinitionKind::Constant => format!("constant `@{name}`"),
                    DefinitionKind::Function => format!("function `@@{name}`"),
                    DefinitionKind::ComputedColumn => {
                        format!("computed column `#{table}.{name}`")
                    }
                    DefinitionKind::CustomComparison => {
                        format!("custom comparison `#{table}.{name}`")
                    }
                    DefinitionKind::TableDefinition => format!("user-defined table `#{name}`"),
                };
                match definition.defined_in {
                    DefinedIn::Prelude => format!("the prelude's {described}"),
                    DefinedIn::Code => format!("the {described}"),
                }
            }
        }
    }

    /// The base table of a section of a query, resolved as the compiler resolves it: a
    /// user-defined table (of the prelude), if one has the name, and otherwise a table of the
    /// database. `None` for code that isn't a section.
    pub fn base_table(&self) -> Option<BaseTable> {
        let Parsed::Section(section) = &self.parsed else {
            return None;
        };
        let name = &section.base_table;
        if !name.has_schema() {
            let defined = self.find_definition(DefinitionKind::TableDefinition, &name.name, None);
            if let Some(index) = defined {
                return Some(BaseTable::Defined(index));
            }
        }
        self.schema()
            .find_table(self.options(), name)
            .map(|table| BaseTable::Real(table.id))
    }

    // ---------------------------------------------------------------------------------------------
    // Locations
    // ---------------------------------------------------------------------------------------------

    /// The text that `span` is a part of: the code's, or the prelude's.
    fn source_of(&self, span: SourceSpan) -> Option<&'a str> {
        let source = if span.section == self.code.section() {
            self.code.text()
        } else if span.section == Some(Section::Prelude) {
            self.prelude_text
        } else {
            return None;
        };
        (span.start <= span.end
            && span.end <= source.len()
            && source.is_char_boundary(span.start)
            && source.is_char_boundary(span.end))
        .then_some(source)
    }

    /// The text of the code (or of the prelude) at `span`.
    pub fn text_at(&self, span: SourceSpan) -> Option<&'a str> {
        self.source_of(span)
            .map(|source| &source[span.start..span.end])
    }

    /// Locates `error` at `span`, which is a part of the code or of the prelude as they were
    /// given.
    pub fn located(&self, error: Error, span: Option<SourceSpan>) -> Error {
        let Some((span, source)) = span.and_then(|span| Some((span, self.source_of(span)?))) else {
            return error;
        };
        error
            .with_span(Span::from_range(source, span.start..span.end))
            .with_section(span.section)
    }

    // ---------------------------------------------------------------------------------------------
    // The world after a modification
    // ---------------------------------------------------------------------------------------------

    /// The world as it is: what the code is compiled against when a modification changes only
    /// the code.
    pub fn same_world(&self) -> World<'a> {
        World {
            schema: None,
            prelude: self.prelude.clone(),
            prelude_edits: EditSet::new(Some(Section::Prelude), self.prelude_text),
            base_table: None,
        }
    }

    /// The world as it is after `modification`: the database with `schema_edit` made to it (if
    /// the modification changes the database), and the prelude with the same modification made
    /// to it, as [`Code::Definitions`] that have no prelude of their own.
    ///
    /// The base table of a section keeps its name: set [`World::base_table`] if the
    /// modification changes it.
    ///
    /// # Errors
    ///
    /// Fails with an [`ErrorKind::Modification`](crate::ErrorKind::Modification) error if the
    /// edit makes the schema invalid, or if the modification can't be made to the prelude. An
    /// error about the prelude is located in [`Section::Prelude`].
    pub fn world_after(
        &self,
        modification: &Modification,
        schema_edit: Option<SchemaEdit>,
    ) -> Result<World<'a>, Error> {
        let schema = schema_edit
            .map(|edit| self.compiler.edited_schema(edit))
            .transpose()
            .map_err(|error| msg::schema_unusable(&error))?;
        let mut world = World {
            schema,
            ..self.same_world()
        };
        if self.prelude_text.trim().is_empty() {
            return Ok(world);
        }
        // The prelude, as the code that's being modified, is in the `Definitions` section.
        let in_prelude = |mut error: Error| {
            if error.section == Some(Section::Definitions) {
                error.section = Some(Section::Prelude);
            }
            error
        };
        let mut prelude = Workspace::open(self.compiler, "", Code::Definitions(self.prelude_text))
            .map_err(in_prelude)?;
        prelude.called = "The prelude";
        let applied = prelude.apply(modification).map_err(in_prelude)?;
        world.prelude_edits = applied.edits.in_section(Some(Section::Prelude));
        if !world.prelude_edits.is_empty() {
            let text = world.prelude_edits.apply()?;
            world.prelude =
                parse_prelude(&text).map_err(|error| msg::modified_code_is_invalid(&error))?;
        }
        Ok(world)
    }

    /// The database of `world`.
    pub fn schema_in<'w>(&'w self, world: &'w World) -> &'w Schema {
        world.schema.as_ref().unwrap_or(self.schema())
    }

    /// Makes `edits` to the code, and traces the result in `world`.
    ///
    /// # Errors
    ///
    /// Fails if the edits can't be made, or give code that doesn't parse: either is a bug in the
    /// code mod that made them. (Code that parses but doesn't compile is no failure here: see
    /// [`Retraced::trace`].)
    pub fn retrace(&self, world: &World, edits: &EditSet) -> Result<Retraced, Error> {
        let code = edits.apply()?;
        let parsed = Parsed::parse(self.code.with_text(&code))
            .map_err(|error| msg::modified_code_is_invalid(&error))?;
        let assembled = assemble(&world.prelude, &parsed, world.base_table.as_ref());
        let trace = trace_assembled(self.options(), self.schema_in(world), assembled);
        Ok(Retraced { code, trace })
    }

    /// Compiles the code as it was given, with its prelude.
    pub fn compile(&self) -> Result<CompileResult, Error> {
        self.compile_assembled(assemble(&self.prelude, &self.parsed, None))
    }

    /// Makes `edits` to the code, and compiles the result (with the prelude, against the
    /// database as it is).
    pub fn recompile(&self, edits: &EditSet) -> Result<CompileResult, Error> {
        let code = edits.apply()?;
        let parsed = Parsed::parse(self.code.with_text(&code))
            .map_err(|error| msg::modified_code_is_invalid(&error))?;
        self.compile_assembled(assemble(&self.prelude, &parsed, None))
    }

    fn compile_assembled(&self, assembled: Assembled) -> Result<CompileResult, Error> {
        match assembled {
            Assembled::Query(query) => self.compiler.compile_query(query),
            Assembled::Definitions(_) => Err(Error::compile(
                "Definitions alone have no query to compile.",
            )),
        }
    }

    /// The part of the code (or of the prelude) as it was given that `span` came from, where
    /// `span` is a part of the code with `edits` made to it (or of the prelude of `world`).
    pub fn span_back(&self, world: &World, edits: &EditSet, span: SourceSpan) -> SourceSpan {
        if span.section == edits.section() {
            edits.span_back(span)
        } else if span.section == Some(Section::Prelude) {
            world.prelude_edits.span_back(span)
        } else {
            span
        }
    }

    /// `error`, which is located in the code with `edits` made to it (or in the prelude of
    /// `world`), located instead in the code (or the prelude) as it was given: at what its
    /// location came from.
    pub fn original_location(&self, mut error: Error, world: &World, edits: &EditSet) -> Error {
        let section = error.section;
        let back = |span: Span| {
            let span = self.span_back(
                world,
                edits,
                SourceSpan {
                    section,
                    start: span.start.offset,
                    end: span.end.offset,
                },
            );
            self.source_of(span)
                .map(|source| Span::from_range(source, span.start..span.end))
        };
        if let Some(span) = error.span {
            error.span = back(span);
            if error.span.is_none() {
                error.section = None;
            }
        }
        error.labels = std::mem::take(&mut error.labels)
            .into_iter()
            .filter_map(|mut label| {
                label.span = back(label.span)?;
                Some(label)
            })
            .collect();
        error
    }

    /// The error that a modification fails with when the code with `edits` made to it doesn't
    /// compile in `world`, for the reason that `error` gives (see [`Retraced::trace`]). It's
    /// located where `error` is, in the code or in the prelude as they were given.
    pub fn compile_failure(&self, error: Error, world: &World, edits: &EditSet) -> Error {
        let error = self.original_location(error, world, edits);
        let what = match error.section {
            Some(Section::Prelude) => "The prelude",
            _ => self.called,
        };
        let mut failure = msg::no_longer_compiles(what, &error);
        failure.span = error.span;
        failure.section = error.section;
        failure.labels = error.labels;
        failure
    }

    /// A reference of a trace of the code with `edits` made to it, in `world`, as it would be in
    /// the trace of the code as it was given: located where it came from, and (when it refers to
    /// a definition) referring to the definition by where that was.
    ///
    /// This is sound for a world whose database has the tables and columns that it had, under
    /// the same ids — as when something is renamed, but not when something is removed.
    fn reference_back(
        &self,
        world: &World,
        edits: &EditSet,
        reference: &Reference,
    ) -> ReferenceKey {
        let (span, target, implicit) = reference_key(reference);
        let span = span.map(|span| self.span_back(world, edits, span));
        (span, self.target_back(world, edits, target), implicit)
    }

    fn target_back(&self, world: &World, edits: &EditSet, target: RefTarget) -> RefTarget {
        match target {
            RefTarget::Definition(id) => {
                RefTarget::Definition(self.definition_back(world, edits, id))
            }
            target => target,
        }
    }

    fn definition_back(&self, world: &World, edits: &EditSet, id: DefinitionId) -> DefinitionId {
        DefinitionId {
            kind: id.kind,
            name: id.name.map(|span| self.span_back(world, edits, span)),
        }
    }

    /// The references of the code as it was given that the code with `edits` made to it, whose
    /// trace in `world` is `after`, doesn't have: what no longer refers to what it did.
    pub fn lost_references(&self, world: &World, edits: &EditSet, after: &Trace) -> Vec<Reference> {
        let after: HashSet<ReferenceKey> = after
            .references
            .iter()
            .map(|reference| self.reference_back(world, edits, reference))
            .collect();
        let lost = |reference: &&Reference| !after.contains(&reference_key(reference));
        self.trace.references.iter().filter(lost).copied().collect()
    }

    /// Checks that the code with `edits` made to it, whose trace in `world` is `after`, means
    /// what the code means as it was given: that it refers to the same things, each in the same
    /// place, that no definition has an error that it didn't have, and that the columns of the
    /// result come from where they came from.
    ///
    /// This is for a modification that changes how things are named, and nothing else: a rename.
    /// It's what finds that a new name would be taken for something else where it's written.
    ///
    /// # Errors
    ///
    /// Fails with an [`ErrorKind::Modification`](crate::ErrorKind::Modification) error that says
    /// what would change, located at the code (as it was given) that would mean something else.
    pub fn check_same_meaning(
        &self,
        world: &World,
        edits: &EditSet,
        after: &Trace,
    ) -> Result<(), Error> {
        let before: HashSet<ReferenceKey> =
            self.trace.references.iter().map(reference_key).collect();
        let after_keys: Vec<ReferenceKey> = after
            .references
            .iter()
            .map(|reference| self.reference_back(world, edits, reference))
            .collect();
        let after_set: HashSet<ReferenceKey> = after_keys.iter().copied().collect();
        if before != after_set {
            let verb = |implicit: bool| match implicit {
                true => "use",
                false => "refer to",
            };
            let subject = |span: Option<SourceSpan>| match span.and_then(|span| self.text_at(span))
            {
                Some(text) => format!("`{text}`"),
                None => "the code".to_string(),
            };
            // A reference that's gone: for another in its place, which says the most about
            // what's wrong, or for nothing.
            let lost: Vec<ReferenceKey> = self
                .trace
                .references
                .iter()
                .map(reference_key)
                .filter(|key| !after_set.contains(key))
                .collect();
            let replaced = lost.iter().find_map(|(span, target, implicit)| {
                let instead = after_keys
                    .iter()
                    .find(|key| key.0 == *span && key.2 == *implicit && !before.contains(key))?;
                Some((*span, *target, *implicit, instead.1))
            });
            if let Some((span, target, implicit, instead)) = replaced {
                let error = msg::refers_elsewhere(
                    &subject(span),
                    verb(implicit),
                    &self.describe(instead),
                    &self.describe(target),
                );
                return Err(self.located(error, span));
            }
            if let Some((span, target, implicit)) = lost.first().copied() {
                let error =
                    msg::refers_no_longer(&subject(span), verb(implicit), &self.describe(target));
                return Err(self.located(error, span));
            }
            // A reference that wasn't there.
            if let Some((span, target, implicit)) =
                after_keys.iter().find(|key| !before.contains(key))
            {
                let error =
                    msg::refers_newly(&subject(*span), verb(*implicit), &self.describe(*target));
                return Err(self.located(error, *span));
            }
        }

        let had_errors: HashSet<DefinitionId> = self
            .trace
            .definition_errors
            .iter()
            .map(|(id, _)| *id)
            .collect();
        for (id, error) in &after.definition_errors {
            let id = self.definition_back(world, edits, *id);
            if !had_errors.contains(&id) {
                let described = self.describe(RefTarget::Definition(id));
                return Err(self.located(msg::definition_breaks(&described, error), id.name));
            }
        }

        if self.trace.columns.len() != after.columns.len() {
            return Err(msg::meaning_changes());
        }
        let columns = self.trace.columns.iter().zip(&after.columns);
        for (index, (before, after)) in columns.enumerate() {
            if before.lineage != after.lineage {
                return Err(msg::column_changes(index));
            }
        }
        Ok(())
    }
}

/// Lists the definitions written at the top of `definitions`, which are those of the prelude or
/// of the code (`defined_in`): kind by kind, and in the order they're written.
fn index_definitions(
    compiler: &Compiler,
    definitions: &Definitions,
    defined_in: DefinedIn,
    index: &mut Vec<TopDefinition>,
) {
    let table_id = |name: &TableName| {
        compiler
            .schema()
            .find_table(compiler.options(), name)
            .map(|table| table.id)
    };
    let mut add = |id: DefinitionId, name: &str, name_loc: Loc, table: Option<TableId>| {
        index.push(TopDefinition {
            id,
            kind: id.kind,
            name: name.to_owned(),
            name_loc,
            table,
            defined_in,
        })
    };
    for def in &definitions.constants {
        add(DefinitionId::constant(def), &def.name, def.name_loc, None);
    }
    for def in &definitions.functions {
        add(DefinitionId::function(def), &def.name, def.name_loc, None);
    }
    for def in &definitions.custom_comparisons {
        let table = table_id(&def.table);
        // A definition on a table that doesn't exist is no definition (and no code with one
        // compiles).
        if table.is_some() {
            let id = DefinitionId::custom_comparison(def);
            add(id, &def.name, def.name_loc, table);
        }
    }
    for def in &definitions.computed_columns {
        let table = table_id(&def.table);
        if table.is_some() {
            let id = DefinitionId::computed_column(def);
            add(id, &def.name, def.name_loc, table);
        }
    }
    for def in &definitions.tables {
        let id = DefinitionId::table_definition(def);
        add(id, &def.name, def.name_loc, None);
    }
}
