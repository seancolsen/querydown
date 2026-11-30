//! Tests the analysis of code ([`crate::analysis`]): what it depends on, what the columns of its
//! result are, and what a modification would do to it.

use serde_json::{json, Value};

use super::corpus_loader::build_options;
use super::get_test_resource;
use crate::analysis::{AnalysisRequest, DefinedIn, DryRunOutcome};
use crate::ast::TableName;
use crate::options::IdentifierResolution;
use crate::{Code, Compiler, ErrorKind, Modification, Section, Target};

fn compiler() -> Compiler {
    let options = build_options(IdentifierResolution::Flexible, "postgres");
    Compiler::new(&get_test_resource("issue_schema.json"), options).unwrap()
}

fn everything() -> AnalysisRequest {
    AnalysisRequest::new().with_dependencies().with_columns()
}

/// The analysis of `code` with `prelude`, as JSON.
#[track_caller]
fn analyzed(prelude: &str, code: Code, request: &AnalysisRequest) -> Value {
    match compiler().analyze(prelude, code, request) {
        Ok(analysis) => serde_json::to_value(&analysis).unwrap(),
        Err(error) => panic!("{}", error.render(code.text())),
    }
}

/// How a dependency is written here: `kind schema/table.name`, and where it's defined.
fn describe(dependency: &Value) -> String {
    let text = |key: &str| dependency[key].as_str().unwrap_or_default().to_string();
    let mut path = String::new();
    if let Some(schema) = dependency["schema"].as_array() {
        for name in schema {
            path.push_str(&format!("/{}", name.as_str().unwrap()));
        }
        if !schema.is_empty() && dependency["kind"] != "schema" {
            path.push('/');
        }
    }
    path.push_str(&text("table"));
    let name = match dependency["kind"].as_str().unwrap() {
        "column" => text("column"),
        _ => text("name"),
    };
    if !name.is_empty() {
        if !path.is_empty() {
            path.push('.');
        }
        path.push_str(&name);
    }
    let mut described = format!("{} {path}", text("kind"));
    if let Some(defined_in) = dependency["definedIn"].as_str() {
        described.push_str(&format!(" ({defined_in})"));
    }
    described
}

/// The dependencies of `code` with `prelude`, each as [`describe`] writes it.
#[track_caller]
fn dependencies_of(prelude: &str, code: Code) -> Vec<String> {
    let request = AnalysisRequest::new().with_dependencies();
    let analysis = analyzed(prelude, code, &request);
    let dependencies = analysis["dependencies"].as_array().unwrap();
    dependencies.iter().map(describe).collect()
}

#[track_caller]
fn dependencies(code: &str) -> Vec<String> {
    dependencies_of("", Code::Query(code))
}

/// The columns of the result of the query `code`, each as `expression: kind (name), lineage`
/// and then ` -> alias` if it has one. A lineage is `none`, or its column followed by the
/// functions applied to it: `|` before a scalar function, `%` before an aggregate function, and
/// `%%` before a window function.
#[track_caller]
fn columns_of(prelude: &str, code: Code) -> Vec<String> {
    let request = AnalysisRequest::new().with_columns();
    let analysis = analyzed(prelude, code, &request);
    let columns = analysis["columns"].as_array().unwrap();
    columns
        .iter()
        .map(|column| {
            let lineage = match &column["lineage"] {
                Value::Null => "none".to_string(),
                lineage => {
                    let mut text = String::new();
                    for name in lineage["schema"].as_array().unwrap() {
                        text.push_str(&format!("/{}", name.as_str().unwrap()));
                    }
                    if !text.is_empty() {
                        text.push('/');
                    }
                    text.push_str(&format!(
                        "{}.{}",
                        lineage["table"].as_str().unwrap(),
                        lineage["column"].as_str().unwrap()
                    ));
                    for function in lineage["functions"].as_array().unwrap() {
                        let sigil = match function["cardinality"].as_str().unwrap() {
                            "scalar" => "|",
                            "aggregate" => "%",
                            "window" => "%%",
                            other => panic!("unknown cardinality {other}"),
                        };
                        text.push_str(sigil);
                        text.push_str(function["name"].as_str().unwrap());
                    }
                    text
                }
            };
            let type_name = match column["type"]["name"].as_str() {
                Some(name) => format!(" ({name})"),
                None => String::new(),
            };
            let alias = match column["alias"].as_str() {
                Some(alias) => format!(" -> {alias}"),
                None => String::new(),
            };
            format!(
                "{}: {}{type_name}, {lineage}{alias}",
                column["expression"].as_str().unwrap(),
                column["type"]["kind"].as_str().unwrap(),
            )
        })
        .collect()
}

