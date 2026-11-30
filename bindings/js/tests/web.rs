//! Tests for the wasm binding, run against a real JS runtime.
//!
//! Run with `wasm-pack test --node bindings/js`. These exercise `wasm_bindgen`'s JS interop, which
//! only works on `wasm32`, so the whole module is gated to that target.
#![cfg(target_arch = "wasm32")]

use querydown_js::{compile, compile_sections, tokenize, Completer as QuerydownCompleter};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_test::*;

const SCHEMA: &str = r#"{
  "tables": [
    {
      "name": "t",
      "columns": [
        { "name": "id", "type": "integer" },
        { "name": "name", "type": "text" }
      ]
    }
  ],
  "links": []
}"#;

/// Reads the string `sql` property off a value returned by `compile`.
fn read_sql(value: &JsValue) -> String {
    assert!(value.is_object(), "compile result should be a JS object");
    js_sys::Reflect::get(value, &JsValue::from_str("sql"))
        .expect("result has a `sql` property")
        .as_string()
        .expect("`sql` is a string")
}

#[wasm_bindgen_test]
fn compile_returns_typed_object() {
    let result = compile(SCHEMA, "postgres", "#t $id".to_string(), None).expect("compiles");
    let value: JsValue = result.unchecked_into();

    // The return value is an object, not the JSON string it used to be.
    assert!(value.is_object());
    assert!(value.as_string().is_none());

    let sql = read_sql(&value);
    assert!(!sql.is_empty(), "sql should be non-empty");
    assert!(sql.to_lowercase().contains("select"));
}

#[wasm_bindgen_test]
fn compile_returns_annotations() {
    let result = compile(
        SCHEMA,
        "postgres",
        r"#t $id @{width:100} $name \\\{view:table size:[1 2]}".to_string(),
        None,
    )
    .expect("compiles");
    let value: JsValue = result.unchecked_into();
    assert_eq!(get_num(&value, "columnAnnotations.0.width"), 100.0);
    assert!(get(&value, "columnAnnotations.1").is_null());
    assert_eq!(get_str(&value, "queryAnnotation.view"), "table");
    assert_eq!(get_num(&value, "queryAnnotation.size.1"), 2.0);

    // Without a query annotation, `queryAnnotation` is `null` (not missing).
    let result = compile(SCHEMA, "postgres", "#t $id".to_string(), None).expect("compiles");
    let value: JsValue = result.unchecked_into();
    assert!(get(&value, "queryAnnotation").is_null());
}

#[wasm_bindgen_test]
fn compile_sections_matches_whole_query() {
    // A sectioned query compiles to the same SQL as the equivalent whole-query source.
    let whole = compile(SCHEMA, "postgres", "#t $id".to_string(), None).expect("whole compiles");
    let sectioned = compile_sections(SCHEMA, "postgres", "t".into(), "", "", "", "$id", None)
        .expect("sections compile");

    let whole_sql = read_sql(&whole.unchecked_into());
    let sectioned_sql = read_sql(&sectioned.unchecked_into());
    assert_eq!(whole_sql, sectioned_sql);
}

#[wasm_bindgen_test]
fn compile_sections_isolates_sections() {
    // A display column (`$`) does not belong in the sort section, so it is rejected as a sort error
    // rather than silently affecting the result set.
    let err = thrown(compile_sections(
        SCHEMA,
        "postgres",
        "t".into(),
        "",
        "",
        "$id",
        "$id",
        None,
    ));
    let message = js_sys::Reflect::get(&err, &JsValue::from_str("message"))
        .ok()
        .and_then(|m| m.as_string())
        .unwrap_or_default();
    assert!(
        message.starts_with("Sort section:"),
        "error should be attributed to the sort section, got: {message}"
    );
}

/// A JS object with the given properties, as options for `compile` and `compile_sections`.
fn compile_options(properties: &[(&str, JsValue)]) -> querydown_js::JsCompileOptionsObject {
    let object = js_sys::Object::new();
    for (key, value) in properties {
        js_sys::Reflect::set(&object, &(*key).into(), value).unwrap();
    }
    JsValue::from(object).unchecked_into()
}

