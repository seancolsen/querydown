use querydown::ast::{Query, TableName};
use querydown::*;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

/// TypeScript declarations for the objects returned and thrown by the exported functions. These are
/// appended to the generated `.d.ts` so the exported functions are typed as `CompileResult` rather
/// than `any`, and so that consumers can work with thrown `QuerydownError`s in a typed way.
/// `columnAnnotations` mirrors the compiler's `Vec<Option<AnnotationValue>>`: one entry per output
/// column, in order, `null` for a column that carries no annotation. `queryAnnotation` mirrors its
/// `Option<AnnotationValue>`.
///
/// These are held in their own constant, rather than written directly into the custom section
/// below, so that a test can check them. (`wasm_bindgen` reads the constant in a way that the
/// dead-code lint doesn't see, hence the `allow`.)
#[allow(dead_code)]
const TS_DECLARATIONS: &str = r#"
/**
 * A value in Querydown's JSON-like annotation sub-language, carrying arbitrary
 * application-defined annotations for result columns or for the whole query.
 */
export type AnnotationValue =
  | null
  | boolean
  | number
  | string
  | AnnotationValue[]
  | { [key: string]: AnnotationValue };

/**
 * The result of compiling Querydown source: the generated SQL plus the annotations written in it.
 */
export interface CompileResult {
  /** The generated SQL query. */
  sql: string;
  /**
   * One entry per output column, in column order; `null` where a column has no annotation.
   */
  columnAnnotations: (AnnotationValue | null)[];
  /**
   * The query-level annotation (`\\\{…}`) that ends the query: an object, or `null` if the query
   * has none. Always `null` from `compile_sections`, whose sections have no place to write one.
   */
  queryAnnotation: AnnotationValue | null;
}

/** Options for {@link compile} and {@link compile_sections}. */
export interface QuerydownCompileOptions {
  /**
   * The maximum number of rows the query returns, rendered as a `LIMIT` clause on the outermost
   * query (never on a user-defined table, an earlier pipeline stage, or a subquery). Must be a
   * non-negative integer. Omit it, or pass `null`, for no limit.
   */
  limit?: number | null;
  /**
   * The number of rows to skip before returning any, rendered as an `OFFSET` clause on the
   * outermost query. Must be a non-negative integer. Omit it, or pass `null`, to skip no rows.
   */
  offset?: number | null;
}

/**
 * The broad category of a {@link QuerydownError}:
 *
 * - `"syntax"`: the Querydown source is not syntactically valid. Always has a `span`.
 * - `"compile"`: the source is valid Querydown but can't be compiled against the schema (e.g. it
 *   refers to a column that doesn't exist). Has a `span` locating the construct at fault (e.g. the
 *   reference to the missing column), except when that construct wasn't written in the source: the
 *   `baseTable` passed to `compile_sections` has no location.
 * - `"schema"`: the schema JSON is invalid. Has no `span`.
 * - `"argument"`: some other argument is invalid (e.g. an unknown dialect). Has no `span`.
 * - `"modification"`: a modification of code (see {@link QuerydownAnalyzer.modify}) can't be made,
 *   e.g. because the new name is taken, or because the code can't do without what's removed. The
 *   code itself is fine. Has a `span` when a particular piece of the code (as it was before the
 *   modification) is at fault.
 *
 * More kinds may be added in the future.
 */
export type QuerydownErrorKind = "syntax" | "compile" | "schema" | "argument" | "modification";

/**
 * The text that an error's `span` is in: one section of a sectioned query (see
 * `compile_sections`), or, for {@link QuerydownAnalyzer}, the code (when it's a section) or the
 * `"prelude"` that comes before it.
 */
export type QuerydownSection = "prelude" | "definitions" | "conditions" | "sorting" | "display";

/**
 * A location within the source text. `offset` and `column` are measured in UTF-16 code units —
 * the same units as JavaScript string indices — so `source.slice(start.offset, end.offset)`
 * extracts a span's text. `line` and `column` are 1-based.
 */
export interface SourcePosition {
  offset: number;
  line: number;
  column: number;
}

/**
 * A region of the source text, from `start` (inclusive) to `end` (exclusive). It may be empty
 * (`start.offset === end.offset`), e.g. when the input ended unexpectedly.
 */
export interface SourceSpan {
  start: SourcePosition;
  end: SourcePosition;
}

/** A secondary location relevant to an error, e.g. where an unclosed bracket was opened. */
export interface QuerydownErrorLabel {
  span: SourceSpan;
  message: string;
}

/**
 * What an error says: the properties of a {@link QuerydownError}. A dry run's error (see
 * {@link QuerydownDryRun}) is a plain object with these properties.
 */
export interface QuerydownErrorDetails {
  /**
   * A one-line description including the section (if any) and location (if any), e.g.
   * ``"Sort section: Unexpected `$`. Expected a sort expression (`\\`) or the end of the input.
   * (line 1, column 6)"``.
   */
  message: string;
  kind: QuerydownErrorKind;
  /** The description of the problem alone, without the section or location. */
  reason: string;
  /**
   * The section whose text the error's `span` (and its labels' spans) refers to: for
   * `compile_sections`, one of the sections; for {@link QuerydownAnalyzer}, `"prelude"` for the
   * prelude, or the code's kind when the code is a section. A compile error may be in a different
   * section from where the construct at fault is used: e.g. an unknown column within a constant's
   * definition is reported in the definitions section, wherever the constant is used. `null` when
   * there is no `span`, or when the span is within a whole query.
   */
  section: QuerydownSection | null;
  /**
   * Where in the source the problem is. Relative to the whole query for `compile`, or to the
   * `section`'s text: for `compile_sections`, the section's; for {@link QuerydownAnalyzer}, the
   * prelude's when `section` is `"prelude"`, and the code's otherwise.
   */
  span: SourceSpan | null;
  /** Secondary locations relevant to the problem, each with a note. */
  labels: QuerydownErrorLabel[];
  /** For syntax errors, descriptions of what would have been accepted at `span`. */
  expected: string[];
  /** For syntax errors, a description of what was found at `span` instead. */
  found: string | null;
  /** A suggestion on how to fix the problem, if one is available. */
  hint: string | null;
}

/**
 * The error thrown by every exported function on failure. It is a real `Error` (so it has a
 * `stack`, and `instanceof Error` holds), with `name` set to `"QuerydownError"` and the extra
 * properties of {@link QuerydownErrorDetails}. Use {@link is_querydown_error} to narrow a caught
 * value to this type.
 */
export interface QuerydownError extends Error, QuerydownErrorDetails {
  name: "QuerydownError";
  message: string;
}

/** Returns true if `value` is a {@link QuerydownError} thrown by this package. */
export function is_querydown_error(value: unknown): value is QuerydownError;

/**
 * Which grammar {@link tokenize} reads source with: a whole query (as passed to `compile`), or one
 * section of a sectioned query (as passed to `compile_sections`).
 */
export type QuerydownGrammar = "query" | "definitions" | "conditions" | "sorting" | "display";

