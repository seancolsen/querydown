//! Tests renaming what code refers to ([`Modification::Rename`]).

use super::corpus_loader::build_options;
use super::get_test_resource;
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

/// A compiler for a database with schemas within schemas.
fn nested() -> Compiler {
    let schema = r#"{
        "tables": [
            {"name": "customers", "columns": [{"name": "id"}, {"name": "name"}]},
            {"name": "orders", "schema": ["archive", "main"],
             "columns": [{"name": "id"}, {"name": "customer"}, {"name": "total"}]},
            {"name": "lines", "schema": ["archive", "main"],
             "columns": [{"name": "id"}, {"name": "order"}, {"name": "qty"}]},
            {"name": "orders", "schema": ["archive", "old"],
             "columns": [{"name": "id"}, {"name": "total"}]},
            {"name": "orders", "schema": ["sales"],
             "columns": [{"name": "id"}, {"name": "total"}]}
        ],
        "links": [
            {"from": {"table": "orders", "schema": ["archive", "main"], "column": "customer"},
             "to": {"table": "customers", "column": "id"}, "unique": false},
            {"from": {"table": "lines", "schema": ["archive", "main"], "column": "order"},
             "to": {"table": "orders", "schema": ["archive", "main"], "column": "id"},
             "unique": false}
        ]
    }"#;
    let options = build_options(IdentifierResolution::Flexible, "postgres");
    Compiler::new(schema, options).unwrap()
}

fn column(table: &str, column: &str) -> Target {
    Target::column(table, column)
}

fn rename_with(
    compiler: &Compiler,
    prelude: &str,
    code: Code,
    target: Target,
    name: &str,
) -> Result<ModOutcome, Error> {
    compiler.modify(prelude, code, &Modification::rename(target, name))
}

/// The code that renaming `target` to `name` gives, which must be other code.
fn renamed_with(
    compiler: &Compiler,
    prelude: &str,
    code: Code,
    target: Target,
    name: &str,
) -> String {
    match rename_with(compiler, prelude, code, target, name) {
        Ok(ModOutcome::Modified(new)) => {
            assert_ne!(new, code.text(), "the code is modified, but the same");
            new
        }
        Ok(ModOutcome::Unchanged) => panic!("the code is unchanged: {}", code.text()),
        Err(error) => panic!("{}", error.render(code.text())),
    }
}

/// Renames in a whole query that has no prelude, for the issue tracker.
fn renamed(code: &str, target: Target, name: &str) -> String {
    renamed_with(&compiler(), "", Code::Query(code), target, name)
}

/// Asserts that the rename leaves the code as it is.
#[track_caller]
fn assert_unchanged(prelude: &str, code: Code, target: Target, name: &str) {
    match rename_with(&compiler(), prelude, code, target, name) {
        Ok(outcome) => assert_eq!(outcome, ModOutcome::Unchanged),
        Err(error) => panic!("{}", error.render(code.text())),
    }
}

/// The error that the rename fails with, which must be about the modification.
#[track_caller]
fn refused_with(
    compiler: &Compiler,
    prelude: &str,
    code: Code,
    target: Target,
    name: &str,
) -> Error {
    match rename_with(compiler, prelude, code, target, name) {
        Ok(outcome) => panic!("the rename is made: {outcome:?}"),
        Err(error) => {
            assert_eq!(error.kind, ErrorKind::Modification, "{}", error.message);
            error
        }
    }
}

#[track_caller]
fn refused(code: &str, target: Target, name: &str) -> Error {
    refused_with(&compiler(), "", Code::Query(code), target, name)
}

/// The text that an error is located at.
fn at<'a>(source: &'a str, error: &Error) -> &'a str {
    &source[error.span.expect("the error has no location").range()]
}

// -------------------------------------------------------------------------------------------------
// Columns
// -------------------------------------------------------------------------------------------------

#[test]
fn a_column_is_renamed_wherever_it_is_named() {
    let title = || column("issues", "title");
    assert_eq!(
        renamed("#issues title:crash \\\\title $title", title(), "name"),
        "#issues name:crash \\\\name $name"
    );
    // At the end of a path, through a link or to many records.
    assert_eq!(
        renamed(
            "#issues $author.username $#comments.user.username%list",
            column("users", "username"),
            "login"
        ),
        "#issues $author.login $#comments.user.login%list"
    );
    // A column that links to another table, in the middle of a path.
    assert_eq!(
        renamed(
            "#issues author.team.name:x $author.username",
            column("issues", "author"),
            "creator"
        ),
        "#issues creator.team.name:x $creator.username"
    );
    // The column that a `#table` is linked by.
    assert_eq!(
        renamed(
            "#issues ++#blocks(blocker) $#blocks(blocking)",
            column("blocks", "blocker"),
            "cause"
        ),
        "#issues ++#blocks(cause) $#blocks(blocking)"
    );
    // In the filter of a `#table`, in a scoped condition set, and in an expansion.
    assert_eq!(
        renamed(
            "#issues ++#comments{body:x} author{username:y} ++#comments{body:[a b]}",
            column("comments", "body"),
            "text"
        ),
        "#issues ++#comments{text:x} author{username:y} ++#comments{text:[a b]}"
    );
    // Among the adjustments of a glob, and in the head of a nesting group.
    assert_eq!(
        renamed(
            "#issues $*(title \\h) $author.*(email \\h)",
            title(),
            "name"
        ),
        "#issues $*(name \\h) $author.*(email \\h)"
    );
    assert_eq!(
        renamed(
            "#issues $project.( $name $product.( $name ) )",
            column("issues", "project"),
            "plan"
        ),
        "#issues $plan.( $name $product.( $name ) )"
    );
    // Within a function's arguments, a format string, a case, a window, and an aggregate's
    // sorting.
    assert_eq!(
        renamed(
            "#issues $title|lowercase $^f\"{title}!\" $? title:x ~ title ~~ id \
             $%%(title\\p id\\s)%row_number $#comments.body%list_all(\\\\created_at)",
            title(),
            "name"
        ),
        "#issues $name|lowercase $^f\"{name}!\" $? name:x ~ name ~~ id \
         $%%(name\\p id\\s)%row_number $#comments.body%list_all(\\\\created_at)"
    );
}

#[test]
fn only_the_column_of_that_table_is_renamed() {
    // Three tables have a column `name`.
    assert_eq!(
        renamed(
            "#issues project.name:x $project.product.name $project.product.client.name",
            column("products", "name"),
            "label"
        ),
        "#issues project.name:x $project.product.label $project.product.client.name"
    );
    // `created_at` of the issues, and not of the comments.
    assert_eq!(
        renamed(
            "#issues created_at:>1y $#comments.created_at%max",
            column("issues", "created_at"),
            "opened"
        ),
        "#issues opened:>1y $#comments.created_at%max"
    );
}

