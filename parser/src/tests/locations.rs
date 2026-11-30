//! Tests of the locations that the parser records in the syntax tree. Each asserts the exact source
//! text that a location covers, since code is edited at these locations.

use super::at;
use crate::ast::*;
use crate::*;

/// The text of `source` at each of `locs`.
fn all_at<'a>(source: &'a str, locs: &[Loc]) -> Vec<&'a str> {
    locs.iter().map(|loc| at(source, *loc)).collect()
}

fn spec(statement: &ResultColumnStatement) -> &ColumnSpec {
    match statement {
        ResultColumnStatement::Spec(spec) => spec,
        other => panic!("expected a column spec, got {other:?}"),
    }
}

fn glob(statement: &ResultColumnStatement) -> &ColumnGlob {
    match statement {
        ResultColumnStatement::Glob(glob) => glob,
        other => panic!("expected a column glob, got {other:?}"),
    }
}

fn path(expr: &Expr) -> &[PathPart] {
    match &expr.kind {
        ExprKind::Path(parts) => parts,
        other => panic!("expected a path, got {other:?}"),
    }
}

fn call(expr: &Expr) -> &Call {
    match &expr.kind {
        ExprKind::Call(call) => call,
        other => panic!("expected a call, got {other:?}"),
    }
}

fn comparison(expr: &Expr) -> &Comparison {
    match &expr.kind {
        ExprKind::Comparison(comparison) => comparison,
        other => panic!("expected a comparison, got {other:?}"),
    }
}

fn side(side: &ComparisonSide) -> &Expr {
    match side {
        ComparisonSide::Expr(expr) => expr,
        other => panic!("expected an expression, got {other:?}"),
    }
}

fn table_with_many(part: &PathPart) -> &TableWithMany {
    match &part.kind {
        PathPartKind::TableWithMany(table) => table,
        other => panic!("expected a `#table` part, got {other:?}"),
    }
}

fn window(expr: &Expr) -> &WindowFn {
    match &expr.kind {
        ExprKind::Window(window) => window,
        other => panic!("expected a window function, got {other:?}"),
    }
}

/// A definition of each kind, on several lines, with comments and whitespace after each.
const DEFINITIONS: &str = "// Shared definitions
@cutoff = @2024-01-01 // the cutoff
@@shout = @text @n =>
  @loud = @text|upper
  @loud|repeat(@n)   \t
#issues.`is old` = created_at:<@cutoff
#/sales/orders.sku:@x = ++#lines{sku:@x} /* by line */
#`open issues` = #(
  @local = 1
  #issues status:open $id
)   // a table
@total = #( #issues $%count )
";

/// Asserts the locations of the [`DEFINITIONS`], as parsed from `source` (which they begin).
fn assert_definition_locations(source: &str, definitions: &Definitions, section: Option<Section>) {
    let constant = &definitions.constants[0];
    assert_eq!(at(source, constant.name_loc), "cutoff");
    assert_eq!(at(source, constant.loc), "@cutoff = @2024-01-01");
    assert_eq!(constant.loc.span().unwrap().start.line, 2);
    assert_eq!(constant.loc.section(), section);
    assert_eq!(constant.name_loc.section(), section);

    // A subquery ends a definition at its `)`.
    let total = &definitions.constants[1];
    assert_eq!(at(source, total.name_loc), "total");
    assert_eq!(at(source, total.loc), "@total = #( #issues $%count )");

    let function = &definitions.functions[0];
    assert_eq!(at(source, function.name_loc), "shout");
    assert_eq!(
        at(source, function.loc),
        "@@shout = @text @n =>\n  @loud = @text|upper\n  @loud|repeat(@n)"
    );
    assert_eq!(function.loc.section(), section);

    let computed_column = &definitions.computed_columns[0];
    assert_eq!(at(source, computed_column.table_loc), "#issues");
    assert_eq!(at(source, computed_column.name_loc), "`is old`");
    assert_eq!(
        at(source, computed_column.loc),
        "#issues.`is old` = created_at:<@cutoff"
    );
    assert_eq!(computed_column.loc.section(), section);

    let custom_comparison = &definitions.custom_comparisons[0];
    assert_eq!(at(source, custom_comparison.table_loc), "#/sales/orders");
    assert_eq!(at(source, custom_comparison.name_loc), "sku");
    assert_eq!(
        at(source, custom_comparison.loc),
        "#/sales/orders.sku:@x = ++#lines{sku:@x}"
    );
    assert_eq!(custom_comparison.loc.section(), section);

    let table = &definitions.tables[0];
    assert_eq!(at(source, table.name_loc), "`open issues`");
    assert_eq!(
        at(source, table.loc),
        "#`open issues` = #(\n  @local = 1\n  #issues status:open $id\n)"
    );
    assert_eq!(table.loc.section(), section);
    // Within a user-defined table's query, locations are still relative to the whole source.
    let local = &table.query.definitions.constants[0];
    assert_eq!(at(source, local.name_loc), "local");
    assert_eq!(at(source, local.loc), "@local = 1");
    assert_eq!(local.loc.span().unwrap().start.line, 9);
    assert_eq!(local.loc.section(), section);
    assert_eq!(at(source, table.query.base_table_loc), "#issues");
    let result_column = spec(&table.query.transformations[0].result_columns[0]);
    assert_eq!(at(source, result_column.loc), "$id");
}

#[test]
fn test_definition_locations() {
    let source = format!("{DEFINITIONS}#issues `is old`:@true");
    let query = parse(&source).unwrap();
    assert_definition_locations(&source, &query.definitions, None);
    assert_eq!(at(&source, query.base_table_loc), "#issues");
}

