//! Tests tracing ([`crate::compiler::trace`]): what a query is found to refer to, and what the
//! columns of its result are found to be.
//!
//! The tests of single queries state the whole of what's recorded for each, in a notation that
//! [`Traced::references`] and [`Traced::columns`] describe. Then every query that the project has
//! (the corpus, and the documentation's examples) is traced, to check what must hold of any trace:
//! see [`check_trace`].

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};

use super::corpus_loader::{
    build_case_options, build_options, has_soloed, is_skipped, is_soloed, load_cases,
};
use super::docs_examples::{load_examples, DIALECTS};
use super::get_test_resource;
use crate::ast::{Definitions, Query};
use crate::compiler::trace::{
    Cardinality, ColumnOrigin, DefinitionId, DefinitionKind, Forced, Lineage, RefTarget, Reference,
    SourceSpan, Trace,
};
use crate::options::{IdentifierResolution, Options};
use crate::schema::Schema;
use crate::{
    parse, parse_conditions, parse_definitions, parse_display, parse_prelude, parse_sorting,
    parse_table_name, print, Compiler, Error, Section,
};

// -------------------------------------------------------------------------------------------------
// Describing a trace
// -------------------------------------------------------------------------------------------------

/// The texts that a query was parsed from: that of each section, or that of a whole query (under
/// `None`).
type Sources<'a> = HashMap<Option<Section>, &'a str>;

fn whole(source: &str) -> Sources<'_> {
    HashMap::from([(None, source)])
}

fn compiler() -> Compiler {
    let options = build_options(IdentifierResolution::Flexible, "postgres");
    Compiler::new(&get_test_resource("issue_schema.json"), options).unwrap()
}

/// A trace, along with what it takes to describe it.
struct Traced<'a> {
    compiler: Compiler,
    sources: Sources<'a>,
    trace: Trace,
}

/// Traces a whole query, forcing its definitions.
fn traced(source: &str) -> Traced<'_> {
    let compiler = compiler();
    let query = parse(source).unwrap_or_else(|e| panic!("{}", e.render(source)));
    let trace = compiler
        .trace(query, Forced::Code)
        .unwrap_or_else(|e| panic!("{}", e.render(source)));
    let traced = Traced {
        compiler,
        sources: whole(source),
        trace,
    };
    traced.check();
    traced
}

/// Traces a whole query that has a prelude, forcing the query's definitions (and not the
/// prelude's).
fn traced_with_prelude<'a>(prelude: &'a str, source: &'a str) -> Traced<'a> {
    let compiler = compiler();
    let mut query = parse(source).unwrap_or_else(|e| panic!("{}", e.render(source)));
    let definitions = parse_prelude(prelude).unwrap_or_else(|e| panic!("{}", e.render(prelude)));
    query.definitions = join_definitions(definitions, query.definitions);
    let trace = compiler
        .trace(query, Forced::Code)
        .unwrap_or_else(|e| panic!("{}: {}", e.message, e.render(source)));
    let traced = Traced {
        compiler,
        sources: HashMap::from([(None, source), (Some(Section::Prelude), prelude)]),
        trace,
    };
    traced.check();
    traced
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

/// How a section is named in the description of a reference.
fn section_name(section: Option<Section>) -> &'static str {
    match section {
        None => "",
        Some(Section::Prelude) => "prelude:",
        Some(Section::Definitions) => "definitions:",
        Some(Section::Conditions) => "conditions:",
        Some(Section::Sorting) => "sorting:",
        Some(Section::Display) => "display:",
    }
}

fn text_at<'a>(sources: &Sources<'a>, span: SourceSpan) -> &'a str {
    let source = sources
        .get(&span.section)
        .unwrap_or_else(|| panic!("no source for {:?}", span.section));
    &source[span.start..span.end]
}

fn describe_definition(sources: &Sources, id: DefinitionId) -> String {
    let kind = match id.kind {
        DefinitionKind::Constant => "constant",
        DefinitionKind::Function => "function",
        DefinitionKind::ComputedColumn => "computed column",
        DefinitionKind::CustomComparison => "custom comparison",
        DefinitionKind::TableDefinition => "user table",
    };
    match id.name {
        Some(span) => format!(
            "{kind} {}{}@{}",
            section_name(span.section),
            text_at(sources, span),
            span.start
        ),
        None => format!("{kind} (unlocated)"),
    }
}

fn describe_target(schema: &Schema, sources: &Sources, target: RefTarget) -> String {
    match target {
        RefTarget::Table(id) => format!("#{}", schema.tables[&id].written_name()),
        RefTarget::Column(table, column) => format!(
            "{}.{}",
            schema.tables[&table].written_name(),
            schema.column(table, column).unwrap().name
        ),
        RefTarget::Definition(id) => describe_definition(sources, id),
    }
}

fn describe_lineage(schema: &Schema, lineage: &Option<Lineage>) -> String {
    let Some(lineage) = lineage else {
        return "none".to_string();
    };
    let mut description = format!(
        "{}.{}",
        schema.tables[&lineage.table].written_name(),
        schema.column(lineage.table, lineage.column).unwrap().name
    );
    for function in &lineage.functions {
        let sigil = match function.cardinality {
            Cardinality::Scalar => "|",
            Cardinality::Aggregate => "%",
            Cardinality::Window => "%%",
        };
        description.push_str(sigil);
        description.push_str(&function.name);
    }
    description
}

impl Traced<'_> {
    fn schema(&self) -> &Schema {
        self.compiler.schema()
    }

    /// Checks what must hold of any trace.
    fn check(&self) {
        if let Err(problem) = check_trace(&self.compiler, &self.sources, &self.trace) {
            panic!("{problem}");
        }
    }

    /// Each reference, in order, as `text => target`. The text is what's written at the reference
    /// (after the name of its section, if it's in one), and it's within parentheses when the
    /// reference is implicit. A target is `#table`, `table.column`, or a definition: its kind,
    /// its name, and the offset of its name (which tells apart two definitions of one name).
    fn references(&self) -> Vec<String> {
        self.trace
            .references
            .iter()
            .map(|reference| {
                let text = match reference.span() {
                    Some(span) => format!(
                        "{}{}",
                        section_name(span.section),
                        text_at(&self.sources, span)
                    ),
                    None => String::new(),
                };
                let target = describe_target(self.schema(), &self.sources, reference.target);
                match reference.implicit {
                    true => format!("({text}) => {target}"),
                    false => format!("{text} => {target}"),
                }
            })
            .collect()
    }

    /// Like [`Traced::references`], without the implicit references.
    fn written(&self) -> Vec<String> {
        let mut references = self.references();
        references.retain(|reference| !reference.starts_with('('));
        references
    }

    /// Each column of the result, as `expression: type, lineage` — where the type is followed by
    /// the database's name for it in parentheses (when it has one), and the lineage is `none` or a
    /// column followed by the functions applied to it — and then ` -> alias`, if it has one.
    fn columns(&self) -> Vec<String> {
        self.trace
            .columns
            .iter()
            .map(|column| {
                let mut description = format!(
                    "{}: {:?}{}, {}",
                    print::expr(&column.expr),
                    column.value_type,
                    column
                        .type_name
                        .as_ref()
                        .map_or(String::new(), |name| format!(" ({name})")),
                    describe_lineage(self.schema(), &column.lineage),
                );
                if let Some(alias) = &column.alias {
                    description.push_str(&format!(" -> {alias}"));
                }
                description
            })
            .collect()
    }

    /// The lineage of each column of the result.
    fn lineages(&self) -> Vec<String> {
        self.trace
            .columns
            .iter()
            .map(|column| describe_lineage(self.schema(), &column.lineage))
            .collect()
    }

    /// What each column of the result takes its name from (see `OutputColumn::inherited`).
    fn inherited(&self) -> Vec<String> {
        self.trace
            .columns
            .iter()
            .map(|column| match column.inherited {
                Some(target) => describe_target(self.schema(), &self.sources, target),
                None => "none".to_string(),
            })
            .collect()
    }

    fn loc_text(&self, loc: crate::ast::Loc) -> String {
        match SourceSpan::of(loc) {
            Some(span) => format!(
                "{}{}",
                section_name(span.section),
                text_at(&self.sources, span)
            ),
            None => "-".to_string(),
        }
    }

    fn describe_origin(&self, origin: &ColumnOrigin) -> String {
        match origin {
            ColumnOrigin::Spec {
                loc,
                annotation_loc,
            } => format!(
                "spec [{}] annotation [{}]",
                self.loc_text(*loc),
                self.loc_text(*annotation_loc)
            ),
            ColumnOrigin::Glob {
                statement_loc,
                glob_loc,
                specs_loc,
                column,
                adjustment,
            } => {
                let adjustment = match adjustment {
                    Some((loc, annotation_loc)) => format!(
                        " adjustment [{}] annotation [{}]",
                        self.loc_text(*loc),
                        self.loc_text(*annotation_loc)
                    ),
                    None => String::new(),
                };
                format!(
                    "glob {column} [{}] [{}] specs [{}]{adjustment}",
                    self.loc_text(*statement_loc),
                    self.loc_text(*glob_loc),
                    self.loc_text(*specs_loc),
                )
            }
            ColumnOrigin::Implicit { column } => format!("implicit {column}"),
        }
    }

    /// Where each column of the result comes from: for each, its origins, joined by ` | `.
    fn origins(&self) -> Vec<String> {
        self.trace
            .columns
            .iter()
            .map(|column| {
                let origins: Vec<String> = column
                    .origins
                    .iter()
                    .map(|origin| self.describe_origin(origin))
                    .collect();
                origins.join(" | ")
            })
            .collect()
    }

    /// The errors in the forced definitions, as `definition: message`.
    fn definition_errors(&self) -> Vec<String> {
        self.trace
            .definition_errors
            .iter()
            .map(|(id, error)| {
                format!(
                    "{}: {}",
                    describe_definition(&self.sources, *id),
                    error.message
                )
            })
            .collect()
    }
}

