//! Tests removing what code refers to ([`Modification::Remove`]).

use super::corpus_loader::build_options;
use super::get_test_resource;
use crate::analysis::{AnalysisRequest, DryRunOutcome};
use crate::ast::TableName;
use crate::options::IdentifierResolution;
use crate::{Code, Compiler, Error, ErrorKind, ModOutcome, Modification, Section, Target};

// -------------------------------------------------------------------------------------------------
// Helpers
// -------------------------------------------------------------------------------------------------

/// A compiler for the issue tracker's schema, with flexible identifier resolution.
fn compiler() -> Compiler {
    let options = build_options(IdentifierResolution::Flexible, "postgres");
    Compiler::new(&get_test_resource("issue_schema.json"), options).unwrap()
}

/// A compiler for the library's schema, whose names have spaces and capitals in them.
fn library(identifier_resolution: IdentifierResolution) -> Compiler {
    let options = build_options(identifier_resolution, "postgres");
    Compiler::new(&get_test_resource("library_schema.json"), options).unwrap()
}

fn column(table: &str, column: &str) -> Target {
    Target::column(table, column)
}

fn title() -> Target {
    column("issues", "title")
}

fn remove_with(
    compiler: &Compiler,
    prelude: &str,
    code: Code,
    target: Target,
) -> Result<ModOutcome, Error> {
    compiler.modify(prelude, code, &Modification::remove(target))
}

/// The code that removing `target` gives, which must be other code.
#[track_caller]
fn removed_with(compiler: &Compiler, prelude: &str, code: Code, target: Target) -> String {
    match remove_with(compiler, prelude, code, target) {
        Ok(ModOutcome::Modified(new)) => {
            assert_ne!(new, code.text(), "the code is modified, but the same");
            new
        }
        Ok(ModOutcome::Unchanged) => panic!("the code is unchanged: {}", code.text()),
        Err(error) => panic!("{}", error.render(code.text())),
    }
}

/// Removes from a whole query that has no prelude, for the issue tracker.
#[track_caller]
fn removed(code: &str, target: Target) -> String {
    removed_with(&compiler(), "", Code::Query(code), target)
}

/// Removes from a whole query that has `prelude`, for the issue tracker.
#[track_caller]
fn removed_after(prelude: &str, code: &str, target: Target) -> String {
    removed_with(&compiler(), prelude, Code::Query(code), target)
}

/// Asserts that the removal leaves the code as it is.
#[track_caller]
fn assert_unchanged(prelude: &str, code: Code, target: Target) {
    match remove_with(&compiler(), prelude, code, target) {
        Ok(outcome) => assert_eq!(outcome, ModOutcome::Unchanged),
        Err(error) => panic!("{}", error.render(code.text())),
    }
}

/// The error that the removal fails with, which must be about the modification.
#[track_caller]
fn refused_with(compiler: &Compiler, prelude: &str, code: Code, target: Target) -> Error {
    match remove_with(compiler, prelude, code, target) {
        Ok(outcome) => panic!("the removal is made: {outcome:?}"),
        Err(error) => {
            assert_eq!(error.kind, ErrorKind::Modification, "{}", error.message);
            error
        }
    }
}

#[track_caller]
fn refused(code: &str, target: Target) -> Error {
    refused_with(&compiler(), "", Code::Query(code), target)
}

/// The text that an error is located at.
fn at<'a>(source: &'a str, error: &Error) -> &'a str {
    &source[error.span.expect("the error has no location").range()]
}

// -------------------------------------------------------------------------------------------------
// Conditions
// -------------------------------------------------------------------------------------------------

#[test]
fn a_condition_that_refers_to_what_is_removed_goes() {
    assert_eq!(
        removed("#issues status:open title:crash $id", title()),
        "#issues status:open $id"
    );
    assert_eq!(
        removed("#issues title:crash status:open $id", title()),
        "#issues status:open $id"
    );
    // However the column is used in it.
    assert_eq!(
        removed("#issues title|uppercase:X !description:@null $id", title()),
        "#issues !description:@null $id"
    );
    // Anywhere in a path, and the column a link is followed by.
    assert_eq!(
        removed(
            "#issues author.team.name:x status:open $id",
            column("users", "team")
        ),
        "#issues status:open $id"
    );
}