#[test]
fn everything_but_the_names_stays_as_it_was_written() {
    let code = "// The issues that crashed.\n#issues\r\n\t title : crash   /* in the\n  title */\n\n  \\\\ title \\d // newest\n  $  title->t  @{ width : 100 }\n  $author.username   \n\\\\\\{ saved:@true }  // title\n";
    assert_eq!(
        renamed(code, column("issues", "title"), "name"),
        "// The issues that crashed.\n#issues\r\n\t name : crash   /* in the\n  title */\n\n  \\\\ name \\d // newest\n  $  name->t  @{ width : 100 }\n  $author.username   \n\\\\\\{ saved:@true }  // title\n"
    );
}

#[test]
fn a_column_is_found_however_its_name_is_written() {
    let compiler = library(IdentifierResolution::Flexible);
    let due = || column("Checkouts", "Due Date");
    let code = "#checkouts due_date:<@now `Due Date`:>1y !DueDate:@null \\\\dueDate $DUE_DATE";
    // The target is found by any spelling of its names, too.
    for target in [due(), column("checkouts", "due_date")] {
        assert_eq!(
            renamed_with(&compiler, "", Code::Query(code), target, "due"),
            "#checkouts due:<@now `due`:>1y !due:@null \\\\due $due"
        );
    }
    // A name that needs backticks gets them.
    assert_eq!(
        renamed_with(&compiler, "", Code::Query(code), due(), "Return By"),
        "#checkouts `Return By`:<@now `Return By`:>1y !`Return By`:@null \\\\`Return By` \
         $`Return By`"
    );
    // Another spelling of the name is another name: the code is rewritten to it.
    assert_eq!(
        renamed_with(&compiler, "", Code::Query(code), due(), "due_date"),
        "#checkouts due_date:<@now `due_date`:>1y !due_date:@null \\\\due_date $due_date"
    );
    // The name that it has changes nothing.
    assert_eq!(
        rename_with(&compiler, "", Code::Query(code), due(), "Due Date"),
        Ok(ModOutcome::Unchanged)
    );
}

#[test]
fn names_are_exact_under_strict_resolution() {
    let compiler = library(IdentifierResolution::Strict);
    let code = "#Checkouts `Due Date`:<@now $`Due Date` $Item.Barcode";
    assert_eq!(
        renamed_with(
            &compiler,
            "",
            Code::Query(code),
            column("Checkouts", "Due Date"),
            "due"
        ),
        "#Checkouts `due`:<@now $`due` $Item.Barcode"
    );
    // No column is named that, exactly.
    assert_eq!(
        rename_with(
            &compiler,
            "",
            Code::Query(code),
            column("Checkouts", "due_date"),
            "due"
        ),
        Ok(ModOutcome::Unchanged)
    );
    // A name that's another spelling of an existing one is another name.
    assert_eq!(
        renamed_with(
            &compiler,
            "",
            Code::Query(code),
            column("Items", "Barcode"),
            "barcode"
        ),
        "#Checkouts `Due Date`:<@now $`Due Date` $Item.barcode"
    );
}

#[test]
fn a_name_that_would_be_read_as_text_is_written_within_backticks() {
    // Alone as a condition, a plain word is a search term: `is_pro_bono` is the column, but
    // `free` would be searched for.
    assert_eq!(
        renamed(
            "#projects is_pro_bono !is_active $name",
            column("projects", "is_pro_bono"),
            "free"
        ),
        "#projects `free` !is_active $name"
    );
    // Only where it would be: elsewhere, a word is a name.
    assert_eq!(
        renamed(
            "#projects is_active [is_active name:x] !is_active id:>3\n  \\\\is_active $is_active",
            column("projects", "is_active"),
            "active"
        ),
        "#projects `active` [`active` name:x] !`active` id:>3\n  \\\\active $active"
    );
    // A name that isn't a plain word is never text.
    assert_eq!(
        renamed(
            "#projects is_active $name",
            column("projects", "is_active"),
            "in_use"
        ),
        "#projects in_use $name"
    );
    let projects = TableName::new("projects");
    let conditions = Code::Conditions {
        base_table: &projects,
        code: "is_active",
    };
    assert_eq!(
        renamed_with(
            &compiler(),
            "",
            conditions,
            column("projects", "is_active"),
            "active"
        ),
        "`active`"
    );
    // A computed column is named like a column.
    assert_eq!(
        renamed(
            "#projects.is_big = #issues.id%count:>100\n#projects is_big $is_big",
            Target::computed_column("projects", "is_big"),
            "big"
        ),
        "#projects.big = #issues.id%count:>100\n#projects `big` $big"
    );
    // On the right of a comparison, a column is always within backticks, and stays so.
    assert_eq!(
        renamed(
            "#issues title:`description` $id",
            column("issues", "description"),
            "body"
        ),
        "#issues title:`body` $id"
    );
}

// -------------------------------------------------------------------------------------------------
// Tables and schemas
// -------------------------------------------------------------------------------------------------

#[test]
fn a_table_is_renamed_wherever_it_is_named() {
    let comments = || Target::table("comments");
    assert_eq!(
        renamed("#comments body:x $issue.title", comments(), "remarks"),
        "#remarks body:x $issue.title"
    );
    assert_eq!(
        renamed(
            "#issues ++#comments{body:x} $#Comments(issue).body%list",
            comments(),
            "remarks"
        ),
        "#issues ++#remarks{body:x} $#remarks(issue).body%list"
    );
    // Each query of a union, a subquery, and the tables that definitions are on.
    assert_eq!(
        renamed(
            "@n = #( #comments $%count )\n#comments.shout = body|uppercase\n\
             #comments.loud:@x = body:@x\n#issues $id +++ #comments $id ~~~ id:<@n",
            comments(),
            "remarks"
        ),
        "@n = #( #remarks $%count )\n#remarks.shout = body|uppercase\n\
         #remarks.loud:@x = body:@x\n#issues $id +++ #remarks $id ~~~ id:<@n"
    );
    // A name that needs backticks gets them, and a name that had them keeps them.
    assert_eq!(
        renamed("#issues $#comments", comments(), "the remarks"),
        "#issues $#`the remarks`"
    );
    assert_eq!(
        renamed("#`comments` $id", comments(), "remarks"),
        "#`remarks` $id"
    );
    // The columns of the table are named as they were.
    assert_eq!(
        renamed("#issues $title", Target::table("issues"), "tickets"),
        "#tickets $title"
    );
}

