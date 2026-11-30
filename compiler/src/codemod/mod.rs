//! Code mods: changing Querydown code programmatically.
//!
//! An application that stores Querydown code (saved queries, a prelude of shared definitions, the
//! filters of a view) needs to change that code when what it refers to changes: when a column of
//! the database is renamed, say. [`Compiler::modify`] makes such a change, as a [`Modification`],
//! to one piece of [`Code`]:
//!
//! ```
//! use querydown::{Code, Compiler, IdentifierResolution, ModOutcome, Modification, Options, Postgres, Target};
//!
//! # fn main() -> Result<(), querydown::Error> {
//! let schema_json = r#"{
//!     "tables": [
//!         {"name": "issues", "columns": [{"name": "id"}, {"name": "title"}, {"name": "author"}]},
//!         {"name": "users", "columns": [{"name": "id"}, {"name": "username"}]}
//!     ],
//!     "links": [{
//!         "from": {"table": "issues", "column": "author"},
//!         "to": {"table": "users", "column": "id"},
//!         "unique": false
//!     }]
//! }"#;
//! let options = Options {
//!     dialect: Box::new(Postgres()),
//!     identifier_resolution: IdentifierResolution::Flexible,
//!     limit: None,
//!     offset: None,
//! };
//! let compiler = Compiler::new(schema_json, options)?;
//!
//! // The column `users.username` is about to be renamed to `login`.
//! let rename = Modification::rename(Target::column("users", "username"), "login");
//! let query = "#issues\n  $title  // what it's about\n  $author.Username";
//! let outcome = compiler.modify("", Code::Query(query), &rename)?;
//! assert_eq!(
//!     outcome,
//!     ModOutcome::Modified("#issues\n  $title  // what it's about\n  $author.login".to_string())
//! );
//!
//! // Code that doesn't refer to the column stays as it is.
//! let outcome = compiler.modify("", Code::Query("#issues $title"), &rename)?;
//! assert_eq!(outcome, ModOutcome::Unchanged);
//! # Ok(())
//! # }
//! ```
//!
//! # How code is modified
//!
//! - **The code is edited as text.** A code mod replaces the least it can of the code: the names
//!   that change, an annotation. Everything else stays as it was written, byte for byte: comments,
//!   spacing, line breaks.
//! - **Names are resolved by the compiler.** The code is compiled, and the mod changes exactly
//!   what the compiler found to refer to the [`Target`], however it's written (`Due Date`,
//!   `due_date`, and `` `Due Date` `` can all name one column) and wherever (through a pipeline,
//!   a user-defined table, a definition). A name that only looks the same is left alone.
//! - **The schema is the database before the change.** The compiler's schema describes the
//!   database as the code was written for it, so the code has to compile against it. Code that
//!   doesn't parse or compile can't be modified: [`Compiler::modify`] returns the error.
//! - **The prelude is never changed.** A prelude is the text of definitions that many pieces of
//!   code share, which come before the code's own definitions. A mod returns the new text of the
//!   code only. To change a prelude, modify it as [`Code::Definitions`], with no prelude of its
//!   own. A mod of code that has a prelude assumes that the same mod is made to the prelude (see
//!   below).
//! - **The result is checked.** After a rename, the new code is compiled against the database as
//!   it will be (and the prelude as it will be: with the same mod made to it), and it has to refer
//!   to the same things as before, each in the same place. If it wouldn't — because the new name
//!   is taken, or would be read as something else where it's written — the mod fails with an
//!   [`ErrorKind::Modification`](crate::ErrorKind::Modification) error, which says why, and where
//!   in the code. Nothing is ever returned that means something else than the code did. (A
//!   removal can't help changing what the code means, but what it returns compiles, in the world
//!   as it will be: see [Removing](#removing).)
//!
//! # What a target names
//!
//! A [`Target`] names something that code can refer to: a schema, a table, or a column of the
//! database, or a definition (a constant, a function, a computed column, a custom comparison, or
//! a user-defined table). Names are matched as the compiler matches them: those of the database,
//! computed columns, custom comparisons, and user-defined tables by the compiler's
//! [identifier resolution](crate::IdentifierResolution), and those of constants and functions
//! exactly.
//!
//! A definition is one that's written at the top of the prelude or of the code, not within a
//! subquery. Where a name is defined more than once, the last definition is the one that counts,
//! so code can define a name that its prelude defines too, and then the code's definition is the
//! one that the code uses. **A target names the prelude's definition when the prelude has one of
//! that name, and otherwise the code's.** So renaming a definition of a shared prelude, in every
//! piece of code that uses the prelude, leaves alone the code that has a definition of its own
//! by that name.
//!
//! A target that names nothing (a column that the table doesn't have, a constant that's defined
//! nowhere) changes nothing: the outcome is [`ModOutcome::Unchanged`].
//!
//! # Renaming
//!
//! [`Modification::Rename`] gives the target a new name: the last name of a schema, or the name
//! of a table, a column, or a definition. Every reference to it in the code is rewritten, and so
//! is the definition itself, when it's a definition written in the code. A new name is written
//! within backticks where it needs them, and where the name it replaces had them.
//!
//! Renaming fails when the new name is taken: by another table of the schema, another column of
//! the table, another definition of the same kind, or (for a definition) by what the definition
//! would take the place of, such as a built-in function or a column of the table. It also fails
//! when the code would mean something else afterwards, as when a column is given the name of a
//! computed column that the code defines on its table.
//!
//! ## What a rename can't follow
//!
//! A rename changes what the compiler resolved, and the compiler doesn't resolve everything:
//!
//! - **Code that's never compiled** is left as it is: an argument that a function ignores, and
//!   the columns named in a constant or a function that nothing uses (what such a name means
//!   depends on the table that the definition is used on). The code still compiles, and means
//!   what it did, but a name in it may be out of date.
//! - **A prelude that's modified on its own** has nothing that uses its constants and
//!   functions, so the columns that they name aren't renamed. (Its computed columns, custom
//!   comparisons, and user-defined tables say which table they're about, so they are.) Code that
//!   uses such a definition then refuses the rename, with an error located in the prelude
//!   ([`Section::Prelude`]), rather than be left with a prelude that it doesn't compile with.
//!
//! # Removing
//!
//! [`Modification::Remove`] adapts the code to the removal of the target: a schema (with the
//! schemas and tables within it), a table (with its columns), a column, or a definition. What
//! refers to the target is taken out of the code, and so is what refers to it only through
//! something else that has to go:
//!
//! ```
//! # use querydown::{Code, Compiler, ErrorKind, IdentifierResolution, ModOutcome, Modification, Options, Postgres, Target};
//! # fn main() -> Result<(), querydown::Error> {
//! # let schema_json = r#"{
//! #     "tables": [
//! #         {"name": "issues", "columns": [{"name": "id"}, {"name": "title"}, {"name": "author"}]},
//! #         {"name": "users", "columns": [{"name": "id"}, {"name": "username"}]}
//! #     ],
//! #     "links": [{
//! #         "from": {"table": "issues", "column": "author"},
//! #         "to": {"table": "users", "column": "id"},
//! #         "unique": false
//! #     }]
//! # }"#;
//! # let options = Options {
//! #     dialect: Box::new(Postgres()),
//! #     identifier_resolution: IdentifierResolution::Flexible,
//! #     limit: None,
//! #     offset: None,
//! # };
//! let compiler = Compiler::new(schema_json, options)?;
//!
//! // The column `issues.title` is about to be removed.
//! let remove = Modification::remove(Target::column("issues", "title"));
//! let query = "@shout = title|uppercase\n#issues\n  title:crash  // crashes\n  $id\n  $@shout";
//! assert_eq!(
//!     compiler.modify("", Code::Query(query), &remove)?,
//!     ModOutcome::Modified("#issues\n  // crashes\n  $id".to_string())
//! );
//!
//! // So is the table `users`: whatever leads to it goes.
//! let remove = Modification::remove(Target::table("users"));
//! let query = "#issues author{username:alice} $id $author.( $username $id )";
//! let outcome = compiler.modify("", Code::Query(query), &remove)?;
//! assert_eq!(outcome, ModOutcome::Modified("#issues $id".to_string()));
//!
//! // But a query can't do without its base table.
//! let remove = Modification::remove(Target::table("issues"));
//! let error = compiler.modify("", Code::Query("#issues $id"), &remove).unwrap_err();
//! assert_eq!(error.kind, ErrorKind::Modification);
//! # Ok(())
//! # }
//! ```
//!
//! ## What's taken out
//!
//! What's taken out of the code is the least part of it that holds what refers to the target and
//! can go, leaving code that still makes sense. That's an *entry* of some list:
//!
//! - a condition: at the top of a query, within `{…}` or `[…]`, in the filter of a `#table{…}`, in
//!   a scoped condition set (`author{…}`), or in an expansion (the `description` of
//!   `[title description]:crash`);
//! - a result column (`$…`), or an adjustment of a glob (the `title \h` of `$*(title \h)`);
//! - a sorting entry: a `\\…` of its own, one within an aggregate function's parentheses, or one
//!   in the definition of a window (`%%( … )`);
//! - a definition.
//!
//! Where every entry of a list goes, what holds the list goes too: a `#table{…}` filter loses its
//! braces, and a glob its parentheses, while a `{…}` set, a scoped condition set, an expansion, and
//! a nesting group (`$author.( … )`) go along with the entry that holds them. A nesting group goes
//! with its head, too (the `author` of `$author.( $username )`). A subquery, or a user-defined
//! table, that would be left without its base table or without result columns goes as a whole.
//!
//! A definition that goes is removed in turn, along with what refers to it, and so on. That's true
//! of a definition of the prelude, as well: the code loses what uses it.
//!
//! An entry is taken out with the whitespace that set it apart (and the comma, in a list written
//! with commas), and nothing else is changed: an expression is never rewritten, and a comment
//! after an entry stays where it was.
//!
//! What's referred to includes what code uses without naming it: the columns that a path follows
//! a link by, and the tables along the way to a `#table` (the `#labels` of the issues pass through
//! `issue_labels`, say). On the other hand, what the compiler finds for itself adapts to what's
//! there, and needs no change: a glob (`$*`) and a query without result columns show the columns
//! that are there, a search searches them, and the computed columns and custom comparisons that
//! the compiler looks for by name (one that a glob lists in place of a column of the same name,
//! and those that configure a search or the comparison of a linked record) are simply not found.
//!
//! The code that's left is compiled against the database without the target, and with the prelude
//! as the same removal leaves it. Where it doesn't compile because of something that refers to
//! nothing that's removed — as when a later stage of a pipeline uses a column of the stage before
//! by its alias, and that column is gone — the entry where it doesn't compile is taken out as
//! well.
//!
//! ## What can't be removed
//!
//! The removal fails, with an [`ErrorKind::Modification`](crate::ErrorKind::Modification) error
//! located at the code at fault, where the code can't do without the target:
//!
//! - when it's (or goes with) the **base table** of the query, of a query of a union, or of a
//!   section of a query ([`Code::Conditions`], [`Code::Sorting`], [`Code::Display`]);
//! - when it's needed by the **last result column** of a query, a stage of its pipeline, a query of
//!   a union, or the [result columns](Code::Display) of a section, which without any would show
//!   every column of its table instead;
//! - when the code still wouldn't compile, and taking out what doesn't compile doesn't help: the
//!   queries of a union that would no longer have the same number of result columns, say, or a
//!   later stage that would be left without result columns.
//!
//! Conditions, sorting, and definitions may be left empty.
//!
//! ## What a removal can't follow
//!
//! As with a rename (see [above](#what-a-rename-cant-follow)), code that's never compiled is left
//! as it is: the columns named in a constant or a function that nothing uses are unknown, so the
//! definition stays. That's always so of a prelude that's modified on its own. But code that uses
//! such a definition of its prelude finds what it refers to, and doesn't use it any more.
//!
//! # Annotations
//!
//! [`Modification::SetQueryAnnotation`] sets or removes the annotation of a whole query
//! (`\\\{…}`), and [`Modification::SetColumnAnnotation`] that of one column of the result
//! (`@{…}`), which is given by its position among the columns that [`Compiler::analyze`]
//! describes. A column that isn't written out gets its annotation as an adjustment of the glob
//! that lists it (`$*(title @{width:100})`), which is added to a query that has no result columns
//! at all. In a union, the annotation is set in the first query, and removed from the others.