#[test]
fn an_entry_of_a_condition_set_goes_and_so_does_a_set_it_empties() {
    // `[…]` and `{…}`, as entries of the conditions.
    assert_eq!(
        removed(
            "#issues [title:crash description:crash] status:open $id",
            title()
        ),
        "#issues [description:crash] status:open $id"
    );
    assert_eq!(
        removed("#issues [title:a title:b] status:open $id", title()),
        "#issues status:open $id"
    );
    // A set within a set.
    assert_eq!(
        removed("#issues [status:open {title:x description:y}] $id", title()),
        "#issues [status:open {description:y}] $id"
    );
    assert_eq!(
        removed("#issues [status:open {title:x title:y}] $id", title()),
        "#issues [status:open] $id"
    );
    // A set written with commas.
    assert_eq!(
        removed("#issues title:crash,status:open $id", title()),
        "#issues status:open $id"
    );
    assert_eq!(
        removed(
            "#issues title:crash,status:open $id",
            column("issues", "status")
        ),
        "#issues title:crash $id"
    );
    assert_eq!(
        removed("#issues status:open , title:x , status:closed $id", title()),
        "#issues status:open , status:closed $id"
    );
}

#[test]
fn an_entry_of_a_filter_goes_and_so_do_braces_it_empties() {
    let body = || column("comments", "body");
    assert_eq!(
        removed("#issues ++#comments{body:x created_at:>1y} $id", body()),
        "#issues ++#comments{created_at:>1y} $id"
    );
    assert_eq!(
        removed("#issues ++#comments{body:x} $id", body()),
        "#issues ++#comments $id"
    );
    assert_eq!(
        removed("#issues $#comments[body:x body:y] -> n $id", body()),
        "#issues $#comments -> n $id"
    );
    // A filter in the head of a nesting group, which each column of the group shares.
    assert_eq!(
        removed(
            "#issues $#comments{body:x}.( $id%count $created_at%max ) $id",
            body()
        ),
        "#issues $#comments.( $id%count $created_at%max ) $id"
    );
    // Within a format string.
    assert_eq!(
        removed(
            "#issues $id $^f\"{#comments{body:x}.id%count} comments\" -> n",
            body()
        ),
        "#issues $id $^f\"{#comments.id%count} comments\" -> n"
    );
}

#[test]
fn an_entry_of_a_scoped_condition_set_goes_and_so_does_a_set_it_empties() {
    let username = || column("users", "username");
    assert_eq!(
        removed("#issues author{username:x email:y} $id", username()),
        "#issues author{email:y} $id"
    );
    assert_eq!(
        removed("#issues author{username:x} status:open $id", username()),
        "#issues status:open $id"
    );
    // What the set is scoped to.
    assert_eq!(
        removed(
            "#issues author{username:x} status:open $id",
            column("issues", "author")
        ),
        "#issues status:open $id"
    );
}

#[test]
fn an_entry_of_an_expansion_goes_and_so_does_a_comparison_it_empties() {
    assert_eq!(
        removed(
            "#issues [title description]:crash $id",
            column("issues", "description")
        ),
        "#issues [title]:crash $id"
    );
    assert_eq!(
        removed(
            "#issues [author.username author.email]:x status:open $id",
            column("issues", "author")
        ),
        "#issues status:open $id"
    );
}

// -------------------------------------------------------------------------------------------------
// Result columns
// -------------------------------------------------------------------------------------------------

#[test]
fn a_result_column_that_refers_to_what_is_removed_goes() {
    assert_eq!(
        removed("#issues $id $title $status", title()),
        "#issues $id $status"
    );
    assert_eq!(
        removed("#issues $title $title -> t2 $id", title()),
        "#issues $id"
    );
    // With its alias, flags, and annotation.
    assert_eq!(
        removed(
            "#issues $title|uppercase -> t \\s1 @{width:100} $id \\s2",
            title()
        ),
        "#issues $id \\s2"
    );
    assert_eq!(
        removed("#issues $? title:x ~ 1 ~~ 2 -> a $id", title()),
        "#issues $id"
    );
    // The query's annotation stays.
    assert_eq!(
        removed("#issues $title $id\n\\\\\\{a:1}", title()),
        "#issues $id\n\\\\\\{a:1}"
    );
}

#[test]
fn an_adjustment_of_a_glob_goes_and_so_do_parentheses_it_empties() {
    assert_eq!(
        removed("#issues $*(title \\h id \\s)", title()),
        "#issues $*(id \\s)"
    );
    assert_eq!(removed("#issues $*(title \\h)", title()), "#issues $*");
    assert_eq!(
        removed("#issues $id $author.*(email \\h)", column("users", "email")),
        "#issues $id $author.*"
    );
    // A glob whose head is gone goes.
    assert_eq!(
        removed("#issues $author.* $id", column("issues", "author")),
        "#issues $id"
    );
}