#[test]
fn test_definition_locations_in_sections() {
    let definitions = parse_definitions(DEFINITIONS).unwrap();
    assert_definition_locations(DEFINITIONS, &definitions, Some(Section::Definitions));
}

#[test]
fn test_parse_prelude() {
    // A prelude is parsed just as a definitions section is…
    let prelude = parse_prelude(DEFINITIONS).unwrap();
    assert_eq!(prelude, parse_definitions(DEFINITIONS).unwrap());
    assert_eq!(parse_prelude("").unwrap(), Definitions::default());
    // … but its locations name the prelude.
    assert_definition_locations(DEFINITIONS, &prelude, Some(Section::Prelude));
    let body = &prelude.constants[0].expr;
    assert_eq!(at(DEFINITIONS, body.loc), "@2024-01-01");
    assert_eq!(body.loc.section(), Some(Section::Prelude));

    // So do its syntax errors.
    let err = parse_prelude("@x = 1\n@y = ").unwrap_err();
    assert_eq!(err.section, Some(Section::Prelude));
    assert_eq!(err.span.unwrap().start.line, 2);
    assert_eq!(
        parse_definitions("@y = ").unwrap_err().section,
        Some(Section::Definitions)
    );
    // It holds only definitions.
    assert!(parse_prelude("@x = 1 #issues").is_err());
}

#[test]
fn test_column_spec_locations() {
    let source = "#issues
  $title // the title
  $author.username -> `the author` \\g1 @{width:100}   // who
  $ #comments%count \\sd
  $id@{hide:@true}
  $created_at|year -> year";
    let query = parse(source).unwrap();
    let columns = &query.transformations[0].result_columns;

    // A statement begins at its `$`, and ends before any whitespace or comment.
    let title = spec(&columns[0]);
    assert_eq!(at(source, title.loc), "$title");
    assert_eq!(at(source, title.expr.loc), "title");
    assert!(title.annotation_loc.span().is_none());
    assert!(title.group_locs.is_empty());
    assert_eq!(title.loc.section(), None);

    // It runs through the alias, flags, and annotation.
    let author = spec(&columns[1]);
    assert_eq!(
        at(source, author.loc),
        "$author.username -> `the author` \\g1 @{width:100}"
    );
    assert_eq!(at(source, author.annotation_loc), "@{width:100}");
    assert_eq!(author.loc.span().unwrap().start.line, 3);

    // Whitespace after the `$` is part of the statement.
    assert_eq!(at(source, spec(&columns[2]).loc), "$ #comments%count \\sd");

    let id = spec(&columns[3]);
    assert_eq!(at(source, id.loc), "$id@{hide:@true}");
    assert_eq!(at(source, id.annotation_loc), "@{hide:@true}");

    // The last statement ends where the source does.
    assert_eq!(
        at(source, spec(&columns[4]).loc),
        "$created_at|year -> year"
    );
}

#[test]
fn test_column_spec_locations_end_before_what_follows() {
    // Whatever follows a statement, it ends at its last character.
    let ends = |source: &str, expected: &str| {
        let query = parse(source).unwrap();
        let column = spec(&query.transformations[0].result_columns[0]);
        assert_eq!(at(source, column.loc), expected, "in: {source}");
    };
    ends("#issues $title   ", "$title");
    ends("#issues $title /* a */ // b\n", "$title");
    ends("#issues $title -> name   $id", "$title -> name");
    ends("#issues $title \\s   $id", "$title \\s");
    ends("#issues $title @{a:1}   $id", "$title @{a:1}");
    ends("#issues $(1 + 2)   $id", "$(1 + 2)");
    ends("#issues $'a b'   $id", "$'a b'");
    ends("#issues $title   ~~~ $title", "$title");
    ends("#issues $title   +++ #issues $title", "$title");
    ends("#issues $title   \\\\\\{a:1}", "$title");

    // Within a subquery, before its `)`.
    let source = "@n = #( #issues $%count -> n   ) #issues";
    let query = parse(source).unwrap();
    let ExprKind::Subquery(subquery) = &query.definitions.constants[0].expr.kind else {
        panic!("expected a subquery");
    };
    let column = spec(&subquery.transformations[0].result_columns[0]);
    assert_eq!(at(source, column.loc), "$%count -> n");
}

#[test]
fn test_column_glob_locations() {
    let source = "#issues
  $*
  $author.*
  $project.owner.*(
    id \\h   // hidden
    username -> `the owner` \\s @{width:100}
  )   // adjusted
  $*()";
    let query = parse(source).unwrap();
    let columns = &query.transformations[0].result_columns;

    let all = glob(&columns[0]);
    assert_eq!(at(source, all.statement_loc), "$*");
    assert_eq!(at(source, all.loc), "*");
    assert!(all.specs_loc.span().is_none());
    assert!(all.group_locs.is_empty());

    let author = glob(&columns[1]);
    assert_eq!(at(source, author.statement_loc), "$author.*");
    assert_eq!(at(source, author.loc), "author.*");
    assert!(author.specs_loc.span().is_none());

    let owner = glob(&columns[2]);
    let specs = "(\n    id \\h   // hidden\n    username -> `the owner` \\s @{width:100}\n  )";
    assert_eq!(
        at(source, owner.statement_loc),
        format!("$project.owner.*{specs}")
    );
    assert_eq!(at(source, owner.loc), "project.owner.*");
    assert_eq!(at(source, owner.specs_loc), specs);
    // An adjustment is located at just the spec: it has no `$`.
    assert_eq!(at(source, owner.specs[0].loc), "id \\h");
    assert_eq!(at(source, owner.specs[0].expr.loc), "id");
    assert!(owner.specs[0].annotation_loc.span().is_none());
    assert_eq!(
        at(source, owner.specs[1].loc),
        "username -> `the owner` \\s @{width:100}"
    );
    assert_eq!(at(source, owner.specs[1].annotation_loc), "@{width:100}");
    assert!(owner.specs[1].group_locs.is_empty());

    // Empty parentheses are still located.
    let empty = glob(&columns[3]);
    assert_eq!(at(source, empty.statement_loc), "$*()");
    assert_eq!(at(source, empty.specs_loc), "()");
}