#[test]
fn a_table_of_another_schema_keeps_its_schema() {
    let invoices = || Target::table("invoices").in_schema(["billing"]);
    assert_eq!(
        renamed(
            "#/billing/invoices amount:>100 $client.name",
            invoices(),
            "bills"
        ),
        "#/billing/bills amount:>100 $client.name"
    );
    assert_eq!(
        renamed(
            "#clients $#/Billing/`invoices`.amount%sum",
            invoices(),
            "Bills Sent"
        ),
        "#clients $#/Billing/`Bills Sent`.amount%sum"
    );
    assert_eq!(
        renamed(
            "#/billing/invoices $amount",
            Target::column("invoices", "amount").in_schema(["billing"]),
            "total"
        ),
        "#/billing/invoices $total"
    );
    // A table of the same name in another schema is another table.
    let compiler = nested();
    let code =
        "#/sales/orders $total +++ #/archive/main/orders $total +++ #/archive/old/orders $total";
    assert_eq!(
        renamed_with(
            &compiler,
            "",
            Code::Query(code),
            Target::table("orders").in_schema(["archive", "main"]),
            "purchases"
        ),
        "#/sales/orders $total +++ #/archive/main/purchases $total +++ #/archive/old/orders $total"
    );
}

#[test]
fn a_schema_is_renamed_in_the_name_of_every_table_in_it() {
    assert_eq!(
        renamed(
            "#/billing/invoices $amount $client.#/`billing`/invoices",
            Target::schema(["billing"]),
            "accounts"
        ),
        "#/accounts/invoices $amount $client.#/`accounts`/invoices"
    );
    let compiler = nested();
    let code = "#/archive/main/orders $#/archive/main/lines.qty%sum \
                +++ #/archive/old/orders $total +++ #/sales/orders $total";
    // A schema, with the schemas within it.
    assert_eq!(
        renamed_with(
            &compiler,
            "",
            Code::Query(code),
            Target::schema(["archive"]),
            "the past"
        ),
        "#/`the past`/main/orders $#/`the past`/main/lines.qty%sum \
         +++ #/`the past`/old/orders $total +++ #/sales/orders $total"
    );
    // A schema within a schema.
    assert_eq!(
        renamed_with(
            &compiler,
            "",
            Code::Query(code),
            Target::schema(["archive", "main"]),
            "current"
        ),
        "#/archive/current/orders $#/archive/current/lines.qty%sum \
         +++ #/archive/old/orders $total +++ #/sales/orders $total"
    );
    // The current schema has no name.
    let error = refused("#issues $id", Target::Schema { schema: vec![] }, "main");
    assert_eq!(
        error.message,
        "The current schema has no name in Querydown, so it can't be renamed."
    );
}

// -------------------------------------------------------------------------------------------------
// Definitions
// -------------------------------------------------------------------------------------------------

#[test]
fn a_constant_is_renamed_with_its_definition() {
    let code = "@cutoff = 30 // days\n@limit = @cutoff * 2\n@@late = @d => @d:>( @cutoff )\n\
                #issues id:>@cutoff id:<( /* at most */ @limit ) $id|late $^f\"{@cutoff}\"";
    assert_eq!(
        renamed(code, Target::constant("cutoff"), "days"),
        "@days = 30 // days\n@limit = @days * 2\n@@late = @d => @d:>( @days )\n\
         #issues id:>@days id:<( /* at most */ @limit ) $id|late $^f\"{@days}\""
    );
    // A parameter of the same name is another thing, and so is a constant of a subquery.
    let code = "@x = 1\n@@f = @x => @x + 1\n@n = #( @x = 2 #issues id:@x $%count )\n\
                #issues id:@x $id|f $@n";
    assert_eq!(
        renamed(code, Target::constant("x"), "one"),
        "@one = 1\n@@f = @x => @x + 1\n@n = #( @x = 2 #issues id:@x $%count )\n\
         #issues id:@one $id|f $@n"
    );
}

#[test]
fn a_function_is_renamed_with_its_definition() {
    let code = "@@shout = @s => @s|uppercase\n@@twice = @s => @s|shout|shout\n\
                #issues $title|shout $@@shout(title) $title| shout $title|twice";
    assert_eq!(
        renamed(code, Target::function("shout"), "yell"),
        "@@yell = @s => @s|uppercase\n@@twice = @s => @s|yell|yell\n\
         #issues $title|yell $@@yell(title) $title| yell $title|twice"
    );
    // An aggregate function of the same name is another function.
    let code = "@@max = @a @b => ? @a:>@b ~ @a ~~ @b\n#issues $id|max(3) $#comments.id%max";
    assert_eq!(
        renamed(code, Target::function("max"), "greater"),
        "@@greater = @a @b => ? @a:>@b ~ @a ~~ @b\n#issues $id|greater(3) $#comments.id%max"
    );
}

#[test]
fn a_computed_column_is_renamed_with_its_definition() {
    let code = "#users.age = birth_date|age|years\n#issues.`Is Old` = created_at:<1y\n\
                #issues author.age:>30 is_old $author.Age $`is old` $#comments.user.age%max";
    assert_eq!(
        renamed(code, Target::computed_column("users", "age"), "years_old"),
        "#users.years_old = birth_date|age|years\n#issues.`Is Old` = created_at:<1y\n\
         #issues author.years_old:>30 is_old $author.years_old $`is old` \
         $#comments.user.years_old%max"
    );
    // A name that had backticks keeps them, and any spelling names the target.
    assert_eq!(
        renamed(code, Target::computed_column("issues", "is_old"), "stale"),
        "#users.age = birth_date|age|years\n#issues.`stale` = created_at:<1y\n\
         #issues author.age:>30 `stale` $author.Age $`stale` $#comments.user.age%max"
    );
    // A computed column that takes the place of a column is told apart from it.
    let code = "#issues.title = description|uppercase\n#issues $title";
    assert_eq!(
        renamed(code, Target::computed_column("issues", "title"), "heading"),
        "#issues.heading = description|uppercase\n#issues $heading"
    );
    assert_unchanged("", Code::Query(code), column("issues", "title"), "name");
}

#[test]
fn a_custom_comparison_is_renamed_with_its_definition() {
    let code = "#issues.about:@x = [title:@x description:@x]\n\
                #issues about:crash !About:test ++#comments{issue{about:x}}";
    assert_eq!(
        renamed(
            code,
            Target::custom_comparison("issues", "about"),
            "mentions"
        ),
        "#issues.mentions:@x = [title:@x description:@x]\n\
         #issues mentions:crash !mentions:test ++#comments{issue{mentions:x}}"
    );
    // A computed column of the same name is another definition.
    let code = "#issues.size = description|length\n#issues.size:@x = description|length:>@x\n\
                #issues size:100 $size";
    assert_eq!(
        renamed(
            code,
            Target::custom_comparison("issues", "size"),
            "longer_than"
        ),
        "#issues.size = description|length\n#issues.longer_than:@x = description|length:>@x\n\
         #issues longer_than:100 $size"
    );
    assert_eq!(
        renamed(code, Target::computed_column("issues", "size"), "length"),
        "#issues.length = description|length\n#issues.size:@x = description|length:>@x\n\
         #issues size:100 $length"
    );
}