#[test]
fn a_nesting_group_goes_with_its_head_or_its_last_column() {
    let username = || column("users", "username");
    assert_eq!(
        removed(
            "#issues $id $author.( $username $email )",
            column("issues", "author")
        ),
        "#issues $id"
    );
    assert_eq!(
        removed("#issues $id $author.( $username $email )", username()),
        "#issues $id $author.( $email )"
    );
    assert_eq!(
        removed("#issues $id $author.( $username )", username()),
        "#issues $id"
    );
    // Groups within groups.
    assert_eq!(
        removed(
            "#issues $id $project.( $name $product.( $name $client.( $name ) ) )",
            column("clients", "name")
        ),
        "#issues $id $project.( $name $product.( $name ) )"
    );
    assert_eq!(
        removed(
            "#issues $id $project.( $product.( $client.( $name ) ) )",
            column("clients", "name")
        ),
        "#issues $id"
    );
}

// -------------------------------------------------------------------------------------------------
// Sorting
// -------------------------------------------------------------------------------------------------

#[test]
fn a_sorting_entry_that_refers_to_what_is_removed_goes() {
    assert_eq!(
        removed("#issues \\\\title \\\\id \\d $id", title()),
        "#issues \\\\id \\d $id"
    );
    // In a scoped sorting group.
    let username = || column("users", "username");
    assert_eq!(
        removed(
            "#issues \\\\author.( \\\\username \\\\email ) $id",
            username()
        ),
        "#issues \\\\author.( \\\\email ) $id"
    );
    assert_eq!(
        removed("#issues \\\\author.( \\\\username ) $id", username()),
        "#issues $id"
    );
    // Within an aggregate function.
    assert_eq!(
        removed(
            "#issues $#comments.body%list_all(\\\\created_at \\\\id \\d) $id",
            column("comments", "created_at")
        ),
        "#issues $#comments.body%list_all(\\\\id \\d) $id"
    );
}

#[test]
fn an_entry_of_a_window_goes() {
    let code = "#issues $%%(project\\p created_at\\s)%row_number -> n $id";
    assert_eq!(
        removed(code, column("issues", "created_at")),
        "#issues $%%(project\\p)%row_number -> n $id"
    );
    assert_eq!(
        removed(code, column("issues", "project")),
        "#issues $%%(created_at\\s)%row_number -> n $id"
    );
    assert_eq!(
        removed(
            "#issues $%%(project\\p)%row_number -> n $id",
            column("issues", "project")
        ),
        "#issues $%%()%row_number -> n $id"
    );
}

// -------------------------------------------------------------------------------------------------
// Definitions
// -------------------------------------------------------------------------------------------------

#[test]
fn a_definition_that_refers_to_what_is_removed_goes_with_its_uses() {
    assert_eq!(
        removed("@c = title|uppercase\n#issues $id $@c", title()),
        "#issues $id"
    );
    assert_eq!(
        removed(
            "#issues.loud = title|uppercase\n#issues loud:X $id $loud",
            title()
        ),
        "#issues $id"
    );
    assert_eq!(
        removed(
            "@@shout = @x => ^f\"{@x|uppercase}: {title}\"\n#issues $status|shout -> s $id",
            title()
        ),
        "#issues $id"
    );
    // And what uses it, and so on.
    assert_eq!(
        removed(
            "@a = title\n@b = @a|uppercase\n@c = 1\n#issues.is_big = @b:X\n#issues is_big id:>@c $id",
            title()
        ),
        "@c = 1\n#issues id:>@c $id"
    );
    // A computed column on a table that's removed.
    assert_eq!(
        removed(
            "#users.shout = username|uppercase\n#issues $id $author.shout",
            Target::table("users")
        ),
        "#issues $id"
    );
}

#[test]
fn only_the_innermost_entry_of_a_definition_goes() {
    let body = || column("comments", "body");
    assert_eq!(
        removed(
            "#issues.comment:@x = ++#comments{body:@x}\n#issues comment:crash $id",
            body()
        ),
        "#issues.comment:@x = ++#comments\n#issues comment:crash $id"
    );
    assert_eq!(
        removed(
            "@n = #( #comments body:x $%count )\n#issues id:<@n $id",
            body()
        ),
        "@n = #( #comments $%count )\n#issues id:<@n $id"
    );
    // A subquery that loses its last result column goes with what holds it.
    assert_eq!(
        removed("@n = #( #comments $body%max )\n#issues id:<@n $id", body()),
        "#issues $id"
    );
}