#[test]
fn test_result_column_nesting_group_locations() {
    let source = "#comments
  $id
  $issue.(
    $title -> name @{width:400} // the title
    $project.( $name \\s $owner.( $* $username ) )
    $*(id \\h)
    $#labels.name%list
  )   // the issue
  $body";
    let query = parse(source).unwrap();
    let columns = &query.transformations[0].result_columns;
    assert_eq!(columns.len(), 8);
    let project = "$project.( $name \\s $owner.( $* $username ) )";
    let issue = format!(
        "$issue.(\n    $title -> name @{{width:400}} // the title\n    {project}\n    \
         $*(id \\h)\n    $#labels.name%list\n  )"
    );

    // Outside of a group.
    assert!(spec(&columns[0]).group_locs.is_empty());
    assert!(spec(&columns[7]).group_locs.is_empty());
    assert_eq!(at(source, spec(&columns[7]).loc), "$body");

    // A statement in a group keeps its own location, from its own `$`, and records the group's:
    // the whole of it, from its `$` through its `)`.
    let title = spec(&columns[1]);
    assert_eq!(at(source, title.loc), "$title -> name @{width:400}");
    assert_eq!(at(source, title.annotation_loc), "@{width:400}");
    assert_eq!(all_at(source, &title.group_locs), [issue.as_str()]);
    // The head is applied to its expression, which is located as written.
    assert_eq!(path(&title.expr).len(), 2);
    assert_eq!(at(source, title.expr.loc), "title");
    assert_eq!(at(source, path(&title.expr)[0].loc), "issue");
    assert_eq!(at(source, path(&title.expr)[1].loc), "title");

    // Groups within groups: outermost first.
    let name = spec(&columns[2]);
    assert_eq!(at(source, name.loc), "$name \\s");
    assert_eq!(all_at(source, &name.group_locs), [issue.as_str(), project]);
    let owner = "$owner.( $* $username )";
    let owner_glob = glob(&columns[3]);
    assert_eq!(at(source, owner_glob.statement_loc), "$*");
    assert_eq!(at(source, owner_glob.loc), "*");
    assert_eq!(
        all_at(source, &owner_glob.group_locs),
        [issue.as_str(), project, owner]
    );
    let username = spec(&columns[4]);
    assert_eq!(at(source, username.loc), "$username");
    assert_eq!(
        all_at(source, &username.group_locs),
        [issue.as_str(), project, owner]
    );
    assert_eq!(
        all_at(
            source,
            &path(&username.expr)
                .iter()
                .map(|part| part.loc)
                .collect::<Vec<_>>()
        ),
        ["issue", "project", "owner", "username"]
    );

    // A glob in a group, with adjustments, which aren't themselves statements of the group.
    let issue_glob = glob(&columns[5]);
    assert_eq!(at(source, issue_glob.statement_loc), "$*(id \\h)");
    assert_eq!(at(source, issue_glob.specs_loc), "(id \\h)");
    assert_eq!(all_at(source, &issue_glob.group_locs), [issue.as_str()]);
    assert_eq!(at(source, issue_glob.specs[0].loc), "id \\h");
    assert!(issue_glob.specs[0].group_locs.is_empty());

    let labels = spec(&columns[6]);
    assert_eq!(at(source, labels.loc), "$#labels.name%list");
    assert_eq!(all_at(source, &labels.group_locs), [issue.as_str()]);
    assert_eq!(at(source, call(&labels.expr).name_loc), "%list");
}

#[test]
fn test_group_locations_do_not_affect_equality() {
    let nested = parse_display("$a.( $b $c.( $* ) )").unwrap();
    let flat = parse_display("$a.b $a.c.*").unwrap();
    assert_eq!(nested, flat);
    assert_eq!(spec(&nested[0]).group_locs.len(), 1);
    assert_eq!(spec(&flat[0]).group_locs.len(), 0);
    assert_eq!(glob(&nested[1]).group_locs.len(), 2);

    let nested = parse_sorting(r"\\a.( \\b \\c.( \\d ) )").unwrap();
    let flat = parse_sorting(r"\\a.b \\a.c.d").unwrap();
    assert_eq!(nested, flat);
    assert_eq!(nested[1].group_locs.len(), 2);
    assert_eq!(flat[1].group_locs.len(), 0);

    assert_eq!(Locs::from(vec![Loc::NONE]), Locs::NONE);
    assert!(Locs::default().is_empty());
}