// -------------------------------------------------------------------------------------------------
// What must hold of any trace
// -------------------------------------------------------------------------------------------------

/// Whether `a` and `b` are the same name, under the identifier resolution of `options`.
fn same_name(options: &Options, a: &str, b: &str) -> bool {
    let lookup = HashMap::from([(a.to_owned(), ())]);
    options.resolve_identifier(&lookup, b).is_some()
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
}

/// The name that `text` is, if it's a name as written in the code: alone, or within backticks.
fn written_name(text: &str) -> Option<&str> {
    match text.strip_prefix('`') {
        Some(rest) => rest.strip_suffix('`').filter(|name| !name.contains('`')),
        None => Some(text).filter(|name| is_identifier(name)),
    }
}

/// The identifier that ends `text`.
fn trailing_identifier(text: &str) -> &str {
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphanumeric() || *c == '_')
        .last()
        .map_or(text.len(), |(index, _)| index);
    &text[start..]
}

/// Checks that the written reference `reference`, located at `text`, is at a name of its target.
/// This is what lets a code mod replace the text of a reference without looking at it.
fn check_written_reference(
    compiler: &Compiler,
    sources: &Sources,
    text: &str,
    reference: &Reference,
) -> Result<(), String> {
    let options = compiler.options();
    let schema = compiler.schema();
    let table_name = |text: &str| {
        let rest = text
            .strip_prefix('#')
            .ok_or_else(|| "a table isn't written with a `#`".to_string())?;
        parse_table_name(rest).map_err(|e| format!("not a table's name: {}", e.message))
    };
    match reference.target {
        RefTarget::Table(id) => {
            let name = table_name(text)?;
            match schema.find_table(options, &name) {
                Some(table) if table.id == id => Ok(()),
                _ => Err("the name is of another table".to_string()),
            }
        }
        RefTarget::Column(table, column) => {
            let name = written_name(text).ok_or("not a column's name")?;
            let column = schema.column(table, column).ok_or("no such column")?;
            match same_name(options, &column.name, name) {
                true => Ok(()),
                false => Err(format!("the name isn't that of `{}`", column.name)),
            }
        }
        RefTarget::Definition(id) => {
            let span = id.name.ok_or("the definition has no location")?;
            let defined = text_at(sources, span);
            let defined = written_name(defined).ok_or_else(|| {
                format!("the definition is named `{defined}`, which isn't a name")
            })?;
            let matches = match id.kind {
                // The location of an expression in parentheses includes them.
                DefinitionKind::Constant => {
                    let inner =
                        text.trim_matches(|c: char| c == '(' || c == ')' || c.is_whitespace());
                    inner.strip_prefix('@') == Some(defined)
                }
                DefinitionKind::Function => {
                    (text.starts_with('|') || text.starts_with("@@"))
                        && trailing_identifier(text) == defined
                }
                DefinitionKind::ComputedColumn | DefinitionKind::CustomComparison => {
                    written_name(text).is_some_and(|name| same_name(options, defined, name))
                }
                DefinitionKind::TableDefinition => {
                    let name = table_name(text)?;
                    !name.has_schema() && same_name(options, defined, &name.name)
                }
            };
            match matches {
                true => Ok(()),
                false => Err(format!("the text doesn't name `{defined}`")),
            }
        }
    }
}

/// Checks what must hold of any trace of code parsed from `sources`:
///
/// - Every reference is located within its source (or nowhere, if it's implicit), and no
///   reference is recorded twice.
/// - Every written reference is located at exactly a name of its target (see the documentation of
///   [`crate::compiler::trace`]).
/// - The references are in order.
/// - Every column has an origin, and every location of an origin is within its source.
fn check_trace(compiler: &Compiler, sources: &Sources, trace: &Trace) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    let mut previous = None;
    for reference in &trace.references {
        let describe = |problem: &str| {
            let target = describe_target(compiler.schema(), sources, reference.target);
            Err(format!(
                "A reference to {target} at {:?} (implicit: {}): {problem}",
                reference.loc, reference.implicit
            ))
        };
        let Some(span) = reference.span() else {
            if !reference.implicit {
                return describe("it's written, but has no location");
            }
            previous = Some((1, (0, 0, 0)));
            continue;
        };
        let Some(source) = sources.get(&span.section) else {
            return describe("there is no such section");
        };
        if span.start > span.end
            || span.end > source.len()
            || !source.is_char_boundary(span.start)
            || !source.is_char_boundary(span.end)
        {
            return describe("it isn't located within the source");
        }
        if !seen.insert((span, reference.target, reference.implicit)) {
            return describe("it's recorded twice");
        }
        let section = match span.section {
            None => 0,
            Some(Section::Prelude) => 1,
            Some(Section::Definitions) => 2,
            Some(Section::Conditions) => 3,
            Some(Section::Sorting) => 4,
            Some(Section::Display) => 5,
        };
        let position = (0, (section, span.start, span.end));
        if previous.is_some_and(|previous| previous > position) {
            return describe("it's out of order");
        }
        previous = Some(position);
        if reference.implicit {
            continue;
        }
        let text = &source[span.start..span.end];
        if let Err(problem) = check_written_reference(compiler, sources, text, reference) {
            return describe(&format!("the text there is `{text}`: {problem}"));
        }
    }
    let in_source = |loc: crate::ast::Loc| match SourceSpan::of(loc) {
        None => true,
        Some(span) => sources.get(&span.section).is_some_and(|source| {
            span.start <= span.end
                && span.end <= source.len()
                && source.is_char_boundary(span.start)
                && source.is_char_boundary(span.end)
        }),
    };
    for (index, column) in trace.columns.iter().enumerate() {
        if column.origins.is_empty() {
            return Err(format!("Column {index} has no origin."));
        }
        for origin in &column.origins {
            let locs = match origin {
                ColumnOrigin::Spec {
                    loc,
                    annotation_loc,
                } => vec![*loc, *annotation_loc],
                ColumnOrigin::Glob {
                    statement_loc,
                    glob_loc,
                    specs_loc,
                    adjustment,
                    ..
                } => {
                    let mut locs = vec![*statement_loc, *glob_loc, *specs_loc];
                    if let Some((loc, annotation_loc)) = adjustment {
                        locs.extend([*loc, *annotation_loc]);
                    }
                    locs
                }
                ColumnOrigin::Implicit { .. } => vec![],
            };
            if !locs.into_iter().all(in_source) {
                return Err(format!(
                    "Column {index} has an origin located outside the source: {origin:?}"
                ));
            }
        }
        // The lineage and the name's source are columns of the schema.
        if let Some(lineage) = &column.lineage {
            if compiler
                .schema()
                .column(lineage.table, lineage.column)
                .is_none()
            {
                return Err(format!("Column {index} has a lineage that isn't a column."));
            }
        }
    }
    Ok(())
}

// -------------------------------------------------------------------------------------------------
// References
// -------------------------------------------------------------------------------------------------

#[test]
fn a_base_table_and_its_columns_are_references() {
    assert_eq!(
        traced("#issues status:open $title").references(),
        [
            "#issues => #issues",
            "status => issues.status",
            "title => issues.title"
        ]
    );
    // A table in another schema is named with its schema.
    assert_eq!(
        traced("#/billing/invoices $amount").references(),
        [
            "#/billing/invoices => #/billing/invoices",
            "amount => /billing/invoices.amount"
        ]
    );
    // Each query of a union has a base table.
    assert_eq!(
        traced("#issues $title +++ #projects $name").references(),
        [
            "#issues => #issues",
            "title => issues.title",
            "#projects => #projects",
            "name => projects.name"
        ]
    );
}

#[test]
fn a_reference_is_located_at_the_name_as_written() {
    // Names are matched flexibly, and a quoted name is located with its backticks.
    assert_eq!(
        traced("#Issues $`title` $Title $author.`User Name`").references(),
        [
            "#Issues => #issues",
            "`title` => issues.title",
            "Title => issues.title",
            "author => issues.author",
            "(author) => users.id",
            "(author) => #users",
            "`User Name` => users.username"
        ]
    );
    assert_eq!(
        traced("#issues $#`Comments`(`Issue`)").written(),
        [
            "#issues => #issues",
            "#`Comments` => #comments",
            "`Issue` => comments.issue"
        ]
    );
}

#[test]
fn a_name_written_twice_is_two_references_and_one_resolved_twice_is_one() {
    // The compiler resolves `created_at` several times here (to infer types, and to compile each
    // bound of the range), which records it once.
    let traced = traced("#issues created_at:@2024-01-01..@2024-02-01 $created_at");
    assert_eq!(
        traced.references(),
        [
            "#issues => #issues",
            "created_at => issues.created_at",
            "created_at => issues.created_at"
        ]
    );
    let spans: Vec<usize> = traced
        .trace
        .references
        .iter()
        .map(|reference| reference.span().unwrap().start)
        .collect();
    assert_eq!(spans, [0, 8, 45]);
}