#[test]
fn a_user_defined_table_loses_entries_or_goes() {
    // An entry of the table.
    assert_eq!(
        removed("#t = #( #issues status:open $id $title )\n#t $id", title()),
        "#t = #( #issues status:open $id )\n#t $id"
    );
    // And what refers to the table's column of the same name.
    assert_eq!(
        removed(
            "#t = #( #issues status:open $id $title )\n#t title:x $id $title",
            title()
        ),
        "#t = #( #issues status:open $id )\n#t $id"
    );
    // A table that loses its base table, or its last result column, goes.
    assert_eq!(
        removed(
            "#t = #( #comments $body )\n#issues $id",
            Target::table("comments")
        ),
        "#issues $id"
    );
    assert_eq!(
        removed("#t = #( #issues $title )\n#issues $id", title()),
        "#issues $id"
    );
    // Unless the query is on it.
    let code = "#t = #( #comments $body )\n#t $body";
    let error = refused(code, column("comments", "body"));
    assert_eq!(at(code, &error), "#t");
    assert_eq!(
        error.message,
        "The query can't do without the user-defined table `#t`, which is its base table."
    );
}

#[test]
fn every_kind_of_definition_can_be_removed() {
    assert_eq!(
        removed(
            "@c = 1\n@d = 2\n#issues id:>@c $id $id + @d -> e",
            Target::constant("c")
        ),
        "@d = 2\n#issues $id $id + @d -> e"
    );
    assert_eq!(
        removed(
            "@@shout = @x => @x|uppercase\n#issues title|shout:X $id $title|shout -> t",
            Target::function("shout")
        ),
        "#issues $id"
    );
    assert_eq!(
        removed(
            "#issues.loud = title|uppercase\n#issues loud:X $id",
            Target::computed_column("issues", "loud")
        ),
        "#issues $id"
    );
    assert_eq!(
        removed(
            "#issues.comment:@x = ++#comments{body:@x}\n#issues comment:crash status:open $id",
            Target::custom_comparison("issues", "comment")
        ),
        "#issues status:open $id"
    );
    assert_eq!(
        removed(
            "#t = #( #issues $id )\n#u = #( #t $id )\n#issues $id",
            Target::table_definition("t")
        ),
        "#issues $id"
    );
    // A definition that replaces another of the same name goes with it.
    assert_eq!(
        removed("@c = 1\n@c = 2\n#issues id:>@c $id", Target::constant("c")),
        "#issues $id"
    );
    // A definition that nothing uses.
    assert_eq!(
        removed("@c = 1\n#issues $id", Target::constant("c")),
        "#issues $id"
    );
}

#[test]
fn a_computed_column_that_a_glob_lists_in_place_of_a_column_needs_no_change() {
    // The glob lists the column of the table instead.
    assert_eq!(
        removed(
            "#issues.title = description|uppercase\n#issues $*",
            Target::computed_column("issues", "title")
        ),
        "#issues $*"
    );
    assert_unchanged(
        "#issues.title = description|uppercase",
        Code::Query("#issues $*"),
        Target::computed_column("issues", "title"),
    );
    // But what names it goes.
    assert_eq!(
        removed_after(
            "#issues.title = description|uppercase",
            "#issues $title $id",
            Target::computed_column("issues", "title")
        ),
        "#issues $id"
    );
}

#[test]
fn what_configures_the_compiler_needs_no_change() {
    assert_unchanged(
        "#issues.__querydown_default_text_search:@x = title:@x",
        Code::Query("#issues crash $id"),
        Target::custom_comparison("issues", "__querydown_default_text_search"),
    );
    assert_unchanged(
        "#users.__querydown_linked_record_comparison:@x = username:@x",
        Code::Query("#issues author:alice $id"),
        Target::custom_comparison("users", "__querydown_linked_record_comparison"),
    );
}

// -------------------------------------------------------------------------------------------------
// What a path uses without naming it
// -------------------------------------------------------------------------------------------------