#[test]
fn test_sort_expr_locations() {
    let source = "#issues
  \\\\created_at \\dn   // newest first
  \\\\ #comments%count
  \\\\project.(
    \\\\name \\d
    \\\\owner.( \\\\username|lower \\n )
  )   // by project
  \\\\id
  $id";
    let query = parse(source).unwrap();
    let sorting = &query.transformations[0].sorting;
    assert_eq!(sorting.len(), 5);

    // An entry begins at its `\\`, and runs through its flags.
    assert_eq!(at(source, sorting[0].loc), "\\\\created_at \\dn");
    assert_eq!(at(source, sorting[0].expr.loc), "created_at");
    assert!(sorting[0].group_locs.is_empty());
    assert_eq!(sorting[0].loc.span().unwrap().start.line, 2);
    assert_eq!(at(source, sorting[1].loc), "\\\\ #comments%count");

    // An entry of a group keeps its own location, and records the group's.
    let owner = "\\\\owner.( \\\\username|lower \\n )";
    let project = format!("\\\\project.(\n    \\\\name \\d\n    {owner}\n  )");
    assert_eq!(at(source, sorting[2].loc), "\\\\name \\d");
    assert_eq!(all_at(source, &sorting[2].group_locs), [project.as_str()]);
    assert_eq!(at(source, sorting[3].loc), "\\\\username|lower \\n");
    assert_eq!(
        all_at(source, &sorting[3].group_locs),
        [project.as_str(), owner]
    );
    assert_eq!(at(source, sorting[3].expr.loc), "username|lower");

    // The last entry ends before the whitespace that separates it from the result columns.
    assert_eq!(at(source, sorting[4].loc), "\\\\id");
    assert!(sorting[4].group_locs.is_empty());
}

#[test]
fn test_window_entry_locations() {
    let source = "#entries $%%( account\\p  kind\n  date \\sd2 // newest\n  id\\s1 )%sum(amount)";
    let query = parse(source).unwrap();
    let column = spec(&query.transformations[0].result_columns[0]);
    assert_eq!(
        at(source, column.loc),
        "$%%( account\\p  kind\n  date \\sd2 // newest\n  id\\s1 )%sum(amount)"
    );
    let window = window(&column.expr);
    assert_eq!(at(source, window.function_loc), "%sum");

    // An ordering entry is located with its flags. (Entries are ordered by their ordinals.)
    assert_eq!(at(source, window.order_by[0].loc), "id\\s1");
    assert_eq!(at(source, window.order_by[0].expr.loc), "id");
    assert_eq!(at(source, window.order_by[1].loc), "date \\sd2");
    assert!(window.order_by[1].group_locs.is_empty());

    // A partition entry is just an expression, so its location with its flags is kept alongside.
    assert_eq!(at(source, window.partition_by[0].loc), "account");
    assert_eq!(at(source, window.partition_by[1].loc), "kind");
    assert_eq!(
        all_at(source, &window.partition_by_locs),
        ["account\\p", "kind"]
    );
}

#[test]
fn test_table_with_many_locations() {
    let source = "#issues
  $#comments
  $#comments( `the user` ){ body:x\n  created_at:>1 }.id%count
  $#/sales/`order lines`(issue)[a:1 b:2]%count
  $assignee.#blocks(blocker).#comments{body:y}";
    let query = parse(source).unwrap();
    let columns = &query.transformations[0].result_columns;

    let plain = &path(&spec(&columns[0]).expr)[0];
    assert_eq!(at(source, plain.loc), "#comments");
    let plain = table_with_many(plain);
    assert_eq!(at(source, plain.table_loc), "#comments");
    assert!(plain.linking_column_loc.span().is_none());
    assert!(plain.condition_set_loc.span().is_none());

    let comments = &path(&call(&spec(&columns[1]).expr).args[0])[0];
    // (The part's own location: the table and its linking column.)
    assert_eq!(at(source, comments.loc), "#comments( `the user` )");
    let comments = table_with_many(comments);
    assert_eq!(at(source, comments.table_loc), "#comments");
    assert_eq!(at(source, comments.linking_column_loc), "`the user`");
    assert_eq!(
        at(source, comments.condition_set_loc),
        "{ body:x\n  created_at:>1 }"
    );
    assert_eq!(
        at(source, comments.condition_set.entries[1].loc),
        "created_at:>1"
    );

    let lines = &path(&call(&spec(&columns[2]).expr).args[0])[0];
    assert_eq!(at(source, lines.loc), "#/sales/`order lines`(issue)");
    let lines = table_with_many(lines);
    assert_eq!(at(source, lines.table_loc), "#/sales/`order lines`");
    assert_eq!(at(source, lines.linking_column_loc), "issue");
    assert_eq!(at(source, lines.condition_set_loc), "[a:1 b:2]");

    let parts = path(&spec(&columns[3]).expr);
    assert_eq!(at(source, parts[0].loc), "assignee");
    assert_eq!(at(source, parts[1].loc), "#blocks(blocker)");
    let blocks = table_with_many(&parts[1]);
    assert_eq!(at(source, blocks.table_loc), "#blocks");
    assert_eq!(at(source, blocks.linking_column_loc), "blocker");
    assert!(blocks.condition_set_loc.span().is_none());
    assert_eq!(at(source, parts[2].loc), "#comments");
    let comments = table_with_many(&parts[2]);
    assert_eq!(at(source, comments.table_loc), "#comments");
    assert!(comments.linking_column_loc.span().is_none());
    assert_eq!(at(source, comments.condition_set_loc), "{body:y}");
}