#[test]
fn a_user_defined_table_is_renamed_with_its_definition() {
    let code = "#open = #( #issues status:open $id $title )\n\
                #`recent` = #( #Open id:>100 )\n\
                #open $title +++ #recent $title";
    assert_eq!(
        renamed(code, Target::table_definition("open"), "open issues"),
        "#`open issues` = #( #issues status:open $id $title )\n\
         #`recent` = #( #`open issues` id:>100 )\n\
         #`open issues` $title +++ #recent $title"
    );
    assert_eq!(
        renamed(code, Target::table_definition("Recent"), "latest"),
        "#open = #( #issues status:open $id $title )\n\
         #`latest` = #( #Open id:>100 )\n\
         #open $title +++ #latest $title"
    );
    // A user-defined table that hides a table of the database is told apart from it.
    let code = "#issues = #( #projects $name )\n#issues $name";
    assert_unchanged("", Code::Query(code), Target::table("issues"), "tickets");
    assert_eq!(
        renamed(code, Target::table_definition("issues"), "plans"),
        "#plans = #( #projects $name )\n#plans $name"
    );
    assert_eq!(
        renamed(code, Target::table("projects"), "plans"),
        "#issues = #( #plans $name )\n#issues $name"
    );
}

#[test]
fn the_definitions_that_a_definition_replaces_are_renamed_with_it() {
    // Only the last definition of a name counts, and the others stay out of the way.
    assert_eq!(
        renamed("@a = 1\n@a = 2\n#issues id:@a", Target::constant("a"), "b"),
        "@b = 1\n@b = 2\n#issues id:@b"
    );
    assert_eq!(
        renamed(
            "#t = #( #issues $nope )\n#T = #( #issues $id )\n#t $id",
            Target::table_definition("t"),
            "some"
        ),
        "#some = #( #issues $nope )\n#some = #( #issues $id )\n#some $id"
    );
}

// -------------------------------------------------------------------------------------------------
// Pipelines, user-defined tables, and unions
// -------------------------------------------------------------------------------------------------

#[test]
fn a_column_that_a_later_stage_inherits_is_renamed_there_too() {
    let title = || column("issues", "title");
    // The second stage's `title` is the column of the first stage's result, which is named
    // after the column of the database.
    assert_eq!(
        renamed(
            "#issues $id $title ~~~ title:x $title ~~~ $Title",
            title(),
            "name"
        ),
        "#issues $id $name ~~~ name:x $name ~~~ $name"
    );
    // Through a glob, and through a query without result columns.
    assert_eq!(
        renamed("#issues $* ~~~ $title", title(), "name"),
        "#issues $* ~~~ $name"
    );
    assert_eq!(
        renamed("#issues status:open ~~~ \\\\title $title", title(), "name"),
        "#issues status:open ~~~ \\\\name $name"
    );
    // A column that has an alias is known by the alias from then on.
    assert_eq!(
        renamed("#issues $title -> title $id ~~~ $title", title(), "name"),
        "#issues $name -> title $id ~~~ $title"
    );
    assert_eq!(
        renamed("#issues $title -> t ~~~ $t", title(), "name"),
        "#issues $name -> t ~~~ $t"
    );
    // The column of a related record gives its name to the result's column.
    assert_eq!(
        renamed(
            "#issues $author.username ~~~ username:x",
            column("users", "username"),
            "login"
        ),
        "#issues $author.login ~~~ login:x"
    );
}

#[test]
fn a_column_that_a_user_defined_table_inherits_is_renamed_where_the_table_is_used() {
    let title = || column("issues", "title");
    assert_eq!(
        renamed(
            "#open = #( #issues status:open $id $title )\n#open title:x $Title",
            title(),
            "name"
        ),
        "#open = #( #issues status:open $id $name )\n#open name:x $name"
    );
    // Through a table that uses a table.
    assert_eq!(
        renamed(
            "#a = #( #issues )\n#b = #( #a $title $id )\n#b $title",
            title(),
            "name"
        ),
        "#a = #( #issues )\n#b = #( #a $name $id )\n#b $name"
    );
}

#[test]
fn a_column_of_a_union_is_renamed_in_every_query_that_names_it() {
    let name = || column("projects", "name");
    assert_eq!(
        renamed(
            "#projects $name +++ #products $name +++ #projects $name ~~~ name:x",
            name(),
            "label"
        ),
        "#projects $label +++ #products $name +++ #projects $label ~~~ label:x"
    );
    // The union's column is named by its last query: here, by the products.
    assert_eq!(
        renamed(
            "#projects $name +++ #products $name ~~~ name:x",
            name(),
            "label"
        ),
        "#projects $label +++ #products $name ~~~ name:x"
    );
}

// -------------------------------------------------------------------------------------------------
// Names that are taken
// -------------------------------------------------------------------------------------------------

#[test]
fn a_name_of_the_database_that_is_taken_is_refused() {
    let error = refused("#issues $title", column("issues", "title"), "status");
    assert_eq!(
        error.message,
        "The name `status` is taken: it's the name of another column of the table `issues`."
    );
    assert_eq!(error.span, None);
    // However it's spelled, and whether or not the code uses the column.
    let error = refused("#users $id", column("issues", "title"), "Due Date");
    assert_eq!(
        error.message,
        "The name `Due Date` is taken: it's the name of another column of the table `issues`."
    );
    let error = refused("#issues $title", Target::table("issues"), "Users");
    assert_eq!(
        error.message,
        "The name `Users` is taken: it's the name of another table of the schema."
    );
    // A table of another schema has the name to itself.
    assert_eq!(
        renamed("#issues $title", Target::table("issues"), "invoices"),
        "#invoices $title"
    );
    let compiler = nested();
    let error = refused_with(
        &compiler,
        "",
        Code::Query("#customers $id"),
        Target::schema(["archive", "main"]),
        "OLD",
    );
    assert_eq!(
        error.message,
        "The name `OLD` is taken: it's the name of another schema."
    );
    // A schema within another schema has its own names.
    assert_eq!(
        renamed_with(
            &compiler,
            "",
            Code::Query("#/archive/main/orders $id"),
            Target::schema(["archive", "main"]),
            "sales"
        ),
        "#/archive/sales/orders $id"
    );
}