#[test]
fn what_a_path_needs_to_get_from_table_to_table_is_followed() {
    // The column that a foreign key refers to.
    assert_eq!(
        removed("#issues $id $author.username", column("users", "id")),
        "#issues $id"
    );
    // But a foreign key that's only read doesn't need it.
    assert_unchanged(
        "",
        Code::Query("#issues $id $author"),
        column("users", "id"),
    );
    // The column that links a `#table`.
    assert_eq!(
        removed(
            "#issues ++#comments status:open $id",
            column("comments", "issue")
        ),
        "#issues status:open $id"
    );
    assert_eq!(
        removed("#issues ++#comments $title", column("issues", "id")),
        "#issues $title"
    );
    // A table along the way to another.
    assert_eq!(
        removed(
            "#issues $id $#labels.name%list",
            Target::table("issue_labels")
        ),
        "#issues $id"
    );
    assert_eq!(
        removed("#issues $id $author.team.name", Target::table("teams")),
        "#issues $id"
    );
    // A linking column.
    assert_eq!(
        removed(
            "#issues ++#blocks(blocker) $id $#blocks(blocking) -> n",
            column("blocks", "blocker")
        ),
        "#issues $id $#blocks(blocking) -> n"
    );
}

// -------------------------------------------------------------------------------------------------
// Tables and schemas
// -------------------------------------------------------------------------------------------------

#[test]
fn what_refers_to_a_table_that_is_removed_goes() {
    assert_eq!(
        removed(
            "#issues ++#comments{body:x} status:open $id $#comments -> n $author.username",
            Target::table("comments")
        ),
        "#issues status:open $id $author.username"
    );
    assert_eq!(
        removed(
            "#issues $id $author.username $author.team.name",
            Target::table("users")
        ),
        "#issues $id"
    );
}

#[test]
fn what_refers_to_a_schema_that_is_removed_goes() {
    assert_eq!(
        removed(
            "#clients $id $#/billing/invoices.amount%sum -> total",
            Target::schema(["billing"])
        ),
        "#clients $id"
    );
    let error = refused("#/billing/invoices $id", Target::schema(["billing"]));
    assert_eq!(
        error.message,
        "The query can't do without the table `/billing/invoices`, which is its base table."
    );
    // The current schema has no name.
    let error = refused("#issues $id", Target::schema(Vec::<String>::new()));
    assert_eq!(
        error.message,
        "The current schema has no name in Querydown, so it can't be removed."
    );
}

#[test]
fn a_target_is_found_however_its_name_is_written() {
    let compiler = library(IdentifierResolution::Flexible);
    let code = "#checkouts due_date:<@now `Due Date`:>1y item.barcode:x \\\\dueDate $id $DUE_DATE";
    for target in [
        column("Checkouts", "Due Date"),
        column("checkouts", "due_date"),
    ] {
        assert_eq!(
            removed_with(&compiler, "", Code::Query(code), target),
            "#checkouts item.barcode:x $id"
        );
    }
    // Under strict resolution, a name is exact.
    let compiler = library(IdentifierResolution::Strict);
    let code = "#Checkouts `Due Date`:<@now $id";
    assert_eq!(
        removed_with(
            &compiler,
            "",
            Code::Query(code),
            column("Checkouts", "Due Date")
        ),
        "#Checkouts $id"
    );
    assert_eq!(
        remove_with(
            &compiler,
            "",
            Code::Query(code),
            column("Checkouts", "due_date")
        ),
        Ok(ModOutcome::Unchanged)
    );
}

// -------------------------------------------------------------------------------------------------
// Pipelines and unions
// -------------------------------------------------------------------------------------------------

#[test]
fn a_later_stage_loses_what_uses_a_column_of_the_stage_before_that_is_gone() {
    // A column that keeps the name of the column it shows.
    assert_eq!(
        removed("#issues $title $id ~~~ title:crash $id", title()),
        "#issues $id ~~~ $id"
    );
    // A column with another name: the later stage doesn't compile until what uses it goes.
    assert_eq!(
        removed("#issues $title -> t $id ~~~ t:crash \\\\t $id", title()),
        "#issues $id ~~~ $id"
    );
    assert_eq!(
        removed("#issues $*(title -> t) ~~~ t:x $id", title()),
        "#issues $* ~~~ $id"
    );
    assert_eq!(
        removed("#issues $title \\g $%count -> n ~~~ n:>1 $n", title()),
        "#issues $%count -> n ~~~ n:>1 $n"
    );
    // A name that's only the same.
    assert_unchanged(
        "",
        Code::Query("#issues $id -> `title` ~~~ title:x $title"),
        title(),
    );
    // A stage that would be left with no result columns.
    let code = "#issues $title \\g $%count -> n ~~~ n:>1 $title";
    let error = refused(code, title());
    assert_eq!(&code[error.span.unwrap().range()], "title");
    assert_eq!(error.span.unwrap().start.offset, 41);
    let code = "#issues $title -> t $id ~~~ $t";
    let error = refused(code, title());
    assert_eq!(at(code, &error), "t");
    assert!(error
        .message
        .starts_with("The code wouldn't compile after the change:"));
}