#[wasm_bindgen_test]
fn compile_applies_limit_and_offset() {
    let options = compile_options(&[("limit", 10.into()), ("offset", 20.into())]);
    let result =
        compile(SCHEMA, "postgres", "#t $id".to_string(), Some(options)).expect("compiles");
    let sql = read_sql(&result.unchecked_into());
    assert!(sql.ends_with("LIMIT 10\nOFFSET 20;"), "got: {sql}");

    let options = compile_options(&[("offset", 5.into())]);
    let result = compile_sections(
        SCHEMA,
        "postgres",
        "t".into(),
        "",
        "",
        "",
        "$id",
        Some(options),
    )
    .expect("compiles");
    let sql = read_sql(&result.unchecked_into());
    assert!(sql.ends_with("FROM \"t\"\nOFFSET 5;"), "got: {sql}");
}

#[wasm_bindgen_test]
fn compile_treats_null_options_as_absent() {
    let plain = read_sql(
        &compile(SCHEMA, "postgres", "#t $id".to_string(), None)
            .expect("compiles")
            .unchecked_into(),
    );
    for options in [
        JsValue::NULL.unchecked_into(),
        compile_options(&[]),
        compile_options(&[("limit", JsValue::NULL), ("offset", JsValue::UNDEFINED)]),
    ] {
        let result =
            compile(SCHEMA, "postgres", "#t $id".to_string(), Some(options)).expect("compiles");
        assert_eq!(read_sql(&result.unchecked_into()), plain);
    }
}

#[wasm_bindgen_test]
fn compile_rejects_invalid_limits_and_offsets() {
    for (key, value) in [
        ("limit", JsValue::from(-1)),
        ("limit", JsValue::from(1.5)),
        ("offset", JsValue::from("10")),
    ] {
        let options = compile_options(&[(key, value)]);
        let err = thrown(compile(
            SCHEMA,
            "postgres",
            "#t $id".to_string(),
            Some(options),
        ));
        assert_eq!(get_str(&err, "kind"), "argument");
        assert!(get_str(&err, "message").starts_with("Invalid compile options:"));
    }
}

/// Calls `f`, expecting it to throw, and returns the thrown value.
fn thrown<T>(result: Result<T, JsValue>) -> JsValue {
    match result {
        Ok(_) => panic!("expected an error to be thrown"),
        Err(e) => e,
    }
}

fn get(value: &JsValue, path: &str) -> JsValue {
    path.split('.').fold(value.clone(), |v, key| {
        js_sys::Reflect::get(&v, &JsValue::from_str(key)).expect("property exists")
    })
}

fn get_str(value: &JsValue, path: &str) -> String {
    get(value, path)
        .as_string()
        .unwrap_or_else(|| panic!("`{path}` should be a string"))
}

fn get_num(value: &JsValue, path: &str) -> f64 {
    get(value, path)
        .as_f64()
        .unwrap_or_else(|| panic!("`{path}` should be a number"))
}

#[wasm_bindgen_test]
fn syntax_error_is_a_located_querydown_error() {
    let err = thrown(compile(
        SCHEMA,
        "postgres",
        "#t\n  name:)".to_string(),
        None,
    ));

    // A real `Error`, recognizable by name and by the exported type guard.
    assert!(err.is_instance_of::<js_sys::Error>());
    assert_eq!(get_str(&err, "name"), "QuerydownError");
    assert!(querydown_js::is_querydown_error(&err));

    assert_eq!(get_str(&err, "kind"), "syntax");
    assert!(get(&err, "section").is_null());
    assert_eq!(
        get_str(&err, "reason"),
        "Unexpected `)`, which has no matching `(`. Expected a value."
    );
    assert_eq!(
        get_str(&err, "message"),
        "Unexpected `)`, which has no matching `(`. Expected a value. (line 2, column 8)"
    );
    assert_eq!(get_num(&err, "span.start.line"), 2.0);
    assert_eq!(get_num(&err, "span.start.column"), 8.0);
    assert_eq!(get_num(&err, "span.start.offset"), 10.0);
    assert_eq!(get_num(&err, "span.end.offset"), 11.0);
    assert_eq!(get_str(&err, "found"), "`)`");
    let expected = js_sys::Array::from(&get(&err, "expected"));
    assert_eq!(expected.length(), 1);
    assert_eq!(expected.get(0).as_string().unwrap(), "a value");
    assert!(get_str(&err, "hint").contains("Remove this `)`"));
    assert_eq!(js_sys::Array::from(&get(&err, "labels")).length(), 0);
}