#[test]
fn a_name_of_a_definition_that_is_taken_is_refused() {
    let code = "@a = 1\n@b = 2\n@@f = @x => @x\n@@g = @x => @x\n\
                #issues.one = 1\n#issues.two = 2\n#issues.c1:@x = id:@x\n#issues.c2:@x = id:@x\n\
                #t1 = #( #issues )\n#t2 = #( #issues )\n#issues id:@a c1:1 $id|f $one";
    let taken = |target: Target, name: &str| {
        let error = refused(code, target, name);
        (error.message.clone(), at(code, &error).to_string())
    };
    assert_eq!(
        taken(Target::constant("a"), "b"),
        (
            "The name `b` is taken: it's the name of another constant.".to_string(),
            "b".to_string()
        )
    );
    assert_eq!(
        taken(Target::function("f"), "g").0,
        "The name `g` is taken: it's the name of another function."
    );
    assert_eq!(
        taken(Target::computed_column("issues", "one"), "Two").0,
        "The name `Two` is taken: it's the name of another computed column of the table `issues`."
    );
    assert_eq!(
        taken(Target::custom_comparison("issues", "c1"), "c2").0,
        "The name `c2` is taken: it's the name of another custom comparison of the table \
         `issues`."
    );
    assert_eq!(
        taken(Target::table_definition("t1"), "T2").0,
        "The name `T2` is taken: it's the name of another user-defined table."
    );
    // Definitions of different kinds don't share their names.
    assert!(renamed(code, Target::constant("a"), "f").starts_with("@f = 1\n@b = 2\n@@f ="));
    assert!(
        renamed(code, Target::computed_column("issues", "one"), "c1").contains("#issues.c1 = 1\n")
    );
}

#[test]
fn a_definition_cannot_take_the_name_of_what_it_would_replace() {
    let code = "@a = 1\n@@f = @x => @x\n#issues.one = 1\n#issues.c1:@x = id:@x\n\
                #t1 = #( #issues )\n#issues id:@a c1:1 $id|f $one";
    let message = |target: Target, name: &str| refused(code, target, name).message;
    assert_eq!(
        message(Target::constant("a"), "now"),
        "The name `now` is taken: `@now` is a built-in constant."
    );
    assert_eq!(
        message(Target::function("f"), "uppercase"),
        "The name `uppercase` is taken: it's the name of a built-in function, which the \
         definition would take the place of."
    );
    assert_eq!(
        message(Target::computed_column("issues", "one"), "Title"),
        "The name `Title` is taken: it's the name of a column of the table `issues`, which the \
         definition would take the place of."
    );
    assert_eq!(
        message(Target::custom_comparison("issues", "c1"), "status"),
        "The name `status` is taken: it's the name of a column of the table `issues`, which the \
         definition would take the place of."
    );
    assert_eq!(
        message(Target::table_definition("t1"), "users"),
        "The name `users` is taken: it's the name of a table of the database, which the \
         definition would take the place of."
    );
    // A definition that takes the place of something already may be respelled.
    assert_eq!(
        renamed(
            "#issues.title = description\n#issues $title",
            Target::computed_column("issues", "title"),
            "Title"
        ),
        "#issues.Title = description\n#issues $Title"
    );
}

#[test]
fn a_name_that_cannot_be_written_is_refused() {
    let message = |target: Target, name: &str| {
        refused("@a = 1\n@@f = @x => @x\n#issues id:@a $id|f", target, name).message
    };
    assert_eq!(
        message(column("issues", "title"), ""),
        "The new name is empty."
    );
    assert_eq!(
        message(column("issues", "title"), "a`b"),
        "The new name, \"a`b\", has a backtick in it, so it can't be written in Querydown."
    );
    assert_eq!(
        message(Target::constant("a"), "the limit"),
        "`the limit` can't be the name of a constant, which is a letter or an underscore \
         followed by letters, digits, and underscores."
    );
    assert_eq!(
        message(Target::function("f"), "2x"),
        "`2x` can't be the name of a function, which is a letter or an underscore followed by \
         letters, digits, and underscores."
    );
}

// -------------------------------------------------------------------------------------------------
// Code that would mean something else
// -------------------------------------------------------------------------------------------------

#[test]
fn a_new_name_that_a_definition_would_capture_is_refused() {
    // The code defines a computed column `name` on the table, which would take the place of the
    // renamed column.
    let code = "#issues.name = description\n#issues $title";
    let error = refused(code, column("issues", "title"), "name");
    assert_eq!(
        error.message,
        "After the change, `title` would refer to the computed column `#issues.name` instead of \
         the column `issues.title`."
    );
    assert_eq!(at(code, &error), "title");
    assert_eq!(error.span.unwrap().start.line, 2);
    assert_eq!(error.section, None);
    // Code that doesn't name the column is fine as it is,
    assert_unchanged(
        "",
        Code::Query("#issues.name = description\n#issues $id $name"),
        column("issues", "title"),
        "name",
    );
    // unless it lists it.
    let code = "#issues.name = description\n#issues $*";
    let error = refused(code, column("issues", "title"), "name");
    assert_eq!(
        error.message,
        "After the change, `*` would use the computed column `#issues.name`, which it doesn't \
         now."
    );
    // A user-defined table takes the place of a table.
    let code = "#tickets = #( #projects )\n#issues $id";
    let error = refused(code, Target::table("issues"), "tickets");
    assert_eq!(
        error.message,
        "After the change, `#issues` would refer to the user-defined table `#tickets` instead \
         of the table `issues`."
    );
    assert_eq!(at(code, &error), "#issues");
}

#[test]
fn a_new_name_that_a_parameter_would_capture_is_refused() {
    let code = "@cutoff = 3\n@@f = @x => @x + @cutoff\n#issues $id|f";
    let error = refused(code, Target::constant("cutoff"), "x");
    assert_eq!(
        error.message,
        "After the change, `@cutoff` would no longer refer to the constant `@cutoff`."
    );
    assert_eq!(at(code, &error), "@cutoff");
    assert_eq!(error.span.unwrap().start.line, 2);
}

#[test]
fn a_new_name_that_a_result_column_would_capture_is_refused() {
    // The second stage would take `name` for the first stage's other column.
    let code = "#issues $title $project.name -> name ~~~ $title $name";
    let error = refused(code, column("issues", "title"), "name");
    assert_eq!(error.kind, ErrorKind::Modification);
    assert!(error.span.is_some());
}

// -------------------------------------------------------------------------------------------------
// Targets that name nothing
// -------------------------------------------------------------------------------------------------

#[test]
fn a_target_that_names_nothing_changes_nothing() {
    let code = "@a = 1\n#issues id:@a $title";
    for target in [
        column("issues", "nope"),
        column("nope", "title"),
        Target::table("nope"),
        Target::table("issues").in_schema(["billing"]),
        Target::schema(["nope"]),
        Target::constant("A"),
        Target::function("a"),
        Target::computed_column("issues", "title"),
        Target::custom_comparison("issues", "title"),
        Target::table_definition("issues"),
    ] {
        assert_unchanged("", Code::Query(code), target, "new_name");
    }
    // Something that the code doesn't refer to.
    assert_unchanged("", Code::Query(code), column("issues", "status"), "state");
    assert_unchanged("", Code::Query(code), Target::table("users"), "people");
}

// -------------------------------------------------------------------------------------------------
// Preludes
// -------------------------------------------------------------------------------------------------