#[test]
fn test_table_with_many_locations_in_other_positions() {
    // After `++`, in a scoped condition set's path, and in a nesting group's head.
    let source = "#users ++#issues(author){status:open} team{#members{active:@true}:>2}";
    let query = parse(source).unwrap();
    let entries = &query.transformations[0].conditions.entries;
    let ExprKind::HasQuantity(has) = &entries[0].kind else {
        panic!("expected a quantity, got {:?}", entries[0]);
    };
    let issues = table_with_many(&has.path_parts[0]);
    assert_eq!(at(source, issues.table_loc), "#issues");
    assert_eq!(at(source, issues.linking_column_loc), "author");
    assert_eq!(at(source, issues.condition_set_loc), "{status:open}");
    let ExprKind::ScopedConditionSet(scoped) = &entries[1].kind else {
        panic!("expected a scoped condition set, got {:?}", entries[1]);
    };
    assert_eq!(
        at(source, entries[1].loc),
        "team{#members{active:@true}:>2}"
    );
    assert_eq!(at(source, scoped.path[0].loc), "team");
    let inner = comparison(&scoped.condition_set.entries[0]);
    let members = table_with_many(&path(side(&inner.left))[0]);
    assert_eq!(at(source, members.table_loc), "#members");
    assert_eq!(at(source, members.condition_set_loc), "{active:@true}");

    let source = "$#comments(user).( $id%count )";
    let display = parse_display(source).unwrap();
    let column = spec(&display[0]);
    assert_eq!(all_at(source, &column.group_locs), [source]);
    let comments = table_with_many(&path(&call(&column.expr).args[0])[0]);
    assert_eq!(at(source, comments.table_loc), "#comments");
    assert_eq!(at(source, comments.linking_column_loc), "user");
    assert_eq!(comments.table_loc.section(), Some(Section::Display));
}

#[test]
fn test_query_annotation_location() {
    let source = "#issues $title @{width:1}\n  \\\\\\{ view:board\n  tags:[a b] }   // done\n";
    let query = parse(source).unwrap();
    assert!(query.annotation.is_some());
    assert_eq!(
        at(source, query.annotation_loc),
        "\\\\\\{ view:board\n  tags:[a b] }"
    );
    assert_eq!(query.annotation_loc.span().unwrap().start.line, 2);
    let column = spec(&query.transformations[0].result_columns[0]);
    assert_eq!(at(source, column.loc), "$title @{width:1}");
    assert_eq!(at(source, column.annotation_loc), "@{width:1}");

    // After a pipeline, and with nothing else.
    let source = r"#issues $author \g ~~~ $author \\\{a:1}";
    assert_eq!(
        at(source, parse(source).unwrap().annotation_loc),
        r"\\\{a:1}"
    );
    let source = r"#issues\\\{}";
    assert_eq!(at(source, parse(source).unwrap().annotation_loc), r"\\\{}");

    // A query without one, a subquery, and a query made of sections have none.
    let query = parse("#t = #( #issues ) #t").unwrap();
    assert!(query.annotation_loc.span().is_none());
    assert!(query.definitions.tables[0]
        .query
        .annotation_loc
        .span()
        .is_none());
    let query = Query::from_parts(
        "issues",
        Definitions::default(),
        ConditionSet::default(),
        vec![],
        vec![],
    );
    assert!(query.annotation_loc.span().is_none());
}

#[test]
fn test_base_table_locations() {
    let source = "#t = #( #/sales/orders +++ #`old orders` )\n#t $id\n+++ #/archive/main/t2 $id\n+++\n  #t3\n~~~ $id";
    let query = parse(source).unwrap();
    // The `#` is included, as are a schema and backticks.
    assert_eq!(at(source, query.base_table_loc), "#t");
    assert_eq!(query.base_table_loc.span().unwrap().start.line, 2);
    assert_eq!(
        at(source, query.unions[0].base_table_loc),
        "#/archive/main/t2"
    );
    assert_eq!(at(source, query.unions[1].base_table_loc), "#t3");
    let table = &query.definitions.tables[0].query;
    assert_eq!(at(source, table.base_table_loc), "#/sales/orders");
    assert_eq!(at(source, table.unions[0].base_table_loc), "#`old orders`");
}

#[test]
fn test_path_part_locations() {
    let source = "#issues $author\n  .`full name` $>>/crm/clients.name $>>teams $project.>>users.#issues(author).id%count";
    let query = parse(source).unwrap();
    let columns = &query.transformations[0].result_columns;

    // A column's location is its name alone, with its backticks.
    let author = path(&spec(&columns[0]).expr);
    assert_eq!(
        at(source, spec(&columns[0]).expr.loc),
        "author\n  .`full name`"
    );
    assert_eq!(at(source, author[0].loc), "author");
    assert_eq!(at(source, author[1].loc), "`full name`");

    // A `>>table` part includes its `>>`, and any schema.
    let clients = path(&spec(&columns[1]).expr);
    assert_eq!(at(source, clients[0].loc), ">>/crm/clients");
    assert_eq!(at(source, clients[1].loc), "name");
    assert_eq!(at(source, path(&spec(&columns[2]).expr)[0].loc), ">>teams");

    let mixed = path(&call(&spec(&columns[3]).expr).args[0]);
    assert_eq!(
        all_at(
            source,
            &mixed.iter().map(|part| part.loc).collect::<Vec<_>>()
        ),
        ["project", ">>users", "#issues(author)", "id"]
    );

    // The head of a glob.
    let source = "$author.>>teams.*";
    let display = parse_display(source).unwrap();
    let head = &glob(&display[0]).head;
    assert_eq!(at(source, head[0].loc), "author");
    assert_eq!(at(source, head[1].loc), ">>teams");
}

