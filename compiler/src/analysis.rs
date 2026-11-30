//! Static analysis: finding out about Querydown code without running it.
//!
//! [`Compiler::analyze`] compiles a piece of [`Code`] (with its prelude) and reports what an
//! [`AnalysisRequest`] asks for:
//!
//! - its **dependencies**: everything in the database, and every definition, that the code
//!   refers to;
//! - the **columns** of its result: for each, its type, its alias, where its values come from,
//!   and its expression;
//! - **dry runs** of [modifications](Modification): whether each would change the code.
//!
//! ```
//! use querydown::analysis::{AnalysisRequest, Dependency};
//! use querydown::{Code, Compiler, IdentifierResolution, Options, Postgres, Target};
//!
//! # fn main() -> Result<(), querydown::Error> {
//! let schema_json = r#"{
//!     "tables": [
//!         {"name": "issues", "columns": [
//!             {"name": "id", "type": "integer"},
//!             {"name": "title", "type": "text"},
//!             {"name": "author", "type": "integer"}
//!         ]},
//!         {"name": "users", "columns": [
//!             {"name": "id", "type": "integer"},
//!             {"name": "username", "type": "varchar"}
//!         ]}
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
//! let request = AnalysisRequest::new().with_dependencies().with_columns();
//! let code = Code::Query("#issues $author.username|uppercase -> who");
//! let analysis = compiler.analyze("", code, &request)?;
//!
//! // The code depends on both tables, and on three columns: `users.id` is what `author` links to.
//! let dependencies: Vec<Target> = analysis
//!     .dependencies
//!     .unwrap()
//!     .into_iter()
//!     .map(|dependency| dependency.target)
//!     .collect();
//! assert_eq!(
//!     dependencies,
//!     [
//!         Target::table("issues"),
//!         Target::table("users"),
//!         Target::column("issues", "author"),
//!         Target::column("users", "id"),
//!         Target::column("users", "username"),
//!     ]
//! );
//!
//! let columns = analysis.columns.unwrap();
//! assert_eq!(
//!     serde_json::to_value(&columns).unwrap(),
//!     serde_json::json!([{
//!         "type": {"kind": "text", "name": null},
//!         "alias": "who",
//!         "lineage": {
//!             "schema": [], "table": "users", "column": "username",
//!             "functions": [{"cardinality": "scalar", "name": "uppercase"}]
//!         },
//!         "expression": "author.username|uppercase"
//!     }])
//! );
//! # Ok(())
//! # }
//! ```
//!
//! An [`Analysis`] serializes to JSON, with the key of each part that was asked for:
//! `dependencies`, `columns`, and `dryRuns`.

use std::collections::BTreeSet;

use querydown_parser::print;
use serde::{Deserialize, Serialize};

use crate::codemod::workspace::Workspace;
use crate::codemod::{Code, ModOutcome, Modification, Target};
use crate::compiler::trace::{self, OutputColumn};
use crate::schema::{Schema, ValueType};
use crate::{Compiler, Error};

/// What to find out about a piece of code: see [`Compiler::analyze`]. By default, nothing.
///
/// ```
/// use querydown::analysis::AnalysisRequest;
/// use querydown::{Modification, Target};
///
/// let rename = Modification::rename(Target::column("issues", "title"), "name");
/// let request = AnalysisRequest::new().with_dependencies().with_dry_run(rename);
/// assert!(request.dependencies && !request.columns);
///
/// // In JSON, every key is optional.
/// let request: AnalysisRequest = serde_json::from_str(r#"{"columns": true}"#).unwrap();
/// assert_eq!(request, AnalysisRequest::new().with_columns());
/// ```
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct AnalysisRequest {
    /// Whether to list what the code depends on ([`Analysis::dependencies`]).
    pub dependencies: bool,
    /// Whether to describe the columns of the code's result ([`Analysis::columns`]).
    pub columns: bool,
    /// Modifications to try without making them ([`Analysis::dry_runs`]).
    pub dry_runs: Vec<Modification>,
}

impl AnalysisRequest {
    /// A request for nothing, to add to.
    pub fn new() -> Self {
        Self::default()
    }

    /// Also asks for the code's dependencies.
    pub fn with_dependencies(mut self) -> Self {
        self.dependencies = true;
        self
    }