#[test]
fn a_query_of_a_union_loses_entries() {
    assert_eq!(
        removed(
            "#issues status:open $id +++ #comments body:x $id",
            column("comments", "body")
        ),
        "#issues status:open $id +++ #comments $id"
    );
    // But not a result column, which the others have too.
    let code = "#issues $id $title +++ #comments $id $body";
    let error = refused(code, title());
    assert_eq!(at(code, &error), "#comments");
    assert!(error.message.contains("same number of result columns"));
    // Nor its base table.
    let code = "#issues status:open $id +++ #comments body:x $id";
    let error = refused(code, Target::table("comments"));
    assert_eq!(at(code, &error), "#comments");
}

// -------------------------------------------------------------------------------------------------
// What can't be removed
// -------------------------------------------------------------------------------------------------

#[test]
fn a_query_can_not_do_without_its_base_table() {
    let code = "#issues status:open $title";
    let error = refused(code, Target::table("issues"));
    assert_eq!(at(code, &error), "#issues");
    assert_eq!(error.section, None);
    assert_eq!(
        error.message,
        "The query can't do without the table `issues`, which is its base table."
    );
    // Nor without a user-defined table that's its base table.
    let code = "#t = #( #issues $id )\n#t $id";
    let error = refused(code, Target::table_definition("t"));
    assert_eq!(at(code, &error), "#t");
}

#[test]
fn a_query_can_not_do_without_its_last_result_column() {
    let code = "#issues status:open $title";
    let error = refused(code, title());
    assert_eq!(at(code, &error), "title");
    assert_eq!(
        error.message,
        "The query can't do without the column `issues.title`: `$title` refers to it, and is the \
         last of its query's result columns. (A query without result columns shows every column \
         of its table.)"
    );
    let code = "#issues $title $title|uppercase -> t";
    refused(code, title());
    // That's every result column of a nesting group, too.
    let code = "#issues $author.( $username $email )";
    let error = refused(code, column("issues", "author"));
    assert_eq!(at(code, &error), "author");
    // A column that refers to a definition that goes with what's removed.
    let code = "@c = title\n#issues $@c";
    let error = refused(code, title());
    assert_eq!(at(code, &error), "@c");
    assert!(error
        .message
        .starts_with("The query can't do without the constant `@c`: `$@c` refers to it"));
}

// -------------------------------------------------------------------------------------------------
// What needs no change
// -------------------------------------------------------------------------------------------------

#[test]
fn code_that_does_without_what_is_removed_is_unchanged() {
    for code in [
        "#issues $id",
        // A glob lists the columns that there are, and so does a query without result columns,
        // and a search searches them.
        "#issues $*",
        "#issues $author.*",
        "#issues",
        "#issues crash $id",
        "#issues ~~~ $*",
    ] {
        assert_unchanged("", Code::Query(code), column("users", "email"));
        assert_unchanged("", Code::Query(code), column("issues", "description"));
    }
    // What isn't there.
    for target in [
        column("issues", "nope"),
        Target::table("nope"),
        Target::schema(["nope"]),
        Target::constant("nope"),
        Target::function("nope"),
        Target::computed_column("issues", "nope"),
        Target::custom_comparison("issues", "nope"),
        Target::table_definition("nope"),
    ] {
        assert_unchanged("", Code::Query("#issues title:x $title"), target);
    }
}

// -------------------------------------------------------------------------------------------------
// Formatting
// -------------------------------------------------------------------------------------------------