#[test]
fn test_call_and_variable_locations() {
    let source = "@@double = @x => @x * 2
#issues
  title|upper:@name
  $#comments.id%max
  $@@max(id 2)|double
  $%count
  $title | lower";
    let query = parse(source).unwrap();
    let transformation = &query.transformations[0];

    // A function is located with its sigil, whichever it's written with.
    let condition = comparison(&transformation.conditions.entries[0]);
    assert_eq!(at(source, call(side(&condition.left)).name_loc), "|upper");
    let columns = &transformation.result_columns;
    assert_eq!(at(source, call(&spec(&columns[0]).expr).name_loc), "%max");
    let piped = call(&spec(&columns[1]).expr);
    assert_eq!(at(source, piped.name_loc), "|double");
    assert_eq!(at(source, call(&piped.args[0]).name_loc), "@@max");
    assert_eq!(at(source, piped.args[0].loc), "@@max(id 2)");
    assert_eq!(at(source, call(&spec(&columns[2]).expr).name_loc), "%count");
    assert_eq!(
        at(source, call(&spec(&columns[3]).expr).name_loc),
        "| lower"
    );

    // A variable is located with its `@`.
    let variable = side(&condition.right);
    assert_eq!(variable.kind, ExprKind::Variable("name".to_string()));
    assert_eq!(at(source, variable.loc), "@name");
    let ExprKind::Product(x, _) = &query.definitions.functions[0].body.expr.kind else {
        panic!("expected a product");
    };
    assert_eq!(at(source, x.loc), "@x");
}

#[test]
fn test_aggregate_sort_locations() {
    let source = "#issues $#labels.name%list( \\\\created_at%min \\d  \\sn )";
    let query = parse(source).unwrap();
    let list = call(&spec(&query.transformations[0].result_columns[0]).expr);
    assert_eq!(at(source, list.name_loc), "%list");
    // An entry is located with its `\\` and its flags.
    assert_eq!(at(source, list.order_by[0].loc), "\\\\created_at%min \\d");
    let AggregateSortKey::Expr(key) = &list.order_by[0].key else {
        panic!("expected an expression");
    };
    assert_eq!(at(source, key.loc), "created_at%min");
    assert_eq!(at(source, list.order_by[1].loc), "\\sn");
}

#[test]
fn test_format_string_interpolation_locations() {
    // The expressions interpolated in a format string are located in the whole source, not in the
    // string's text. Here the string is on the second line, after a character of several bytes.
    let source = "#issues // é\n  $^f\"Hi {author.username}! {{x}} { #comments{body:x}%count } {^f'{ title|upper }'}\" -> greeting";
    let query = parse(source).unwrap();
    let column = spec(&query.transformations[0].result_columns[0]);
    assert_eq!(
        at(source, column.expr.loc),
        "^f\"Hi {author.username}! {{x}} { #comments{body:x}%count } {^f'{ title|upper }'}\""
    );
    let ExprKind::FormatString(parts) = &column.expr.kind else {
        panic!("expected a format string, got {:?}", column.expr);
    };
    let exprs: Vec<&Expr> = parts.iter().filter_map(FormatStringPart::expr).collect();
    assert_eq!(exprs.len(), 3);

    assert_eq!(at(source, exprs[0].loc), "author.username");
    let author = path(exprs[0]);
    assert_eq!(at(source, author[0].loc), "author");
    assert_eq!(at(source, author[1].loc), "username");
    let position = author[1].loc.span().unwrap().start;
    assert_eq!((position.line, position.column), (2, 18));
    assert_eq!(position.offset, source.find("username").unwrap());

    assert_eq!(at(source, exprs[1].loc), "#comments{body:x}%count");
    assert_eq!(at(source, call(exprs[1]).name_loc), "%count");
    let comments = table_with_many(&path(&call(exprs[1]).args[0])[0]);
    assert_eq!(at(source, comments.table_loc), "#comments");
    assert_eq!(at(source, comments.condition_set_loc), "{body:x}");

    // A format string within a format string.
    assert_eq!(at(source, exprs[2].loc), "^f'{ title|upper }'");
    let ExprKind::FormatString(parts) = &exprs[2].kind else {
        panic!("expected a format string, got {:?}", exprs[2]);
    };
    let inner = parts[0].expr().unwrap();
    assert_eq!(at(source, inner.loc), "title|upper");
    assert_eq!(at(source, call(inner).name_loc), "|upper");
    assert_eq!(at(source, path(&call(inner).args[0])[0].loc), "title");
}

#[test]
fn test_format_string_interpolation_locations_in_sections() {
    let source = "\n  title:^fe\"\\u{e9}{ author.username }\"";
    let conditions = parse_conditions(source).unwrap();
    let right = side(&comparison(&conditions.entries[0]).right);
    let ExprKind::FormatString(parts) = &right.kind else {
        panic!("expected a format string, got {right:?}");
    };
    let interpolated = parts[1].expr().unwrap();
    assert_eq!(at(source, interpolated.loc), "author.username");
    assert_eq!(interpolated.loc.section(), Some(Section::Conditions));
    assert_eq!(at(source, path(interpolated)[1].loc), "username");
    assert_eq!(
        path(interpolated)[1].loc.section(),
        Some(Section::Conditions)
    );
}