#[track_caller]
fn columns(code: &str) -> Vec<String> {
    columns_of("", Code::Query(code))
}

// -------------------------------------------------------------------------------------------------
// The JSON
// -------------------------------------------------------------------------------------------------

#[test]
fn an_analysis_serializes_to_the_documented_json() {
    let prelude = "@cutoff = 1m\n@@shout = @s => @s|uppercase\n\
                   #users.age = birth_date|age|years\n\
                   #issues.about:@x = [title:@x description:@x]\n\
                   #open_issues = #( #issues status:open )";
    let code = "@mine = 7\n\
                #recent = #( #open_issues id:>100 )\n\
                #issues about:crash author:@mine\n  \
                $#comments{created_at:<@cutoff}.user.username%list\n  \
                $title|shout -> heading\n  \
                $author.age\n  \
                $project.product.client.#/billing/invoices.amount%sum";
    let request = everything()
        .with_dry_run(Modification::rename(
            Target::column("issues", "title"),
            "name",
        ))
        .with_dry_run(Modification::rename(
            Target::column("issues", "due_date"),
            "due",
        ))
        .with_dry_run(Modification::rename(
            Target::column("issues", "title"),
            "status",
        ));
    let analysis = analyzed(prelude, Code::Query(code), &request);
    assert_eq!(
        analysis,
        json!({
            "dependencies": [
                {"kind": "schema", "schema": ["billing"]},
                {"kind": "table", "schema": [], "table": "clients"},
                {"kind": "table", "schema": [], "table": "comments"},
                {"kind": "table", "schema": [], "table": "issues"},
                {"kind": "table", "schema": [], "table": "products"},
                {"kind": "table", "schema": [], "table": "projects"},
                {"kind": "table", "schema": [], "table": "users"},
                {"kind": "table", "schema": ["billing"], "table": "invoices"},
                {"kind": "column", "schema": [], "table": "clients", "column": "id"},
                {"kind": "column", "schema": [], "table": "comments", "column": "created_at"},
                {"kind": "column", "schema": [], "table": "comments", "column": "issue"},
                {"kind": "column", "schema": [], "table": "comments", "column": "user"},
                {"kind": "column", "schema": [], "table": "issues", "column": "author"},
                {"kind": "column", "schema": [], "table": "issues", "column": "description"},
                {"kind": "column", "schema": [], "table": "issues", "column": "id"},
                {"kind": "column", "schema": [], "table": "issues", "column": "project"},
                {"kind": "column", "schema": [], "table": "issues", "column": "status"},
                {"kind": "column", "schema": [], "table": "issues", "column": "title"},
                {"kind": "column", "schema": [], "table": "products", "column": "client"},
                {"kind": "column", "schema": [], "table": "products", "column": "id"},
                {"kind": "column", "schema": [], "table": "projects", "column": "id"},
                {"kind": "column", "schema": [], "table": "projects", "column": "product"},
                {"kind": "column", "schema": [], "table": "users", "column": "birth_date"},
                {"kind": "column", "schema": [], "table": "users", "column": "id"},
                {"kind": "column", "schema": [], "table": "users", "column": "username"},
                {"kind": "column", "schema": ["billing"], "table": "invoices", "column": "amount"},
                {"kind": "column", "schema": ["billing"], "table": "invoices", "column": "client"},
                {"kind": "constant", "name": "cutoff", "definedIn": "prelude"},
                {"kind": "constant", "name": "mine", "definedIn": "code"},
                {"kind": "function", "name": "shout", "definedIn": "prelude"},
                {"kind": "computed-column", "schema": [], "table": "users", "name": "age",
                 "definedIn": "prelude"},
                {"kind": "custom-comparison", "schema": [], "table": "issues", "name": "about",
                 "definedIn": "prelude"},
                {"kind": "table-definition", "name": "open_issues", "definedIn": "prelude"}
            ],
            "columns": [
                {
                    "type": {"kind": "array", "name": null},
                    "alias": null,
                    "lineage": {
                        "schema": [], "table": "users", "column": "username",
                        "functions": [{"cardinality": "aggregate", "name": "list"}]
                    },
                    "expression": "#comments{created_at:<@cutoff}.user.username%list"
                },
                {
                    "type": {"kind": "text", "name": null},
                    "alias": "heading",
                    "lineage": {
                        "schema": [], "table": "issues", "column": "title",
                        "functions": [{"cardinality": "scalar", "name": "uppercase"}]
                    },
                    "expression": "title|shout"
                },
                {
                    "type": {"kind": "number", "name": null},
                    "alias": null,
                    "lineage": {
                        "schema": [], "table": "users", "column": "birth_date",
                        "functions": [
                            {"cardinality": "scalar", "name": "age"},
                            {"cardinality": "scalar", "name": "years"}
                        ]
                    },
                    "expression": "author.age"
                },
                {
                    "type": {"kind": "number", "name": null},
                    "alias": null,
                    "lineage": {
                        "schema": ["billing"], "table": "invoices", "column": "amount",
                        "functions": [{"cardinality": "aggregate", "name": "sum"}]
                    },
                    "expression": "project.product.client.#/billing/invoices.amount%sum"
                }
            ],
            "dryRuns": [
                {"outcome": "modified"},
                {"outcome": "unchanged"},
                {"outcome": "error", "error": {
                    "kind": "modification",
                    "message": "The name `status` is taken: it's the name of another column of \
                                the table `issues`.",
                    "span": null,
                    "section": null,
                    "labels": [],
                    "expected": [],
                    "found": null,
                    "hint": null
                }}
            ]
        })
    );
}

