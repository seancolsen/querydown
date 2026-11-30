//! Tests setting annotations ([`Modification::SetQueryAnnotation`] and
//! [`Modification::SetColumnAnnotation`]).

use super::corpus_loader::build_options;
use super::get_test_resource;
use crate::ast::TableName;
use crate::options::IdentifierResolution;
use crate::{AnnotationValue, Code, Compiler, Error, ErrorKind, ModOutcome, Modification};

fn compiler() -> Compiler {
    let options = build_options(IdentifierResolution::Flexible, "postgres");
    Compiler::new(&get_test_resource("issue_schema.json"), options).unwrap()
}

/// An annotation's value, from its JSON.
fn value(json: &str) -> AnnotationValue {
    serde_json::from_str(json).unwrap()
}

fn annotations_json(annotations: &[Option<AnnotationValue>]) -> String {
    serde_json::to_string(annotations).unwrap()
}

/// Makes `modification` to the query `code`, and checks that the result compiles to the same SQL
/// as the code.
#[track_caller]
fn modify(code: &str, modification: &Modification) -> Result<ModOutcome, Error> {
    let compiler = compiler();
    let outcome = compiler.modify("", Code::Query(code), modification)?;
    if let ModOutcome::Modified(new) = &outcome {
        let before = compiler.compile(code.to_string()).unwrap();
        let after = compiler
            .compile(new.clone())
            .unwrap_or_else(|error| panic!("{}", error.render(new)));
        assert_eq!(before.sql, after.sql, "the query changed: {new}");
    }
    Ok(outcome)
}

/// The code that setting the annotation of the column at `column` to `json` gives (or removing
/// it, for `None`).
#[track_caller]
fn set_column(code: &str, column: usize, json: Option<&str>) -> String {
    let modification = Modification::set_column_annotation(column, json.map(value));
    match modify(code, &modification) {
        Ok(ModOutcome::Modified(new)) => {
            // The result has the annotation, and the other columns have theirs.
            let compiler = compiler();
            let mut expected = compiler
                .compile(code.to_string())
                .unwrap()
                .column_annotations;
            expected[column] = json.map(value);
            let found = compiler.compile(new.clone()).unwrap().column_annotations;
            assert_eq!(
                annotations_json(&found),
                annotations_json(&expected),
                "in: {new}"
            );
            new
        }
        Ok(ModOutcome::Unchanged) => panic!("the code is unchanged: {code}"),
        Err(error) => panic!("{}", error.render(code)),
    }
}

#[track_caller]
fn set_query(code: &str, json: Option<&str>) -> String {
    let modification = Modification::set_query_annotation(json.map(value));
    match modify(code, &modification) {
        Ok(ModOutcome::Modified(new)) => {
            let found = compiler().compile(new.clone()).unwrap().query_annotation;
            assert_eq!(found, json.map(value), "in: {new}");
            new
        }
        Ok(ModOutcome::Unchanged) => panic!("the code is unchanged: {code}"),
        Err(error) => panic!("{}", error.render(code)),
    }
}

#[track_caller]
fn assert_unchanged(code: &str, modification: Modification) {
    match modify(code, &modification) {
        Ok(outcome) => assert_eq!(outcome, ModOutcome::Unchanged),
        Err(error) => panic!("{}", error.render(code)),
    }
}

#[track_caller]
fn refused(code: Code, modification: Modification) -> String {
    match compiler().modify("", code, &modification) {
        Ok(outcome) => panic!("the modification is made: {outcome:?}"),
        Err(error) => {
            assert_eq!(error.kind, ErrorKind::Modification, "{}", error.message);
            error.message
        }
    }
}