/**
 * The role a {@link QuerydownToken} plays, for syntax highlighting:
 *
 * - `"comment"`: `// ...` or `/* ... *\/`
 * - `"string"`: a quoted string, or a bare word on the right of a comparison (`title:performance`)
 * - `"string-flags"`: the `^` and flags that begin a flagged string, e.g. the `^f` of `^f"Hi {name}"`
 * - `"string-escape"`: an escape sequence in a flagged string, e.g. `\n` (with `e`) or `{{` (with `f`)
 * - `"string-interpolation"`: a brace around an interpolation, e.g. the `{` and `}` of `^f"{name}"`
 * - `"search-term"`: a bare word standing alone as a condition, e.g. `#issues backend`
 * - `"number"`, `"duration"` (`3d`), `"date"` (`@2024-01-31`)
 * - `"constant"`: a built-in constant, e.g. `@true` or `@now`
 * - `"variable"`: a user-defined constant or function parameter, e.g. `@user_id`
 * - `"base-table"`: the query's base table; `"table"`: any other table, e.g. `#comments`
 * - `"column"`: a column reference
 * - `"function"`: a scalar function name, e.g. `upper` in `|upper` or `@@max`
 * - `"aggregate-function"`: an aggregate or window function name, e.g. `count` in `%count`
 * - `"pipe"`: `|`, `%`, or `%%`
 * - `"comparison-operator"`: e.g. `:`, `:=`, `:>=`
 * - `"operator"`: `+ - * /`, `!`, `,`, a range (`..`, `<`), or the alias arrow `->`
 * - `"has-quantity"`: `++` or `--`
 * - `"glob"`: the `*` in `$*`
 * - `"case"`: `?`, `~`, `~~`
 * - `"path-separator"`: `.` or `>>`
 * - `"result-column"`: `$`; `"sort"`: `\\`; `"flag"`: e.g. `\sd`
 * - `"alias"`: e.g. `total` in `-> total`
 * - `"annotation"`: the `@` of `@{...}`, or the `\\\` of `\\\{...}`; `"annotation-key"`: e.g.
 *   `width` in `@{width:100}`
 * - `"annotation-value"`: a scalar in an annotation, e.g. `100`; `"annotation-bracket"`: its `{ } [ ]`
 * - `"pipeline"`: `~~~`
 * - `"union"`: `+++`
 * - `"definition"`: `=` and `=>` in definitions
 * - `"bracket"`: `( ) [ ] { }`
 * - `"punctuation"`: e.g. the `:` in an annotation entry
 * - `"invalid"`: a character that can't begin any valid syntax
 *
 * More kinds may be added in the future, so handle unknown kinds gracefully.
 */
export type QuerydownTokenKind =
  | "comment"
  | "string"
  | "string-flags"
  | "string-escape"
  | "string-interpolation"
  | "search-term"
  | "number"
  | "duration"
  | "date"
  | "constant"
  | "variable"
  | "base-table"
  | "table"
  | "column"
  | "function"
  | "aggregate-function"
  | "pipe"
  | "comparison-operator"
  | "operator"
  | "has-quantity"
  | "glob"
  | "case"
  | "path-separator"
  | "result-column"
  | "sort"
  | "flag"
  | "alias"
  | "annotation"
  | "annotation-key"
  | "annotation-value"
  | "annotation-bracket"
  | "pipeline"
  | "union"
  | "definition"
  | "bracket"
  | "punctuation"
  | "invalid";

/**
 * A classified span of source. `from` (inclusive) and `to` (exclusive) are offsets in UTF-16 code
 * units, like JavaScript string indices, so `source.slice(token.from, token.to)` is its text.
 */
export interface QuerydownToken {
  from: number;
  to: number;
  kind: QuerydownTokenKind;
}

/**
 * Classifies `source` for syntax highlighting, reading it with the given `grammar`. The tokens are
 * in order, don't overlap, and cover every character except whitespace. Never throws on invalid
 * Querydown: source that doesn't parse is still fully tokenized, falling back from the parser's
 * understanding to a lexical one past the point where parsing failed. Throws a `QuerydownError` of
 * kind `"argument"` for an unknown `grammar`.
 */
export function tokenize(source: string, grammar: QuerydownGrammar): QuerydownToken[];

/**
 * The name of a table, as passed to `compile_sections`: a string for a table in the current schema
 * (`"issues"`), or a list of names for a table in another schema, giving the names of the schema and
 * then the table's (`["sales", "orders"]` for the table written `#/sales/orders` in Querydown).
 */
export type QuerydownTableName = string | string[];

/** Options for {@link QuerydownCompleter.complete}. */
export interface QuerydownCompletionOptions {
  /**
   * How to read the source: `"query"` (the default) for a whole query, or the name of a section
   * for the text of one section of a sectioned query.
   */
  grammar?: QuerydownGrammar;
  /**
   * For a section other than `"definitions"`: the query's base table (which a sectioned query
   * supplies separately), as for `compile_sections`. Columns are offered from it.
   */
  baseTable?: QuerydownTableName;
  /**
   * For a section other than `"definitions"`: the text of the definitions section, so that the
   * constants, functions, computed columns and custom comparisons it defines are offered.
   */
  definitions?: string;
}

/**
 * What a {@link QuerydownCompletionItem} names:
 *
 * - `"table"`: a table from the schema, or a user-defined table
 * - `"column"`: a column (including one output by an earlier pipeline stage)
 * - `"computed-column"`: a computed column defined in the query, e.g. `#users.age = …`
 * - `"custom-comparison"`: a custom comparison defined in the query, e.g. `#issues.comment:@x = …`
 * - `"function"`: a scalar function, built-in or user-defined
 * - `"aggregate-function"`: an aggregate function, applied with `%`
 * - `"window-function"`: a window function, applied after `%%( … )`
 * - `"constant"`: a built-in constant, e.g. `now` (written `@now`)
 * - `"variable"`: a user-defined constant, function parameter or local assignment
 *
 * More kinds may be added in the future, so handle unknown kinds gracefully.
 */
export type QuerydownCompletionKind =
  | "table"
  | "column"
  | "computed-column"
  | "custom-comparison"
  | "function"
  | "aggregate-function"
  | "window-function"
  | "constant"
  | "variable";

/** Something that could be typed at the cursor. */
export interface QuerydownCompletionItem {
  /** The name, as shown and matched against what has been typed so far, e.g. `due date`. */
  label: string;
  kind: QuerydownCompletionKind;
  /** The text to insert, when it differs from `label`, e.g. `` `due date` `` (quoted). */
  insert: string | null;
  /** A short note to show beside the label, e.g. a column's type or a function's usage. */
  detail: string | null;
  /** A longer description, e.g. what a function does. */
  info: string | null;
  /** Ranks the item above (positive) or below (negative) others that match equally well. */
  boost: number;
}

/**
 * Where the cursor is within an annotation: a column annotation (`@{…}`) or a query annotation
 * (`\\\{…}`). Querydown doesn't know which annotations an application accepts, so it leaves
 * completing them to the application.
 */
