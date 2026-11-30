# Rust

The `querydown` crate is the compiler itself. Use it to compile queries within a Rust application, typically one that then runs the SQL against its own database connection.

If you haven't yet, [add the crate to your project](./installation.md#add-the-rust-crate).

## Compile a query

1. Get your database's schema as JSON. To begin with, [generate it with the CLI](./cli.md#generate-your-schema-file) and save it as `schema.json`. Later, your application can [generate it itself](#generate-the-schema-yourself).

1. Create a `Compiler` from the schema and some [options](#options):

    ```rust
    use querydown::{Compiler, IdentifierResolution, Options, Postgres};

    let schema_json = std::fs::read_to_string("schema.json").expect("could not read schema.json");
    let options = Options {
        dialect: Box::new(Postgres()),
        identifier_resolution: IdentifierResolution::Flexible,
        limit: None,
        offset: None,
    };
    let compiler = Compiler::new(&schema_json, options)?;
    ```

    Creating a compiler parses the schema, so keep the compiler and reuse it for each query.

1. Compile a query:

    ```rust
    let query = "#issues status:open $title @{width:300} $author.username";
    let result = compiler.compile(query.to_string())?;
    ```

1. Run `result.sql` against your database, with whichever database library you use. Querydown doesn't connect to a database itself.

    ```rust
    println!("{}", result.sql);
    ```

## Read the annotations

A query can carry [annotations](../language.md#annotations), which the compiler doesn't interpret. It hands them to you along with the SQL, for your application to make use of.

The result of compiling is a `CompileResult`:

| Field | Type | Meaning |
| -- | -- | -- |
| `sql` | `String` | The SQL to run |
| `column_annotations` | `Vec<Option<AnnotationValue>>` | One entry for each column of the results, in order. `None` for a column without an annotation. |
| `query_annotation` | `Option<AnnotationValue>` | The [query's own annotation](../language.md#query-level-annotations), if it has one |

`AnnotationValue` is a JSON-like value. It implements `serde::Serialize`, as `CompileResult` does, so you can turn either into JSON:

```rust
println!("{}", serde_json::to_string_pretty(&result.column_annotations).unwrap());
```

```json
[
  {
    "width": 300
  },
  null
]
```

## Options

`Options` has these fields, all of which you must set:

| Field | Type | Meaning |
| -- | -- | -- |
| `dialect` | `Box<dyn Dialect>` | The SQL dialect to produce: `Box::new(Postgres())` or `Box::new(DuckDB())` |
| `identifier_resolution` | `IdentifierResolution` | `Flexible` to resolve table and column names [flexibly](../language.md#flexible-identifiers), or `Strict` to require exact names |
| `limit` | `Option<u64>` | The most rows the query may return. See [limit and offset](../language.md#limit-and-offset). |
| `offset` | `Option<u64>` | The number of rows to skip before returning any |

The options belong to the compiler, not to each query. To compile the same query for another page of results, create another compiler with a different `offset`.

## Handle errors

Everything that can fail returns `Result<_, querydown::Error>`. An error says what kind of problem it is, where in the query it is, and often how to fix it.

```rust
match compiler.compile(input.to_string()) {
    Ok(result) => run(&result.sql),
    // Prints a diagnostic that quotes the query and underlines the problem.
    Err(error) => eprintln!("{}", error.render(input)),
}
```

The [errors](../errors.md#rust) page describes the error type.

## Generate the schema yourself

Rather than keeping a schema file up to date, your application can ask the database to describe itself whenever it starts (or whenever the structure of the database changes).

1. Get the introspection query for your dialect. It's static, so you can do this once:

    ```rust
    use querydown::{Dialect, Postgres};

    let sql = Postgres().introspection_sql();
    ```

1. Run that query against your database. It returns one row with one column, which holds the schema JSON as text.

1. Pass that text to `Compiler::new`.

The [introspection](./introspection.md) page explains what the query finds, and what the JSON looks like.

## Supply definitions for your users

Querydown's [definitions](../language.md#variables) let you extend the language for your application: constants, functions, [computed columns](../language.md#computed-columns), [custom comparisons](../language.md#custom-comparisons), and a table's [default text search](../language.md#configuring-the-default-text-search). To give your users definitions without making them write them, put the definitions before each query that you compile.

```rust
let prelude = "#issues.comment:@x = ++#comments{body:@x}";
let result = compiler.compile(format!("{prelude}\n{query}"))?;
```

The locations in an error then count the prelude's lines too. If that matters to you, compile the query [in sections](#compile-a-query-in-sections) instead, which keeps the definitions apart.

A definition named like a built-in function or a real column [takes its place](../language.md#hiding-a-built-in-function-a-column-or-a-table), so a prelude can change what a column means for your users, and a column added to your database later doesn't change what the prelude means.

## Compile a query in sections

An application with a query builder might hold a query as several inputs instead of as one piece of text: a base table chosen from a menu, and separate fields for the conditions, the sorting, and the result columns. You can parse each of those on its own and assemble them into a query.

```rust
use querydown::{ast::Query, parse_conditions, parse_definitions, parse_display, parse_sorting};

let query = Query::from_parts(
    "issues".to_string(),
    parse_definitions("@recent = 1w")?,
    parse_conditions("status:open created_at:<@recent")?,
    parse_sorting(r"\\created_at \d")?,
    parse_display("$title $author.username")?,
);
let result = compiler.compile_query(query)?;
```

The base table is anything that converts into an `ast::TableName`: a `String` or `&str` names a table in the current schema. For a table in [another schema](../language.md#tables-in-other-schemas), use `TableName::in_schema(vec!["billing".to_string()], "invoices")`, or parse what the user would write after the `#` with `querydown::parse_table_name("/billing/invoices")`.

Each section has a parser of its own, so the syntax of one can't leak into another: a `$` typed into the sorting field is an error, not a result column. An error from a section [says which section it's in](../errors.md#rust), and locates the problem within that section's text.

A query assembled this way has one stage and no [query annotation](../language.md#query-level-annotations).

## Print a syntax tree as code

`querydown::print` does the opposite of parsing: it turns a syntax tree back into Querydown code. Use it to show a query that your application has built or changed as a tree, or to write it back to storage.

```rust
use querydown::{parse, print};

let query = parse("#issues  status : open\n  $title   $author.username")?;
assert_eq!(print::query(&query), "#issues status:open $title $author.username");
```

- There's a function for each parser: `print::query`, `print::definitions`, `print::conditions`, `print::sorting`, and `print::display`, and `print::table_name` for what `parse_table_name` reads. Others print a part of a tree: `print::expr`, `print::result_column`, `print::column_spec`, and `print::annotation`. `print::identifier` writes a table's or a column's name, within backticks only if it needs them.
- The code is compact: it's on one line, with one space between entries, and parentheses and backticks only where they're needed.
- What's printed parses back to the same tree, but it isn't the code as it was written: the tree doesn't keep comments, and shorthands are written out in full (`a:1,b:2` as `[a:1 b:2]`, and the nesting group `$author.( $username $email )` as `$author.username $author.email`).
- A tree put together by hand can hold what no code says, such as a case expression on the right of a comparison. It's printed as near as it can be, but won't parse back to the same tree.

## Highlight and complete queries

The crate also has what an editor needs, built on the same parser as the compiler:

- `querydown::highlight::tokenize(source, Grammar::Query)` classifies the source into tokens (a column, a string, a search term, and so on) for syntax highlighting. It never fails, even on source that doesn't parse.
- `compiler.complete(&CompletionRequest::query(source, cursor))` lists what could be typed at a position: the tables, the columns of the table in scope, functions, and so on.

```rust
use querydown::completion::CompletionRequest;

let source = "#issues $author.us";
let completions = compiler.complete(&CompletionRequest::query(source, source.len()));
for item in &completions.items {
    println!("{} ({})", item.label, item.kind.as_str()); // "username (column)", …
}
```

Offsets are in bytes, as usual for Rust strings. If your editor is CodeMirror, the [CodeMirror package](./codemirror.md) has already done this work for you.

## Analyze and modify code

If your application stores Querydown code, such as saved queries, the compiler can tell you what the code depends on, and change it for you when the database changes. [Analysis and code mods](../code-mods.md) explains what each call does.

1. Say what kind of code you have, with a `Code`:

    ```rust
    use querydown::{ast::TableName, Code};

    let code = Code::Query("#issues $title $author.username");

    // A section of a query has its base table.
    let issues = TableName::new("issues");
    let display = Code::Display { base_table: &issues, code: "$title $author.handle" };
    ```

    The others are `Code::Definitions` (definitions alone, such as a prelude), `Code::Conditions`, and `Code::Sorting`.

1. Analyze the code, asking for what you want to know:

    ```rust
    use querydown::AnalysisRequest;

    let request = AnalysisRequest::new().with_dependencies().with_columns();
    let analysis = compiler.analyze("", code, &request)?;
    for dependency in analysis.dependencies.unwrap() {
        println!("{:?}", dependency.target); // Table { schema: [], table: "issues" }, …
    }
    ```

    The first argument is the [prelude](../code-mods.md#the-prelude): definitions that come before the code's own, or `""` for none.

1. Modify the code, with a `Modification` of a `Target`:

    ```rust
    use querydown::{ModOutcome, Modification, Target};

    let rename = Modification::rename(Target::computed_column("users", "handle"), "nickname");
    let prelude = "#users.handle = username|lowercase";
    match compiler.modify(prelude, display, &rename)? {
        ModOutcome::Modified(new_code) => println!("{new_code}"), // "$title $author.nickname"
        ModOutcome::Unchanged => {}
    }
    ```

1. Modify the prelude too, if it might be concerned. A modification never changes the prelude, so modify it as `Code::Definitions`, with no prelude of its own:

    ```rust
    let outcome = compiler.modify("", Code::Definitions(prelude), &rename)?;
    assert_eq!(outcome.code(), Some("#users.nickname = username|lowercase"));
    ```

The types are in the `querydown::analysis` and `querydown::codemod` modules, and the main ones are at the crate's root too:

| Type | What it is |
| -- | -- |
| `Code` | A piece of code, and its kind |
| `Target` | Something that code can refer to. Make one with `Target::schema`, `table`, `column`, `constant`, `function`, `computed_column`, `custom_comparison`, or `table_definition`, and add `.in_schema(["billing"])` for a table in another schema. |
| `Modification` | `Modification::rename(target, name)`, `remove(target)`, `set_query_annotation(annotation)`, or `set_column_annotation(column, annotation)` |
| `ModOutcome` | `Modified(String)`, with the new text of the code, or `Unchanged` |
| `AnalysisRequest` | What to analyze: `new()`, then `with_dependencies()`, `with_columns()`, and `with_dry_run(modification)` |
| `Analysis` | Its `dependencies` (each a `Dependency`, of a `target` and, for a definition, where it's `defined_in`), `columns` (each a `Column`), and `dry_runs` (each a `DryRun`, of an `outcome` and an `error`), each `Some` if it was asked for |

`Target`, `Modification`, and `AnalysisRequest` implement `serde::Deserialize`, and `Analysis` and `ModOutcome` implement `serde::Serialize`, in the JSON that the [JavaScript package](./javascript.md#querydownanalyzer) uses. So a front end can send a modification to your server as JSON, and get the analysis back as JSON.

Both functions return an [error](../errors.md#rust) when the code or the prelude doesn't parse or compile: its `section` is `Some(Section::Prelude)` when the error is in the prelude, and its span is then within the prelude's text. `modify` returns an error of the kind `ErrorKind::Modification` when the modification can't be made. To parse a prelude yourself, use `querydown::parse_prelude`, which reads definitions as `parse_definitions` does, with locations that name `Section::Prelude`.

## What's missing

Much of the crate's [API documentation](https://docs.rs/querydown) on docs.rs is thin. For anything that this page doesn't cover, read the doc comments in [the source](../../compiler/src/lib.rs).