#[test]
fn an_analysis_has_only_what_was_asked_for() {
    let code = Code::Query("#issues $title");
    assert_eq!(analyzed("", code, &AnalysisRequest::new()), json!({}));
    assert_eq!(
        analyzed("", code, &AnalysisRequest::new().with_dependencies()),
        json!({"dependencies": [
            {"kind": "table", "schema": [], "table": "issues"},
            {"kind": "column", "schema": [], "table": "issues", "column": "title"}
        ]})
    );
    let columns = analyzed("", code, &AnalysisRequest::new().with_columns());
    assert_eq!(
        columns,
        json!({"columns": [{
            "type": {"kind": "text", "name": "text"},
            "alias": null,
            "lineage": {"schema": [], "table": "issues", "column": "title", "functions": []},
            "expression": "title"
        }]})
    );
    let rename = Modification::rename(Target::table("issues"), "tickets");
    assert_eq!(
        analyzed("", code, &AnalysisRequest::new().with_dry_run(rename)),
        json!({"dryRuns": [{"outcome": "modified"}]})
    );
    // In Rust, each part is an `Option`.
    let analysis = compiler()
        .analyze("", code, &AnalysisRequest::new().with_columns())
        .unwrap();
    assert!(analysis.dependencies.is_none() && analysis.dry_runs.is_none());
    assert_eq!(analysis.columns.unwrap().len(), 1);
}