#[test]
fn following_a_foreign_key_refers_to_what_it_links_to() {
    assert_eq!(
        traced("#issues $author.username").references(),
        [
            "#issues => #issues",
            "author => issues.author",
            "(author) => users.id",
            "(author) => #users",
            "username => users.username"
        ]
    );
    // Each link of a longer path is followed.
    assert_eq!(
        traced("#issues $project.product.client.name").references(),
        [
            "#issues => #issues",
            "project => issues.project",
            "(project) => projects.id",
            "(project) => #projects",
            "product => projects.product",
            "(product) => products.id",
            "(product) => #products",
            "client => products.client",
            "(client) => clients.id",
            "(client) => #clients",
            "name => clients.name"
        ]
    );
    // A foreign key column that's only read refers to nothing else, even when it's aggregated.
    assert_eq!(
        traced("#issues $author $project%distinct").references(),
        [
            "#issues => #issues",
            "author => issues.author",
            "project => issues.project"
        ]
    );
    // Reading the column that a foreign key refers to still follows the link.
    assert_eq!(
        traced("#issues $project.id%max").references(),
        [
            "#issues => #issues",
            "project => issues.project",
            "(project) => projects.id",
            "(project) => #projects",
            "id => projects.id"
        ]
    );
}

#[test]
fn a_path_to_related_records_refers_to_its_route() {
    assert_eq!(
        traced("#issues $#comments").references(),
        [
            "#issues => #issues",
            "#comments => #comments",
            "(#comments) => issues.id",
            "(#comments) => comments.issue"
        ]
    );
    // A linking column is named, and the route's columns are implied by the whole part.
    assert_eq!(
        traced("#issues $#blocks(blocker)").references(),
        [
            "#issues => #issues",
            "#blocks => #blocks",
            "(#blocks(blocker)) => issues.id",
            "(#blocks(blocker)) => blocks.blocker",
            "blocker => blocks.blocker"
        ]
    );
    // A route through another table refers to that table, and to the columns of each link.
    assert_eq!(
        traced("#issues $#labels.name%list").references(),
        [
            "#issues => #issues",
            "#labels => #labels",
            "(#labels) => issues.id",
            "(#labels) => issue_labels.issue",
            "(#labels) => #issue_labels",
            "(#labels) => issue_labels.label",
            "(#labels) => labels.id",
            "name => labels.name"
        ]
    );
    // A table in another schema, with a filter.
    assert_eq!(
        traced("#clients $#/billing/invoices{is_paid:@false}.amount%sum").references(),
        [
            "#clients => #clients",
            "#/billing/invoices => #/billing/invoices",
            "(#/billing/invoices) => clients.id",
            "(#/billing/invoices) => /billing/invoices.client",
            "is_paid => /billing/invoices.is_paid",
            "amount => /billing/invoices.amount"
        ]
    );
    // One `#table` after another, after a foreign key.
    assert_eq!(
        traced("#issues $author.#issues.#comments").references(),
        [
            "#issues => #issues",
            "author => issues.author",
            "(author) => users.id",
            "(author) => #users",
            "#issues => #issues",
            "(#issues) => users.id",
            "(#issues) => issues.author",
            "#comments => #comments",
            "(#comments) => issues.id",
            "(#comments) => comments.issue"
        ]
    );
}

#[test]
fn what_is_written_within_a_path_is_traced() {
    // The filter of related records, which is compiled against their table.
    assert_eq!(
        traced("#issues ++#comments{body:foo user.username:bar}").references(),
        [
            "#issues => #issues",
            "#comments => #comments",
            "(#comments) => issues.id",
            "(#comments) => comments.issue",
            "body => comments.body",
            "user => comments.user",
            "(user) => users.id",
            "(user) => #users",
            "username => users.username"
        ]
    );
    // The sorting of an aggregate.
    assert_eq!(
        traced("#issues $#comments.body%list(\\\\created_at%min \\d)").written(),
        [
            "#issues => #issues",
            "#comments => #comments",
            "body => comments.body",
            "created_at => comments.created_at"
        ]
    );
    // A sort by the aggregated value itself, written as a path, is a reference like any other.
    assert_eq!(
        traced("#issues $#comments.user.username%list(\\\\user.username)").written(),
        [
            "#issues => #issues",
            "#comments => #comments",
            "user => comments.user",
            "username => users.username",
            "user => comments.user",
            "username => users.username"
        ]
    );
}

#[test]
fn a_scoped_condition_set_is_traced_against_its_record() {
    assert_eq!(
        traced("#comments issue{title:foo project.name:bar}").references(),
        [
            "#comments => #comments",
            "issue => comments.issue",
            "(issue) => issues.id",
            "(issue) => #issues",
            "title => issues.title",
            "project => issues.project",
            "(project) => projects.id",
            "(project) => #projects",
            "name => projects.name"
        ]
    );
}

#[test]
fn every_kind_of_expression_is_traced() {
    let written = |source| traced(source).written();
    assert_eq!(
        written("#issues $(? status:open ~ title ~~ description)"),
        [
            "#issues => #issues",
            "status => issues.status",
            "title => issues.title",
            "description => issues.description"
        ]
    );
    assert_eq!(
        written("#issues $^f\"{title} by {author.username}\""),
        [
            "#issues => #issues",
            "title => issues.title",
            "author => issues.author",
            "username => users.username"
        ]
    );
    assert_eq!(
        written("#issues \\\\created_at $id + project * 2 $title \\s"),
        [
            "#issues => #issues",
            "created_at => issues.created_at",
            "id => issues.id",
            "project => issues.project",
            "title => issues.title"
        ]
    );
    // A window function among the conditions is computed in a query of its own.
    assert_eq!(
        written("#issues status:open %%(project\\p created_at\\s)%lag(id):>1 $title"),
        [
            "#issues => #issues",
            "status => issues.status",
            "project => issues.project",
            "created_at => issues.created_at",
            "id => issues.id",
            "title => issues.title"
        ]
    );
    assert_eq!(
        written(
            "#issues $title|(@t => @t|length + id) $title|split(\" \")|map(@w => @w|length + id)"
        ),
        [
            "#issues => #issues",
            "title => issues.title",
            "id => issues.id",
            "title => issues.title",
            "id => issues.id"
        ]
    );
    assert_eq!(
        written("#issues id:[1 2] [id project]:3 !title:x --#comments{id:>3}"),
        [
            "#issues => #issues",
            "id => issues.id",
            "id => issues.id",
            "project => issues.project",
            "title => issues.title",
            "#comments => #comments",
            "id => comments.id"
        ]
    );
}

#[test]
fn a_default_text_search_refers_only_to_its_table() {
    assert_eq!(
        traced("#issues foo $id").references(),
        ["#issues => #issues", "(foo) => #issues", "id => issues.id"]
    );
    assert_eq!(
        traced("#issues author{\"foo bar\"} $id").references(),
        [
            "#issues => #issues",
            "author => issues.author",
            "(author) => users.id",
            "(author) => #users",
            "(\"foo bar\") => #users",
            "id => issues.id"
        ]
    );
}

// -------------------------------------------------------------------------------------------------
// References to definitions
// -------------------------------------------------------------------------------------------------

#[test]
fn a_variable_refers_to_its_constant() {
    // The location of an expression in parentheses includes them.
    assert_eq!(
        traced("@k = 5\n#issues id:@k id:( @k ) $@k").references(),
        [
            "#issues => #issues",
            "id => issues.id",
            "@k => constant k@1",
            "id => issues.id",
            "( @k ) => constant k@1",
            "@k => constant k@1"
        ]
    );
    // A constant that uses another refers to it where it's defined.
    assert_eq!(
        traced("@a = @b\n@b = 3\n#issues id:@a").references(),
        [
            "@b => constant b@9",
            "#issues => #issues",
            "id => issues.id",
            "@a => constant a@1"
        ]
    );
    // The last definition of a name is the one that counts.
    assert_eq!(
        traced("@k = 1\n@k = 2\n#issues id:@k").written(),
        [
            "#issues => #issues",
            "id => issues.id",
            "@k => constant k@8"
        ]
    );
}

#[test]
fn a_constant_that_is_only_looked_through_is_still_referred_to() {
    // Neither constant is ever compiled: a zero makes the comparison a check for no comments, and
    // the pattern is written into the SQL as a literal.
    assert_eq!(
        traced("@z = 0\n@p = \"a.c\"\n#issues #comments:@z $title|regex_extract(@p)").written(),
        [
            "#issues => #issues",
            "#comments => #comments",
            "@z => constant z@1",
            "title => issues.title",
            "@p => constant p@8"
        ]
    );
    assert_eq!(
        traced("@none = @null\n#issues due_date:@none").written(),
        [
            "#issues => #issues",
            "due_date => issues.due_date",
            "@none => constant none@1"
        ]
    );
}

#[test]
fn a_call_refers_to_its_function() {
    // However it's written. The location is that of the sigil and the name.
    assert_eq!(
        traced("@@f = @x => @x + 1\n#issues $id|f $@@f(id) $id| f").references(),
        [
            "#issues => #issues",
            "id => issues.id",
            "|f => function f@2",
            "@@f => function f@2",
            "id => issues.id",
            "id => issues.id",
            "| f => function f@2"
        ]
    );
    // A function that takes the place of a built-in one is a definition all the same, and a
    // built-in function is nothing.
    assert_eq!(
        traced("@@uppercase = @x => @x|lowercase\n#issues $title|uppercase").references(),
        [
            "#issues => #issues",
            "title => issues.title",
            "|uppercase => function uppercase@2"
        ]
    );
}

#[test]
fn parameters_and_locals_are_not_references() {
    // `@k` is the constant only in `@@h`: it's a parameter of `@@f`, and a local of `@@g`.
    let source = "@k = 2\n@@f = @k => @k + 1\n@@g = @x =>\n  @k = @x\n  @k * 2\n\
                  @@h = @x => @x + @k\n#issues $id|f|g|h";
    let traced = traced(source);
    assert_eq!(
        traced.references(),
        [
            "@k => constant k@1",
            "#issues => #issues",
            "id => issues.id",
            "|f => function f@9",
            "|g => function g@28",
            "|h => function h@59"
        ]
    );
    assert_eq!(
        traced.trace.references[0].span().unwrap().start,
        source.find("@x + @k").unwrap() + 5
    );
}