mod annotate;
pub(crate) mod edits;
pub(crate) mod msg;
mod remove;
mod rename;
pub(crate) mod workspace;

use querydown_parser::ast::{AnnotationValue, TableName};
use querydown_parser::error::Section;
use serde::{Deserialize, Serialize};

use crate::{Compiler, Error};

use self::workspace::Workspace;

/// A piece of Querydown code to analyze or modify, and what kind of code it is.
///
/// The locations in an error about the code are within its text, and name its
/// [`section`](Code::section).
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum Code<'a> {
    /// A whole query, as [`parse`](crate::parse) reads it.
    Query(&'a str),
    /// Definitions alone, as [`parse_definitions`](crate::parse_definitions) reads them: the
    /// definitions section of a query, or a prelude that's being modified itself.
    Definitions(&'a str),
    /// The conditions of a query on `base_table`, as
    /// [`parse_conditions`](crate::parse_conditions) reads them.
    Conditions {
        /// The table that the conditions apply to: a table of the database, or a user-defined
        /// table of the prelude.
        base_table: &'a TableName,
        code: &'a str,
    },
    /// The sorting of a query on `base_table`, as [`parse_sorting`](crate::parse_sorting) reads
    /// it.
    Sorting {
        base_table: &'a TableName,
        code: &'a str,
    },
    /// The result columns of a query on `base_table`, as
    /// [`parse_display`](crate::parse_display) reads them.
    Display {
        base_table: &'a TableName,
        code: &'a str,
    },
}

impl<'a> Code<'a> {
    /// The text of the code.
    pub fn text(&self) -> &'a str {
        match self {
            Code::Query(code)
            | Code::Definitions(code)
            | Code::Conditions { code, .. }
            | Code::Sorting { code, .. }
            | Code::Display { code, .. } => code,
        }
    }

    /// The section that locations within the code name: `None` for a whole query.
    pub fn section(&self) -> Option<Section> {
        match self {
            Code::Query(_) => None,
            Code::Definitions(_) => Some(Section::Definitions),
            Code::Conditions { .. } => Some(Section::Conditions),
            Code::Sorting { .. } => Some(Section::Sorting),
            Code::Display { .. } => Some(Section::Display),
        }
    }

    /// Code of the same kind (and on the same base table), with another text.
    pub(crate) fn with_text<'b>(&self, text: &'b str) -> Code<'b>
    where
        'a: 'b,
    {
        match *self {
            Code::Query(_) => Code::Query(text),
            Code::Definitions(_) => Code::Definitions(text),
            Code::Conditions { base_table, .. } => Code::Conditions {
                base_table,
                code: text,
            },
            Code::Sorting { base_table, .. } => Code::Sorting {
                base_table,
                code: text,
            },
            Code::Display { base_table, .. } => Code::Display {
                base_table,
                code: text,
            },
        }
    }

    /// The table that a section of a query is written for.
    pub fn base_table(&self) -> Option<&'a TableName> {
        match self {
            Code::Query(_) | Code::Definitions(_) => None,
            Code::Conditions { base_table, .. }
            | Code::Sorting { base_table, .. }
            | Code::Display { base_table, .. } => Some(base_table),
        }
    }
}