#[test]
fn a_request_is_read_from_json() {
    let request: AnalysisRequest = serde_json::from_value(json!({})).unwrap();
    assert_eq!(request, AnalysisRequest::new());
    let request: AnalysisRequest = serde_json::from_value(json!({
        "dependencies": true,
        "columns": true,
        "dryRuns": [
            {"kind": "rename", "target": {"kind": "table", "table": "issues"}, "name": "tickets"},
            {"kind": "set-column-annotation", "column": 0, "annotation": {"width": 100}}
        ]
    }))
    .unwrap();
    assert!(request.dependencies && request.columns);
    assert_eq!(
        request.dry_runs[0],
        Modification::rename(Target::table("issues"), "tickets")
    );
    assert_eq!(request.dry_runs.len(), 2);
    assert_eq!(
        serde_json::from_value::<AnalysisRequest>(serde_json::to_value(&request).unwrap()).unwrap(),
        request
    );
}

#[test]
fn a_dependency_can_be_given_back_as_a_target() {
    let prelude = "@cutoff = 3";
    let code = Code::Query("#issues id:>@cutoff $title");
    let compiler = compiler();
    let analysis = compiler
        .analyze(prelude, code, &AnalysisRequest::new().with_dependencies())
        .unwrap();
    let dependencies = analysis.dependencies.unwrap();
    let constant = dependencies.last().unwrap();
    assert_eq!(constant.target, Target::constant("cutoff"));
    assert_eq!(constant.defined_in, Some(DefinedIn::Prelude));
    assert_eq!(dependencies[0].defined_in, None);
    // As JSON, it's a target with one more key, which reading a target ignores.
    let json = serde_json::to_value(constant).unwrap();
    assert_eq!(
        json,
        json!({"kind": "constant", "name": "cutoff", "definedIn": "prelude"})
    );
    let target: Target = serde_json::from_value(json).unwrap();
    let outcome = compiler
        .modify(prelude, code, &Modification::rename(target, "limit"))
        .unwrap();
    assert_eq!(outcome.code(), Some("#issues id:>@limit $title"));
}

// -------------------------------------------------------------------------------------------------
// Dependencies
// -------------------------------------------------------------------------------------------------

#[test]
fn code_depends_on_what_it_names() {
    assert_eq!(
        dependencies("#issues status:open \\\\created_at $title"),
        [
            "table issues",
            "column issues.created_at",
            "column issues.status",
            "column issues.title"
        ]
    );
    // Once, however often and however it names it.
    assert_eq!(
        dependencies("#Issues `Title`:a title:b $TITLE"),
        ["table issues", "column issues.title"]
    );
    // A query without result columns shows every column, but names none.
    assert_eq!(dependencies("#issues"), ["table issues"]);
    assert_eq!(dependencies("#issues $*"), ["table issues"]);
}

#[test]
fn code_depends_on_the_columns_that_link_its_tables() {
    // `author` links to `users.id`.
    assert_eq!(
        dependencies("#issues $author.username"),
        [
            "table issues",
            "table users",
            "column issues.author",
            "column users.id",
            "column users.username"
        ]
    );
    // A column that links to another table, but isn't followed there.
    assert_eq!(
        dependencies("#issues $author"),
        ["table issues", "column issues.author"]
    );
    // `#comments` are the comments whose `issue` is the issue's `id`.
    assert_eq!(
        dependencies("#issues $#comments"),
        [
            "table comments",
            "table issues",
            "column comments.issue",
            "column issues.id"
        ]
    );
    // The labels of an issue are found through the table that pairs them.
    assert_eq!(
        dependencies("#issues $#labels.name%list"),
        [
            "table issue_labels",
            "table issues",
            "table labels",
            "column issue_labels.issue",
            "column issue_labels.label",
            "column issues.id",
            "column labels.id",
            "column labels.name"
        ]
    );
}

#[test]
fn a_table_of_another_schema_comes_with_its_schemas() {
    assert_eq!(
        dependencies("#/billing/invoices $amount $client.name"),
        [
            "schema /billing",
            "table clients",
            "table /billing/invoices",
            "column clients.id",
            "column clients.name",
            "column /billing/invoices.amount",
            "column /billing/invoices.client"
        ]
    );
}