#[test]
fn a_path_refers_to_the_computed_column_it_names() {
    // Using the computed column traces its definition, including the table that it names.
    assert_eq!(
        traced("#issues.n = #comments\n#issues n:>2 $n").references(),
        [
            "#issues => #issues",
            "#comments => #comments",
            "(#comments) => issues.id",
            "(#comments) => comments.issue",
            "#issues => #issues",
            "n => computed column n@8",
            "n => computed column n@8"
        ]
    );
    // Through a foreign key.
    assert_eq!(
        traced("#issues.n = id + 1\n#comments $issue.n").references(),
        [
            "#issues => #issues",
            "id => issues.id",
            "#comments => #comments",
            "issue => comments.issue",
            "(issue) => issues.id",
            "(issue) => #issues",
            "n => computed column n@8"
        ]
    );
    // Aggregated over related records, where it's expanded within the query that reaches them.
    assert_eq!(
        traced("#issues.n = id + 1\n#projects $#issues.n%max").references(),
        [
            "#issues => #issues",
            "id => issues.id",
            "#projects => #projects",
            "#issues => #issues",
            "(#issues) => projects.id",
            "(#issues) => issues.project",
            "n => computed column n@8"
        ]
    );
    // One that takes the place of a real column is still the definition.
    assert_eq!(
        traced("#issues.title = description\n#issues $title").references(),
        [
            "#issues => #issues",
            "description => issues.description",
            "#issues => #issues",
            "title => computed column title@8"
        ]
    );
}

#[test]
fn a_comparison_refers_to_the_custom_comparison_it_names() {
    assert_eq!(
        traced("#issues.c:@x = title:@x\n#issues c:foo").references(),
        [
            "#issues => #issues",
            "title => issues.title",
            "#issues => #issues",
            "c => custom comparison c@8"
        ]
    );
    // On a related record, and within an expansion on the left.
    assert_eq!(
        traced("#users.c:@x = username:@x\n#issues author.c:foo [author.c author.email]:bar")
            .written(),
        [
            "#users => #users",
            "username => users.username",
            "#issues => #issues",
            "author => issues.author",
            "c => custom comparison c@7",
            "author => issues.author",
            "c => custom comparison c@7",
            "author => issues.author",
            "email => users.email"
        ]
    );
    // What's compared with is written where the comparison is used, so it's traced there.
    assert_eq!(
        traced("#issues.c:@x = title:@x\n#issues c:`description`").written(),
        [
            "#issues => #issues",
            "title => issues.title",
            "#issues => #issues",
            "c => custom comparison c@8",
            "`description` => issues.description"
        ]
    );
}

#[test]
fn a_custom_comparison_that_is_not_named_is_referred_to_implicitly() {
    // The one that configures the default text search, at each search term.
    assert_eq!(
        traced(
            "#issues.__querydown_default_text_search:@x = title:@x\n#issues foo \"bar\" author{baz}"
        )
        .references(),
        [
            "#issues => #issues",
            "title => issues.title",
            "#issues => #issues",
            "(foo) => custom comparison __querydown_default_text_search@8",
            "(\"bar\") => custom comparison __querydown_default_text_search@8",
            "author => issues.author",
            "(author) => users.id",
            "(author) => #users",
            "(baz) => #users"
        ]
    );
    // A variable that's a search term is written, though the comparison it's given to isn't.
    assert_eq!(
        traced("@t = \"x\"\n#issues.__querydown_default_text_search:@x = title:@x\n#issues @t")
            .references(),
        [
            "#issues => #issues",
            "title => issues.title",
            "#issues => #issues",
            "@t => constant t@1",
            "(@t) => custom comparison __querydown_default_text_search@17"
        ]
    );
    // The one that compares a linked record, at the path to the record.
    assert_eq!(
        traced(
            "#users.__querydown_linked_record_comparison:@x = username:@x\n#issues author:alice"
        )
        .references(),
        [
            "#users => #users",
            "username => users.username",
            "#issues => #issues",
            "author => issues.author",
            "(author) => custom comparison __querydown_linked_record_comparison@7",
            "(author) => users.id",
            "(author) => #users"
        ]
    );
}

#[test]
fn a_glob_refers_to_its_table_and_to_the_columns_it_adjusts() {
    assert_eq!(
        traced("#issues $*").references(),
        ["#issues => #issues", "(*) => #issues"]
    );
    assert_eq!(
        traced("#issues $author.*(id \\h username -> name)").references(),
        [
            "#issues => #issues",
            "author => issues.author",
            "(author) => users.id",
            "(author) => #users",
            "(author.*) => #users",
            "id => users.id",
            "username => users.username"
        ]
    );
    // A computed column that takes the place of a column that the glob lists isn't named there.
    // (The adjustment for `email` names the real column, whose place it takes.)
    assert_eq!(
        traced("#users.email = username|uppercase\n#issues $author.*(email -> e)").references(),
        [
            "#users => #users",
            "username => users.username",
            "#issues => #issues",
            "author => issues.author",
            "(author) => users.id",
            "(author) => #users",
            "(author.*) => #users",
            "(author.*) => computed column email@7",
            "email => users.email"
        ]
    );
    // A sorted adjustment is compiled as a path.
    assert_eq!(
        traced("#issues $*(created_at \\s)").references(),
        [
            "#issues => #issues",
            "(*) => #issues",
            "created_at => issues.created_at"
        ]
    );
    // A nesting group's head is written once, and is one reference.
    assert_eq!(
        traced("#issues $author.( $username $email )").references(),
        [
            "#issues => #issues",
            "author => issues.author",
            "(author) => users.id",
            "(author) => #users",
            "username => users.username",
            "email => users.email"
        ]
    );
}

#[test]
fn a_query_without_result_columns_refers_to_none() {
    assert_eq!(traced("#issues").references(), ["#issues => #issues"]);
}

// -------------------------------------------------------------------------------------------------
// User-defined tables, stages, and subqueries
// -------------------------------------------------------------------------------------------------

#[test]
fn a_base_table_refers_to_the_user_defined_table_it_names() {
    assert_eq!(
        traced("#t = #( #issues $title )\n#t $title").references(),
        [
            "#issues => #issues",
            "title => issues.title",
            "#t => user table t@1",
            "title => issues.title"
        ]
    );
    // One that uses another, defined after it. And one that hides a table of the schema.
    assert_eq!(
        traced("#a = #( #users $id )\n#users = #( #issues $title $id )\n#a $id +++ #users $id")
            .references(),
        [
            "#users => user table users@22",
            "id => issues.id",
            "#issues => #issues",
            "title => issues.title",
            "id => issues.id",
            "#a => user table a@1",
            "id => issues.id",
            "#users => user table users@22",
            "id => issues.id"
        ]
    );
}

#[test]
fn a_column_of_a_user_defined_table_is_the_column_it_is_named_after() {
    let traced = traced(
        "#t = #( #issues status:open $title $author.username $id -> n )\n#t username:foo $title $n",
    );
    // `n` has an alias, so it's named after nothing.
    assert_eq!(
        traced.references(),
        [
            "#issues => #issues",
            "status => issues.status",
            "title => issues.title",
            "author => issues.author",
            "(author) => users.id",
            "(author) => #users",
            "username => users.username",
            "id => issues.id",
            "#t => user table t@1",
            "username => users.username",
            "title => issues.title"
        ]
    );
    assert_eq!(traced.inherited(), ["issues.title", "none"]);
}

#[test]
fn a_column_of_an_earlier_stage_is_the_column_it_is_named_after() {
    let traced = traced(
        "#issues $title $author.username $#comments -> n ~~~ title:foo n:>1 $username \
         ~~~ $username|uppercase",
    );
    assert_eq!(
        traced.written(),
        [
            "#issues => #issues",
            "title => issues.title",
            "author => issues.author",
            "username => users.username",
            "#comments => #comments",
            "title => issues.title",
            "username => users.username",
            "username => users.username"
        ]
    );
    // Through a glob, and through a stage without result columns.
    assert_eq!(
        self::traced("#issues ~~~ $*(title -> t) ~~~ $t $id ~~~ id:1").references(),
        [
            "#issues => #issues",
            "title => issues.title",
            "id => issues.id",
            "id => issues.id"
        ]
    );
    // A column named after a computed column refers to that.
    assert_eq!(
        self::traced("#issues.age = created_at|age\n#issues $age $id ~~~ age:>1d $*").references(),
        [
            "#issues => #issues",
            "created_at => issues.created_at",
            "#issues => #issues",
            "age => computed column age@8",
            "id => issues.id",
            "age => computed column age@8"
        ]
    );
}

#[test]
fn a_name_that_had_to_be_changed_is_named_after_nothing() {
    // The second `id` becomes `id_2`, which no rename of a column would follow.
    let traced = traced("#issues $id $project.id ~~~ $id $id_2");
    assert_eq!(
        traced.written(),
        [
            "#issues => #issues",
            "id => issues.id",
            "project => issues.project",
            "id => projects.id",
            "id => issues.id"
        ]
    );
    assert_eq!(traced.inherited(), ["issues.id", "none"]);
}