/// Something that code can refer to: what a [`Modification`] renames or removes, and what the
/// code is found to [depend on](crate::analysis::Dependency).
///
/// A `schema` is the names of a schema, outermost first (`["sales"]` for the schema of
/// `#/sales/orders`), and is empty for the current schema. See the
/// [module documentation](self#what-a-target-names) for how names are matched, and for which
/// definition a target names when the prelude and the code both define one.
///
/// In JSON, a target is an object with a `kind` (`"schema"`, `"table"`, `"column"`, `"constant"`,
/// `"function"`, `"computed-column"`, `"custom-comparison"`, or `"table-definition"`) and the
/// fields of that kind, as in `{"kind": "column", "schema": [], "table": "issues", "column":
/// "title"}`. A `schema` that's left out is the current schema, and keys that a target doesn't
/// have are ignored, so that a [dependency](crate::analysis::Dependency) can be given as a target.
///
/// ```
/// use querydown::Target;
///
/// let target = Target::column("orders", "placed_on").in_schema(["sales"]);
/// let json = serde_json::json!({
///     "kind": "column", "schema": ["sales"], "table": "orders", "column": "placed_on"
/// });
/// assert_eq!(serde_json::to_value(&target).unwrap(), json);
/// assert_eq!(serde_json::from_value::<Target>(json).unwrap(), target);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Target {
    /// A schema of the database (never the current schema, which has no name), along with the
    /// schemas nested within it.
    Schema {
        /// The names of the schema, outermost first. Never empty.
        schema: Vec<String>,
    },
    /// A table of the database.
    Table {
        #[serde(default)]
        schema: Vec<String>,
        table: String,
    },
    /// A column of a table of the database.
    Column {
        #[serde(default)]
        schema: Vec<String>,
        table: String,
        column: String,
    },
    /// A user-defined constant (`@name = …`).
    Constant { name: String },
    /// A user-defined function (`@@name = …`).
    Function { name: String },
    /// A computed column (`#table.name = …`) of a table of the database.
    ComputedColumn {
        #[serde(default)]
        schema: Vec<String>,
        table: String,
        name: String,
    },
    /// A custom comparison (`#table.name:@value = …`) of a table of the database.
    CustomComparison {
        #[serde(default)]
        schema: Vec<String>,
        table: String,
        name: String,
    },
    /// A user-defined table (`#name = #( … )`).
    TableDefinition { name: String },
}