    /// Also asks for the columns of the code's result.
    pub fn with_columns(mut self) -> Self {
        self.columns = true;
        self
    }

    /// Also asks whether `modification` would change the code.
    pub fn with_dry_run(mut self, modification: Modification) -> Self {
        self.dry_runs.push(modification);
        self
    }
}

/// What [`Compiler::analyze`] found out about a piece of code. Each part is there if the
/// [request](AnalysisRequest) asked for it, and its key is left out of the JSON otherwise.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Analysis {
    /// What the code depends on: everything that it refers to, by name or otherwise (the columns
    /// that link two tables, when it goes from one to the other), itself or through the
    /// definitions it uses — those of its prelude too, though not what's used only by
    /// definitions of the prelude that the code doesn't use. Built-in functions and constants
    /// aren't listed.
    ///
    /// Each thing is listed once: first the schemas, then the tables, the columns, the
    /// constants, the functions, the computed columns, the custom comparisons, and the
    /// user-defined tables, each sorted by schema, table, and name. A column comes with its
    /// table, and a table of another schema with its schema (and the schemas that it's nested
    /// in).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dependencies: Option<Vec<Dependency>>,
    /// The columns of the code's result, in order: those of the last stage of a query. Columns
    /// that aren't written out (those that a glob like `$*` stands for, and those of a query
    /// without result columns) are listed one by one all the same. Empty for
    /// [definitions](Code::Definitions), which have no result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub columns: Option<Vec<Column>>,
    /// The outcome of each of the modifications of the request, in order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dry_runs: Option<Vec<DryRun>>,
}

/// Which text a definition is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DefinedIn {
    /// The prelude that comes before the code.
    Prelude,
    /// The code itself.
    Code,
}

/// Something that code depends on.
///
/// In JSON, it's the [target](Target), with the key `definedIn` (`"prelude"` or `"code"`) added
/// when it's a definition, as in `{"kind": "constant", "name": "cutoff", "definedIn": "prelude"}`.
/// A target is read from such an object too, so that a dependency can be given back as the
/// target of a modification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Dependency {
    /// What the code depends on.
    #[serde(flatten)]
    pub target: Target,
    /// For a definition: whether it's written in the prelude or in the code. `None` for
    /// something of the database.
    #[serde(rename = "definedIn", skip_serializing_if = "Option::is_none")]
    pub defined_in: Option<DefinedIn>,
}

/// A column of the result of a query.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct Column {
    /// The type of the column's values, as far as the compiler can tell.
    pub r#type: ColumnType,
    /// The alias that the query gives the column (`-> alias`), if it gives it one.
    pub alias: Option<String>,
    /// The column of the database that the values come from, if they come from one.
    pub lineage: Option<Lineage>,
    /// The column's expression, as Querydown code: what would be written after a `$` for this
    /// column alone, in its most compact form. For a column that a glob stands for, that's the
    /// path to the column (`author.username`).
    pub expression: String,
}

/// The type of a column of a result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ColumnType {
    /// What kind of value the column holds.
    pub kind: TypeKind,
    /// The database's own name for the type (`"varchar"`, `"timestamptz"`), when the column is a
    /// column of the database as it is: one with a [lineage](Column::lineage) that has no
    /// functions.
    pub name: Option<String>,
}

/// The kinds of value that the compiler tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum TypeKind {
    Text,
    Number,
    Date,
    /// A date with a time of day, with or without a time zone.
    Time,
    /// A length of time.
    Duration,
    Boolean,
    Array,
    Json,
    /// The compiler can't tell.
    Unknown,
}

/// The column of the database that the values of a column of a result come from, and the
/// functions applied to them since.
///
/// A column has a lineage when its expression is a column of the database, perhaps with functions
/// applied to it: a path to a column (of the query's table, or of related records), a function of
/// such a value (its first argument), an aggregate of it, or a window function of it.
/// User-defined functions, computed columns, and constants are seen through, and so are the
/// earlier stages of a pipeline and user-defined tables. Anything else has no lineage:
/// arithmetic, a comparison, a `?` case, a format string, a literal, a count of records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Lineage {
    /// The names of the schema that the table is in, outermost first. Empty for the current
    /// schema.
    pub schema: Vec<String>,
    pub table: String,
    pub column: String,
    /// The functions applied to the column's value, innermost first.
    pub functions: Vec<LineageFunction>,
}