#[wasm_bindgen_test]
fn span_offsets_and_columns_are_utf16_code_units() {
    // `😀` is one char in Rust but two UTF-16 code units in JS, so everything after it is shifted
    // by one relative to a char count (and by three relative to a byte count).
    let source = "#t name:'😀' [id:1";
    let err = thrown(compile(SCHEMA, "postgres", source.to_string(), None));
    assert_eq!(
        get_str(&err, "reason"),
        "Unclosed `[`. Expected a matching `]` before the end of input."
    );
    let start = get_num(&err, "span.start.offset") as usize;
    let utf16: Vec<u16> = source.encode_utf16().collect();
    assert_eq!(String::from_utf16(&utf16[start..start + 1]).unwrap(), "[");
    assert_eq!(get_num(&err, "span.start.column"), (start + 1) as f64);
    // The secondary label marks where the `]` was expected: the end of the input.
    let labels = js_sys::Array::from(&get(&err, "labels"));
    assert_eq!(labels.length(), 1);
    assert_eq!(
        get_num(&labels.get(0), "span.start.offset"),
        utf16.len() as f64
    );
}

#[wasm_bindgen_test]
fn section_syntax_error_is_attributed_to_its_section() {
    let err = thrown(compile_sections(
        SCHEMA,
        "postgres",
        "t".into(),
        "",
        "name:1",
        r"\\id $id",
        "",
        None,
    ));
    assert_eq!(get_str(&err, "kind"), "syntax");
    assert_eq!(get_str(&err, "section"), "sorting");
    // The span is relative to the section's own text.
    assert_eq!(get_num(&err, "span.start.offset"), 5.0);
    assert!(get_str(&err, "message").starts_with("Sort section: Unexpected `$`."));
    assert!(get_str(&err, "message").ends_with("(line 1, column 6)"));
}

#[wasm_bindgen_test]
fn compile_error_is_located() {
    let err = thrown(compile(
        SCHEMA,
        "postgres",
        "#t\n  $id $nope".to_string(),
        None,
    ));
    assert!(querydown_js::is_querydown_error(&err));
    assert_eq!(get_str(&err, "kind"), "compile");
    assert_eq!(
        get_str(&err, "reason"),
        "Column `nope` not found within table `t`."
    );
    assert_eq!(
        get_str(&err, "message"),
        "Column `nope` not found within table `t`. (line 2, column 8)"
    );
    assert_eq!(get_num(&err, "span.start.offset"), 10.0);
    assert_eq!(get_num(&err, "span.end.offset"), 14.0);
    assert!(get(&err, "section").is_null());
    // Absent values are `null`, not `undefined`, to match the TypeScript declarations.
    assert!(get(&err, "hint").is_null());
    assert!(get(&err, "found").is_null());
}

#[wasm_bindgen_test]
fn section_compile_error_is_attributed_to_its_section() {
    let err = thrown(compile_sections(
        SCHEMA,
        "postgres",
        "t".into(),
        "",
        "name:x",
        "",
        "$id\n$name|nope",
        None,
    ));
    // The span is relative to the display section's own text.
    assert_eq!(get_str(&err, "kind"), "compile");
    assert_eq!(get_str(&err, "section"), "display");
    assert_eq!(get_num(&err, "span.start.offset"), 9.0);
    assert_eq!(get_num(&err, "span.end.offset"), 14.0);
    assert_eq!(
        get_str(&err, "message"),
        "Display section: Scalar function `nope` does not exist. (line 2, column 6)"
    );
}