fn names<I, S>(names: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    names.into_iter().map(Into::into).collect()
}

impl Target {
    /// The schema with these names, outermost first.
    pub fn schema<I, S>(schema: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Target::Schema {
            schema: names(schema),
        }
    }

    /// The table `table` of the current schema. (For a table of another schema, add
    /// [`in_schema`](Target::in_schema).)
    pub fn table(table: impl Into<String>) -> Self {
        Target::Table {
            schema: vec![],
            table: table.into(),
        }
    }

    /// The column `column` of the table `table` of the current schema.
    pub fn column(table: impl Into<String>, column: impl Into<String>) -> Self {
        Target::Column {
            schema: vec![],
            table: table.into(),
            column: column.into(),
        }
    }

    /// The constant `@name`.
    pub fn constant(name: impl Into<String>) -> Self {
        Target::Constant { name: name.into() }
    }

    /// The function `@@name`.
    pub fn function(name: impl Into<String>) -> Self {
        Target::Function { name: name.into() }
    }

    /// The computed column `name` of the table `table` of the current schema.
    pub fn computed_column(table: impl Into<String>, name: impl Into<String>) -> Self {
        Target::ComputedColumn {
            schema: vec![],
            table: table.into(),
            name: name.into(),
        }
    }

    /// The custom comparison `name` of the table `table` of the current schema.
    pub fn custom_comparison(table: impl Into<String>, name: impl Into<String>) -> Self {
        Target::CustomComparison {
            schema: vec![],
            table: table.into(),
            name: name.into(),
        }
    }