export interface QuerydownAnnotationPosition {
  /** Which kind of annotation the cursor is in. */
  target: "column" | "query";
  /**
   * The keys and array indices leading from the top-level annotation object to the object or array
   * the cursor is in. When a value is being typed, the last element is its key or index.
   */
  path: (string | number)[];
  /** Whether a key or a value is being typed. */
  slot: "key" | "value";
  /** When a key is being typed, the keys its object already has (before the cursor). */
  keys: string[];
}

/** What could be typed at the cursor. */
export interface QuerydownCompletions {
  /**
   * Where the text the items would replace begins, as a UTF-16 offset: typically the start of the
   * word being typed. (Items aren't filtered by what has been typed so far.)
   */
  from: number;
  /** Where the text the items would replace ends: the cursor. */
  to: number;
  items: QuerydownCompletionItem[];
  /** Set when the cursor is within an annotation, in which case there are no items. */
  annotation: QuerydownAnnotationPosition | null;
}

/**
 * A piece of Querydown code for {@link QuerydownAnalyzer} to analyze or modify, and what kind of
 * code it is:
 *
 * - `"query"`: a whole query, as passed to `compile`.
 * - `"definitions"`: definitions alone: the definitions section of a query, or a prelude that's
 *   being modified itself.
 * - `"conditions"`, `"sorting"`, `"display"`: one section of a query on `baseTable` (a table of the
 *   database, or a user-defined table of the prelude), as passed to `compile_sections`.
 */
export type QuerydownCode =
  | { kind: "query"; code: string }
  | { kind: "definitions"; code: string }
  | { kind: "conditions" | "sorting" | "display"; baseTable: QuerydownTableName; code: string };

/**
 * Something that code can refer to: what a {@link QuerydownModification} renames or removes, and
 * what code is found to depend on ({@link QuerydownDependency}).
 *
 * `schema` is the names of a schema, outermost first (`["billing"]` for the schema of
 * `#/billing/invoices`). For a table, it's empty (or left out) for the current schema. A schema
 * target names a schema other than the current one, along with the schemas nested in it.
 *
 * The definition kinds name a definition written at the top of the prelude or of the code, not one
 * within a subquery. When the prelude and the code both define a name, the target names the
 * prelude's definition. Names are matched as the compiler matches them: those of constants and
 * functions exactly, and the others flexibly.
 *
 * Properties that a target doesn't have are ignored, so a dependency can be given as a target.
 */
export type QuerydownTarget =
  | { kind: "schema"; schema: string[] }
  | { kind: "table"; schema?: string[]; table: string }
  | { kind: "column"; schema?: string[]; table: string; column: string }
  /** A user-defined constant, `@name = …`. */
  | { kind: "constant"; name: string }
  /** A user-defined function, `@@name = …`. */
  | { kind: "function"; name: string }
  /** A computed column, `#table.name = …`. */
  | { kind: "computed-column"; schema?: string[]; table: string; name: string }
  /** A custom comparison, `#table.name:@value = …`. */
  | { kind: "custom-comparison"; schema?: string[]; table: string; name: string }
  /** A user-defined table, `#name = #( … )`. */
  | { kind: "table-definition"; name: string };

/**
 * A change to make to a piece of code, with {@link QuerydownAnalyzer.modify}:
 *
 * - `"rename"`: refer to `target` by the new `name`, which is only its last name: a table stays in
 *   its schema, and a column on its table.
 * - `"remove"`: take out of the code what refers to `target`, which is about to be removed.
 * - `"set-query-annotation"`: set the annotation of a whole query (`\\\{…}`) to `annotation`, which
 *   is an object, or remove it (`null`). Only for code of kind `"query"`.
 * - `"set-column-annotation"`: set the annotation (`@{…}`) of a column of the result to
 *   `annotation`, which is an object, or remove it (`null`). `column` counts from 0, among the
 *   columns that {@link QuerydownAnalysis.columns} lists. For code of kind `"query"` or
 *   `"display"`.
 */
export type QuerydownModification =
  | { kind: "rename"; target: QuerydownTarget; name: string }
  | { kind: "remove"; target: QuerydownTarget }
  | { kind: "set-query-annotation"; annotation: AnnotationValue | null }
  | { kind: "set-column-annotation"; column: number; annotation: AnnotationValue | null };

/**
 * What {@link QuerydownAnalyzer.modify} did: the whole new text of the code, or `modified: false`
 * when the modification doesn't concern the code.
 */
export type QuerydownModOutcome = { modified: true; code: string } | { modified: false };

/** What {@link QuerydownAnalyzer.analyze} is to find out. Each property is optional. */
export interface QuerydownAnalysisRequest {
  /** Whether to list what the code depends on. */
  dependencies?: boolean;
  /** Whether to describe the columns of the code's result. */
  columns?: boolean;
  /** Modifications to try, without making them. */
  dryRuns?: QuerydownModification[];
}

/** Whether a definition is written in the prelude or in the code. */
export type QuerydownDefinedIn = "prelude" | "code";

/**
 * Something that code depends on: a {@link QuerydownTarget} (with its `schema` always present), and,
 * for a definition, where it's written.
 */
export type QuerydownDependency =
  | { kind: "schema"; schema: string[] }
  | { kind: "table"; schema: string[]; table: string }
  | { kind: "column"; schema: string[]; table: string; column: string }
  | { kind: "constant"; name: string; definedIn: QuerydownDefinedIn }
  | { kind: "function"; name: string; definedIn: QuerydownDefinedIn }
  | {
      kind: "computed-column";
      schema: string[];
      table: string;
      name: string;
      definedIn: QuerydownDefinedIn;
    }
  | {
      kind: "custom-comparison";
      schema: string[];
      table: string;
      name: string;
      definedIn: QuerydownDefinedIn;
    }
  | { kind: "table-definition"; name: string; definedIn: QuerydownDefinedIn };

/**
 * The kinds of value that the compiler tells apart. `"time"` is a date with a time of day, with or
 * without a time zone. `"unknown"` is used where the compiler can't tell.
 */
export type QuerydownTypeKind =
  | "text"
  | "number"
  | "date"
  | "time"
  | "duration"
  | "boolean"
  | "array"
  | "json"
  | "unknown";

/** A function applied to a column's values: see {@link QuerydownLineage}. */
export interface QuerydownLineageFunction {
  /** Whether the function takes one value (`|f`), the values of many records (`%f`), or a window. */
  cardinality: "scalar" | "aggregate" | "window";
  name: string;
}

/**
 * The column of the database that a result column's values come from, and the functions applied to
 * them since, innermost first. User-defined functions, computed columns, constants, earlier stages
 * of a pipeline, and user-defined tables are seen through.
 */
export interface QuerydownLineage {
  /** The names of the table's schema, outermost first. Empty for the current schema. */
  schema: string[];
  table: string;
  column: string;
  functions: QuerydownLineageFunction[];
}