#[test]
fn everything_else_stays_as_it_was_written() {
    let code = "// The open issues.\n#issues\r\n\t status : open   /* not closed */\n  title:crash // crashes\n  ++#comments{ body:x  created_at:>1y }\n\n  \\\\ title \\d // newest\n  $  id->i  @{ width : 100 }\n  $title\n  $author.username   \n\\\\\\{ saved:@true }  // title\n";
    assert_eq!(
        removed(code, title()),
        "// The open issues.\n#issues\r\n\t status : open   /* not closed */\n  // crashes\n  ++#comments{ body:x  created_at:>1y }\n\n  // newest\n  $  id->i  @{ width : 100 }\n  $author.username   \n\\\\\\{ saved:@true }  // title\n"
    );
    assert_eq!(
        removed(code, column("comments", "body")),
        "// The open issues.\n#issues\r\n\t status : open   /* not closed */\n  title:crash // crashes\n  ++#comments{ created_at:>1y }\n\n  \\\\ title \\d // newest\n  $  id->i  @{ width : 100 }\n  $title\n  $author.username   \n\\\\\\{ saved:@true }  // title\n"
    );
    assert_eq!(
        removed(
            "#issues\r\n  status:open\r\n  title:x\r\n  $id\r\n",
            title()
        ),
        "#issues\r\n  status:open\r\n  $id\r\n"
    );
}

#[test]
fn entries_side_by_side_go_together() {
    assert_eq!(
        removed("#issues title:a title:b status:open $id", title()),
        "#issues status:open $id"
    );
    assert_eq!(
        removed("#issues\ntitle:a\ntitle:b\nstatus:open $id", title()),
        "#issues\nstatus:open $id"
    );
    let issues = TableName::new("issues");
    let conditions = Code::Conditions {
        base_table: &issues,
        code: "title:a title:b\ntitle:c\nstatus:open",
    };
    assert_eq!(
        removed_with(&compiler(), "", conditions, title()),
        "status:open"
    );
}

// -------------------------------------------------------------------------------------------------
// Kinds of code
// -------------------------------------------------------------------------------------------------

#[test]
fn every_kind_of_code_can_lose_entries() {
    let issues = TableName::new("issues");
    let compiler = compiler();
    let remove = |code: Code| remove_with(&compiler, "", code, title());
    let modified = |code: &str| Ok(ModOutcome::Modified(code.to_string()));
    // Conditions and sorting may be left empty.
    let conditions = |code| Code::Conditions {
        base_table: &issues,
        code,
    };
    assert_eq!(
        remove(conditions("status:open title:x")),
        modified("status:open")
    );
    assert_eq!(remove(conditions("title:x")), modified(""));
    let sorting = |code| Code::Sorting {
        base_table: &issues,
        code,
    };
    assert_eq!(remove(sorting("\\\\title \\\\id")), modified("\\\\id"));
    assert_eq!(remove(sorting("\\\\title")), modified(""));
    // Result columns may not.
    let display = |code| Code::Display {
        base_table: &issues,
        code,
    };
    assert_eq!(remove(display("$title $id")), modified("$id"));
    let error = remove(display("$title")).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Modification);
    assert_eq!(error.section, Some(Section::Display));
    assert_eq!(&"$title"[error.span.unwrap().range()], "title");
    // Definitions may be left empty.
    assert_eq!(
        remove(Code::Definitions("#issues.c = title|uppercase\n@d = 2")),
        modified("@d = 2")
    );
    assert_eq!(
        remove(Code::Definitions("#issues.c = title|uppercase")),
        modified("")
    );
    assert_eq!(
        remove(Code::Definitions(
            "#t = #( #issues status:open $id $title )"
        )),
        modified("#t = #( #issues status:open $id )")
    );
}

#[test]
fn a_section_can_not_do_without_its_base_table() {
    let issues = TableName::new("issues");
    for code in [
        Code::Conditions {
            base_table: &issues,
            code: "status:open",
        },
        Code::Sorting {
            base_table: &issues,
            code: "",
        },
        Code::Display {
            base_table: &issues,
            code: "$id",
        },
    ] {
        let error = refused_with(&compiler(), "", code, Target::table("issues"));
        assert_eq!(
            error.message,
            "The query can't do without the table `issues`, which is its base table."
        );
        assert_eq!(error.span, None);
    }
    // Nor without a user-defined table of the prelude.
    let open = TableName::new("open");
    let conditions = Code::Conditions {
        base_table: &open,
        code: "title:x",
    };
    let error = refused_with(
        &compiler(),
        "#open = #( #issues status:open $id $title )",
        conditions,
        Target::table_definition("open"),
    );
    assert_eq!(
        error.message,
        "The query can't do without the prelude's user-defined table `#open`, which is its base \
         table."
    );
    // But it can do without what the table loses.
    assert_eq!(
        removed_with(
            &compiler(),
            "#open = #( #issues status:open $id $title )",
            conditions,
            title()
        ),
        ""
    );
}