/// A function applied to the value of a column: see [`Lineage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct LineageFunction {
    pub cardinality: Cardinality,
    /// The function's name, as it's written in the code.
    pub name: String,
}

/// What a function is applied to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Cardinality {
    /// One value (`|uppercase`).
    Scalar,
    /// The values of many records (`%max`).
    Aggregate,
    /// A window of records (`%%( … )%lag`).
    Window,
}

/// What a modification would do to the code, were it made.
///
/// In JSON: `{"outcome": "modified"}`, `{"outcome": "unchanged"}`, or `{"outcome": "error",
/// "error": {…}}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct DryRun {
    pub outcome: DryRunOutcome,
    /// Why the modification can't be made, when the outcome is [`DryRunOutcome::Error`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Error>,
}

/// Whether a modification would change the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DryRunOutcome {
    /// [`Compiler::modify`] would return [`ModOutcome::Modified`].
    Modified,
    /// [`Compiler::modify`] would return [`ModOutcome::Unchanged`].
    Unchanged,
    /// [`Compiler::modify`] would fail.
    Error,
}

impl Compiler {
    /// Analyzes `code`, which has the definitions of `prelude` before its own (pass `""` for code
    /// without a prelude), and reports what `request` asks for. See the
    /// [module documentation](crate::analysis).
    ///
    /// # Errors
    ///
    /// Fails if the code (with its prelude) doesn't parse, or doesn't compile against the
    /// compiler's schema, with the [`ErrorKind::Syntax`](crate::ErrorKind::Syntax) or
    /// [`ErrorKind::Compile`](crate::ErrorKind::Compile) error that says why. The error's
    /// [`section`](Error::section) says which text its [`span`](Error::span) is in: `None` for a
    /// whole query, [`Section::Prelude`](crate::Section::Prelude) for the prelude, and otherwise
    /// the section that the code is.
    ///
    /// A modification of a dry run that can't be made is no failure: its error is in the
    /// [`DryRun`].
    pub fn analyze(
        &self,
        prelude: &str,
        code: Code,
        request: &AnalysisRequest,
    ) -> Result<Analysis, Error> {
        let workspace = Workspace::open(self, prelude, code)?;
        Ok(analyze(&workspace, request))
    }
}

/// Reports what `request` asks for about the code of `workspace`.
pub(crate) fn analyze(workspace: &Workspace, request: &AnalysisRequest) -> Analysis {
    let dry_runs = request
        .dry_runs
        .iter()
        .map(|modification| dry_run(workspace, modification))
        .collect::<Vec<_>>();
    Analysis {
        dependencies: request.dependencies.then(|| dependencies(workspace)),
        columns: request.columns.then(|| {
            let schema = workspace.schema();
            let columns = workspace.trace.columns.iter();
            columns
                .map(|column| describe_column(schema, column))
                .collect()
        }),
        dry_runs: (!dry_runs.is_empty()).then_some(dry_runs),
    }
}

fn dry_run(workspace: &Workspace, modification: &Modification) -> DryRun {
    let outcome = workspace
        .apply(modification)
        .and_then(|applied| applied.outcome());
    match outcome {
        Ok(ModOutcome::Modified(_)) => DryRun {
            outcome: DryRunOutcome::Modified,
            error: None,
        },
        Ok(ModOutcome::Unchanged) => DryRun {
            outcome: DryRunOutcome::Unchanged,
            error: None,
        },
        Err(error) => DryRun {
            outcome: DryRunOutcome::Error,
            error: Some(error),
        },
    }
}

/// The order of the kinds of dependency.
fn kind_rank(target: &Target) -> u8 {
    match target {
        Target::Schema { .. } => 0,
        Target::Table { .. } => 1,
        Target::Column { .. } => 2,
        Target::Constant { .. } => 3,
        Target::Function { .. } => 4,
        Target::ComputedColumn { .. } => 5,
        Target::CustomComparison { .. } => 6,
        Target::TableDefinition { .. } => 7,
    }
}