/** A column of the result of a query, as {@link QuerydownAnalyzer.analyze} describes it. */
export interface QuerydownColumn {
  type: {
    /** What kind of value the column holds, as far as the compiler can tell. */
    kind: QuerydownTypeKind;
    /**
     * The database's own name for the type (`"text"`, `"timestamptz"`), when the column is a column
     * of the database as it is: one with a lineage that has no functions.
     */
    name: string | null;
  };
  /** The alias that the code gives the column (`-> alias`), or `null`. */
  alias: string | null;
  /**
   * Where the values come from, or `null` when they don't come from one column of the database (a
   * calculation, a literal, a count of records).
   */
  lineage: QuerydownLineage | null;
  /** The column's expression, as compact Querydown code: what would be written after its `$`. */
  expression: string;
}

/**
 * What a modification would do, were it made: change the code, leave it unchanged, or fail with
 * `error`, a plain object with the properties of a {@link QuerydownError}.
 */
export type QuerydownDryRun =
  | { outcome: "modified" }
  | { outcome: "unchanged" }
  | { outcome: "error"; error: QuerydownErrorDetails };

/**
 * What {@link QuerydownAnalyzer.analyze} found out. Each property is there only when the request
 * asked for it.
 */
export interface QuerydownAnalysis {
  /**
   * Everything that the code refers to, itself or through the definitions it uses, including the
   * columns that link the tables it goes between. Each is listed once: schemas, then tables,
   * columns, constants, functions, computed columns, custom comparisons, and user-defined tables.
   * Built-in functions aren't listed.
   */
  dependencies?: QuerydownDependency[];
  /**
   * The columns of the result (of the last stage of a query), one by one, including those that a
   * glob like `$*` stands for. Empty for code of kind `"definitions"`.
   */
  columns?: QuerydownColumn[];
  /** The outcome of each modification of the request's `dryRuns`, in order. */
  dryRuns?: QuerydownDryRun[];
}
"#;

#[wasm_bindgen(typescript_custom_section)]
const TS_APPEND_CONTENT: &'static str = TS_DECLARATIONS;

#[wasm_bindgen]
extern "C" {
    /// The typed `CompileResult` object returned to JavaScript. Backed by a plain object produced by
    /// `serde_wasm_bindgen`; the `typescript_type` gives it an accurate `.d.ts` signature.
    #[wasm_bindgen(typescript_type = "CompileResult")]
    pub type JsCompileResult;

    /// The options object passed to `compile` and `compile_sections`.
    #[wasm_bindgen(typescript_type = "QuerydownCompileOptions")]
    pub type JsCompileOptionsObject;

    /// The options object passed to `QuerydownCompleter.complete`.
    #[wasm_bindgen(typescript_type = "QuerydownCompletionOptions")]
    pub type JsCompletionOptionsObject;

    /// The code passed to `QuerydownAnalyzer.analyze` and `QuerydownAnalyzer.modify`.
    #[wasm_bindgen(typescript_type = "QuerydownCode")]
    pub type JsCodeObject;

    /// The request passed to `QuerydownAnalyzer.analyze`.
    #[wasm_bindgen(typescript_type = "QuerydownAnalysisRequest")]
    pub type JsAnalysisRequestObject;

    /// The modification passed to `QuerydownAnalyzer.modify`.
    #[wasm_bindgen(typescript_type = "QuerydownModification")]
    pub type JsModificationObject;
}

/// The `name` given to every error thrown by this package.
const ERROR_NAME: &str = "QuerydownError";

/// The `QuerydownSection` naming a section of a sectioned query.
fn section_id(section: Section) -> &'static str {
    match section {
        Section::Prelude => "prelude",
        Section::Definitions => "definitions",
        Section::Conditions => "conditions",
        Section::Sorting => "sorting",
        Section::Display => "display",
    }
}

/// How a section is named at the start of an error message.
fn section_title(section: Section) -> &'static str {
    match section {
        Section::Prelude => "Prelude",
        Section::Definitions => "Definitions",
        Section::Conditions => "Conditions",
        Section::Sorting => "Sort",
        Section::Display => "Display",
    }
}

/// The source text of each section of a sectioned query, to which the locations of errors in it
/// refer.
struct SectionSources<'a> {
    definitions: &'a str,
    conditions: &'a str,
    sorting: &'a str,
    display: &'a str,
}

impl SectionSources<'_> {
    fn get(&self, section: Section) -> &str {
        match section {
            // A sectioned query has no prelude, so nothing in it is located there.
            Section::Prelude => "",
            Section::Definitions => self.definitions,
            Section::Conditions => self.conditions,
            Section::Sorting => self.sorting,
            Section::Display => self.display,
        }
    }
}

/// A [`Position`] re-expressed in UTF-16 code units, as JavaScript measures strings.
#[derive(Serialize)]
struct JsPosition {
    offset: usize,
    line: usize,
    column: usize,
}

#[derive(Serialize)]
struct JsSpan {
    start: JsPosition,
    end: JsPosition,
}

#[derive(Serialize)]
struct JsLabel {
    span: JsSpan,
    message: String,
}

/// The extra properties copied onto the thrown JS `Error`. See `QuerydownError` in the TypeScript
/// declarations above.
#[derive(Serialize)]
struct JsErrorDetails {
    kind: &'static str,
    reason: String,
    section: Option<&'static str>,
    span: Option<JsSpan>,
    labels: Vec<JsLabel>,
    expected: Vec<String>,
    found: Option<String>,
    hint: Option<String>,
}

fn to_js_position(source: &str, position: &Position) -> JsPosition {
    // `position.offset` is a byte offset at a char boundary (guaranteed by `Position`), so these
    // slices are safe.
    let before = &source[..position.offset.min(source.len())];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    JsPosition {
        offset: before.encode_utf16().count(),
        line: position.line,
        column: before[line_start..].encode_utf16().count() + 1,
    }
}

fn to_js_span(source: &str, span: &Span) -> JsSpan {
    JsSpan {
        start: to_js_position(source, &span.start),
        end: to_js_position(source, &span.end),
    }
}

/// Builds a JS `Error` carrying the given details, with `name` set to [`ERROR_NAME`].
fn make_js_error(message: &str, details: JsErrorDetails) -> JsValue {
    let error = js_sys::Error::new(message);
    error.set_name(ERROR_NAME);
    // `null` (rather than `undefined`) for absent values, to match the TypeScript declarations.
    let serializer = serde_wasm_bindgen::Serializer::new().serialize_missing_as_null(true);
    if let Ok(details) = details.serialize(&serializer) {
        js_sys::Object::assign(&error, &details.unchecked_into());
    }
    error.into()
}

/// A `QuerydownError`'s properties as a plain object, with its `message`: how an error is given
/// within a result (a dry run's), rather than thrown. See `QuerydownErrorDetails` in the
/// TypeScript declarations above.
#[derive(Serialize)]
struct JsErrorObject {
    message: String,
    #[serde(flatten)]
    details: JsErrorDetails,
}

/// Converts a Querydown [`Error`] into a thrown `QuerydownError`. `source` is the text the error's
/// spans refer to: the whole query, or the text of the error's section.
fn to_js_error(err: &Error, source: &str) -> JsValue {
    let JsErrorObject { message, details } = error_object(err, source);
    make_js_error(&message, details)
}