#[test]
fn code_depends_on_the_definitions_it_uses_and_on_what_they_use() {
    let prelude = "@cutoff = 30\n@unused = #( #teams $%count )\n\
                   @@shout = @s => @s|uppercase\n@@quiet = @s => @s|lowercase\n\
                   #users.age = birth_date|age|years\n#users.initial = username|shout\n\
                   #projects.big:@x = #issues.id%count:>@x\n\
                   #open = #( #issues status:open $id $author )\n\
                   #closed = #( #issues status:closed )";
    // The definitions of the prelude that the code uses, and what they refer to.
    assert_eq!(
        dependencies_of(prelude, Code::Query("#users age:>@cutoff $initial")),
        [
            "table users",
            "column users.birth_date",
            "column users.username",
            "constant cutoff (prelude)",
            "function shout (prelude)",
            "computed-column users.age (prelude)",
            "computed-column users.initial (prelude)"
        ]
    );
    assert_eq!(
        dependencies_of(prelude, Code::Query("#projects big:3")),
        [
            "table issues",
            "table projects",
            "column issues.id",
            "column issues.project",
            "column projects.id",
            "custom-comparison projects.big (prelude)"
        ]
    );
    assert_eq!(
        dependencies_of(prelude, Code::Query("#open $author")),
        [
            "table issues",
            "column issues.author",
            "column issues.id",
            "column issues.status",
            "table-definition open (prelude)"
        ]
    );
    // The code's own definitions count, whether or not anything uses them: they're part of the
    // code.
    assert_eq!(
        dependencies_of(
            prelude,
            Code::Query("@mine = @cutoff\n#teams.size = #users.id%count\n#issues id:@mine")
        ),
        [
            "table issues",
            "table teams",
            "table users",
            "column issues.id",
            "column teams.id",
            "column users.id",
            "column users.team",
            "constant cutoff (prelude)",
            "constant mine (code)"
        ]
    );
}

#[test]
fn a_definition_of_the_code_hides_the_one_of_the_prelude() {
    let prelude = "@cutoff = #( #teams $%count )\n#users.age = birth_date|age|years";
    assert_eq!(
        dependencies_of(
            prelude,
            Code::Query("@cutoff = 7\n#users.age = 1\n#users age:>@cutoff")
        ),
        [
            "table users",
            "constant cutoff (code)",
            "computed-column users.age (code)"
        ]
    );
}

#[test]
fn a_definition_within_a_subquery_is_not_a_dependency() {
    assert_eq!(
        dependencies("@n = #( @x = 3 #comments id:>@x $%count )\n#issues id:@n"),
        [
            "table comments",
            "table issues",
            "column comments.id",
            "column issues.id",
            "constant n (code)"
        ]
    );
    // Nor is a built-in.
    assert_eq!(
        dependencies("#issues created_at:<@now $title|uppercase $%count"),
        [
            "table issues",
            "column issues.created_at",
            "column issues.title"
        ]
    );
}

#[test]
fn a_section_depends_on_its_base_table() {
    let issues = TableName::new("issues");
    assert_eq!(
        dependencies_of(
            "",
            Code::Conditions {
                base_table: &issues,
                code: "status:open"
            }
        ),
        ["table issues", "column issues.status"]
    );
    assert_eq!(
        dependencies_of(
            "",
            Code::Sorting {
                base_table: &issues,
                code: ""
            }
        ),
        ["table issues"]
    );
    // Its base table may be a user-defined table of the prelude.
    let open = TableName::new("open");
    assert_eq!(
        dependencies_of(
            "#open = #( #issues status:open $id $title )",
            Code::Display {
                base_table: &open,
                code: "$title"
            }
        ),
        [
            "table issues",
            "column issues.id",
            "column issues.status",
            "column issues.title",
            "table-definition open (prelude)"
        ]
    );
}