/// What a dependency is sorted by: its kind, and then its schema, its table, and its name. (The
/// rest tells apart what's otherwise the same.)
type DependencyKey = (u8, Vec<String>, String, String, Option<DefinedIn>);

fn dependency_key(target: &Target, defined_in: Option<DefinedIn>) -> DependencyKey {
    let rank = kind_rank(target);
    let (schema, table, name) = match target {
        Target::Schema { schema } => (schema.clone(), String::new(), String::new()),
        Target::Table { schema, table } => (schema.clone(), table.clone(), String::new()),
        Target::Column {
            schema,
            table,
            column,
        } => (schema.clone(), table.clone(), column.clone()),
        Target::Constant { name }
        | Target::Function { name }
        | Target::TableDefinition { name } => (vec![], String::new(), name.clone()),
        Target::ComputedColumn {
            schema,
            table,
            name,
        }
        | Target::CustomComparison {
            schema,
            table,
            name,
        } => (schema.clone(), table.clone(), name.clone()),
    };
    (rank, schema, table, name, defined_in)
}

/// What the code of `workspace` depends on: see [`Analysis::dependencies`].
fn dependencies(workspace: &Workspace) -> Vec<Dependency> {
    let mut seen: BTreeSet<DependencyKey> = BTreeSet::new();
    let mut found: Vec<(DependencyKey, Dependency)> = Vec::new();
    let mut add = |target: Target, defined_in: Option<DefinedIn>| {
        let key = dependency_key(&target, defined_in);
        if seen.insert(key.clone()) {
            found.push((key, Dependency { target, defined_in }));
        }
    };
    for reference in &workspace.trace.references {
        // A definition within a subquery isn't something that the code depends on: what it
        // refers to is.
        let Some((target, defined_in)) = workspace.target_of(reference.target) else {
            continue;
        };
        // A column comes with its table, and a table with its schema.
        let table = match &target {
            Target::Column { schema, table, .. } => Some(Target::Table {
                schema: schema.clone(),
                table: table.clone(),
            }),
            _ => None,
        };
        let schema = match &target {
            Target::Table { schema, .. } | Target::Column { schema, .. } => schema.clone(),
            _ => vec![],
        };
        for depth in 1..=schema.len() {
            add(
                Target::Schema {
                    schema: schema[..depth].to_vec(),
                },
                None,
            );
        }
        if let Some(table) = table {
            add(table, None);
        }
        add(target, defined_in);
    }
    found.sort_by(|(a, _), (b, _)| a.cmp(b));
    found
        .into_iter()
        .map(|(_, dependency)| dependency)
        .collect()
}

fn type_kind(value_type: &ValueType) -> TypeKind {
    match value_type {
        ValueType::Text => TypeKind::Text,
        ValueType::Number => TypeKind::Number,
        ValueType::Date => TypeKind::Date,
        ValueType::Time { .. } => TypeKind::Time,
        ValueType::Duration => TypeKind::Duration,
        ValueType::Boolean => TypeKind::Boolean,
        ValueType::Array(_) => TypeKind::Array,
        ValueType::Json => TypeKind::Json,
        ValueType::Unknown => TypeKind::Unknown,
    }
}

fn describe_lineage(schema: &Schema, lineage: &trace::Lineage) -> Option<Lineage> {
    let table = schema.tables.get(&lineage.table)?;
    let column = table.columns.get(&lineage.column)?;
    let functions = lineage.functions.iter().map(|function| LineageFunction {
        cardinality: match function.cardinality {
            trace::Cardinality::Scalar => Cardinality::Scalar,
            trace::Cardinality::Aggregate => Cardinality::Aggregate,
            trace::Cardinality::Window => Cardinality::Window,
        },
        name: function.name.clone(),
    });
    Some(Lineage {
        schema: table.schema.clone(),
        table: table.name.clone(),
        column: column.name.clone(),
        functions: functions.collect(),
    })
}

fn describe_column(schema: &Schema, column: &OutputColumn) -> Column {
    Column {
        r#type: ColumnType {
            kind: type_kind(&column.value_type),
            name: column.type_name.clone(),
        },
        alias: column.alias.clone(),
        lineage: column
            .lineage
            .as_ref()
            .and_then(|lineage| describe_lineage(schema, lineage)),
        expression: print::expr(&column.expr),
    }
}