/// The message and the other properties of the `QuerydownError` for a Querydown [`Error`]. `source`
/// is the text the error's spans refer to.
fn error_object(err: &Error, source: &str) -> JsErrorObject {
    let kind = match err.kind {
        ErrorKind::Syntax => "syntax",
        ErrorKind::Schema => "schema",
        ErrorKind::Modification => "modification",
        // `ErrorKind` is non-exhaustive: a kind added later is reported as a compile error until
        // it's given a name here.
        _ => "compile",
    };
    let message = match err.section {
        Some(section) => format!("{} section: {err}", section_title(section)),
        None => err.to_string(),
    };
    let details = JsErrorDetails {
        kind,
        reason: err.message.clone(),
        section: err.section.map(section_id),
        span: err.span.as_ref().map(|span| to_js_span(source, span)),
        labels: err
            .labels
            .iter()
            .map(|label| JsLabel {
                span: to_js_span(source, &label.span),
                message: label.message.clone(),
            })
            .collect(),
        expected: err.expected.clone(),
        found: err.found.clone(),
        hint: err.hint.clone(),
    };
    JsErrorObject { message, details }
}

/// Builds a `QuerydownError` of kind `"argument"`, for invalid arguments other than the query and
/// schema.
fn argument_error(message: String) -> JsValue {
    let details = JsErrorDetails {
        kind: "argument",
        reason: message.clone(),
        section: None,
        span: None,
        labels: Vec::new(),
        expected: Vec::new(),
        found: None,
        hint: None,
    };
    make_js_error(&message, details)
}

fn parse_dialect(dialect: &str) -> Result<Box<dyn Dialect>, JsValue> {
    match dialect {
        "postgres" => Ok(Box::new(Postgres())),
        "duckdb" => Ok(Box::new(DuckDB())),
        _ => Err(argument_error(format!(
            "Invalid dialect `{dialect}`. Expected \"postgres\" or \"duckdb\"."
        ))),
    }
}

/// Reads an optional options object passed from JavaScript, treating `undefined` and `null` as
/// all-default options. `what` names the options in the error thrown when they are invalid.
fn read_options<T: DeserializeOwned + Default>(
    options: Option<JsValue>,
    what: &str,
) -> Result<T, JsValue> {
    match options {
        Some(value) if !value.is_undefined() && !value.is_null() => {
            serde_wasm_bindgen::from_value(value)
                .map_err(|e| argument_error(format!("Invalid {what} options: {e}")))
        }
        _ => Ok(T::default()),
    }
}

/// The options accepted by [`compile`] and [`compile_sections`]; see `QuerydownCompileOptions` in
/// the TypeScript declarations above.
#[derive(Deserialize, Default)]
struct JsCompileOptions {
    limit: Option<u64>,
    offset: Option<u64>,
}

/// Builds a [`Compiler`] for the given schema, dialect, and options, mapping any setup error to a
/// thrown `QuerydownError`.
fn make_compiler(
    schema_json: &str,
    dialect: &str,
    compile_options: JsCompileOptions,
) -> Result<Compiler, JsValue> {
    let options = Options {
        dialect: parse_dialect(dialect)?,
        identifier_resolution: IdentifierResolution::Flexible,
        limit: compile_options.limit,
        offset: compile_options.offset,
    };
    Compiler::new(schema_json, options).map_err(|e| to_js_error(&e, schema_json))
}

/// Serializes a [`CompileResult`] into the typed JS object returned to callers.
fn to_js_result(result: &CompileResult) -> Result<JsCompileResult, JsValue> {
    // JSON-compatible, as `CompileResult` is declared: annotation objects become plain objects
    // rather than `Map`s, and absent annotations become `null` rather than `undefined`.
    result
        .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
        .map(|value| value.unchecked_into())
        .map_err(|e| JsError::new(&e.to_string()).into())
}

/// Return the static SQL query that introspects a database of the given dialect to produce the
/// schema JSON consumed by [`compile`]. The query yields a single row with a single column
/// containing the JSON. Throws a `QuerydownError` of kind `"argument"` for an unknown dialect.
#[wasm_bindgen]
pub fn introspection_sql(dialect: &str) -> Result<String, JsValue> {
    Ok(parse_dialect(dialect)?.introspection_sql().to_string())
}

/// Compiles whole-query Querydown source into SQL plus its annotations, returning a typed
/// `CompileResult` object. Failures are thrown as `QuerydownError`s, whose spans refer to `input`.
/// The optional `options` supply a limit and offset for the result set; invalid options are thrown
/// as a `QuerydownError` of kind `"argument"`.
#[wasm_bindgen]
pub fn compile(
    schema_json: &str,
    dialect: &str,
    input: String,
    options: Option<JsCompileOptionsObject>,
) -> Result<JsCompileResult, JsValue> {
    let options = read_options(options.map(JsValue::from), "compile")?;
    let compiler = make_compiler(schema_json, dialect, options)?;
    let result = compiler
        .compile(input.clone())
        .map_err(|e| to_js_error(&e, &input))?;
    to_js_result(&result)
}

/// Compiles a query supplied as independently-parsed sections — definitions, conditions, sorting,
/// and display — plus a base table, returning the same typed `CompileResult` as [`compile`].
///
/// Each section is parsed with its own parser, so one section's syntax cannot leak into another (a
/// stray display `$` in the sort input is reported as a sort error rather than silently altering the
/// result set). An error's `section` names the section it is located in, its `span` is relative to
/// that section's text, and its `message` is prefixed with the section's name. This applies to
/// compile errors as well as syntax errors; only an error with no location (e.g. about the
/// `base_table`) has no section. The optional `options` are as for [`compile`].
///
/// The `base_table` is a `QuerydownTableName`: a string for a table in the current schema, or a list
/// of the names of a schema and a table in it. An invalid one throws a `QuerydownError` of kind
/// `"argument"`.
// The parameters are the function's positional JS arguments, so they can't be bundled into a struct.
#[allow(clippy::too_many_arguments)]
#[wasm_bindgen]
pub fn compile_sections(
    schema_json: &str,
    dialect: &str,
    #[wasm_bindgen(unchecked_param_type = "QuerydownTableName")] base_table: JsValue,
    definitions: &str,
    conditions: &str,
    sorting: &str,
    display: &str,
    options: Option<JsCompileOptionsObject>,
) -> Result<JsCompileResult, JsValue> {
    let options = read_options(options.map(JsValue::from), "compile")?;
    let base_table = serde_wasm_bindgen::from_value::<JsTableName>(base_table)
        .ok()
        .and_then(JsTableName::into_table_name)
        .ok_or_else(|| {
            argument_error(
                "Invalid base table. Expected a table's name, or a list of the names of a schema \
                 and a table in it."
                    .to_string(),
            )
        })?;
    let sources = SectionSources {
        definitions,
        conditions,
        sorting,
        display,
    };
    // Every error's locations refer to the text of the section it names.
    let to_js_error = |e: Error| match e.section {
        Some(section) => to_js_error(&e, sources.get(section)),
        None => to_js_error(&e, ""),
    };
    let query = Query::from_parts(
        base_table,
        parse_definitions(definitions).map_err(to_js_error)?,
        parse_conditions(conditions).map_err(to_js_error)?,
        parse_sorting(sorting).map_err(to_js_error)?,
        parse_display(display).map_err(to_js_error)?,
    );
    let compiler = make_compiler(schema_json, dialect, options)?;
    let result = compiler.compile_query(query).map_err(to_js_error)?;
    to_js_result(&result)
}