#[wasm_bindgen_test]
fn compile_error_about_the_base_table_of_sections_has_no_section() {
    let err = thrown(compile_sections(
        SCHEMA,
        "postgres",
        "nope".into(),
        "",
        "",
        "",
        "",
        None,
    ));
    assert_eq!(get_str(&err, "kind"), "compile");
    assert!(get(&err, "span").is_null());
    assert!(get(&err, "section").is_null());
    assert_eq!(
        get_str(&err, "message"),
        "Base table `nope` does not exist."
    );
}

#[wasm_bindgen_test]
fn schema_and_argument_errors_have_their_own_kinds() {
    let err = thrown(compile("{", "postgres", "#t".to_string(), None));
    assert_eq!(get_str(&err, "kind"), "schema");
    assert!(get_str(&err, "message").starts_with("The schema is not valid"));

    let err = thrown(compile(SCHEMA, "mysql", "#t".to_string(), None));
    assert_eq!(get_str(&err, "kind"), "argument");
    assert!(get_str(&err, "message").contains("mysql"));

    let err = thrown(querydown_js::introspection_sql("mysql"));
    assert!(querydown_js::is_querydown_error(&err));
    assert_eq!(get_str(&err, "kind"), "argument");
}

#[wasm_bindgen_test]
fn is_querydown_error_rejects_other_values() {
    assert!(!querydown_js::is_querydown_error(
        &js_sys::Error::new("plain").into()
    ));
    assert!(!querydown_js::is_querydown_error(&JsValue::from_str(
        "QuerydownError"
    )));
    assert!(!querydown_js::is_querydown_error(&JsValue::NULL));
}

#[wasm_bindgen_test]
fn tokenize_returns_tokens_with_utf16_offsets() {
    let source = "#t name:'😀' $id";
    let tokens = js_sys::Array::from(&tokenize(source, "query").expect("tokenizes"));
    let utf16: Vec<u16> = source.encode_utf16().collect();
    let rendered: Vec<String> = tokens
        .iter()
        .map(|token| {
            let from = get_num(&token, "from") as usize;
            let to = get_num(&token, "to") as usize;
            let text = String::from_utf16(&utf16[from..to]).unwrap();
            format!("{text}:{}", get_str(&token, "kind"))
        })
        .collect();
    assert_eq!(
        rendered,
        [
            "#t:base-table",
            "name:column",
            "::comparison-operator",
            "'😀':string",
            "$:result-column",
            "id:column",
        ]
    );
}

#[wasm_bindgen_test]
fn tokenize_tolerates_invalid_source_but_not_an_unknown_grammar() {
    let tokens = js_sys::Array::from(&tokenize("name:)", "conditions").expect("tokenizes"));
    assert_eq!(tokens.length(), 3);
    let err = thrown(tokenize("", "nope"));
    assert_eq!(get_str(&err, "kind"), "argument");
}

fn completer() -> QuerydownCompleter {
    QuerydownCompleter::new(SCHEMA).expect("the schema is valid")
}

/// The labels of the items in a value returned by `complete`.
fn item_labels(completions: &JsValue) -> Vec<String> {
    js_sys::Array::from(&get(completions, "items"))
        .iter()
        .map(|item| get_str(&item, "label"))
        .collect()
}

/// A JS object with the given string properties.
fn object(properties: &[(&str, &str)]) -> querydown_js::JsCompletionOptionsObject {
    let object = js_sys::Object::new();
    for (key, value) in properties {
        js_sys::Reflect::set(&object, &(*key).into(), &(*value).into()).unwrap();
    }
    JsValue::from(object).unchecked_into()
}