#[test]
fn test_section_locations() {
    // Each section parser locates its nodes in its own text, and names its section.
    let source = "\n  status:open // open\n  {#comments(user){body:x} author.name:y}";
    let conditions = parse_conditions(source).unwrap();
    let set = &conditions.entries[1];
    assert_eq!(
        at(source, set.loc),
        "{#comments(user){body:x} author.name:y}"
    );
    assert_eq!(set.loc.section(), Some(Section::Conditions));
    let ExprKind::ConditionSet(set) = &set.kind else {
        panic!("expected a condition set, got {set:?}");
    };
    let comments = &path(&set.entries[0])[0];
    assert_eq!(at(source, comments.loc), "#comments(user)");
    let comments = table_with_many(comments);
    assert_eq!(at(source, comments.table_loc), "#comments");
    assert_eq!(at(source, comments.linking_column_loc), "user");
    assert_eq!(at(source, comments.condition_set_loc), "{body:x}");
    assert_eq!(
        comments.condition_set_loc.section(),
        Some(Section::Conditions)
    );
    assert_eq!(comments.condition_set_loc.span().unwrap().start.line, 3);

    let source = "\n\\\\created_at \\d // newest\n\\\\project.( \\\\name )";
    let sorting = parse_sorting(source).unwrap();
    assert_eq!(at(source, sorting[0].loc), "\\\\created_at \\d");
    assert_eq!(sorting[0].loc.section(), Some(Section::Sorting));
    assert_eq!(at(source, sorting[1].loc), "\\\\name");
    assert_eq!(
        all_at(source, &sorting[1].group_locs),
        ["\\\\project.( \\\\name )"]
    );
    assert_eq!(sorting[1].group_locs[0].section(), Some(Section::Sorting));
    assert_eq!(sorting[1].group_locs[0].span().unwrap().start.line, 3);

    let source = "\n$title -> name @{a:1} // the title\n$author.( $*(id \\h) )\n$%%(project\\p id\\s)%row_number";
    let display = parse_display(source).unwrap();
    let title = spec(&display[0]);
    assert_eq!(at(source, title.loc), "$title -> name @{a:1}");
    assert_eq!(at(source, title.annotation_loc), "@{a:1}");
    assert_eq!(title.loc.section(), Some(Section::Display));
    assert_eq!(title.annotation_loc.section(), Some(Section::Display));
    let author = glob(&display[1]);
    assert_eq!(at(source, author.statement_loc), "$*(id \\h)");
    assert_eq!(at(source, author.specs_loc), "(id \\h)");
    assert_eq!(at(source, author.specs[0].loc), "id \\h");
    assert_eq!(
        all_at(source, &author.group_locs),
        ["$author.( $*(id \\h) )"]
    );
    assert_eq!(author.statement_loc.section(), Some(Section::Display));
    assert_eq!(author.specs_loc.section(), Some(Section::Display));
    assert_eq!(author.group_locs[0].section(), Some(Section::Display));
    let window = window(&spec(&display[2]).expr);
    assert_eq!(at(source, window.order_by[0].loc), "id\\s");
    assert_eq!(all_at(source, &window.partition_by_locs), ["project\\p"]);
    assert_eq!(window.order_by[0].loc.section(), Some(Section::Display));
    assert_eq!(
        window.partition_by_locs[0].section(),
        Some(Section::Display)
    );
}

#[test]
fn test_locations_in_later_stages_and_unions() {
    let source = "#issues $author \\g $%count -> n\n+++ #archived \\\\id $author.( $name )\n~~~ n:>1 \\\\n \\d $*(n \\h)";
    let query = parse(source).unwrap();
    let member = &query.unions[0].transformation;
    assert_eq!(at(source, member.sorting[0].loc), "\\\\id");
    let name = spec(&member.result_columns[0]);
    assert_eq!(at(source, name.loc), "$name");
    assert_eq!(all_at(source, &name.group_locs), ["$author.( $name )"]);
    let stage = &query.transformations[1];
    assert_eq!(at(source, stage.conditions.entries[0].loc), "n:>1");
    assert_eq!(at(source, stage.sorting[0].loc), "\\\\n \\d");
    let all = glob(&stage.result_columns[0]);
    assert_eq!(at(source, all.statement_loc), "$*(n \\h)");
    assert_eq!(at(source, all.specs_loc), "(n \\h)");
    assert_eq!(all.statement_loc.span().unwrap().start.line, 3);
}

#[test]
fn test_unlocated_nodes() {
    // A parser run without the source to hand (as the parser's own unit tests do) locates nothing.
    use chumsky::Parser;
    let query = crate::parser::query()
        .parse("@x = 1 #issues \\\\id $a.( $b ) $*(c)")
        .into_result()
        .unwrap();
    let constant = &query.definitions.constants[0];
    assert!(constant.loc.span().is_none());
    assert!(constant.name_loc.span().is_none());
    let transformation = &query.transformations[0];
    assert!(transformation.sorting[0].loc.span().is_none());
    let column = spec(&transformation.result_columns[0]);
    assert!(column.loc.span().is_none());
    assert!(column.group_locs.iter().all(|loc| loc.span().is_none()));
    let all = glob(&transformation.result_columns[1]);
    assert!(all.statement_loc.span().is_none());
    assert!(all.specs_loc.span().is_none());
}

/// Expressions that end in each of the ways an expression can.
const EXPRESSIONS: &[&str] = &[
    "title",
    "author.name",
    "author.`full name`",
    ">>clients.name",
    "#comments",
    "#comments(user)",
    "#comments{body:x}",
    "#comments[body:x body:y]",
    "title|upper",
    "title|replace(a b)",
    "%count",
    "#comments.id%max",
    "#labels.name%list(\\\\name \\d)",
    "#labels.name%list(\\sd)",
    "@@max(id 2)",
    "id * 2",
    "id + 2 - 1",
    "(id + 2)",
    "(id + 2) / 3",
    "title:foo",
    "title:'foo bar'",
    "title:^\"foo\"",
    "title:~^/fo+/",
    "id:1..5",
    "id:1<..<5",
    "status:open,status:closed",
    "title:[a b]",
    "[title id]:x",
    "!is_open",
    "!title:x",
    "++#comments",
    "--#comments{body:x}",
    "? id:1 ~ \"one\" ~~ \"other\"",
    "%%(project\\p id\\s)%row_number",
    "%%(project\\p id\\s)%lag(id 1)",
    "^f\"Hi {name}\"",
    "^e'a\\n'",
    "@now",
    "@true",
    "@2024-01-01",
    "@2026-11-22T11:33:00",
    "3d",
    "1.5",
    "'a b'",
    "\"a b\"",
    "author{name:x}",
    "author[name:x name:y]",
    "{a:1 b:2}",
    "[a:1 {b:2 c:3}]",
    "tags|some(@t => @t:x)",
    "title|(@d => @d|upper)",
    "title|(@d => @d|upper)(2)",
];