/// A table's name as JavaScript gives it; see `QuerydownTableName` in the TypeScript declarations
/// above.
#[derive(Deserialize)]
#[serde(untagged)]
enum JsTableName {
    Name(String),
    Path(Vec<String>),
}

impl JsTableName {
    /// The table named, or `None` for an empty list.
    fn into_table_name(self) -> Option<TableName> {
        match self {
            JsTableName::Name(name) => Some(TableName::new(name)),
            JsTableName::Path(mut names) => {
                let name = names.pop()?;
                Some(TableName::in_schema(names, name))
            }
        }
    }
}

/// One token returned by [`tokenize`]; see `QuerydownToken` in the TypeScript declarations above.
#[derive(Serialize)]
struct JsToken {
    from: usize,
    to: usize,
    kind: &'static str,
}

fn parse_grammar(grammar: &str) -> Result<highlight::Grammar, JsValue> {
    use highlight::Grammar as G;
    match grammar {
        "query" => Ok(G::Query),
        "definitions" => Ok(G::Definitions),
        "conditions" => Ok(G::Conditions),
        "sorting" => Ok(G::Sorting),
        "display" => Ok(G::Display),
        _ => Err(argument_error(format!(
            "Invalid grammar `{grammar}`. Expected \"query\", \"definitions\", \"conditions\", \
             \"sorting\", or \"display\"."
        ))),
    }
}

/// Converts tokens' byte spans into UTF-16 `from`/`to` offsets. Relies on the tokens being in order
/// and non-overlapping, so that a single pass over `source` suffices.
fn to_js_tokens(source: &str, tokens: Vec<highlight::Token>) -> Vec<JsToken> {
    let mut byte = 0;
    let mut utf16 = 0;
    let mut advance = |to: usize| {
        utf16 += source[byte..to].encode_utf16().count();
        byte = to;
        utf16
    };
    tokens
        .into_iter()
        .map(|token| JsToken {
            from: advance(token.span.start),
            to: advance(token.span.end),
            kind: token.kind.as_str(),
        })
        .collect()
}

/// Classifies `source` for syntax highlighting, reading it with the given grammar (`"query"` or a
/// section name). Returns an array of `{ from, to, kind }` tokens with UTF-16 offsets. Never throws
/// for invalid Querydown; throws a `QuerydownError` of kind `"argument"` for an unknown grammar.
#[wasm_bindgen(skip_typescript)]
pub fn tokenize(source: &str, grammar: &str) -> Result<JsValue, JsValue> {
    let tokens = highlight::tokenize(source, parse_grammar(grammar)?);
    serde_wasm_bindgen::to_value(&to_js_tokens(source, tokens))
        .map_err(|e| JsError::new(&e.to_string()).into())
}

/// Autocompletion for Querydown source against a schema. The schema is parsed once, when the
/// completer is created, so create one per schema and reuse it.
#[wasm_bindgen(js_name = QuerydownCompleter)]
pub struct Completer {
    compiler: Compiler,
}

/// The options accepted by [`Completer::complete`]; see `QuerydownCompletionOptions` in the
/// TypeScript declarations above.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct JsCompletionOptions {
    grammar: Option<String>,
    base_table: Option<JsTableName>,
    definitions: Option<String>,
}

/// The completions returned by [`Completer::complete`], with UTF-16 offsets; see
/// `QuerydownCompletions` in the TypeScript declarations above.
#[derive(Serialize)]
struct JsCompletions<'a> {
    from: usize,
    to: usize,
    items: &'a [completion::CompletionItem],
    annotation: &'a Option<completion::AnnotationPosition>,
}

#[wasm_bindgen(js_class = QuerydownCompleter)]
impl Completer {
    /// Creates a completer for the database described by `schemaJson` (as for `compile`). Throws a
    /// `QuerydownError` of kind `"schema"` if the schema is invalid.
    #[wasm_bindgen(constructor)]
    pub fn new(
        #[wasm_bindgen(js_name = schemaJson)] schema_json: &str,
    ) -> Result<Completer, JsValue> {
        // The dialect doesn't affect completion.
        let compiler = make_compiler(schema_json, "postgres", JsCompileOptions::default())?;
        Ok(Completer { compiler })
    }

    /// Lists what could be typed at `cursor` (a UTF-16 offset) in `source`. Never throws on invalid
    /// Querydown, which is what source being edited usually is; throws a `QuerydownError` of kind
    /// `"argument"` for an unknown grammar.
    #[wasm_bindgen(unchecked_return_type = "QuerydownCompletions")]
    pub fn complete(
        &self,
        source: &str,
        cursor: usize,
        options: Option<JsCompletionOptionsObject>,
    ) -> Result<JsValue, JsValue> {
        let options: JsCompletionOptions = read_options(options.map(JsValue::from), "completion")?;
        let grammar = parse_grammar(options.grammar.as_deref().unwrap_or("query"))?;
        let base_table = match options.base_table {
            None => None,
            Some(name) => Some(name.into_table_name().ok_or_else(|| {
                argument_error("Invalid completion options: `baseTable` is empty.".to_string())
            })?),
        };
        let completions = self.compiler.complete(&completion::CompletionRequest {
            source,
            cursor: utf16_to_byte_offset(source, cursor),
            grammar,
            base_table: base_table.as_ref(),
            definitions: options.definitions.as_deref(),
        });
        let utf16 = |byte: usize| source[..byte].encode_utf16().count();
        let result = JsCompletions {
            from: utf16(completions.from),
            to: utf16(completions.to),
            items: &completions.items,
            annotation: &completions.annotation,
        };
        result
            .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
            .map_err(|e| JsError::new(&e.to_string()).into())
    }
}

/// The byte offset in `source` of the UTF-16 `offset`, clamped to `source`. An offset within a
/// character (between the two halves of a surrogate pair) is rounded down to its start.
fn utf16_to_byte_offset(source: &str, offset: usize) -> usize {
    let mut utf16 = 0;
    for (byte, c) in source.char_indices() {
        utf16 += c.len_utf16();
        if utf16 > offset {
            return byte;
        }
    }
    source.len()
}

/// A piece of code as JavaScript gives it; see `QuerydownCode` in the TypeScript declarations above.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsCode {
    kind: JsCodeKind,
    code: String,
    #[serde(default)]
    base_table: Option<JsTableName>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
enum JsCodeKind {
    Query,
    Definitions,
    Conditions,
    Sorting,
    Display,
}

/// A piece of code to analyze or modify, read from a [`JsCode`] and checked.
#[derive(Debug, PartialEq)]
struct CodeInput {
    kind: JsCodeKind,
    text: String,
    /// The base table of a section, and `None` for a query or definitions.
    base_table: Option<TableName>,
}