#[test]
fn a_column_of_a_union_is_named_as_the_union_names_it() {
    // The last query names the column, if it gives it a name.
    assert_eq!(
        traced("#issues $title +++ #projects $name ~~~ $name").references(),
        [
            "#issues => #issues",
            "title => issues.title",
            "#projects => #projects",
            "name => projects.name",
            "name => projects.name"
        ]
    );
    // Otherwise the first does.
    assert_eq!(
        traced("#issues $title +++ #projects $name|uppercase ~~~ $title").references(),
        [
            "#issues => #issues",
            "title => issues.title",
            "#projects => #projects",
            "name => projects.name",
            "title => issues.title"
        ]
    );
    // An alias is a name of its own.
    assert_eq!(
        traced("#issues $title +++ #projects $name -> title ~~~ $title").references(),
        [
            "#issues => #issues",
            "title => issues.title",
            "#projects => #projects",
            "name => projects.name"
        ]
    );
}

#[test]
fn a_subquery_has_definitions_of_its_own() {
    // The `@k` within the subquery is another definition than the one outside it.
    let traced = traced("@c = #(\n  @k = 6\n  #issues id:@k $id%max\n)\n@k = 5\n#issues id:@k $@c");
    assert_eq!(
        traced.references(),
        [
            "#issues => #issues",
            "id => issues.id",
            "@k => constant k@11",
            "id => issues.id",
            "#issues => #issues",
            "id => issues.id",
            "@k => constant k@44",
            "@c => constant c@1"
        ]
    );
    // So has a user-defined table.
    assert_eq!(
        self::traced("#t = #(\n  #issues.n = id\n  #issues $n\n)\n#t $n").references(),
        [
            "#issues => #issues",
            "id => issues.id",
            "#issues => #issues",
            "n => computed column n@18",
            "#t => user table t@1",
            "n => computed column n@18"
        ]
    );
}

// -------------------------------------------------------------------------------------------------
// Forced definitions
// -------------------------------------------------------------------------------------------------

#[test]
fn an_unused_constant_or_function_is_read() {
    let traced = traced(
        "@unused = @other + 1\n@other = 2\n@@f = @x => @x + @other + @x|g\n@@g = @y => @y\n\
         #issues $id",
    );
    assert_eq!(
        traced.references(),
        [
            "@other => constant other@22",
            "@other => constant other@22",
            "|g => function g@65",
            "#issues => #issues",
            "id => issues.id"
        ]
    );
    assert!(traced.definition_errors().is_empty());
}

#[test]
fn reading_a_definition_resolves_names_as_the_compiler_does() {
    // A parameter, a local, and the parameter of a function given as an argument each hide the
    // constant, but a built-in constant can't be hidden. Paths stay unresolved, but what's
    // written within them is read.
    let traced = traced(
        "@k = 1\n@now = 2\n\
         @@f = @k => @k + @now\n\
         @@g = @x =>\n  @k = @x\n  @k\n\
         @@h = @x => @x|map(@k => @k + 1) + @k\n\
         @@i = @x => #comments{id:@k id:@x}.body%list(\\\\created_at + @k) + nope.nope\n\
         @@j = @x => @x|(@k => @k) + (? @x:@k ~ @k ~~ ^f\"{@k}\")\n\
         #issues $id",
    );
    let source = traced.sources[&None];
    let uses: Vec<&str> = traced
        .trace
        .references
        .iter()
        .filter(|reference| matches!(reference.target, RefTarget::Definition(_)))
        .map(|reference| {
            // The line that the reference is on.
            let start = reference.span().unwrap().start;
            let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
            &source[line_start..line_start + 3]
        })
        .collect();
    // One in `@@h`, two in `@@i`, and three in `@@j`.
    assert_eq!(uses, ["@@h", "@@i", "@@i", "@@j", "@@j", "@@j"]);
    assert!(traced.trace.references.iter().all(|reference| !matches!(
        reference.target,
        RefTarget::Column(..)
    ) || reference.span().unwrap().start
        > source.find("#issues").unwrap()));
    assert!(traced.definition_errors().is_empty());
}

#[test]
fn reading_a_definition_finds_the_tables_that_its_paths_name() {
    // A `#table` in a path is a table of the database, whatever table the path starts from.
    let traced = traced(
        "@@f = @x => #comments{id:@x}.body%list\n@c = author.#/billing/invoices + #nope\n\
         #users $id",
    );
    assert_eq!(
        traced.references(),
        [
            "#comments => #comments",
            "#/billing/invoices => #/billing/invoices",
            "#users => #users",
            "id => users.id"
        ]
    );
    assert_eq!(
        traced.definition_errors(),
        ["constant c@40: Table `nope` not found."]
    );
}

#[test]
fn a_subquery_in_an_unused_definition_is_compiled() {
    // (A subquery can only be the whole value of a constant.)
    let traced = traced("@s = #( #issues $id%max )\n@bad = #( #projects $nope%max )\n#users $id");
    assert_eq!(
        traced.references(),
        [
            "#issues => #issues",
            "id => issues.id",
            "#projects => #projects",
            "#users => #users",
            "id => users.id"
        ]
    );
    assert_eq!(
        traced.definition_errors(),
        ["constant bad@27: Column `nope` not found within table `projects`."]
    );
}

#[test]
fn an_unused_computed_column_or_custom_comparison_is_compiled_on_its_own() {
    let traced = traced(
        "#issues.a = title|f\n#issues.b:@x = [description:@x a:@x @x]\n@@f = @x => @x\n\
         #users $id",
    );
    assert_eq!(
        traced.references(),
        [
            "#issues => #issues",
            "title => issues.title",
            "|f => function f@62",
            "#issues => #issues",
            "description => issues.description",
            "a => computed column a@8",
            "(@x) => #issues",
            "#users => #users",
            "id => users.id"
        ]
    );
    assert!(traced.definition_errors().is_empty());
}

#[test]
fn an_error_in_a_forced_definition_does_not_fail_the_trace() {
    let traced = traced(
        "@bad = @nope\n@@h = @x => @x|nope\n#issues.bad = nope\n#issues.bad2:@x = nope:@x\n\
         #issues.self = self + 1\n#issues $id",
    );
    assert_eq!(
        traced.definition_errors(),
        [
            "computed column bad@41: Column `nope` not found within table `issues`.",
            "computed column self@86: The computed column `self` on the table `issues` is \
             defined in terms of itself.",
            "custom comparison bad2@60: Column `nope` not found within table `issues`.",
            "constant bad@1: Unknown variable `@nope`.",
            "function h@15: Scalar function `nope` does not exist."
        ]
    );
    // Each error is located in the definition.
    let source = traced.sources[&None];
    let located: Vec<&str> = traced
        .trace
        .definition_errors
        .iter()
        .map(|(_, error)| {
            let span = error.span.expect("the error should be located");
            &source[span.start.offset..span.end.offset]
        })
        .collect();
    assert_eq!(located, ["nope", "self", "nope", "@nope", "|nope"]);
    // Without forcing, none of it is looked at.
    let query = parse(source).unwrap();
    let unforced = traced.compiler.trace(query, Forced::Nothing).unwrap();
    assert!(unforced.definition_errors.is_empty());
    assert_eq!(unforced.references.len(), 2);
}

#[test]
fn a_definition_that_another_replaces_is_traced_too() {
    // Within the first `a`, the name refers to the second, which is the one that counts. Within
    // the second, it refers to itself, which is an error.
    let traced = self::traced("#issues.a = a + 1\n#issues.a = id\n#issues $id");
    assert_eq!(
        traced.references(),
        [
            "#issues => #issues",
            "a => computed column a@26",
            "#issues => #issues",
            "id => issues.id",
            "#issues => #issues",
            "id => issues.id"
        ]
    );
    assert!(traced.definition_errors().is_empty());
    let traced = self::traced("#issues.a = id\n#issues.a = a + 1\n#issues $id");
    assert_eq!(
        traced.definition_errors(),
        ["computed column a@23: The computed column `a` on the table `issues` is defined in terms \
          of itself."]
    );
    // A user-defined table that's replaced is compiled apart, and its errors don't fail the trace.
    let traced = self::traced("#t = #( #issues $id $nope )\n#t = #( #issues $title )\n#t $title");
    assert_eq!(
        traced.references(),
        [
            "#issues => #issues",
            "id => issues.id",
            "#issues => #issues",
            "title => issues.title",
            "#t => user table t@29",
            "title => issues.title"
        ]
    );
    assert_eq!(
        traced.definition_errors(),
        ["user table t@1: Column `nope` not found within table `issues`."]
    );
}

#[test]
fn an_unused_user_defined_table_is_traced() {
    assert_eq!(
        traced("#t = #( #issues $title )\n#users $id").references(),
        [
            "#issues => #issues",
            "title => issues.title",
            "#users => #users",
            "id => users.id"
        ]
    );
    // An error in one fails the trace, as it fails compilation.
    let source = "#t = #( #issues $nope )\n#users $id";
    let compiler = compiler();
    let traced = compiler.trace(parse(source).unwrap(), Forced::Code);
    let compiled = compiler.compile(source.to_string());
    assert_eq!(
        error_key(&traced.unwrap_err()),
        error_key(&compiled.unwrap_err())
    );
}

#[test]
fn nothing_is_forced_unless_asked() {
    let compiler = compiler();
    let source = "@k = @other\n@other = 1\n#issues.n = id\n#t = #( #projects $name )\n#users $id";
    let unforced = compiler
        .trace(parse(source).unwrap(), Forced::Nothing)
        .unwrap();
    let traced = Traced {
        compiler,
        sources: whole(source),
        trace: unforced,
    };
    traced.check();
    assert_eq!(traced.references(), ["#users => #users", "id => users.id"]);
    // The table is compiled all the same, so an error in it still fails the trace.
    let source = "#t = #( #projects $nope )\n#users $id";
    let error = traced
        .compiler
        .trace(parse(source).unwrap(), Forced::Nothing)
        .unwrap_err();
    assert_eq!(
        error.message,
        "Column `nope` not found within table `projects`."
    );
}