#[wasm_bindgen_test]
fn completer_offers_columns_with_utf16_offsets() {
    // `😀` is 2 UTF-16 code units, so the word `na` starts at offset 14 (not 16, as in bytes).
    let source = "#t name:'😀' $na";
    let utf16_len = source.encode_utf16().count();
    let completions = completer()
        .complete(source, utf16_len, None)
        .expect("completes");
    assert_eq!(get_num(&completions, "from"), 14.0);
    assert_eq!(get_num(&completions, "to"), 16.0);
    assert_eq!(item_labels(&completions), ["id", "name"]);
    let item = js_sys::Array::from(&get(&completions, "items")).get(1);
    assert_eq!(get_str(&item, "kind"), "column");
    assert_eq!(get_str(&item, "detail"), "text");
    // Absent values are `null`, not `undefined`, to match the TypeScript declarations.
    assert!(get(&item, "insert").is_null());
    assert!(get(&completions, "annotation").is_null());
}

#[wasm_bindgen_test]
fn completer_accepts_section_options() {
    let options = object(&[
        ("grammar", "display"),
        ("baseTable", "t"),
        ("definitions", "#t.upper_name = name|uppercase"),
    ]);
    let completions = completer()
        .complete("$", 1, Some(options))
        .expect("completes");
    assert_eq!(item_labels(&completions), ["id", "name", "upper_name"]);
}

#[wasm_bindgen_test]
fn completer_reports_annotation_positions() {
    let source = "#t $id @{width:100 ";
    let completions = completer()
        .complete(source, source.len(), None)
        .expect("completes");
    assert_eq!(item_labels(&completions), Vec::<String>::new());
    assert_eq!(get_str(&completions, "annotation.slot"), "key");
    let keys = js_sys::Array::from(&get(&completions, "annotation.keys"));
    assert_eq!(keys.get(0).as_string().as_deref(), Some("width"));
    assert_eq!(get_str(&completions, "annotation.target"), "column");

    let source = r"#t $id \\\{";
    let completions = completer()
        .complete(source, source.len(), None)
        .expect("completes");
    assert_eq!(get_str(&completions, "annotation.target"), "query");
}

#[wasm_bindgen_test]
fn completer_errors() {
    let err = thrown(QuerydownCompleter::new("{"));
    assert_eq!(get_str(&err, "kind"), "schema");
    let err = thrown(completer().complete("", 0, Some(object(&[("grammar", "nope")]))));
    assert_eq!(get_str(&err, "kind"), "argument");
}

/// A schema with a table in another schema, `s`.
const SCHEMA_WITH_SCHEMAS: &str = r#"{
  "tables": [
    { "name": "t", "columns": [{ "name": "id", "type": "integer" }] },
    {
      "name": "u",
      "schema": ["s"],
      "columns": [{ "name": "id", "type": "integer" }, { "name": "t", "type": "integer" }]
    }
  ],
  "links": [
    {
      "from": { "table": "u", "schema": ["s"], "column": "t" },
      "to": { "table": "t", "column": "id" },
      "unique": false
    }
  ]
}"#;

/// A JS array of the given strings.
fn names(names: &[&str]) -> JsValue {
    names
        .iter()
        .map(|name| JsValue::from_str(name))
        .collect::<js_sys::Array>()
        .into()
}