    /// The user-defined table `#name`.
    pub fn table_definition(name: impl Into<String>) -> Self {
        Target::TableDefinition { name: name.into() }
    }

    /// This target, with its table in the schema with these names (outermost first) rather than
    /// in the current schema. A target that has no table (a constant, say) stays as it is.
    pub fn in_schema<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        match &mut self {
            Target::Schema { schema }
            | Target::Table { schema, .. }
            | Target::Column { schema, .. }
            | Target::ComputedColumn { schema, .. }
            | Target::CustomComparison { schema, .. } => {
                *schema = self::names(names);
            }
            Target::Constant { .. } | Target::Function { .. } | Target::TableDefinition { .. } => {}
        }
        self
    }
}

/// A change to make to a piece of code. See the [module documentation](self).
///
/// In JSON, a modification is an object with a `kind`:
///
/// ```
/// use querydown::{AnnotationValue, Modification, Target};
///
/// let modification = Modification::rename(Target::table("issues"), "tickets");
/// let json = serde_json::json!({
///     "kind": "rename",
///     "target": {"kind": "table", "schema": [], "table": "issues"},
///     "name": "tickets"
/// });
/// assert_eq!(serde_json::to_value(&modification).unwrap(), json);
/// assert_eq!(serde_json::from_value::<Modification>(json).unwrap(), modification);
///
/// let width = AnnotationValue::Object(vec![
///     ("width".to_string(), AnnotationValue::Number("100".to_string())),
/// ]);
/// let modification = Modification::set_column_annotation(0, Some(width));
/// let json = serde_json::json!({
///     "kind": "set-column-annotation", "column": 0, "annotation": {"width": 100}
/// });
/// assert_eq!(serde_json::to_value(&modification).unwrap(), json);
/// assert_eq!(serde_json::from_value::<Modification>(json).unwrap(), modification);
/// ```
///
/// The others are `{"kind": "remove", "target": …}` and `{"kind": "set-query-annotation",
/// "annotation": …}`. An `annotation` that's `null` (or left out) removes the annotation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Modification {
    /// Gives `target` the name `name`: the code is changed to refer to it by that name. A table
    /// stays in its schema, and a column or a definition on its table: `name` is only the last
    /// name of the target.
    Rename { target: Target, name: String },
    /// Takes out of the code what refers to `target`, which is about to be removed. Fails where the
    /// code can't do without it, as when it's the query's base table. See
    /// [Removing](self#removing).
    Remove { target: Target },
    /// Sets the annotation of a whole query (`\\\{…}`) to `annotation`, which is an
    /// [object](AnnotationValue::Object), or removes it. Only a [whole query](Code::Query) has
    /// one.
    SetQueryAnnotation {
        #[serde(default)]
        annotation: Option<AnnotationValue>,
    },
    /// Sets the annotation of a column of the result (`@{…}`) to `annotation`, which is an
    /// [object](AnnotationValue::Object), or removes it. For a [whole query](Code::Query), or its
    /// [result columns](Code::Display).
    SetColumnAnnotation {
        /// Which column of the result: 0 for the first. These are the columns that
        /// [`Compiler::analyze`] describes.
        column: usize,
        #[serde(default)]
        annotation: Option<AnnotationValue>,
    },
}

