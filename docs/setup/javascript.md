# JavaScript

The `querydown-js` package is the Querydown compiler, built to WebAssembly. It lets a JavaScript or TypeScript application compile queries in the browser, with no server involved, or in Node.js. It comes with TypeScript types.

If you haven't yet, [install the package](./installation.md#install-the-javascript-package).

## Load the compiler

The package loads its WebAssembly when you call its `init` function, rather than when you import it, so you decide when to fetch the `.wasm` file.

1. Import the package's `init` function, and the URL of the `.wasm` file. With Vite, a `?url` import gives you the URL of a file that Vite serves:

    ```ts
    import init from "querydown-js";
    import wasmUrl from "querydown-js/querydown_js_bg.wasm?url";
    ```

1. Call `init` once, when your application starts, and wait for it:

    ```ts
    await init({ module_or_path: wasmUrl });
    ```

    Every other function of the package throws if you call it before `init` has finished.

In Node.js there's no URL to fetch, so pass `init` the contents of the file instead:

```ts
import { readFile } from "node:fs/promises";
import init from "querydown-js";

const wasm = await readFile(new URL(import.meta.resolve("querydown-js/querydown_js_bg.wasm")));
await init({ module_or_path: wasm });
```

## Compile a query

1. Get your database's schema as a JSON string. To begin with, [generate it with the CLI](./cli.md#generate-your-schema-file). Later, your application can run the [introspection query](#introspection_sql) itself.

1. Compile a query for your dialect, `"postgres"` or `"duckdb"`:

    ```ts
    import { compile } from "querydown-js";

    const result = compile(schemaJson, "postgres", "#issues status:open $title @{width:300}");
    ```

1. Run `result.sql` against your database. Querydown doesn't connect to a database itself.

    ```ts
    console.log(result.sql);
    console.log(result.columnAnnotations); // [{ width: 300 }]
    ```

1. Catch the error that `compile` throws when the query is invalid, and show it to whoever wrote the query:

    ```ts
    import { compile, is_querydown_error } from "querydown-js";

    try {
      run(compile(schemaJson, "postgres", input).sql);
    } catch (error) {
      if (!is_querydown_error(error)) throw error;
      showMessage(error.hint ? `${error.message} ${error.hint}` : error.message);
    }
    ```

    The error also says where in the query the problem is. See [errors](../errors.md#javascript).

## Functions

### `compile`

```ts
function compile(
  schemaJson: string,
  dialect: string,
  input: string,
  options?: QuerydownCompileOptions,
): CompileResult;
```

Compiles a whole query, `input`, against the schema, for a dialect (`"postgres"` or `"duckdb"`). It throws a [`QuerydownError`](../errors.md#javascript) if the query, the schema, or another argument is invalid.

The `options` control pagination, which belongs to your application rather than to the query's author. See [limit and offset](../language.md#limit-and-offset).

| Option | Type | Meaning |
| -- | -- | -- |
| `limit` | `number \| null` | The most rows the query may return |
| `offset` | `number \| null` | The number of rows to skip before returning any |

Each must be a non-negative integer. Leave one out, or pass `null`, for no limit or no offset.

```ts
// The third page of 50 issues
const { sql } = compile(schemaJson, "postgres", String.raw`#issues \\id $title`, {
  limit: 50,
  offset: 100,
});
```

The result has the SQL, and the [annotations](../language.md#annotations) that the query carries:

```ts
interface CompileResult {
  sql: string;
  // One entry for each column of the results, in order. `null` for a column without an annotation.
  columnAnnotations: (AnnotationValue | null)[];
  // The query's own annotation, or `null` if it has none.
  queryAnnotation: AnnotationValue | null;
}

type AnnotationValue =
  | null
  | boolean
  | number
  | string
  | AnnotationValue[]
  | { [key: string]: AnnotationValue };