#[wasm_bindgen_test]
fn tables_in_other_schemas() {
    let whole = compile(
        SCHEMA_WITH_SCHEMAS,
        "postgres",
        "#/s/u $t.id".to_string(),
        None,
    )
    .expect("whole compiles");
    let whole_sql = read_sql(&whole.unchecked_into());
    assert!(
        whole_sql.contains("FROM \"s\".\"u\" AS \"u\""),
        "got: {whole_sql}"
    );
    // A sectioned query's base table in another schema is given as a list of names.
    let sectioned = compile_sections(
        SCHEMA_WITH_SCHEMAS,
        "postgres",
        names(&["s", "u"]),
        "",
        "",
        "",
        "$t.id",
        None,
    )
    .expect("sections compile");
    assert_eq!(read_sql(&sectioned.unchecked_into()), whole_sql);
    // A list of one name is a table in the current schema, like a string.
    let sectioned = compile_sections(
        SCHEMA_WITH_SCHEMAS,
        "postgres",
        names(&["t"]),
        "",
        "",
        "",
        "$id",
        None,
    )
    .expect("sections compile");
    assert!(read_sql(&sectioned.unchecked_into()).ends_with("FROM \"t\";"));
    for invalid in [names(&[]), JsValue::from(5)] {
        let err = thrown(compile_sections(
            SCHEMA_WITH_SCHEMAS,
            "postgres",
            invalid,
            "",
            "",
            "",
            "",
            None,
        ));
        assert_eq!(get_str(&err, "kind"), "argument");
    }

    let completer = QuerydownCompleter::new(SCHEMA_WITH_SCHEMAS).expect("the schema is valid");
    let completions = completer.complete("#/s/", 4, None).expect("completes");
    assert_eq!(get_num(&completions, "from"), 1.0);
    assert!(item_labels(&completions).contains(&"/s/u".to_string()));
    let options = js_sys::Object::new();
    js_sys::Reflect::set(&options, &"grammar".into(), &"display".into()).unwrap();
    js_sys::Reflect::set(&options, &"baseTable".into(), &names(&["s", "u"])).unwrap();
    let completions = completer
        .complete("$", 1, Some(JsValue::from(options).unchecked_into()))
        .expect("completes");
    assert_eq!(item_labels(&completions), ["id", "t"]);
}

/// A schema of two linked tables, for the analyzer.
const LINKED_SCHEMA: &str = r#"{
  "tables": [
    {
      "name": "issues",
      "columns": [
        { "name": "id", "type": "integer" },
        { "name": "title", "type": "text" },
        { "name": "author", "type": "integer" }
      ]
    },
    {
      "name": "users",
      "columns": [{ "name": "id", "type": "integer" }, { "name": "username", "type": "varchar" }]
    }
  ],
  "links": [
    {
      "from": { "table": "issues", "column": "author" },
      "to": { "table": "users", "column": "id" },
      "unique": false
    }
  ]
}"#;

fn analyzer() -> querydown_js::Analyzer {
    querydown_js::Analyzer::new(LINKED_SCHEMA).expect("the schema is valid")
}

/// Parses JSON into a JS value, as JavaScript would pass it.
fn json(text: &str) -> JsValue {
    js_sys::JSON::parse(text).expect("valid JSON")
}

/// Serializes a JS value as JSON, to compare it whole.
fn to_json(value: &JsValue) -> String {
    js_sys::JSON::stringify(value).unwrap().as_string().unwrap()
}