impl Modification {
    /// Renames `target` to `name`. See [`Modification::Rename`].
    pub fn rename(target: Target, name: impl Into<String>) -> Self {
        Modification::Rename {
            target,
            name: name.into(),
        }
    }

    /// Removes what refers to `target`. See [`Modification::Remove`].
    pub fn remove(target: Target) -> Self {
        Modification::Remove { target }
    }

    /// Sets the query's annotation, or removes it. See [`Modification::SetQueryAnnotation`].
    pub fn set_query_annotation(annotation: Option<AnnotationValue>) -> Self {
        Modification::SetQueryAnnotation { annotation }
    }

    /// Sets a column's annotation, or removes it. See [`Modification::SetColumnAnnotation`].
    pub fn set_column_annotation(column: usize, annotation: Option<AnnotationValue>) -> Self {
        Modification::SetColumnAnnotation { column, annotation }
    }
}

/// What a [`Modification`] did to a piece of code.
///
/// In JSON, it's `{"modified": true, "code": "…"}` or `{"modified": false}`.
///
/// ```
/// use querydown::ModOutcome;
///
/// let outcome = ModOutcome::Modified("#tickets".to_string());
/// assert_eq!(
///     serde_json::to_string(&outcome).unwrap(),
///     r##"{"modified":true,"code":"#tickets"}"##
/// );
/// assert_eq!(serde_json::to_string(&ModOutcome::Unchanged).unwrap(), r#"{"modified":false}"#);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "OutcomeJson", try_from = "OutcomeJson")]
pub enum ModOutcome {
    /// The code had to change. This is the whole of its new text.
    Modified(String),
    /// The code is fine as it is: the modification doesn't concern it.
    Unchanged,
}