const PRELUDE: &str = "@cutoff = 30\n@@shout = @s => @s|uppercase\n\
                       #users.age = birth_date|age|years\n\
                       #issues.about:@x = [title:@x description:@x]\n\
                       #open = #( #issues status:open $id $title $author )";

#[test]
fn a_definition_of_the_prelude_is_renamed_where_the_code_uses_it() {
    let rename = |code: &str, target: Target, name: &str| {
        renamed_with(&compiler(), PRELUDE, Code::Query(code), target, name)
    };
    // Only the code's new text is returned: the prelude isn't the code's to change.
    assert_eq!(
        rename(
            "#issues id:>@cutoff $title|shout",
            Target::constant("cutoff"),
            "days"
        ),
        "#issues id:>@days $title|shout"
    );
    assert_eq!(
        rename(
            "#issues id:>@cutoff $title|shout",
            Target::function("shout"),
            "yell"
        ),
        "#issues id:>@cutoff $title|yell"
    );
    assert_eq!(
        rename(
            "#issues about:x $author.age",
            Target::computed_column("users", "age"),
            "years"
        ),
        "#issues about:x $author.years"
    );
    assert_eq!(
        rename(
            "#issues about:x $author.age",
            Target::custom_comparison("issues", "about"),
            "mentions"
        ),
        "#issues mentions:x $author.age"
    );
    assert_eq!(
        rename(
            "#open $title",
            Target::table_definition("open"),
            "unresolved"
        ),
        "#unresolved $title"
    );
    // The code's own definitions use the prelude's, too.
    assert_eq!(
        rename(
            "@twice = @cutoff * 2\n#issues id:>@twice",
            Target::constant("cutoff"),
            "days"
        ),
        "@twice = @days * 2\n#issues id:>@twice"
    );
    // Code that doesn't use the definition stays as it is.
    assert_unchanged(
        PRELUDE,
        Code::Query("#issues $title|shout"),
        Target::constant("cutoff"),
        "days",
    );
}

#[test]
fn a_prelude_is_modified_as_definitions() {
    let compiler = compiler();
    let rename = |target: Target, name: &str| {
        renamed_with(&compiler, "", Code::Definitions(PRELUDE), target, name)
    };
    assert_eq!(
        rename(Target::constant("cutoff"), "days"),
        PRELUDE.replace("@cutoff", "@days")
    );
    // What the definitions refer to is renamed though nothing uses them.
    assert_eq!(
        rename(column("users", "birth_date"), "born"),
        PRELUDE.replace("birth_date", "born")
    );
    assert_eq!(
        rename(column("issues", "title"), "name"),
        PRELUDE.replace("title", "name")
    );
    assert_eq!(
        rename(Target::table("issues"), "tickets"),
        PRELUDE.replace("#issues", "#tickets")
    );
}

#[test]
fn the_code_is_checked_against_the_prelude_as_it_will_be() {
    let compiler = compiler();
    // The prelude's computed column reads the column that's renamed. The code doesn't name the
    // column, so it stays as it is — which is right only because the prelude is renamed too.
    assert_unchanged(
        PRELUDE,
        Code::Query("#issues $author.age"),
        column("users", "birth_date"),
        "born",
    );
    // The code names a column that it inherits from a table of the prelude.
    assert_eq!(
        renamed_with(
            &compiler,
            PRELUDE,
            Code::Query("#open title:x $id"),
            column("issues", "title"),
            "name"
        ),
        "#open name:x $id"
    );
    // The code doesn't name the table that the prelude's table is made of.
    assert_unchanged(
        PRELUDE,
        Code::Query("#open $title"),
        Target::table("issues"),
        "tickets",
    );
}

#[test]
fn a_definition_of_the_code_hides_the_one_of_the_prelude() {
    // The code has its own `@cutoff`, so it doesn't use the prelude's, which is the one that
    // the target names.
    assert_unchanged(
        PRELUDE,
        Code::Query("@cutoff = 7\n#issues id:>@cutoff"),
        Target::constant("cutoff"),
        "days",
    );
    assert_unchanged(
        PRELUDE,
        Code::Query("#users.age = 1\n#issues $author.age"),
        Target::computed_column("users", "age"),
        "years",
    );
    assert_unchanged(
        PRELUDE,
        Code::Query("#open = #( #issues )\n#open $title"),
        Target::table_definition("open"),
        "unresolved",
    );
    // A definition that only the code has is the code's.
    assert_eq!(
        renamed_with(
            &compiler(),
            PRELUDE,
            Code::Query("@mine = 7\n#issues id:>@mine id:<@cutoff"),
            Target::constant("mine"),
            "ours"
        ),
        "@ours = 7\n#issues id:>@ours id:<@cutoff"
    );
}

#[test]
fn a_name_is_taken_by_a_definition_of_the_prelude_or_of_the_code() {
    // The code's definition can't take the name of the prelude's,
    let code = "@mine = 7\n#issues id:>@mine id:<@cutoff";
    let error = refused_with(
        &compiler(),
        PRELUDE,
        Code::Query(code),
        Target::constant("mine"),
        "cutoff",
    );
    assert_eq!(
        error.message,
        "The name `cutoff` is taken: it's the name of another constant."
    );
    // which is where the error is.
    assert_eq!(error.section, Some(Section::Prelude));
    assert_eq!(&PRELUDE[error.span.unwrap().range()], "cutoff");
    // Nor the prelude's the name of the code's.
    let error = refused_with(
        &compiler(),
        PRELUDE,
        Code::Query(code),
        Target::constant("cutoff"),
        "mine",
    );
    assert_eq!(
        error.message,
        "The name `mine` is taken: it's the name of another constant."
    );
    assert_eq!(error.section, None);
    assert_eq!(at(code, &error), "mine");
}