#[test]
fn what_the_compiler_never_compiles_is_not_traced() {
    // An argument is compiled where the function uses its parameter. A function that ignores its
    // parameter never compiles the argument, so the compiler doesn't notice what's in it (not
    // even that `nope` isn't a column), and nor does a trace.
    assert_eq!(
        traced("@@one = @x => 1\n#issues $nope|one $id|one").references(),
        [
            "#issues => #issues",
            "|one => function one@2",
            "|one => function one@2"
        ]
    );
    // Likewise a local assignment that nothing uses.
    assert_eq!(
        traced("@@f = @x =>\n  @unused = nope\n  @x\n#issues $id|f").references(),
        [
            "#issues => #issues",
            "id => issues.id",
            "|f => function f@2"
        ]
    );
}

// -------------------------------------------------------------------------------------------------
// The prelude, and sections
// -------------------------------------------------------------------------------------------------

#[test]
fn the_definitions_of_a_prelude_are_traced_only_when_used() {
    let prelude = "@k = 1\n@unused = @k\n@@f = @x => @x + @k\n@@g = @x => @x\n\
                   #issues.n = #comments\n#issues.m = nope\n\
                   #issues.c:@x = title:@x\n#users.d:@x = nope:@x\n\
                   #t = #( #issues $title )\n#u = #( #users $username )";
    let traced = traced_with_prelude(prelude, "@mine = @k|g\n#t $title|f");
    assert_eq!(
        traced.references(),
        [
            "@k => constant prelude:k@1",
            "|g => function prelude:g@42",
            "#t => user table prelude:t@141",
            "title => issues.title",
            "|f => function prelude:f@22",
            "prelude:@k => constant prelude:k@1",
            "prelude:#issues => #issues",
            "prelude:title => issues.title"
        ]
    );
    // Nothing of the prelude is forced, so its errors go unnoticed (as they do when compiling).
    assert!(traced.definition_errors().is_empty());

    // Using the rest of it traces the rest of it.
    let traced = traced_with_prelude(prelude, "#issues c:foo n:>1 $n");
    assert_eq!(
        traced.references(),
        [
            "#issues => #issues",
            "c => custom comparison prelude:c@102",
            "n => computed column prelude:n@63",
            "n => computed column prelude:n@63",
            "prelude:#issues => #issues",
            "prelude:#comments => #comments",
            "(prelude:#comments) => issues.id",
            "(prelude:#comments) => comments.issue",
            "prelude:#issues => #issues",
            "prelude:title => issues.title"
        ]
    );
}

#[test]
fn the_code_takes_the_place_of_the_prelude_where_both_define_a_name() {
    let traced = traced_with_prelude(
        "@k = 1\n#issues.n = id\n#t = #( #issues $title )",
        "@k = 2\n#issues.n = project\n#t = #( #issues $id )\n#t id:@k",
    );
    assert_eq!(
        traced.references(),
        [
            "#issues => #issues",
            "project => issues.project",
            "#issues => #issues",
            "id => issues.id",
            "#t => user table t@28",
            "id => issues.id",
            "@k => constant k@1"
        ]
    );
}

#[test]
fn an_error_in_a_user_defined_table_of_the_prelude_fails_the_trace_as_it_fails_compilation() {
    let compiler = compiler();
    let mut query = parse("#issues $id").unwrap();
    query.definitions = parse_prelude("#t = #( #issues $nope )").unwrap();
    let traced = compiler.trace(query.clone(), Forced::Code).unwrap_err();
    let compiled = compiler.compile_query(query).unwrap_err();
    assert_eq!(error_key(&traced), error_key(&compiled));
    assert_eq!(traced.section, Some(Section::Prelude));
}

/// Traces a query written in sections, with a prelude.
fn traced_sections<'a>(
    prelude: &'a str,
    base_table: &str,
    [definitions, conditions, sorting, display]: [&'a str; 4],
) -> Traced<'a> {
    let compiler = compiler();
    let query = Query::from_parts(
        parse_table_name(base_table).unwrap(),
        join_definitions(
            parse_prelude(prelude).unwrap(),
            parse_definitions(definitions).unwrap(),
        ),
        parse_conditions(conditions).unwrap(),
        parse_sorting(sorting).unwrap(),
        parse_display(display).unwrap(),
    );
    let trace = compiler
        .trace(query, Forced::Code)
        .unwrap_or_else(|e| panic!("{}", e.message));
    let traced = Traced {
        compiler,
        sources: HashMap::from([
            (Some(Section::Prelude), prelude),
            (Some(Section::Definitions), definitions),
            (Some(Section::Conditions), conditions),
            (Some(Section::Sorting), sorting),
            (Some(Section::Display), display),
        ]),
        trace,
    };
    traced.check();
    traced
}

#[test]
fn a_query_in_sections_is_traced_section_by_section() {
    let traced = traced_sections(
        "@k = 1\n#issues.n = #comments",
        "issues",
        [
            "@@f = @x => @x + @k",
            "n:>@k status:open",
            "\\\\created_at",
            "$title $id|f",
        ],
    );
    // The references are in the order of the sections, and the base table (which is written in
    // none of them) comes last, as an implicit reference with no location.
    assert_eq!(
        traced.references(),
        [
            "prelude:#issues => #issues",
            "prelude:#comments => #comments",
            "(prelude:#comments) => issues.id",
            "(prelude:#comments) => comments.issue",
            "definitions:@k => constant prelude:k@1",
            "conditions:n => computed column prelude:n@15",
            "conditions:@k => constant prelude:k@1",
            "conditions:status => issues.status",
            "sorting:created_at => issues.created_at",
            "display:title => issues.title",
            "display:id => issues.id",
            "display:|f => function definitions:f@2",
            "() => #issues"
        ]
    );
    assert_eq!(
        traced.origins(),
        [
            "spec [display:$title] annotation [-]",
            "spec [display:$id|f] annotation [-]"
        ]
    );
}

#[test]
fn definitions_alone_are_traced() {
    let compiler = compiler();
    let trace_definitions = |prelude: &'static str, source: &'static str| {
        let definitions = join_definitions(
            parse_prelude(prelude).unwrap(),
            parse_definitions(source).unwrap(),
        );
        let trace = compiler.trace_definitions(&definitions, Forced::Code)?;
        let traced = Traced {
            compiler: self::compiler(),
            sources: HashMap::from([
                (Some(Section::Prelude), prelude),
                (Some(Section::Definitions), source),
            ]),
            trace,
        };
        traced.check();
        Ok::<_, Error>(traced)
    };
    let traced = trace_definitions(
        "@k = 1\n@@unused = @x => @x + @k\n#p = #( #projects $name )\n#q = #( #teams $name )",
        "@c = @k + 1\n@@f = @x => @x + @c\n#issues.n = id|f\n#issues.c:@x = title:@x\n\
         #t = #( #p $name )\n@bad = @nope",
    )
    .unwrap();
    assert_eq!(
        traced.references(),
        [
            "prelude:#projects => #projects",
            "prelude:name => projects.name",
            "definitions:@k => constant prelude:k@1",
            "definitions:@c => constant definitions:c@1",
            "definitions:#issues => #issues",
            "definitions:id => issues.id",
            "definitions:|f => function definitions:f@14",
            "definitions:#issues => #issues",
            "definitions:title => issues.title",
            "definitions:#p => user table prelude:p@33",
            "definitions:name => projects.name"
        ]
    );
    assert_eq!(
        traced.definition_errors(),
        ["constant definitions:bad@93: Unknown variable `@nope`."]
    );
    assert!(traced.trace.columns.is_empty());

    // What would keep any query with these definitions from compiling fails the trace.
    let error = trace_definitions("", "#t = #( #issues $nope )")
        .err()
        .unwrap();
    assert_eq!(
        error.message,
        "Column `nope` not found within table `issues`."
    );
    assert_eq!(error.section, Some(Section::Definitions));
    let error = trace_definitions("", "#nope.n = 1").err().unwrap();
    assert_eq!(
        error.message,
        "Computed column refers to unknown table `nope`."
    );
    let error = trace_definitions("#nope.c:@x = 1", "@k = 1").err().unwrap();
    assert_eq!(error.section, Some(Section::Prelude));
}

// -------------------------------------------------------------------------------------------------
// Output columns
// -------------------------------------------------------------------------------------------------

#[test]
fn a_column_is_described_by_its_type_alias_lineage_and_expression() {
    assert_eq!(
        traced(
            "#issues $title $created_at -> created $author $author.username $id + 1 $\"x\" -> x"
        )
        .columns(),
        [
            "title: Text (text), issues.title",
            "created_at: Time { has_tz: false } (timestamp), issues.created_at -> created",
            "author: Number (integer), issues.author",
            "author.username: Text (text), users.username",
            "id+1: Number, none",
            "\"x\": Text, none -> x"
        ]
    );
}