#[test]
fn definitions_depend_on_what_they_refer_to() {
    let code = "@cutoff = 30\n#users.age = birth_date|age|years\n\
                #issues.author_age = author.age\n\
                #open = #( #issues status:open $author.username )";
    assert_eq!(
        dependencies_of("", Code::Definitions(code)),
        [
            "table issues",
            "table users",
            "column issues.author",
            "column issues.status",
            "column users.birth_date",
            "column users.id",
            "column users.username",
            "computed-column users.age (code)"
        ]
    );
    // They have no result.
    let analysis = analyzed("", Code::Definitions(code), &everything());
    assert_eq!(analysis["columns"], json!([]));
}

// -------------------------------------------------------------------------------------------------
// Columns
// -------------------------------------------------------------------------------------------------

#[test]
fn each_column_of_the_result_is_described() {
    assert_eq!(
        columns(
            "#issues $id $title -> name $created_at $author.last_seen $author.username|uppercase \
             $#comments.created_at%max -> latest $#comments $id + 1 $^f\"#{id}\""
        ),
        [
            "id: number (integer), issues.id",
            "title: text (text), issues.title -> name",
            "created_at: time (timestamp), issues.created_at",
            "author.last_seen: time (timestamptz), users.last_seen",
            "author.username|uppercase: text, users.username|uppercase",
            "#comments.created_at%max: time, comments.created_at%max -> latest",
            "#comments: number, none",
            "id+1: number, none",
            "^f\"#{id}\": text, none"
        ]
    );
    // A count keeps its type through the stages of a pipeline.
    assert_eq!(
        columns("#issues $id $#comments -> n ~~~ $n"),
        ["n: number, none"]
    );
    assert_eq!(
        columns("#users $birth_date $preferences $team $%%(team\\p id\\s)%row_number"),
        [
            "birth_date: date (date), users.birth_date",
            "preferences: json (json), users.preferences",
            "team: number (integer), users.team",
            "%%(team\\p id\\s)%row_number: number, none"
        ]
    );
}

#[test]
fn the_columns_that_a_glob_stands_for_are_listed_one_by_one() {
    assert_eq!(
        columns("#teams $* $name|uppercase -> loud"),
        [
            "id: number (integer), teams.id",
            "name: text (text), teams.name",
            "name|uppercase: text, teams.name|uppercase -> loud"
        ]
    );
    assert_eq!(
        columns("#issues $id $project.*(id \\h  name -> project)"),
        [
            "id: number (integer), issues.id",
            "project.name: text (text), projects.name -> project",
            "project.product: number (integer), projects.product",
            "project.is_active: boolean (boolean), projects.is_active",
            "project.is_pro_bono: boolean (boolean), projects.is_pro_bono"
        ]
    );
    // A query without result columns shows every column of its table.
    assert_eq!(
        columns("#labels name:bug"),
        [
            "id: number (integer), labels.id",
            "name: text (text), labels.name"
        ]
    );
    // A nesting group is the columns in it.
    assert_eq!(
        columns("#issues $author.( $username $team.( $name ) )"),
        [
            "author.username: text (text), users.username",
            "author.team.name: text (text), teams.name"
        ]
    );
}

#[test]
fn columns_are_followed_through_stages_definitions_and_unions() {
    // The last stage's columns are the result's, and they come from the stages before.
    assert_eq!(
        columns("#issues $title|lowercase -> t $author.username ~~~ $t|uppercase $username"),
        [
            "t|uppercase: text, issues.title|lowercase|uppercase",
            "username: text (text), users.username"
        ]
    );
    // Through the definitions that the columns use, and through a user-defined table.
    let prelude = "@@shout = @s => @s|uppercase\n#users.name = username|shout\n\
                   #people = #( #users $username|lowercase -> login $birth_date -> born )";
    assert_eq!(
        columns_of(prelude, Code::Query("#users $name $team.name|shout")),
        [
            "name: text, users.username|uppercase",
            "team.name|shout: text, teams.name|uppercase"
        ]
    );
    assert_eq!(
        columns_of(prelude, Code::Query("#people $login|shout $born")),
        [
            "login|shout: text, users.username|lowercase|uppercase",
            "born: date (date), users.birth_date"
        ]
    );
    // A column of a union comes from one place only if every query agrees on it.
    assert_eq!(
        columns("#projects $id $name +++ #projects $id $name|uppercase"),
        ["id: number (integer), projects.id", "name: text, none"]
    );
    // A section's columns are those of the query it's part of.
    let issues = TableName::new("issues");
    assert_eq!(
        columns_of(
            "",
            Code::Display {
                base_table: &issues,
                code: "$title -> t"
            }
        ),
        ["title: text (text), issues.title -> t"]
    );
    assert_eq!(
        columns_of(
            "",
            Code::Conditions {
                base_table: &issues,
                code: "status:open"
            }
        )
        .len(),
        9
    );
}