#[test]
fn a_rename_that_the_prelude_cannot_follow_is_refused() {
    let compiler = compiler();
    // The prelude's function reads a column of whatever table it's used on, which can't be told
    // from the prelude alone. So the prelude isn't renamed, and the code that uses the function
    // wouldn't compile.
    let prelude = "@@headline = @x => title|uppercase";
    assert_eq!(
        rename_with(
            &compiler,
            "",
            Code::Definitions(prelude),
            column("issues", "title"),
            "name"
        ),
        Ok(ModOutcome::Unchanged)
    );
    let error = refused_with(
        &compiler,
        prelude,
        Code::Query("#issues $id|headline"),
        column("issues", "title"),
        "name",
    );
    assert_eq!(
        error.message,
        "The prelude wouldn't compile after the change: Column `title` not found within table \
         `issues`."
    );
    assert_eq!(error.section, Some(Section::Prelude));
    assert_eq!(&prelude[error.span.unwrap().range()], "title");
    // Code that doesn't use the function is renamed all the same.
    assert_eq!(
        renamed_with(
            &compiler,
            prelude,
            Code::Query("#issues $title"),
            column("issues", "title"),
            "name"
        ),
        "#issues $name"
    );
    // The prelude's definition would take the place of what the code names.
    let prelude = "#issues.name = description";
    let code = "#issues $title";
    let error = refused_with(
        &compiler,
        prelude,
        Code::Query(code),
        column("issues", "title"),
        "name",
    );
    assert_eq!(
        error.message,
        "After the change, `title` would refer to the prelude's computed column `#issues.name` \
         instead of the column `issues.title`."
    );
    assert_eq!(at(code, &error), "title");
    // The prelude itself would mean something else: its custom comparison would compare its
    // computed column.
    let prelude = "#issues.name = description\n#issues.heading:@x = title:@x";
    let error = refused_with(
        &compiler,
        prelude,
        Code::Query("#issues $id"),
        column("issues", "title"),
        "name",
    );
    assert_eq!(
        error.message,
        "After the change, `title` would refer to the computed column `#issues.name` instead of \
         the column `issues.title`."
    );
    assert_eq!(error.section, Some(Section::Prelude));
    assert_eq!(&prelude[error.span.unwrap().range()], "title");
    // A rename that the prelude itself refuses.
    let prelude = "@a = 1\n@b = 2";
    let error = refused_with(
        &compiler,
        prelude,
        Code::Query("#issues id:@a"),
        Target::constant("a"),
        "b",
    );
    assert_eq!(
        error.message,
        "The name `b` is taken: it's the name of another constant."
    );
    assert_eq!(error.section, Some(Section::Prelude));
}

// -------------------------------------------------------------------------------------------------
// Sections
// -------------------------------------------------------------------------------------------------

#[test]
fn a_section_is_renamed_as_part_of_a_query_on_its_base_table() {
    let compiler = compiler();
    let issues = TableName::new("issues");
    let title = || column("issues", "title");
    let conditions = Code::Conditions {
        base_table: &issues,
        code: "title:crash  author.username:x",
    };
    assert_eq!(
        renamed_with(&compiler, "", conditions, title(), "name"),
        "name:crash  author.username:x"
    );
    let sorting = Code::Sorting {
        base_table: &issues,
        code: "\\\\title \\d  \\\\id",
    };
    assert_eq!(
        renamed_with(&compiler, "", sorting, title(), "name"),
        "\\\\name \\d  \\\\id"
    );
    let display = Code::Display {
        base_table: &issues,
        code: "$id $title -> t\n$#comments",
    };
    assert_eq!(
        renamed_with(&compiler, "", display, title(), "name"),
        "$id $name -> t\n$#comments"
    );
    assert_eq!(
        renamed_with(&compiler, "", display, Target::table("comments"), "remarks"),
        "$id $title -> t\n$#remarks"
    );
    // With a prelude.
    let conditions = Code::Conditions {
        base_table: &issues,
        code: "id:>@cutoff about:x",
    };
    assert_eq!(
        renamed_with(
            &compiler,
            PRELUDE,
            conditions,
            Target::constant("cutoff"),
            "days"
        ),
        "id:>@days about:x"
    );
}

#[test]
fn the_base_table_of_a_section_is_not_in_its_code() {
    let compiler = compiler();
    let issues = TableName::new("Issues");
    let display = Code::Display {
        base_table: &issues,
        code: "$title $author.username",
    };
    // The code doesn't name its base table, so renaming the table doesn't change it. It's
    // checked as code on the table as renamed.
    assert_eq!(
        rename_with(&compiler, "", display, Target::table("issues"), "tickets"),
        Ok(ModOutcome::Unchanged)
    );
    let invoices = TableName::in_schema(vec!["billing".to_string()], "invoices");
    let display = Code::Display {
        base_table: &invoices,
        code: "$amount $client.name",
    };
    assert_eq!(
        rename_with(
            &compiler,
            "",
            display,
            Target::schema(["billing"]),
            "accounts"
        ),
        Ok(ModOutcome::Unchanged)
    );
    // A user-defined table of the prelude is a base table too.
    let open = TableName::new("open");
    let conditions = Code::Conditions {
        base_table: &open,
        code: "title:x",
    };
    assert_eq!(
        rename_with(
            &compiler,
            PRELUDE,
            conditions,
            Target::table_definition("open"),
            "unresolved"
        ),
        Ok(ModOutcome::Unchanged)
    );
    assert_eq!(
        renamed_with(
            &compiler,
            PRELUDE,
            conditions,
            column("issues", "title"),
            "name"
        ),
        "name:x"
    );
    // A base table that would be taken for another is refused.
    let prelude = "#tickets = #( #projects $id $name -> title )";
    let display = Code::Display {
        base_table: &issues,
        code: "$title",
    };
    let error = refused_with(
        &compiler,
        prelude,
        display,
        Target::table("issues"),
        "tickets",
    );
    assert_eq!(
        error.message,
        "After the change, the code would use the prelude's user-defined table `#tickets` \
         instead of the table `issues`."
    );
}

#[test]
fn definitions_are_renamed_though_nothing_uses_them() {
    let compiler = compiler();
    let code = "@cutoff = 30\n@twice = @cutoff * 2\n#users.age = birth_date|age|years\n\
                #issues.old:@x = created_at:<@x\n#issues.author_age = author.age\n\
                #open = #( #issues status:open $author.username )";
    let rename = |target: Target, name: &str| {
        renamed_with(&compiler, "", Code::Definitions(code), target, name)
    };
    assert_eq!(
        rename(Target::constant("cutoff"), "days"),
        code.replace("cutoff", "days")
    );
    assert_eq!(
        rename(column("issues", "created_at"), "opened"),
        code.replace("created_at", "opened")
    );
    assert_eq!(
        rename(Target::computed_column("users", "age"), "years_old"),
        code.replace("#users.age", "#users.years_old")
            .replace("author.age", "author.years_old")
    );
    assert_eq!(
        rename(Target::table("users"), "people"),
        code.replace("#users", "#people")
    );
    // With a prelude of their own.
    assert_eq!(
        renamed_with(
            &compiler,
            "@cutoff = 30",
            Code::Definitions("@twice = @cutoff * 2"),
            Target::constant("cutoff"),
            "days"
        ),
        "@twice = @days * 2"
    );
}

// -------------------------------------------------------------------------------------------------
// Code that can't be modified
// -------------------------------------------------------------------------------------------------