#[test]
fn functions_are_part_of_a_lineage() {
    // Scalar, aggregate, and window functions, innermost first. A function follows its first
    // argument.
    assert_eq!(
        traced(
            "#issues $title|uppercase|length $#comments.body|length%max \
             $#comments{id:>1}.user.username%list $@@if_null(description title) \
             $%%(project\\p created_at\\s)%lag(title) $title|split(\" \")|map(@w => @w|length)"
        )
        .columns(),
        [
            "title|uppercase|length: Number, issues.title|uppercase|length",
            "#comments.body|length%max: Number, comments.body|length%max",
            "#comments{id:>1}.user.username%list: Array(Text), users.username%list",
            "@@if_null(description title): Text, issues.description|if_null",
            "%%(project\\p created_at\\s)%lag(title): Text, issues.title%%lag",
            "title|split(\" \")|map(@w => @w|length): Array(Number), issues.title|split|map"
        ]
    );
    // Grouped aggregates.
    assert_eq!(
        traced("#issues $project \\g $created_at%max $author%distinct $%count").columns(),
        [
            "project: Number (integer), issues.project",
            "created_at%max: Time { has_tz: false }, issues.created_at%max",
            "author%distinct: Number, issues.author%distinct",
            "%count: Number, none"
        ]
    );
}

#[test]
fn what_is_not_one_column_has_no_lineage() {
    assert_eq!(
        traced(
            "@c = #( #users $id%max )\n#issues $id * 2 $id:1 $(? id:1 ~ title ~~ description) $^f\"{title}\" $5 $#comments \
             $++#comments $@now $%%(project\\p)%row_number $@c $\"a\"|uppercase"
        )
        .lineages(),
        ["none"; 11]
    );
}

#[test]
fn definitions_are_seen_through_in_a_lineage() {
    assert_eq!(
        traced(
            "@c = #comments.body%list\n@@shout = @x =>\n  @y = @x|uppercase\n  @y\n\
             #issues.name = title|shout\n#users.n = #issues.name%list\n\
             #issues $@c $name $title|shout|(@t => @t|length) $author.n $author.username|shout"
        )
        .columns(),
        [
            "@c: Array(Text), comments.body%list",
            "name: Text, issues.title|uppercase",
            "title|shout|(@t => @t|length): Number, issues.title|uppercase|length",
            "author.n: Array(Text), issues.title|uppercase%list",
            "author.username|shout: Text, users.username|uppercase"
        ]
    );
    // A computed column that is a column as it is has that column's type.
    assert_eq!(
        self::traced("#issues.t = title\n#issues $t").columns(),
        ["t: Text (text), issues.title"]
    );
    // A definition in terms of itself has no lineage (and doesn't compile, where it's used).
    assert_eq!(
        self::traced("#issues.a = a\n#issues $id").columns(),
        ["id: Number (integer), issues.id"]
    );
}

#[test]
fn the_columns_of_a_glob_are_spelled_out() {
    let traced = traced(
        "#users.email = username|uppercase\n\
         #issues $id $author.*(id \\h username -> name @{w:1} team @{w:2} team -> t) $*(title \\s)",
    );
    assert_eq!(
        traced.columns()[..7],
        [
            "id: Number (integer), issues.id",
            "author.username: Text (text), users.username -> name",
            "author.email: Text, users.username|uppercase",
            "author.team: Number (integer), users.team -> t",
            "author.birth_date: Date (date), users.birth_date",
            "author.last_seen: Time { has_tz: true } (timestamptz), users.last_seen",
            "author.preferences: Json (json), users.preferences"
        ]
    );
    assert_eq!(traced.trace.columns.len(), 7 + 9);
    let glob = "glob {} [$author.*(id \\h username -> name @{w:1} team @{w:2} team -> t)] \
                [author.*] specs [(id \\h username -> name @{w:1} team @{w:2} team -> t)]";
    let origin = |column: &str, adjustment: &str| glob.replace("{}", column) + adjustment;
    assert_eq!(
        traced.origins()[..5],
        [
            "spec [$id] annotation [-]".to_string(),
            origin(
                "username",
                " adjustment [username -> name @{w:1}] annotation [@{w:1}]"
            ),
            origin("email", ""),
            // The adjustment whose annotation applies, rather than the last one.
            origin("team", " adjustment [team @{w:2}] annotation [@{w:2}]"),
            origin("birth_date", ""),
        ]
    );
    assert_eq!(
        traced.origins()[8],
        "glob title [$*(title \\s)] [*] specs [(title \\s)] adjustment [title \\s] annotation [-]"
    );
    // A column that a glob gives another name isn't named after the column.
    assert_eq!(
        traced.inherited()[..4],
        ["issues.id", "none", "users.email", "none"]
    );
}

#[test]
fn the_columns_of_a_query_without_result_columns_are_spelled_out() {
    let traced = traced("#teams");
    assert_eq!(
        traced.columns(),
        [
            "id: Number (integer), teams.id",
            "name: Text (text), teams.name"
        ]
    );
    assert_eq!(traced.origins(), ["implicit id", "implicit name"]);
    assert_eq!(traced.inherited(), ["teams.id", "teams.name"]);
}

#[test]
fn a_column_knows_where_it_was_written() {
    let traced = traced(
        "#issues\n  $title -> t \\s @{width: 100}\n  $author.( $username @{a:1} $*(id \\h) )",
    );
    assert_eq!(
        traced.origins()[..3],
        [
            "spec [$title -> t \\s @{width: 100}] annotation [@{width: 100}]",
            "spec [$username @{a:1}] annotation [@{a:1}]",
            "glob username [$*(id \\h)] [*] specs [(id \\h)]"
        ]
    );
    assert_eq!(
        traced.columns()[1],
        "author.username: Text (text), users.username"
    );
}

#[test]
fn lineage_and_types_flow_through_stages_and_user_defined_tables() {
    let traced = traced(
        "#t = #( #issues $title $#comments.body%list -> bodies $author.username|uppercase -> who \
         $id + 1 -> n )\n\
         #t $title $bodies $who|length $n ~~~ $* ~~~ ~~~ $title|lowercase $bodies $n",
    );
    // The compiler itself forgets the type of a column of a stage, unless it's a date or a time.
    assert_eq!(
        traced.columns(),
        [
            "title|lowercase: Text, issues.title|lowercase",
            "bodies: Array(Text), comments.body%list",
            "n: Number, none"
        ]
    );
    assert_eq!(traced.inherited(), ["none", "none", "none"]);
    assert_eq!(
        traced.origins(),
        [
            "spec [$title|lowercase] annotation [-]",
            "spec [$bodies] annotation [-]",
            "spec [$n] annotation [-]"
        ]
    );
    // The final stage is the one described, whatever comes before it.
    let traced = self::traced("#issues $title $id ~~~ $*");
    assert_eq!(
        traced.columns(),
        [
            "title: Text (text), issues.title",
            "id: Number (integer), issues.id"
        ]
    );
    assert_eq!(
        traced.origins(),
        [
            "glob title [$*] [*] specs [-]",
            "glob id [$*] [*] specs [-]"
        ]
    );
    let traced = self::traced("#issues $title $id ~~~ title:x");
    assert_eq!(traced.origins(), ["implicit title", "implicit id"]);
    assert_eq!(traced.inherited(), ["issues.title", "issues.id"]);
}

#[test]
fn the_columns_of_a_union_are_described_from_all_its_queries() {
    let traced = traced(
        "#issues $title @{a:1} $created_at -> at $id\n\
         +++ #issues status:open $title $due_date $project @{b:2}\n\
         +++ #projects $name -> label $id $id",
    );
    // A lineage needs every query to agree. A date and a timestamp unite as a timestamp. The alias
    // is the last query's, where it names the column, and otherwise the first's.
    assert_eq!(
        traced.columns(),
        [
            "title: Text, none -> label",
            "created_at: Unknown, none",
            "id: Number, none"
        ]
    );
    assert_eq!(
        self::traced("#issues $title $created_at -> at +++ #issues $title $due_date").columns(),
        [
            "title: Text (text), issues.title",
            "created_at: Time { has_tz: false }, none"
        ]
    );
    assert_eq!(
        traced.origins(),
        [
            "spec [$title @{a:1}] annotation [@{a:1}] | spec [$title] annotation [-] | \
             spec [$name -> label] annotation [-]",
            "spec [$created_at -> at] annotation [-] | spec [$due_date] annotation [-] | \
             spec [$id] annotation [-]",
            "spec [$id] annotation [-] | spec [$project @{b:2}] annotation [@{b:2}] | \
             spec [$id] annotation [-]"
        ]
    );
    assert_eq!(traced.inherited(), ["none", "projects.id", "projects.id"]);
    // A union of globs.
    let traced = self::traced("#teams $* +++ #labels");
    assert_eq!(
        traced.origins(),
        [
            "glob id [$*] [*] specs [-] | implicit id",
            "glob name [$*] [*] specs [-] | implicit name"
        ]
    );
    assert_eq!(traced.inherited(), ["labels.id", "labels.name"]);
}

// -------------------------------------------------------------------------------------------------
// Names and ids
// -------------------------------------------------------------------------------------------------

#[test]
fn tables_columns_and_schemas_are_found_by_name_and_named_by_id() {
    let compiler = compiler();
    let (options, schema) = (compiler.options(), compiler.schema());
    let invoices = schema
        .find_table(options, &parse_table_name("/Billing/INVOICES").unwrap())
        .unwrap();
    assert_eq!(invoices.schema, ["billing"]);
    assert_eq!(invoices.name, "invoices");
    let column = schema.find_column(options, invoices, "Is Paid").unwrap();
    assert_eq!(column.name, "is_paid");
    assert_eq!(
        schema.column(invoices.id, column.id).unwrap().name,
        "is_paid"
    );
    assert!(schema.find_column(options, invoices, "nope").is_none());
    assert!(schema.column(invoices.id, 99).is_none());
    let path = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    assert_eq!(
        schema.find_schema(options, &path(&["Billing"])),
        Some(path(&["billing"]))
    );
    assert_eq!(schema.find_schema(options, &[]), Some(vec![]));
    assert_eq!(schema.find_schema(options, &path(&["nope"])), None);
    assert_eq!(schema.find_schema(options, &path(&["billing", "x"])), None);
}