impl CodeInput {
    /// Checks that a section has its base table. Returns the message of the `"argument"` error to
    /// throw if not.
    fn new(code: JsCode) -> Result<CodeInput, String> {
        let base_table = match code.kind {
            JsCodeKind::Query | JsCodeKind::Definitions => None,
            JsCodeKind::Conditions | JsCodeKind::Sorting | JsCodeKind::Display => {
                let table = code.base_table.and_then(JsTableName::into_table_name);
                Some(table.ok_or_else(|| {
                    "Invalid code: a section of a query needs its `baseTable`: a table's name, or \
                     a list of the names of a schema and a table in it."
                        .to_string()
                })?)
            }
        };
        Ok(CodeInput {
            kind: code.kind,
            text: code.code,
            base_table,
        })
    }

    fn read(value: JsValue) -> Result<CodeInput, JsValue> {
        let code: JsCode = serde_wasm_bindgen::from_value(value)
            .map_err(|e| argument_error(format!("Invalid code: {e}")))?;
        CodeInput::new(code).map_err(argument_error)
    }

    fn code(&self) -> Code<'_> {
        let code = &self.text;
        match (self.kind, &self.base_table) {
            (JsCodeKind::Query, _) => Code::Query(code),
            (JsCodeKind::Definitions, _) => Code::Definitions(code),
            (JsCodeKind::Conditions, Some(base_table)) => Code::Conditions { base_table, code },
            (JsCodeKind::Sorting, Some(base_table)) => Code::Sorting { base_table, code },
            (JsCodeKind::Display, Some(base_table)) => Code::Display { base_table, code },
            (_, None) => unreachable!("`CodeInput::new` checks that a section has a base table"),
        }
    }
}

/// The text that the locations of `err`, an error about some code and its prelude, are in: the
/// prelude's when the error names [`Section::Prelude`], and otherwise the code's (which is the
/// section it names, if it names one).
fn source_of<'a>(err: &Error, prelude: &'a str, code: &'a str) -> &'a str {
    match err.section {
        Some(Section::Prelude) => prelude,
        _ => code,
    }
}

/// Reads an argument from JavaScript with serde, throwing an `"argument"` error that starts with
/// `what` if it's invalid.
fn read_argument<T: DeserializeOwned>(value: JsValue, what: &str) -> Result<T, JsValue> {
    serde_wasm_bindgen::from_value(value)
        .map_err(|e| argument_error(format!("Invalid {what}: {e}")))
}

/// Static analysis and code mods for Querydown code against a schema: what code depends on, what
/// the columns of its result are, and changes to it, such as renaming a column that it refers to.
/// The schema is parsed once, when the analyzer is created, so create one per schema and reuse it.
#[wasm_bindgen(js_name = QuerydownAnalyzer)]
pub struct Analyzer {
    compiler: Compiler,
}

#[wasm_bindgen(js_class = QuerydownAnalyzer)]
impl Analyzer {
    /// Creates an analyzer for the database described by `schemaJson` (as for `compile`). Throws a
    /// `QuerydownError` of kind `"schema"` if the schema is invalid.
    #[wasm_bindgen(constructor)]
    pub fn new(
        #[wasm_bindgen(js_name = schemaJson)] schema_json: &str,
    ) -> Result<Analyzer, JsValue> {
        // The dialect doesn't affect what code means, or whether it compiles.
        let compiler = make_compiler(schema_json, "postgres", JsCompileOptions::default())?;
        Ok(Analyzer { compiler })
    }

    /// Analyzes `code`, which has the definitions of `prelude` before its own (pass `""` for none),
    /// and reports what `request` asks for.
    ///
    /// Throws a `QuerydownError` if the code or the prelude doesn't parse, or doesn't compile
    /// against the schema: its `section` is `"prelude"` when the error is in the prelude, and its
    /// locations are then within the prelude's text. A modification of a dry run that can't be
    /// made is no failure: its error is in the result. Throws a `QuerydownError` of kind
    /// `"argument"` for invalid `code` or `request`.
    #[wasm_bindgen(unchecked_return_type = "QuerydownAnalysis")]
    pub fn analyze(
        &self,
        prelude: &str,
        code: JsCodeObject,
        request: JsAnalysisRequestObject,
    ) -> Result<JsValue, JsValue> {
        let code = CodeInput::read(code.into())?;
        let request: AnalysisRequest = read_argument(request.into(), "analysis request")?;
        let analysis = self
            .compiler
            .analyze(prelude, code.code(), &request)
            .map_err(|e| to_js_error(&e, source_of(&e, prelude, &code.text)))?;
        let serializer = serde_wasm_bindgen::Serializer::json_compatible();
        let to_js = |e: serde_wasm_bindgen::Error| JsValue::from(JsError::new(&e.to_string()));
        let value = analysis.serialize(&serializer).map_err(to_js)?;
        // A dry run's error is given as the binding gives any error: with its locations in UTF-16,
        // within the text that it names.
        if let Some(dry_runs) = &analysis.dry_runs {
            let js_dry_runs = js_sys::Reflect::get(&value, &"dryRuns".into())?;
            for (index, dry_run) in dry_runs.iter().enumerate() {
                let Some(error) = &dry_run.error else {
                    continue;
                };
                let source = source_of(error, prelude, &code.text);
                let error = error_object(error, source)
                    .serialize(&serializer)
                    .map_err(to_js)?;
                let js_dry_run = js_sys::Reflect::get_u32(&js_dry_runs, index as u32)?;
                js_sys::Reflect::set(&js_dry_run, &"error".into(), &error)?;
            }
        }
        Ok(value)
    }

    /// Makes `modification` to `code`, which has the definitions of `prelude` before its own (pass
    /// `""` for none). Returns `{ modified: true, code }` with the whole new text of the code, or
    /// `{ modified: false }` if the modification doesn't concern it. The prelude is never changed:
    /// to modify a prelude, pass it as code of kind `"definitions"`, with no prelude.
    ///
    /// Throws a `QuerydownError` if the code or the prelude doesn't parse, or doesn't compile (as
    /// for `analyze`), or of kind `"modification"` if the modification can't be made. Throws a
    /// `QuerydownError` of kind `"argument"` for invalid `code` or `modification`.
    #[wasm_bindgen(unchecked_return_type = "QuerydownModOutcome")]
    pub fn modify(
        &self,
        prelude: &str,
        code: JsCodeObject,
        modification: JsModificationObject,
    ) -> Result<JsValue, JsValue> {
        let code = CodeInput::read(code.into())?;
        let modification: Modification = read_argument(modification.into(), "modification")?;
        let outcome = self
            .compiler
            .modify(prelude, code.code(), &modification)
            .map_err(|e| to_js_error(&e, source_of(&e, prelude, &code.text)))?;
        outcome
            .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
            .map_err(|e| JsError::new(&e.to_string()).into())
    }
}