// -------------------------------------------------------------------------------------------------
// Dry runs
// -------------------------------------------------------------------------------------------------

#[test]
fn a_dry_run_says_what_a_modification_would_do() {
    let code = "#issues.name = description\n#issues $title";
    let rename =
        |column: &str, name: &str| Modification::rename(Target::column("issues", column), name);
    let request = AnalysisRequest::new()
        .with_dry_run(rename("title", "heading"))
        .with_dry_run(rename("status", "state"))
        .with_dry_run(rename("title", "name"))
        .with_dry_run(Modification::set_column_annotation(0, None))
        .with_dry_run(Modification::set_column_annotation(3, None));
    let analysis = compiler().analyze("", Code::Query(code), &request).unwrap();
    let dry_runs = analysis.dry_runs.unwrap();
    let outcomes: Vec<DryRunOutcome> = dry_runs.iter().map(|dry_run| dry_run.outcome).collect();
    assert_eq!(
        outcomes,
        [
            DryRunOutcome::Modified,
            DryRunOutcome::Unchanged,
            DryRunOutcome::Error,
            DryRunOutcome::Unchanged,
            DryRunOutcome::Error
        ]
    );
    // An error is the one that making the modification gives.
    let error = dry_runs[2].error.as_ref().unwrap();
    assert_eq!(
        Err(error.clone()),
        compiler().modify("", Code::Query(code), &rename("title", "name"))
    );
    assert_eq!(error.kind, ErrorKind::Modification);
    assert_eq!(&code[error.span.unwrap().range()], "title");
    assert!(dry_runs[0].error.is_none());
}

// -------------------------------------------------------------------------------------------------
// Code that can't be analyzed
// -------------------------------------------------------------------------------------------------

#[test]
fn code_that_does_not_parse_or_compile_is_not_analyzed() {
    let compiler = compiler();
    let analyze = |prelude: &str, code: Code| compiler.analyze(prelude, code, &everything());
    let error = analyze("", Code::Query("#issues $")).unwrap_err();
    assert_eq!((error.kind, error.section), (ErrorKind::Syntax, None));
    let error = analyze("", Code::Query("#issues $nope")).unwrap_err();
    assert_eq!((error.kind, error.section), (ErrorKind::Compile, None));
    assert_eq!(error.span.unwrap().range(), 9..13);
    // The error is the one that compiling gives.
    assert_eq!(
        error,
        compiler.compile("#issues $nope".to_string()).unwrap_err()
    );
    let issues = TableName::new("issues");
    let display = Code::Display {
        base_table: &issues,
        code: "$nope",
    };
    let error = analyze("", display).unwrap_err();
    assert_eq!(
        (error.kind, error.section),
        (ErrorKind::Compile, Some(Section::Display))
    );
    let error = analyze("@a = ", Code::Query("#issues")).unwrap_err();
    assert_eq!(
        (error.kind, error.section),
        (ErrorKind::Syntax, Some(Section::Prelude))
    );
    let error = analyze("@a = nope", Code::Query("#issues $@a")).unwrap_err();
    assert_eq!(
        (error.kind, error.section),
        (ErrorKind::Compile, Some(Section::Prelude))
    );
    // A definition of the prelude that the code doesn't use needn't compile.
    assert!(analyze("@a = nope", Code::Query("#issues")).is_ok());
}