#[wasm_bindgen_test]
fn analyzer_analyzes_code() {
    let analysis = analyzer()
        .analyze(
            "@@shout = @x => @x|uppercase",
            json(r##"{"kind": "query", "code": "#issues $author.username|shout -> who"}"##)
                .unchecked_into(),
            json(r#"{"dependencies": true, "columns": true}"#).unchecked_into(),
        )
        .expect("analyzes");
    assert_eq!(
        to_json(&get(&analysis, "dependencies")),
        concat!(
            r#"[{"kind":"table","schema":[],"table":"issues"},"#,
            r#"{"kind":"table","schema":[],"table":"users"},"#,
            r#"{"kind":"column","schema":[],"table":"issues","column":"author"},"#,
            r#"{"kind":"column","schema":[],"table":"users","column":"id"},"#,
            r#"{"kind":"column","schema":[],"table":"users","column":"username"},"#,
            r#"{"kind":"function","name":"shout","definedIn":"prelude"}]"#,
        )
    );
    assert_eq!(
        to_json(&get(&analysis, "columns")),
        concat!(
            r#"[{"type":{"kind":"text","name":null},"alias":"who","#,
            r#""lineage":{"schema":[],"table":"users","column":"username","#,
            r#""functions":[{"cardinality":"scalar","name":"uppercase"}]},"#,
            r#""expression":"author.username|shout"}]"#,
        )
    );
    // What wasn't asked for isn't there.
    assert!(get(&analysis, "dryRuns").is_undefined());
}

#[wasm_bindgen_test]
fn analyzer_modifies_code() {
    let rename = || {
        json(r#"{"kind": "rename", "target": {"kind": "column", "table": "users", "column": "username"}, "name": "login"}"#)
            .unchecked_into()
    };
    let code = json(
        r#"{"kind": "display", "baseTable": "issues", "code": "$title // ✅\n$author.username"}"#,
    );
    let outcome = analyzer()
        .modify("", code.unchecked_into(), rename())
        .expect("modifies");
    assert_eq!(
        to_json(&outcome),
        r#"{"modified":true,"code":"$title // ✅\n$author.login"}"#
    );

    let code = json(r##"{"kind": "query", "code": "#issues $title"}"##);
    let outcome = analyzer()
        .modify("", code.unchecked_into(), rename())
        .expect("modifies");
    assert_eq!(to_json(&outcome), r#"{"modified":false}"#);

    let annotate =
        json(r#"{"kind": "set-column-annotation", "column": 0, "annotation": {"width": 100}}"#);
    let code = json(r##"{"kind": "query", "code": "#issues $title"}"##);
    let outcome = analyzer()
        .modify("", code.unchecked_into(), annotate.unchecked_into())
        .expect("modifies");
    assert_eq!(
        to_json(&outcome),
        r##"{"modified":true,"code":"#issues $title @{width:100}"}"##
    );
}

#[wasm_bindgen_test]
fn analyzer_errors() {
    // An error in the prelude is located within the prelude, in UTF-16 code units.
    let err = thrown(analyzer().analyze(
        "@a = '😀' + nope",
        json(r##"{"kind": "query", "code": "#issues $@a"}"##).unchecked_into(),
        json("{}").unchecked_into(),
    ));
    assert_eq!(get_str(&err, "kind"), "compile");
    assert_eq!(get_str(&err, "section"), "prelude");
    assert_eq!(get_num(&err, "span.start.offset"), 12.0);
    assert!(get_str(&err, "message").starts_with("Prelude section: "));

    // A modification that can't be made.
    let remove = json(r#"{"kind": "remove", "target": {"kind": "table", "table": "issues"}}"#);
    let err = thrown(analyzer().modify(
        "",
        json(r##"{"kind": "query", "code": "#issues $id"}"##).unchecked_into(),
        remove.clone().unchecked_into(),
    ));
    assert!(querydown_js::is_querydown_error(&err));
    assert_eq!(get_str(&err, "kind"), "modification");
    assert!(get(&err, "section").is_null());
    assert_eq!(get_num(&err, "span.start.offset"), 0.0);

    // In a dry run, the same error is a plain object of the same shape.
    let request = js_sys::Object::new();
    js_sys::Reflect::set(&request, &"dryRuns".into(), &js_sys::Array::of1(&remove)).unwrap();
    let analysis = analyzer()
        .analyze(
            "",
            json(r##"{"kind": "query", "code": "#issues $id"}"##).unchecked_into(),
            JsValue::from(request).unchecked_into(),
        )
        .expect("analyzes");
    let dry_run = get(&analysis, "dryRuns.0");
    assert_eq!(get_str(&dry_run, "outcome"), "error");
    let error = get(&dry_run, "error");
    assert!(!error.is_instance_of::<js_sys::Error>());
    assert_eq!(get_str(&error, "kind"), "modification");
    assert_eq!(get_str(&error, "message"), get_str(&err, "message"));
    assert_eq!(get_str(&error, "reason"), get_str(&err, "reason"));
    assert_eq!(to_json(&get(&error, "span")), to_json(&get(&err, "span")));
    assert!(get(&error, "section").is_null());
    assert!(get(&error, "hint").is_null() || get(&error, "hint").is_string());

    // Invalid arguments.
    for (code, modification) in [
        (
            r#"{"kind": "sorting", "code": ""}"#,
            r#"{"kind": "remove", "target": {"kind": "table", "table": "t"}}"#,
        ),
        (r#"{"kind": "query", "code": ""}"#, r#"{"kind": "nope"}"#),
    ] {
        let err = thrown(analyzer().modify(
            "",
            json(code).unchecked_into(),
            json(modification).unchecked_into(),
        ));
        assert_eq!(get_str(&err, "kind"), "argument");
    }
}