#[test]
fn test_locations_end_where_the_code_does() {
    // No location includes the whitespace or comments that follow it, however its code ends. This
    // puts each expression last in every construct that an expression can end.
    let after = "  \t// a comment\n  /* another */\n  ";
    for expression in EXPRESSIONS {
        // An expression itself, as a condition.
        let source = format!("{expression}{after}id:1");
        let conditions = parse_conditions(&source).unwrap_or_else(|e| panic!("{source}: {e}"));
        assert_eq!(conditions.entries.len(), 2, "in: {source}");
        assert_eq!(at(&source, conditions.entries[0].loc), *expression);

        // A result column, and its expression.
        let source = format!("$ {expression}{after}$id");
        let display = parse_display(&source).unwrap_or_else(|e| panic!("{source}: {e}"));
        assert_eq!(display.len(), 2, "in: {source}");
        let column = spec(&display[0]);
        assert_eq!(at(&source, column.loc), format!("$ {expression}"));
        assert_eq!(at(&source, column.expr.loc), *expression);

        // A sorting entry.
        let source = format!("\\\\{expression}{after}\\\\id");
        let sorting = parse_sorting(&source).unwrap_or_else(|e| panic!("{source}: {e}"));
        assert_eq!(sorting.len(), 2, "in: {source}");
        assert_eq!(at(&source, sorting[0].loc), format!("\\\\{expression}"));

        // A definition of each kind that ends with an expression.
        let constant = format!("@a = {expression}");
        let function = format!("@@f = @x => {expression}");
        let computed_column = format!("#issues.c = {expression}");
        let custom_comparison = format!("#issues.d:@x = {expression}");
        let source = format!(
            "{constant}{after}{function}{after}{computed_column}{after}{custom_comparison}{after}"
        );
        let definitions = parse_definitions(&source).unwrap_or_else(|e| panic!("{source}: {e}"));
        assert_eq!(at(&source, definitions.constants[0].loc), constant);
        assert_eq!(at(&source, definitions.functions[0].loc), function);
        assert_eq!(
            at(&source, definitions.computed_columns[0].loc),
            computed_column
        );
        assert_eq!(
            at(&source, definitions.custom_comparisons[0].loc),
            custom_comparison
        );
    }
}

#[test]
fn test_parenthesized_expression_locations() {
    // The tree has no node for parentheses: a parenthesized expression is located with them. So the
    // location of a variable written in parentheses isn't just its `@name`…
    let source = "#issues $( @x ) + 1 $(title) $(title|upper)";
    let query = parse(source).unwrap();
    let columns = &query.transformations[0].result_columns;
    let ExprKind::Sum(variable, _) = &spec(&columns[0]).expr.kind else {
        panic!("expected a sum");
    };
    assert_eq!(variable.kind, ExprKind::Variable("x".to_string()));
    assert_eq!(at(source, variable.loc), "( @x )");
    // … whereas the parts of a path, and the name of a function, have locations of their own.
    let title = &spec(&columns[1]).expr;
    assert_eq!(at(source, title.loc), "(title)");
    assert_eq!(at(source, path(title)[0].loc), "title");
    let upper = &spec(&columns[2]).expr;
    assert_eq!(at(source, upper.loc), "(title|upper)");
    assert_eq!(at(source, call(upper).name_loc), "|upper");
}

#[test]
fn test_condition_set_entry_locations() {
    // The entries of a condition set are expressions, each with its location. A set written with
    // the comma shorthand is located from its first entry through its last.
    let source = "status:open , status:closed  [a:1 b:2] title:[x 'y z']";
    let conditions = parse_conditions(source).unwrap();
    let shorthand = &conditions.entries[0];
    assert_eq!(at(source, shorthand.loc), "status:open , status:closed");
    let ExprKind::ConditionSet(set) = &shorthand.kind else {
        panic!("expected a condition set, got {shorthand:?}");
    };
    assert_eq!(at(source, set.entries[0].loc), "status:open");
    assert_eq!(at(source, set.entries[1].loc), "status:closed");

    let bracketed = &conditions.entries[1];
    assert_eq!(at(source, bracketed.loc), "[a:1 b:2]");
    let ExprKind::ConditionSet(set) = &bracketed.kind else {
        panic!("expected a condition set, got {bracketed:?}");
    };
    assert_eq!(at(source, set.entries[1].loc), "b:2");

    // An expansion has no location of its own, but its entries do.
    let expanded = comparison(&conditions.entries[2]);
    assert_eq!(at(source, conditions.entries[2].loc), "title:[x 'y z']");
    let ComparisonSide::Expansion(expansion) = &expanded.right else {
        panic!("expected an expansion, got {:?}", expanded.right);
    };
    assert_eq!(at(source, expansion.entries[0].loc), "x");
    assert_eq!(at(source, expansion.entries[1].loc), "'y z'");
}