```

### `compile_sections`

```ts
function compile_sections(
  schemaJson: string,
  dialect: string,
  baseTable: string | string[],
  definitions: string,
  conditions: string,
  sorting: string,
  display: string,
  options?: QuerydownCompileOptions,
): CompileResult;
```

Compiles a query that your application holds in parts, as a query builder with several inputs would, instead of as one piece of text.

| Parameter | Holds |
| -- | -- |
| `baseTable` | The name of the query's base table, without a `#`. For a table in [another schema](../language.md#tables-in-other-schemas), a list of the schema's names and then the table's: `["billing", "invoices"]` for `#/billing/invoices`. |
| `definitions` | [Definitions](../language.md#variables): constants, functions, computed columns, and so on |
| `conditions` | The [conditions](../language.md#comparisons-and-conditions) |
| `sorting` | [Sorting expressions](../language.md#sorting-outside-of-result-columns), each prefixed with `\\` |
| `display` | The [result columns](../language.md#result-columns), each prefixed with `$` |

Each section is parsed on its own, so the syntax of one can't leak into another: a `$` typed into the sorting input is an error, not a result column. An error [names the section](../errors.md#errors-in-a-section) it's in.

It takes the same `options` and returns the same `CompileResult` as [`compile`](#compile), though `queryAnnotation` is always `null`, as the sections have nowhere to write one.

The `definitions` section is also where your application can [supply definitions for its users](./rust.md#supply-definitions-for-your-users), such as custom comparisons, ahead of what they write.

### `introspection_sql`

```ts
function introspection_sql(dialect: string): string;
```

Returns the SQL query that makes a database of the given dialect describe itself. Run it against your database, and it returns one row with one column: the schema JSON to pass to `compile`. See [introspection](./introspection.md).

### `tokenize`

```ts
function tokenize(source: string, grammar: QuerydownGrammar): QuerydownToken[];
```

Classifies Querydown source into tokens, for **syntax highlighting**. The `grammar` says how to read the source: `"query"` for a whole query, or `"definitions"`, `"conditions"`, `"sorting"`, or `"display"` for one section of a query, as passed to [`compile_sections`](#compile_sections).

```ts
tokenize("#issues title:performance backend", "query");
// [ { from: 0, to: 7, kind: "base-table" }, { from: 8, to: 13, kind: "column" },
//   { from: 13, to: 14, kind: "comparison-operator" }, { from: 14, to: 25, kind: "string" },
//   { from: 26, to: 33, kind: "search-term" } ]
```

- The tokens are in order, don't overlap, and cover every character except whitespace.
- `from` and `to` are offsets in UTF-16 code units, like the indices of a JavaScript string.
- `kind` is one of the [kinds of token](./codemirror.md#kinds-of-token).
- The tokens come from Querydown's own parser, so they follow the language's rules exactly. Above, `performance` is a string because it's on the right of a comparison, while `backend` is a search term because it stands alone.
- `tokenize` doesn't throw on invalid Querydown, which source being edited usually is. Past the point where the parser gives up, the tokens fall back to a simpler classification.

For CodeMirror, the [CodeMirror package](./codemirror.md) turns this function into a language with highlighting.

### `QuerydownCompleter`

```ts
class QuerydownCompleter {
  constructor(schemaJson: string);
  complete(source: string, cursor: number, options?: QuerydownCompletionOptions): QuerydownCompletions;
  free(): void;
}
```

Lists what could be typed at a position in a query, for **autocompletion**. Create one completer for each schema and reuse it, since creating it parses the schema.

```ts
const completer = new QuerydownCompleter(schemaJson);
completer.complete("#issues $author.us", 18);
// { from: 16, to: 18, annotation: null, items: [
//   { label: "id", kind: "column", detail: "integer", insert: null, info: null, boost: 0 },
//   { label: "username", kind: "column", detail: "text", insert: null, info: null, boost: 0 },
//   … ] }
```

`cursor` is an offset in UTF-16 code units. What's offered depends on what's being typed there: tables after `#`, the columns of the table in scope after `$` or `.` or in a condition, functions after `|` or `%` or `@@`, and variables after `@`. The source is read by Querydown's own parser, so the columns offered within `#comments issue{…}` are those of `issues`.

The `options` are for completing one section of a query:

| Option | Meaning |
| -- | -- |
| `grammar` | How to read `source`, as for [`tokenize`](#tokenize). The default is `"query"`. |
| `baseTable` | The query's base table, whose columns are offered, as for [`compile_sections`](#compile_sections). For any section but `"definitions"`. |
| `definitions` | The text of the definitions section, so that what it defines is offered. For any section but `"definitions"`. |

The result:

| Property | Meaning |
| -- | -- |
| `from`, `to` | The range that an item would replace: the word being typed, up to the cursor |
| `items` | What could be typed there. They're **not** filtered by what has been typed so far, which is left to your editor. |
| `annotation` | Where the cursor is within an [annotation](../language.md#annotations), if it's in one. There are no items then, because only your application knows what its annotations may hold. |

Each item has a `label` and a `kind` (`"table"`, `"column"`, `"computed-column"`, `"custom-comparison"`, `"function"`, `"aggregate-function"`, `"window-function"`, `"constant"`, or `"variable"`). It may also have an `insert` text that differs from the label (a name quoted with backticks, say), a `detail` (such as a column's type), an `info` (such as what a function does), and a `boost` that ranks it above or below equally good matches.

The completer's memory is released when it's garbage collected. Call `free()` to release it sooner.

For CodeMirror, the [CodeMirror package](./codemirror.md#add-autocompletion) turns the completer into autocompletion, and completes annotations too, from a JSON Schema.

### `QuerydownAnalyzer`

```ts
class QuerydownAnalyzer {
  constructor(schemaJson: string);
  analyze(prelude: string, code: QuerydownCode, request: QuerydownAnalysisRequest): QuerydownAnalysis;
  modify(prelude: string, code: QuerydownCode, modification: QuerydownModification): QuerydownModOutcome;
  free(): void;
}
```

Analyzes Querydown code without running it, and modifies it: for an application that stores code, such as saved queries, and needs to know what it depends on, or to keep it working when the database changes. [Analysis and code mods](../code-mods.md) explains what each call does. Create one analyzer for each schema and reuse it, since creating it parses the schema.

```ts
import { QuerydownAnalyzer, type QuerydownCode } from "querydown-js";

const analyzer = new QuerydownAnalyzer(schemaJson);
const code: QuerydownCode = { kind: "query", code: "#issues $title $author.username" };

analyzer.analyze("", code, { dependencies: true, columns: true });
// { dependencies: [ { kind: "table", schema: [], table: "issues" }, …,
//     { kind: "column", schema: [], table: "users", column: "username" } ],
//   columns: [ { type: { kind: "text", name: "text" }, alias: null, expression: "title",
//     lineage: { schema: [], table: "issues", column: "title", functions: [] } }, … ] }

analyzer.modify("", code, {
  kind: "rename",
  target: { kind: "column", table: "users", column: "username" },
  name: "login",
});
// { modified: true, code: "#issues $title $author.login" }
```

The first argument of both is the [prelude](../code-mods.md#the-prelude): definitions that come before the code's own, or `""` for none. `modify` never changes the prelude. To change the prelude too, modify it as code of the kind `"definitions"`, with no prelude:

```ts
const prelude = "#users.handle = username|lowercase";
const rename = {
  kind: "rename",
  target: { kind: "computed-column", table: "users", name: "handle" },
  name: "nickname",
} as const;

analyzer.modify(prelude, { kind: "display", baseTable: "issues", code: "$title $author.handle" }, rename);
// { modified: true, code: "$title $author.nickname" }
analyzer.modify("", { kind: "definitions", code: prelude }, rename);
// { modified: true, code: "#users.nickname = username|lowercase" }
```

The `code` is an object with the code's `kind` and its text:

| `kind` | Other properties | The code is… |
| -- | -- | -- |
| `"query"` | `code` | A whole query, as for [`compile`](#compile) |
| `"definitions"` | `code` | Definitions alone: a definitions section, or a prelude |
| `"conditions"`, `"sorting"`, or `"display"` | `baseTable`, `code` | One section of a query on `baseTable`, as for [`compile_sections`](#compile_sections). `baseTable` is a table of the database or a user-defined table of the prelude. |

`analyze` returns what the `request` asks for, of `dependencies: true`, `columns: true`, and `dryRuns`, a list of modifications to try. Each is a property of the result only when it's asked for. See [analyze code](../code-mods.md#analyze-code).

`modify` returns `{ modified: true, code }`, with the whole new text of the code, or `{ modified: false }` when the modification doesn't concern the code. See [modify code](../code-mods.md#modify-code).

Both throw a [`QuerydownError`](../errors.md#javascript):

- of the kind `"syntax"` or `"compile"` when the code or the prelude doesn't parse or compile. Its `section` is `"prelude"` when the error is in the prelude, and its span is then within the prelude's text. Otherwise, its span is within the code's text.
- of the kind `"modification"`, from `modify`, when the modification can't be made. In a dry run, such an error is the dry run's `error` instead, a plain object with the same properties as a `QuerydownError`.
- of the kind `"argument"` when the `code`, the `request`, or the `modification` isn't valid.

The types, which the package declares in full, with comments:

```ts
type QuerydownCode =
  | { kind: "query"; code: string }
  | { kind: "definitions"; code: string }
  | { kind: "conditions" | "sorting" | "display"; baseTable: string | string[]; code: string };

type QuerydownTarget =
  | { kind: "schema"; schema: string[] }
  | { kind: "table"; schema?: string[]; table: string }
  | { kind: "column"; schema?: string[]; table: string; column: string }
  | { kind: "constant"; name: string }
  | { kind: "function"; name: string }
  | { kind: "computed-column"; schema?: string[]; table: string; name: string }
  | { kind: "custom-comparison"; schema?: string[]; table: string; name: string }
  | { kind: "table-definition"; name: string };

type QuerydownModification =
  | { kind: "rename"; target: QuerydownTarget; name: string }
  | { kind: "remove"; target: QuerydownTarget }
  | { kind: "set-query-annotation"; annotation: AnnotationValue | null }
  | { kind: "set-column-annotation"; column: number; annotation: AnnotationValue | null };

type QuerydownModOutcome = { modified: true; code: string } | { modified: false };

interface QuerydownAnalysisRequest {
  dependencies?: boolean;
  columns?: boolean;
  dryRuns?: QuerydownModification[];
}

interface QuerydownAnalysis {
  // A target, with its `schema` (if it has one) always present, and `definedIn: "prelude" | "code"`
  // for a definition. You can pass one as the target of a modification.
  dependencies?: QuerydownDependency[];
  columns?: QuerydownColumn[];
  dryRuns?: QuerydownDryRun[];
}

interface QuerydownColumn {
  type: { kind: QuerydownTypeKind; name: string | null };
  alias: string | null;
  lineage: QuerydownLineage | null;
  expression: string;
}

type QuerydownTypeKind =
  | "text" | "number" | "date" | "time" | "duration" | "boolean" | "array" | "json" | "unknown";

interface QuerydownLineage {
  schema: string[];
  table: string;
  column: string;
  functions: { cardinality: "scalar" | "aggregate" | "window"; name: string }[];
}

type QuerydownDryRun =
  | { outcome: "modified" }
  | { outcome: "unchanged" }
  | { outcome: "error"; error: QuerydownErrorDetails }; // The properties of a `QuerydownError`
```

The analyzer's memory is released when it's garbage collected. Call `free()` to release it sooner.

### `is_querydown_error`

```ts
function is_querydown_error(value: unknown): value is QuerydownError;
```

Tells you whether a caught value is an error thrown by this package. See [errors](../errors.md#javascript).

## Other build targets

The package on npm is built with `wasm-pack`'s `web` target, which is why you call `init()`. If your bundler handles WebAssembly modules itself, you can instead [build the package from a commit](./installation.md#build-from-a-commit) with the `bundler` target, and leave out the call to `init()`:

```sh
wasm-pack build vendor/querydown/bindings/js --target bundler
```

With Vite, the `bundler` target needs [`vite-plugin-wasm`](https://github.com/Menci/vite-plugin-wasm) and `vite-plugin-top-level-await`.

## What's missing

- The `.wasm` file is about 1 MB (under 400 kB compressed), so load it only on the pages that compile queries.
- There are no bindings for other languages yet. From a language without bindings, you can run the [CLI](./cli.md) as a subprocess.