impl ModOutcome {
    /// The new text of the code, if it changed.
    pub fn code(&self) -> Option<&str> {
        match self {
            ModOutcome::Modified(code) => Some(code),
            ModOutcome::Unchanged => None,
        }
    }

    pub fn is_modified(&self) -> bool {
        matches!(self, ModOutcome::Modified(_))
    }
}

/// How a [`ModOutcome`] is written in JSON.
#[derive(Serialize, Deserialize)]
struct OutcomeJson {
    modified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    code: Option<String>,
}

impl From<ModOutcome> for OutcomeJson {
    fn from(outcome: ModOutcome) -> Self {
        match outcome {
            ModOutcome::Modified(code) => OutcomeJson {
                modified: true,
                code: Some(code),
            },
            ModOutcome::Unchanged => OutcomeJson {
                modified: false,
                code: None,
            },
        }
    }
}

impl TryFrom<OutcomeJson> for ModOutcome {
    type Error = String;

    fn try_from(json: OutcomeJson) -> Result<Self, String> {
        match (json.modified, json.code) {
            (true, Some(code)) => Ok(ModOutcome::Modified(code)),
            (true, None) => Err("an outcome that's modified has the new `code`".to_string()),
            (false, _) => Ok(ModOutcome::Unchanged),
        }
    }
}

impl Compiler {
    /// Makes `modification` to `code`, which has the definitions of `prelude` before its own
    /// (pass `""` for code without a prelude). Returns the new text of the code, or
    /// [`ModOutcome::Unchanged`] if the modification doesn't concern it. The prelude is never
    /// changed: to modify a prelude, pass it as [`Code::Definitions`].
    ///
    /// See the [module documentation](crate::codemod) for what each modification does.
    ///
    /// # Errors
    ///
    /// - An [`ErrorKind::Syntax`](crate::ErrorKind::Syntax) or
    ///   [`ErrorKind::Compile`](crate::ErrorKind::Compile) error if the code (with its prelude)
    ///   doesn't parse, or doesn't compile against the compiler's schema. Its
    ///   [`section`](Error::section) says which text its [`span`](Error::span) is in: `None` for
    ///   a whole query, [`Section::Prelude`] for the prelude, and otherwise the section that the
    ///   code is.
    /// - An [`ErrorKind::Modification`](crate::ErrorKind::Modification) error if the modification
    ///   can't be made. Its message says why, and it has a span when a part of the code (as it
    ///   was) is at fault.
    pub fn modify(
        &self,
        prelude: &str,
        code: Code,
        modification: &Modification,
    ) -> Result<ModOutcome, Error> {
        Workspace::open(self, prelude, code)?
            .apply(modification)?
            .outcome()
    }
}