#[test]
fn a_query_is_traced_against_an_edited_schema() {
    use crate::schema::edit::SchemaEdit;
    let compiler = compiler();
    let source = "#issues $author.username";
    let before = compiler
        .trace(parse(source).unwrap(), Forced::Code)
        .unwrap();
    // A rename leaves the ids as they were, so the references of the renamed code are the same.
    let renamed = compiler
        .edited_schema(SchemaEdit::RenameColumn {
            schema: &[],
            table: "users",
            column: "username",
            name: "login",
        })
        .unwrap();
    let error = crate::compiler::trace::trace(
        compiler.options(),
        &renamed,
        parse(source).unwrap(),
        Forced::Code,
    )
    .unwrap_err();
    assert_eq!(
        error.message,
        "Column `username` not found within table `users`."
    );
    let after = crate::compiler::trace::trace(
        compiler.options(),
        &renamed,
        parse("#issues $author.login").unwrap(),
        Forced::Code,
    )
    .unwrap();
    let targets = |trace: &Trace| -> Vec<(RefTarget, bool)> {
        trace
            .references
            .iter()
            .map(|reference| (reference.target, reference.implicit))
            .collect()
    };
    assert_eq!(targets(&before), targets(&after));
    assert_eq!(
        renamed
            .column(
                after.columns[0].lineage.as_ref().unwrap().table,
                after.columns[0].lineage.as_ref().unwrap().column
            )
            .unwrap()
            .name,
        "login"
    );
}

// -------------------------------------------------------------------------------------------------
// Every query that the project has
// -------------------------------------------------------------------------------------------------

/// What matters of an error, for telling whether two are the same.
fn error_key(error: &Error) -> String {
    format!(
        "{:?} {:?} {:?}: {} (hint: {:?})",
        error.kind, error.section, error.span, error.message, error.hint
    )
}

/// Compiles and traces `query` (parsed from `source`), and checks that:
///
/// - tracing it succeeds exactly when compiling it does, and otherwise fails with the same error;
/// - the trace is sound (see [`check_trace`]);
/// - the trace has a column for each column of the compiled query's result;
/// - forcing the definitions only adds to what's recorded.
///
/// Returns whether the query compiles.
fn check_query(compiler: &Compiler, source: &str, query: &Query) -> Result<bool, String> {
    let run = |forced: Forced| {
        catch_unwind(AssertUnwindSafe(|| compiler.trace(query.clone(), forced)))
            .map_err(|_| "Tracing the query panicked.".to_string())
    };
    let compiled = catch_unwind(AssertUnwindSafe(|| compiler.compile_query(query.clone())))
        .map_err(|_| "Compiling the query panicked.".to_string())?;
    let traced = run(Forced::Code)?;
    let (compiled, traced) = match (compiled, traced) {
        (Ok(compiled), Ok(traced)) => (compiled, traced),
        (Err(compile_error), Err(trace_error)) => {
            let (compile_error, trace_error) = (error_key(&compile_error), error_key(&trace_error));
            return match compile_error == trace_error {
                true => Ok(false),
                false => Err(format!(
                    "Compiling and tracing fail differently.\n  Compiling: {compile_error}\n  \
                     Tracing:   {trace_error}"
                )),
            };
        }
        (Ok(_), Err(error)) => {
            return Err(format!(
                "The query compiles, but tracing it fails:\n{}",
                error.render(source)
            ))
        }
        (Err(error), Ok(_)) => {
            return Err(format!(
                "Tracing the query succeeds, but it doesn't compile:\n{}",
                error.render(source)
            ))
        }
    };
    let sources = whole(source);
    check_trace(compiler, &sources, &traced)?;
    // A trace doesn't depend on the order that the compiler's hash maps happen to have.
    let key = |reference: &Reference| (reference.span(), reference.target, reference.implicit);
    let again = run(Forced::Code)?.map_err(|_| "Tracing the query again fails.".to_string())?;
    let keys = |trace: &Trace| trace.references.iter().map(key).collect::<Vec<_>>();
    if keys(&traced) != keys(&again) {
        return Err("Tracing the query twice gives different references.".to_string());
    }
    if traced.columns.len() != compiled.column_annotations.len() {
        return Err(format!(
            "The trace has {} columns, but the result has {}.",
            traced.columns.len(),
            compiled.column_annotations.len()
        ));
    }
    // Tracing only what the query uses records nothing that forcing its definitions doesn't.
    let unforced = run(Forced::Nothing)?
        .map_err(|error| format!("Tracing without forcing fails:\n{}", error.render(source)))?;
    check_trace(compiler, &sources, &unforced)?;
    let forced_keys: std::collections::HashSet<_> = traced.references.iter().map(key).collect();
    if let Some(extra) = unforced
        .references
        .iter()
        .find(|reference| !forced_keys.contains(&key(reference)))
    {
        return Err(format!(
            "A reference is recorded only when the definitions aren't forced: {extra:?}"
        ));
    }
    if !unforced.definition_errors.is_empty() {
        return Err("Tracing without forcing reports errors in definitions.".to_string());
    }
    if unforced.columns.len() != traced.columns.len() {
        return Err("Forcing the definitions changes the columns.".to_string());
    }
    Ok(true)
}

fn report(location: &str, source: &str, problem: &str) -> String {
    format!("\n── {location} ──\n{source}\n\n{problem}\n")
}

#[test]
fn every_corpus_query_traces_as_it_compiles() {
    let cases = load_cases();
    // As in the corpus test itself, soloing some cases leaves the others out.
    let soloed = has_soloed(&cases);
    let mut checked = 0usize;
    let mut failures = 0usize;
    for case in &cases {
        if is_skipped(case) || (soloed && !is_soloed(case)) {
            continue;
        }
        let source = case.args.first().expect("missing input code block");
        let location = format!("corpus.md:{} {}", case.line_number, case.name);
        let query = parse(source).expect("a corpus query should parse");
        let options = build_case_options(&case.options, &case.options.dialect);
        let compiler = Compiler::new(&case.options.schema_json, options).unwrap();
        match check_query(&compiler, source, &query) {
            Ok(true) => {}
            Ok(false) => {
                println!(
                    "{}",
                    report(&location, source, "The query doesn't compile.")
                );
                failures += 1;
            }
            Err(problem) => {
                println!("{}", report(&location, source, &problem));
                failures += 1;
            }
        }
        checked += 1;
    }
    // Guards against the corpus moving without this test following it.
    assert!(
        soloed || checked > 500,
        "expected to check the corpus, but checked only {checked} cases"
    );
    assert_eq!(
        failures, 0,
        "{failures} of {checked} corpus queries failed. See output above."
    );
}

#[test]
fn every_docs_example_traces_as_it_compiles() {
    let examples = load_examples();
    let schema_json = get_test_resource("issue_schema.json");
    let mut compiled = 0usize;
    let mut failed = 0usize;
    let mut failures = 0usize;
    for example in &examples {
        // An example of a syntax error has nothing to trace.
        let Ok(query) = parse(&example.source) else {
            continue;
        };
        for dialect in DIALECTS {
            let options = Options {
                limit: example.limit,
                offset: example.offset,
                ..build_options(IdentifierResolution::Flexible, dialect)
            };
            let compiler = Compiler::new(&schema_json, options).unwrap();
            match check_query(&compiler, &example.source, &query) {
                Ok(true) => compiled += 1,
                Ok(false) => failed += 1,
                Err(problem) => {
                    let location = format!("{} ({dialect})", example.location());
                    println!("{}", report(&location, &example.source, &problem));
                    failures += 1;
                }
            }
        }
    }
    assert!(
        compiled > 200 && failed > 0,
        "expected to check the docs' examples, but checked only {compiled} that compile and \
         {failed} that don't"
    );
    assert_eq!(failures, 0, "{failures} failure(s). See output above.");
}

/// Mutations of the corpus's queries (as in the test of how the compiler fails), of which a
/// sample is traced: a broken query must fail to trace just as it fails to compile, and one that
/// still compiles must still trace soundly.
#[test]
fn mutated_corpus_queries_trace_as_they_compile() {
    let mut checked = 0usize;
    let mut uncompiled = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for (case_index, case) in load_cases().iter().enumerate() {
        let input = case.args.first().expect("missing input code block");
        let options = build_case_options(&case.options, &case.options.dialect);
        let compiler = Compiler::new(&case.options.schema_json, options).unwrap();
        let is_word_char = |c: char| c.is_alphanumeric() || c == '_';
        // Each query with one of its punctuation characters deleted, or cut short at a space.
        let mutations = input.char_indices().filter_map(|(i, c)| {
            if c.is_whitespace() {
                Some(input[..i].to_string())
            } else if !is_word_char(c) {
                let mut mutated = input.clone();
                mutated.replace_range(i..i + c.len_utf8(), "");
                Some(mutated)
            } else {
                None
            }
        });
        for (index, mutated) in mutations.enumerate() {
            // A sample, which differs from one query to the next.
            if (index + case_index) % 5 != 0 {
                continue;
            }
            let Ok(query) = parse(&mutated) else {
                continue;
            };
            checked += 1;
            match check_query(&compiler, &mutated, &query) {
                Ok(true) => {}
                Ok(false) => uncompiled += 1,
                Err(problem) => failures.push(format!("{mutated:?}: {problem}")),
            }
        }
    }
    assert!(
        checked > 1000 && uncompiled > 100,
        "too few inputs checked ({checked}, of which {uncompiled} don't compile)"
    );
    assert!(
        failures.is_empty(),
        "{} of {checked} mutated queries failed:\n{}",
        failures.len(),
        failures
            .iter()
            .take(20)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