/// Returns true if `value` is a `QuerydownError` thrown by this package. (Its TypeScript signature,
/// a type guard, is declared in the custom section above.)
#[wasm_bindgen(skip_typescript)]
pub fn is_querydown_error(value: &JsValue) -> bool {
    value
        .dyn_ref::<js_sys::Error>()
        .map_or(false, |error| error.name() == ERROR_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every token kind is declared in the TypeScript `QuerydownTokenKind` union.
    #[test]
    fn test_typescript_declares_every_token_kind() {
        for kind in highlight::TokenKind::ALL {
            let member = format!("| \"{}\"", kind.as_str());
            assert!(
                TS_DECLARATIONS.contains(&member),
                "`QuerydownTokenKind` is missing {member}"
            );
        }
    }

    /// Every completion kind is declared in the TypeScript `QuerydownCompletionKind` union.
    #[test]
    fn test_typescript_declares_every_completion_kind() {
        for kind in completion::CompletionKind::ALL {
            let member = format!("| \"{}\"", kind.as_str());
            assert!(
                TS_DECLARATIONS.contains(&member),
                "`QuerydownCompletionKind` is missing {member}"
            );
        }
    }

    /// Every kind of target and of modification is declared in the TypeScript types, with the
    /// properties that it serializes to.
    #[test]
    fn test_typescript_declares_every_target_and_modification() {
        let targets = [
            Target::schema(["s"]),
            Target::table("t"),
            Target::column("t", "c"),
            Target::constant("c"),
            Target::function("f"),
            Target::computed_column("t", "c"),
            Target::custom_comparison("t", "c"),
            Target::table_definition("t"),
        ];
        let modifications = [
            Modification::rename(Target::table("t"), "u"),
            Modification::remove(Target::table("t")),
            Modification::set_query_annotation(None),
            Modification::set_column_annotation(0, None),
        ];
        let targets = targets.iter().map(|t| serde_json::to_value(t).unwrap());
        let modifications = modifications
            .iter()
            .map(|m| serde_json::to_value(m).unwrap());
        for value in targets.chain(modifications) {
            let object = value.as_object().unwrap();
            let kind = object["kind"].as_str().unwrap();
            let declaration = format!("{{ kind: \"{kind}\";");
            let line = TS_DECLARATIONS
                .lines()
                .find(|line| line.contains(&declaration))
                .unwrap_or_else(|| panic!("no TypeScript declaration for {value}"));
            for key in object.keys() {
                assert!(
                    line.contains(&format!(" {key}")),
                    "the declaration of `{kind}` lacks `{key}`: {line}"
                );
            }
        }
    }

    fn compiler() -> Compiler {
        let schema = r#"{
            "tables": [
                {"name": "t", "columns": [{"name": "id", "type": "integer"}, {"name": "name", "type": "text"}]}
            ],
            "links": []
        }"#;
        make_compiler(schema, "postgres", JsCompileOptions::default()).unwrap()
    }

    fn read_code(json: serde_json::Value) -> Result<CodeInput, String> {
        let code: JsCode = serde_json::from_value(json).map_err(|e| e.to_string())?;
        CodeInput::new(code)
    }

    #[test]
    fn test_code_is_read_by_kind() {
        let code = read_code(serde_json::json!({"kind": "query", "code": "#t"})).unwrap();
        assert_eq!(code.code(), Code::Query("#t"));
        let code = read_code(serde_json::json!({"kind": "definitions", "code": "@a = 1"})).unwrap();
        assert_eq!(code.code(), Code::Definitions("@a = 1"));
        let code =
            read_code(serde_json::json!({"kind": "display", "baseTable": "t", "code": "$id"}))
                .unwrap();
        let t = TableName::new("t");
        assert_eq!(
            code.code(),
            Code::Display {
                base_table: &t,
                code: "$id"
            }
        );
        let code = read_code(serde_json::json!({
            "kind": "conditions", "baseTable": ["s", "u"], "code": "id:1"
        }))
        .unwrap();
        let u = TableName::in_schema(vec!["s".to_string()], "u");
        assert_eq!(
            code.code(),
            Code::Conditions {
                base_table: &u,
                code: "id:1"
            }
        );
        // A section needs its base table.
        for json in [
            serde_json::json!({"kind": "sorting", "code": ""}),
            serde_json::json!({"kind": "sorting", "baseTable": [], "code": ""}),
        ] {
            let error = read_code(json).unwrap_err();
            assert!(error.contains("`baseTable`"), "{error}");
        }
        assert!(read_code(serde_json::json!({"kind": "nope", "code": ""})).is_err());
    }

    /// An error in the prelude is located within the prelude's text, in UTF-16 code units, and
    /// one in the code within the code's.
    #[test]
    fn test_errors_are_located_in_the_text_they_name() {
        let compiler = compiler();
        let prelude = "@a = '😀' + nope";
        let code = "#t $@a";
        let error = compiler
            .analyze(prelude, Code::Query(code), &AnalysisRequest::new())
            .unwrap_err();
        assert_eq!(error.section, Some(Section::Prelude));
        let object = error_object(&error, source_of(&error, prelude, code));
        let span = object.details.span.unwrap();
        // `😀` is 4 bytes, but 2 UTF-16 code units.
        assert_eq!((span.start.offset, span.end.offset), (12, 16));
        assert_eq!(span.start.column, 13);
        assert_eq!(object.details.section, Some("prelude"));
        assert!(
            object.message.starts_with("Prelude section: "),
            "{}",
            object.message
        );

        let code = "#t '😀' $nope";
        let error = compiler
            .analyze("@a = 1", Code::Query(code), &AnalysisRequest::new())
            .unwrap_err();
        assert_eq!(error.section, None);
        let span = error_object(&error, source_of(&error, "@a = 1", code))
            .details
            .span
            .unwrap();
        assert_eq!((span.start.offset, span.end.offset), (9, 13));
    }

    #[test]
    fn test_modification_errors_have_their_own_kind() {
        let compiler = compiler();
        let remove = Modification::remove(Target::table("t"));
        let error = compiler
            .modify("", Code::Query("#t $id"), &remove)
            .unwrap_err();
        let object = error_object(&error, "#t $id");
        assert_eq!(object.details.kind, "modification");
    }

    #[test]
    fn test_utf16_to_byte_offset() {
        // `é` is 2 bytes and 1 UTF-16 unit; `😀` is 4 bytes and 2 units.
        let source = "é😀x";
        let offsets: Vec<usize> = (0..6).map(|i| utf16_to_byte_offset(source, i)).collect();
        assert_eq!(offsets, [0, 2, 2, 6, 7, 7]);
    }

    #[test]
    fn test_token_offsets_are_utf16() {
        // `😀` is 4 bytes in UTF-8 but 2 code units in UTF-16.
        let source = "a:'😀' b";
        let tokens = highlight::tokenize(source, highlight::Grammar::Conditions);
        let offsets: Vec<_> = to_js_tokens(source, tokens)
            .into_iter()
            .map(|t| (t.from, t.to, t.kind))
            .collect();
        assert_eq!(
            offsets,
            [
                (0, 1, "column"),
                (1, 2, "comparison-operator"),
                (2, 6, "string"),
                (7, 8, "search-term"),
            ]
        );
    }
}