const WIDTH: Option<&str> = Some(r#"{"width":100}"#);

// -------------------------------------------------------------------------------------------------
// A query's annotation
// -------------------------------------------------------------------------------------------------

#[test]
fn a_query_annotation_is_added_on_a_line_of_its_own() {
    assert_eq!(
        set_query("#issues $title", Some(r#"{"saved":true}"#)),
        "#issues $title\n\\\\\\{saved:@true}"
    );
    // After a comment that ends the code, and before the whitespace that does.
    assert_eq!(
        set_query(
            "#issues\n  $title // the title\n\n",
            Some(r#"{"view":"board"}"#)
        ),
        "#issues\n  $title // the title\n\\\\\\{view:board}\n\n"
    );
}

#[test]
fn a_query_annotation_is_replaced_where_it_is() {
    assert_eq!(
        set_query(
            "#issues $title // t\n  \\\\\\{ saved : @true }  // why\n",
            Some(r#"{"saved":false,"n":2}"#)
        ),
        "#issues $title // t\n  \\\\\\{saved:@false n:2}  // why\n"
    );
    // The same value is no change, however it's written.
    assert_unchanged(
        "#issues $title \\\\\\{ saved : @true  n:2 }",
        Modification::set_query_annotation(Some(value(r#"{"saved":true,"n":2}"#))),
    );
}

#[test]
fn a_query_annotation_is_removed_with_its_line() {
    assert_eq!(
        set_query("#issues $title\n\\\\\\{saved:@true}\n", None),
        "#issues $title\n"
    );
    assert_eq!(
        set_query("#issues $title // t\n  \\\\\\{saved:@true}", None),
        "#issues $title // t"
    );
    assert_eq!(
        set_query("#issues $title \\\\\\{saved:@true} // why", None),
        "#issues $title // why"
    );
    // A query that has none has none to remove.
    assert_unchanged("#issues $title", Modification::set_query_annotation(None));
}

#[test]
fn an_annotation_holds_any_json_that_can_be_written() {
    let json = r#"{"name":"Open issues","tags":["a b","it's",true,null,-2.5],"nested":{"q":"say \"hi\"","empty":{}},"a key":1}"#;
    assert_eq!(
        set_query("#issues", Some(json)),
        "#issues\n\\\\\\{name:\"Open issues\" tags:[\"a b\" \"it's\" @true @null -2.5] \
         nested:{q:'say \"hi\"' empty:{}} \"a key\":1}"
    );
    assert_eq!(
        set_column("#issues $title", 0, Some(json)),
        "#issues $title @{name:\"Open issues\" tags:[\"a b\" \"it's\" @true @null -2.5] \
         nested:{q:'say \"hi\"' empty:{}} \"a key\":1}"
    );
    // Text within an annotation can't hold both kinds of quote.
    let message = refused(
        Code::Query("#issues"),
        Modification::set_query_annotation(Some(value(r#"{"q":"it's \"so\""}"#))),
    );
    assert!(
        message.starts_with("The annotation can't be written in Querydown"),
        "{message}"
    );
    // An annotation is an object.
    for json in ["[1]", "\"text\"", "1", "true", "null"] {
        let annotation: AnnotationValue = serde_json::from_str(json).unwrap();
        assert_eq!(
            refused(
                Code::Query("#issues"),
                Modification::set_query_annotation(Some(annotation.clone()))
            ),
            "The value of a query's annotation must be an object, like `{width:100}`."
        );
        assert_eq!(
            refused(
                Code::Query("#issues"),
                Modification::set_column_annotation(0, Some(annotation))
            ),
            "The value of a column's annotation must be an object, like `{width:100}`."
        );
    }
}

#[test]
fn only_a_whole_query_has_an_annotation_of_its_own() {
    let issues = TableName::new("issues");
    let set = || Modification::set_query_annotation(Some(value(r#"{"a":1}"#)));
    assert_eq!(
        refused(
            Code::Display {
                base_table: &issues,
                code: "$title"
            },
            set()
        ),
        "Only a whole query has an annotation of its own, and this code is result columns."
    );
    assert_eq!(
        refused(Code::Definitions("@a = 1"), set()),
        "Only a whole query has an annotation of its own, and this code is definitions."
    );
}

// -------------------------------------------------------------------------------------------------
// The annotation of a column that's written out
// -------------------------------------------------------------------------------------------------

#[test]
fn a_column_annotation_is_added_after_everything_else_in_the_column() {
    assert_eq!(
        set_column("#issues $id $title", 0, WIDTH),
        "#issues $id @{width:100} $title"
    );
    assert_eq!(
        set_column("#issues $id $title", 1, WIDTH),
        "#issues $id $title @{width:100}"
    );
    // After the alias and the flags, and before a comment.
    assert_eq!(
        set_column(
            "#issues\n  $id\n  $title|uppercase -> t \\sd // the title\n  $status",
            1,
            WIDTH
        ),
        "#issues\n  $id\n  $title|uppercase -> t \\sd @{width:100} // the title\n  $status"
    );
    // A column within a nesting group.
    assert_eq!(
        set_column("#issues $author.( $username $email ) $id", 1, WIDTH),
        "#issues $author.( $username $email @{width:100} ) $id"
    );
    // The last stage's columns are the result's.
    assert_eq!(
        set_column("#issues $id $title ~~~ $title $id", 0, WIDTH),
        "#issues $id $title ~~~ $title @{width:100} $id"
    );
}

#[test]
fn a_column_annotation_is_replaced_where_it_is() {
    assert_eq!(
        set_column(
            "#issues $id@{ width : 5 }  $title @{a:1} // t",
            0,
            Some(r#"{"width":100,"pinned":true}"#)
        ),
        "#issues $id@{width:100 pinned:@true}  $title @{a:1} // t"
    );
    // The same value is no change.
    assert_unchanged(
        "#issues $id @{ width : 100 } $title",
        Modification::set_column_annotation(0, WIDTH.map(value)),
    );
}

#[test]
fn a_column_annotation_is_removed_with_the_space_before_it() {
    assert_eq!(
        set_column("#issues $id @{width:5} $title @{a:1}", 0, None),
        "#issues $id $title @{a:1}"
    );
    assert_eq!(
        set_column("#issues $id @{width:5} $title @{a:1}", 1, None),
        "#issues $id @{width:5} $title"
    );
    assert_eq!(
        set_column("#issues $id@{width:5}$title", 0, None),
        "#issues $id $title"
    );
    assert_eq!(
        set_column("#issues $id // the id\n    @{width:5}\n  $title", 0, None),
        "#issues $id // the id\n  $title"
    );
    assert_eq!(
        set_column("#issues $id // the id\n    @{width:5} $title", 0, None),
        "#issues $id // the id\n    $title"
    );
    assert_unchanged(
        "#issues $id $title",
        Modification::set_column_annotation(1, None),
    );
}

// -------------------------------------------------------------------------------------------------
// The annotation of a column that a glob stands for
// -------------------------------------------------------------------------------------------------

#[test]
fn a_column_of_a_glob_is_annotated_by_an_adjustment() {
    // `$*` lists the columns of `issues`: id, title, description, and so on.
    assert_eq!(
        set_column("#issues $*", 1, WIDTH),
        "#issues $*(title @{width:100})"
    );
    assert_eq!(
        set_column("#issues $id $author.* // who\n", 2, WIDTH),
        "#issues $id $author.*(username @{width:100}) // who\n"
    );
    // After the adjustments that the glob has.
    assert_eq!(
        set_column("#issues $*(id \\h)", 0, WIDTH),
        "#issues $*(id \\h title @{width:100})"
    );
    assert_eq!(
        set_column("#issues $*( id \\h // not shown\n )", 0, WIDTH),
        "#issues $*( id \\h // not shown\n title @{width:100})"
    );
    assert_eq!(
        set_column("#issues $*()", 1, WIDTH),
        "#issues $*(title @{width:100})"
    );
    // A glob within a nesting group.
    assert_eq!(
        set_column("#issues $author.( $* ) $id", 1, WIDTH),
        "#issues $author.( $*(username @{width:100}) ) $id"
    );
    // A glob of the columns of the stage before.
    assert_eq!(
        set_column("#issues $id $title -> name ~~~ $*", 1, WIDTH),
        "#issues $id $title -> name ~~~ $*(name @{width:100})"
    );
}

#[test]
fn an_adjustment_of_a_glob_is_given_the_annotation() {
    // The column has an adjustment already.
    assert_eq!(
        set_column("#issues $*(title -> name \\s  id \\h)", 0, WIDTH),
        "#issues $*(title -> name \\s @{width:100}  id \\h)"
    );
    assert_eq!(
        set_column("#issues $*(title -> name @{ width:5 })", 1, WIDTH),
        "#issues $*(title -> name @{width:100})"
    );
    assert_unchanged(
        "#issues $*(title @{ width:100 })",
        Modification::set_column_annotation(1, WIDTH.map(value)),
    );
    // Removing the annotation leaves the adjustment.
    assert_eq!(
        set_column("#issues $*(title -> name @{width:5} id \\h)", 0, None),
        "#issues $*(title -> name id \\h)"
    );
    assert_eq!(
        set_column("#issues $*(title @{width:5})", 1, None),
        "#issues $*(title)"
    );
    assert_unchanged("#issues $*", Modification::set_column_annotation(1, None));
    // A column may have several adjustments. The last annotation is the one that counts, and
    // none is left when it's removed.
    assert_eq!(
        set_column(
            "#issues $*(title @{a:1} id \\h Title @{b:2} `title` \\s)",
            0,
            WIDTH
        ),
        "#issues $*(title @{a:1} id \\h Title @{width:100} `title` \\s)"
    );
    assert_eq!(
        set_column(
            "#issues $*(title @{a:1} id \\h Title @{b:2} `title` \\s)",
            0,
            None
        ),
        "#issues $*(title id \\h Title `title` \\s)"
    );
}

#[test]
fn a_column_whose_name_needs_backticks_is_named_with_them() {
    let options = build_options(IdentifierResolution::Flexible, "postgres");
    let compiler = Compiler::new(&get_test_resource("library_schema.json"), options).unwrap();
    let modification = Modification::set_column_annotation(4, WIDTH.map(value));
    assert_eq!(
        compiler.modify("", Code::Query("#checkouts $*"), &modification),
        Ok(ModOutcome::Modified(
            "#checkouts $*(`Due Date` @{width:100})".to_string()
        ))
    );
    assert_eq!(
        compiler.modify("", Code::Query("#checkouts"), &modification),
        Ok(ModOutcome::Modified(
            "#checkouts $*(`Due Date` @{width:100})".to_string()
        ))
    );
}

// -------------------------------------------------------------------------------------------------
// The annotation of a column of a query without result columns
// -------------------------------------------------------------------------------------------------

#[test]
fn a_query_without_result_columns_is_given_a_glob() {
    assert_eq!(
        set_column("#issues", 1, WIDTH),
        "#issues $*(title @{width:100})"
    );
    // After everything else in the query, and before a comment that follows it.
    assert_eq!(
        set_column("#issues\n  status:open // not done\n", 1, WIDTH),
        "#issues\n  status:open $*(title @{width:100}) // not done\n"
    );
    assert_eq!(
        set_column(
            "#issues status:open \\\\created_at \\d\n\\\\\\{saved:@true}",
            0,
            WIDTH
        ),
        "#issues status:open \\\\created_at \\d $*(id @{width:100})\n\\\\\\{saved:@true}"
    );
    assert_eq!(
        set_column(
            "#issues \\\\project.( \\\\name \\\\id ) // sorted",
            0,
            WIDTH
        ),
        "#issues \\\\project.( \\\\name \\\\id ) $*(id @{width:100}) // sorted"
    );
    // A stage of a pipeline that has nothing in it.
    assert_eq!(
        set_column("#issues $id $title ~~~ // all of it", 1, WIDTH),
        "#issues $id $title ~~~ // all of it\n$*(title @{width:100})"
    );
    assert_eq!(
        set_column("#issues $id $title ~~~\n\\\\\\{saved:@true}", 1, WIDTH),
        "#issues $id $title ~~~\n$*(title @{width:100})\n\\\\\\{saved:@true}"
    );
    assert_eq!(
        set_column("#issues $id $title ~~~ id:>3 // some", 1, WIDTH),
        "#issues $id $title ~~~ id:>3 $*(title @{width:100}) // some"
    );
    // There's no annotation to remove.
    assert_unchanged("#issues", Modification::set_column_annotation(1, None));
    // A query without result columns shows the columns of its table as they are, where `$*`
    // shows the computed columns that take their place. Then the annotation would come at the
    // cost of other columns.
    let message = refused(
        Code::Query("#users.email = @null\n#users"),
        Modification::set_column_annotation(1, WIDTH.map(value)),
    );
    assert!(
        message
            .starts_with("The column can't be annotated, because the query has no result columns"),
        "{message}"
    );
}

// -------------------------------------------------------------------------------------------------
// Unions
// -------------------------------------------------------------------------------------------------

#[test]
fn a_column_of_a_union_is_annotated_in_its_first_query() {
    assert_eq!(
        set_column("#projects $id $name +++ #products $id $name", 1, WIDTH),
        "#projects $id $name @{width:100} +++ #products $id $name"
    );
    // The last query's annotation is the one that counts, so the others lose theirs.
    assert_eq!(
        set_column(
            "#projects $id $name @{a:1} +++ #products $id @{b:2} $name @{a:2} +++ #clients $id $name @{a:3}",
            1,
            WIDTH
        ),
        "#projects $id $name @{width:100} +++ #products $id @{b:2} $name +++ #clients $id $name"
    );
    assert_eq!(
        set_column(
            "#projects $id $name @{a:1} +++ #products $id $name @{a:2}",
            1,
            None
        ),
        "#projects $id $name +++ #products $id $name"
    );
    // Each query of the union comes by the column in its own way.
    assert_eq!(
        set_column("#projects +++ #projects $* +++ #projects $id $name $product $is_active $is_pro_bono", 1, WIDTH),
        "#projects $*(name @{width:100}) +++ #projects $* +++ #projects $id $name $product $is_active $is_pro_bono"
    );
    assert_eq!(
        set_column("#teams // all\n+++ #labels $*(name @{a:1})", 1, WIDTH),
        "#teams $*(name @{width:100}) // all\n+++ #labels $*(name)"
    );
}

// -------------------------------------------------------------------------------------------------
// Sections, and what can't be annotated
// -------------------------------------------------------------------------------------------------

#[test]
fn the_result_columns_of_a_query_are_annotated_on_their_own() {
    let compiler = compiler();
    let issues = TableName::new("issues");
    let set = |code: &str, column: usize, json: Option<&str>| {
        let display = Code::Display {
            base_table: &issues,
            code,
        };
        let modification = Modification::set_column_annotation(column, json.map(value));
        compiler.modify("", display, &modification).unwrap()
    };
    assert_eq!(
        set("$id $title -> t", 1, WIDTH),
        ModOutcome::Modified("$id $title -> t @{width:100}".to_string())
    );
    assert_eq!(
        set("$id $author.*", 2, WIDTH),
        ModOutcome::Modified("$id $author.*(username @{width:100})".to_string())
    );
    assert_eq!(set("$id @{width:100}", 0, WIDTH), ModOutcome::Unchanged);
    assert_eq!(
        set("$id @{width:100}", 0, None),
        ModOutcome::Modified("$id".to_string())
    );
    // Without result columns, the query shows every column of its table.
    assert_eq!(
        set("", 1, WIDTH),
        ModOutcome::Modified("$*(title @{width:100})".to_string())
    );
    assert_eq!(
        set("  // everything\n", 1, WIDTH),
        ModOutcome::Modified("  // everything\n$*(title @{width:100})\n".to_string())
    );
}

#[test]
fn a_column_that_is_not_there_cannot_be_annotated() {
    let set = || Modification::set_column_annotation(2, WIDTH.map(value));
    assert_eq!(
        refused(Code::Query("#issues $id $title"), set()),
        "The result has 2 columns, so there is no column 2 to annotate (the first is column 0)."
    );
    let issues = TableName::new("issues");
    assert_eq!(
        refused(
            Code::Conditions {
                base_table: &issues,
                code: "status:open"
            },
            set()
        ),
        "Only a whole query, or its result columns, has columns to annotate, and this code is \
         conditions."
    );
    assert_eq!(
        refused(
            Code::Sorting {
                base_table: &issues,
                code: "\\\\id"
            },
            set()
        ),
        "Only a whole query, or its result columns, has columns to annotate, and this code is \
         sorting."
    );
    assert_eq!(
        refused(Code::Definitions("@a = 1"), set()),
        "Only a whole query, or its result columns, has columns to annotate, and this code is \
         definitions."
    );
    // Code that doesn't compile can't be modified.
    let error = compiler()
        .modify("", Code::Query("#issues $nope"), &set())
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Compile);
}

#[test]
fn annotations_are_set_in_code_that_has_a_prelude() {
    let compiler = compiler();
    let prelude = "#users.age = birth_date|age|years\n#open = #( #issues status:open $id $title )";
    let set = |code: &str, column: usize| {
        let modification = Modification::set_column_annotation(column, WIDTH.map(value));
        compiler.modify(prelude, Code::Query(code), &modification)
    };
    assert_eq!(
        set("#users $username $age", 1),
        Ok(ModOutcome::Modified(
            "#users $username $age @{width:100}".to_string()
        ))
    );
    // The columns of a user-defined table of the prelude.
    assert_eq!(
        set("#open", 1),
        Ok(ModOutcome::Modified(
            "#open $*(title @{width:100})".to_string()
        ))
    );
    let open = TableName::new("open");
    let display = Code::Display {
        base_table: &open,
        code: "$*",
    };
    assert_eq!(
        compiler.modify(
            prelude,
            display,
            &Modification::set_column_annotation(0, WIDTH.map(value))
        ),
        Ok(ModOutcome::Modified("$*(id @{width:100})".to_string()))
    );
}