#[test]
fn code_that_does_not_parse_or_compile_is_an_error() {
    let compiler = compiler();
    let rename = |prelude: &str, code: Code| {
        rename_with(&compiler, prelude, code, column("issues", "title"), "name").unwrap_err()
    };
    let error = rename("", Code::Query("#issues $title $"));
    assert_eq!(error.kind, ErrorKind::Syntax);
    assert_eq!(error.section, None);
    let code = "#issues $title $nope";
    let error = rename("", Code::Query(code));
    assert_eq!(error.kind, ErrorKind::Compile);
    assert_eq!(error.section, None);
    assert_eq!(at(code, &error), "nope");
    // In a section,
    let issues = TableName::new("issues");
    let error = rename(
        "",
        Code::Conditions {
            base_table: &issues,
            code: "title:x nope:y",
        },
    );
    assert_eq!(error.kind, ErrorKind::Compile);
    assert_eq!(error.section, Some(Section::Conditions));
    assert_eq!(error.span.unwrap().range(), 8..12);
    let error = rename("", Code::Definitions("@a = "));
    assert_eq!(error.kind, ErrorKind::Syntax);
    assert_eq!(error.section, Some(Section::Definitions));
    // on a base table that doesn't exist,
    let nope = TableName::new("nope");
    let error = rename(
        "",
        Code::Display {
            base_table: &nope,
            code: "$title",
        },
    );
    assert_eq!(error.kind, ErrorKind::Compile);
    assert_eq!(error.span, None);
    // and in the prelude.
    let error = rename("@a = ", Code::Query("#issues $title"));
    assert_eq!(error.kind, ErrorKind::Syntax);
    assert_eq!(error.section, Some(Section::Prelude));
    let prelude = "#nope.x = 1";
    let error = rename(prelude, Code::Query("#issues $title"));
    assert_eq!(error.kind, ErrorKind::Compile);
    assert_eq!(error.section, Some(Section::Prelude));
    assert_eq!(&prelude[error.span.unwrap().range()], "#nope");
    let prelude = "@a = nope";
    let error = rename(prelude, Code::Query("#issues $@a"));
    assert_eq!(error.kind, ErrorKind::Compile);
    assert_eq!(error.section, Some(Section::Prelude));
    assert_eq!(&prelude[error.span.unwrap().range()], "nope");
}

#[test]
fn removal_is_not_implemented_yet() {
    let error = compiler()
        .modify(
            "",
            Code::Query("#issues $title"),
            &Modification::remove(column("issues", "title")),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Modification);
    assert_eq!(
        error.message,
        "Removing what code refers to isn't implemented yet."
    );
}

// -------------------------------------------------------------------------------------------------
// JSON
// -------------------------------------------------------------------------------------------------

#[test]
fn targets_and_modifications_round_trip_through_json() {
    use crate::AnnotationValue;
    use serde_json::json;
    let cases = [
        (
            Target::schema(["archive", "main"]),
            json!({"kind": "schema", "schema": ["archive", "main"]}),
        ),
        (
            Target::table("issues"),
            json!({"kind": "table", "schema": [], "table": "issues"}),
        ),
        (
            column("orders", "total").in_schema(["sales"]),
            json!({"kind": "column", "schema": ["sales"], "table": "orders", "column": "total"}),
        ),
        (
            Target::constant("cutoff"),
            json!({"kind": "constant", "name": "cutoff"}),
        ),
        (
            Target::function("shout"),
            json!({"kind": "function", "name": "shout"}),
        ),
        (
            Target::computed_column("users", "age"),
            json!({"kind": "computed-column", "schema": [], "table": "users", "name": "age"}),
        ),
        (
            Target::custom_comparison("issues", "about"),
            json!({"kind": "custom-comparison", "schema": [], "table": "issues", "name": "about"}),
        ),
        (
            Target::table_definition("open"),
            json!({"kind": "table-definition", "name": "open"}),
        ),
    ];
    for (target, json) in &cases {
        assert_eq!(&serde_json::to_value(target).unwrap(), json);
        assert_eq!(
            &serde_json::from_value::<Target>(json.clone()).unwrap(),
            target
        );
    }
    // A schema that's left out is the current schema, and other keys are ignored: a dependency
    // of an analysis is a target.
    assert_eq!(
        serde_json::from_value::<Target>(json!({"kind": "table", "table": "issues"})).unwrap(),
        Target::table("issues")
    );
    assert_eq!(
        serde_json::from_value::<Target>(
            json!({"kind": "constant", "name": "cutoff", "definedIn": "prelude"})
        )
        .unwrap(),
        Target::constant("cutoff")
    );
    assert!(serde_json::from_value::<Target>(json!({"kind": "nope"})).is_err());
    assert!(serde_json::from_value::<Target>(json!({"kind": "column", "table": "t"})).is_err());

    // (Without its `preserve_order` feature, `serde_json` keeps the keys of a `Value` in
    // alphabetical order, so that's the order they're in here.)
    let width = AnnotationValue::Object(vec![
        (
            "tags".to_string(),
            AnnotationValue::Array(vec![
                AnnotationValue::String("a b".to_string()),
                AnnotationValue::Bool(true),
            ]),
        ),
        (
            "width".to_string(),
            AnnotationValue::Number("100".to_string()),
        ),
    ]);
    let cases = [
        (
            Modification::rename(Target::table("issues"), "tickets"),
            json!({
                "kind": "rename",
                "target": {"kind": "table", "schema": [], "table": "issues"},
                "name": "tickets"
            }),
        ),
        (
            Modification::remove(Target::constant("cutoff")),
            json!({"kind": "remove", "target": {"kind": "constant", "name": "cutoff"}}),
        ),
        (
            Modification::set_query_annotation(Some(width.clone())),
            json!({
                "kind": "set-query-annotation",
                "annotation": {"width": 100, "tags": ["a b", true]}
            }),
        ),
        (
            Modification::set_query_annotation(None),
            json!({"kind": "set-query-annotation", "annotation": null}),
        ),
        (
            Modification::set_column_annotation(2, Some(width)),
            json!({
                "kind": "set-column-annotation",
                "column": 2,
                "annotation": {"width": 100, "tags": ["a b", true]}
            }),
        ),
        (
            Modification::set_column_annotation(0, None),
            json!({"kind": "set-column-annotation", "column": 0, "annotation": null}),
        ),
    ];
    for (modification, json) in &cases {
        assert_eq!(&serde_json::to_value(modification).unwrap(), json);
        assert_eq!(
            &serde_json::from_value::<Modification>(json.clone()).unwrap(),
            modification
        );
    }
    // An annotation that's left out is none.
    assert_eq!(
        serde_json::from_value::<Modification>(
            json!({"kind": "set-column-annotation", "column": 1})
        )
        .unwrap(),
        Modification::set_column_annotation(1, None)
    );

    for (outcome, text) in [
        (
            ModOutcome::Modified("#tickets $id".to_string()),
            r##"{"modified":true,"code":"#tickets $id"}"##,
        ),
        (ModOutcome::Unchanged, r#"{"modified":false}"#),
    ] {
        assert_eq!(serde_json::to_string(&outcome).unwrap(), text);
        assert_eq!(serde_json::from_str::<ModOutcome>(text).unwrap(), outcome);
    }
    assert!(serde_json::from_str::<ModOutcome>(r#"{"modified":true}"#).is_err());
}