// -------------------------------------------------------------------------------------------------
// Preludes
// -------------------------------------------------------------------------------------------------

#[test]
fn what_uses_a_definition_of_the_prelude_that_goes_goes() {
    // A computed column, which the prelude loses too.
    assert_eq!(
        removed_after(
            "#issues.loud = title|uppercase",
            "#issues loud:X $id $loud",
            title()
        ),
        "#issues $id"
    );
    // A constant or a function, which the prelude keeps (since what the columns named in it
    // are depends on where it's used), but which the code can't use any more.
    assert_eq!(
        removed_after(
            "@c = title|uppercase\n@d = 1",
            "#issues id:>@d $id $@c",
            title()
        ),
        "#issues id:>@d $id"
    );
    assert_eq!(
        removed_after(
            "@@f = @x => @x + @a\n@a = 1",
            "#issues $id|f -> a $id",
            Target::constant("a")
        ),
        "#issues $id"
    );
    // A definition of the prelude itself.
    assert_eq!(
        removed_after("@c = 1", "#issues id:>@c $id", Target::constant("c")),
        "#issues $id"
    );
    // A user-defined table of the prelude that loses an entry.
    assert_eq!(
        removed_after(
            "#t = #( #issues status:open $id $title )",
            "#t title:x $id",
            title()
        ),
        "#t $id"
    );
}

#[test]
fn a_definition_of_the_prelude_that_the_code_does_not_use_changes_nothing() {
    assert_unchanged("@c = 1", Code::Query("#issues $id"), Target::constant("c"));
    assert_unchanged(
        "@c = title\n#t = #( #issues $title )",
        Code::Query("#issues $id"),
        title(),
    );
    // Nor one that the code has its own definition in place of.
    assert_unchanged(
        "@c = 1",
        Code::Query("@c = 2\n#issues id:>@c $id"),
        Target::constant("c"),
    );
    assert_unchanged(
        "#t = #( #issues $id $title )",
        Code::Query("#t = #( #issues $id )\n#t $id"),
        title(),
    );
}

#[test]
fn definitions_with_a_prelude_lose_what_uses_the_prelude() {
    assert_eq!(
        removed_with(
            &compiler(),
            "@a = 1",
            Code::Definitions("@b = @a + 1\n@c = 2"),
            Target::constant("a")
        ),
        "@c = 2"
    );
    assert_eq!(
        removed_with(
            &compiler(),
            "@a = title",
            Code::Definitions("@b = @a|uppercase\n#issues.x = @b\n@c = 2"),
            title()
        ),
        "@c = 2"
    );
}

#[test]
fn a_user_defined_table_of_the_prelude_that_can_not_be_adapted_goes() {
    // Its queries would no longer agree.
    let prelude = "#t = #( #issues $id $title +++ #comments $id $body )";
    assert_unchanged(
        prelude,
        Code::Query("#issues $id"),
        column("comments", "body"),
    );
    let error = refused_with(
        &compiler(),
        prelude,
        Code::Query("#t $id"),
        column("comments", "body"),
    );
    assert_eq!(at("#t $id", &error), "#t");
    assert_eq!(error.section, None);
}

// -------------------------------------------------------------------------------------------------
// The API
// -------------------------------------------------------------------------------------------------

#[test]
fn code_that_does_not_compile_is_an_error() {
    let error = remove_with(&compiler(), "", Code::Query("#issues $nope"), title()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Compile);
    let error = remove_with(
        &compiler(),
        "@c = nope(",
        Code::Query("#issues $id"),
        title(),
    )
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Syntax);
    assert_eq!(error.section, Some(Section::Prelude));
}

#[test]
fn a_dry_run_says_what_a_removal_would_do() {
    let request = AnalysisRequest::new()
        .with_dry_run(Modification::remove(title()))
        .with_dry_run(Modification::remove(Target::table("users")))
        .with_dry_run(Modification::remove(Target::table("issues")));
    let analysis = compiler()
        .analyze("", Code::Query("#issues $id $title"), &request)
        .unwrap();
    let outcomes: Vec<DryRunOutcome> = analysis
        .dry_runs
        .unwrap()
        .into_iter()
        .map(|dry_run| dry_run.outcome)
        .collect();
    assert_eq!(
        outcomes,
        [
            DryRunOutcome::Modified,
            DryRunOutcome::Unchanged,
            DryRunOutcome::Error
        ]
    );
}
