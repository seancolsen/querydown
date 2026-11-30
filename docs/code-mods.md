# Analysis and code mods

Querydown can analyze a piece of Querydown code without running it, to find what in your database it depends on and what the columns of its result are, and it can modify the code for you: rename or remove what it refers to, or set its annotations. That's for applications that store Querydown code, such as saved queries, and need to keep it working as the database changes.

You do both from [Rust](./setup/rust.md#analyze-and-modify-code) or from [JavaScript](./setup/javascript.md#querydownanalyzer). This page explains what they do, which is the same in both. The examples use the [sample schema](./sample-schema.md).

## Code

What you analyze or modify is a piece of code of one of these kinds:

| Kind | What it is |
| -- | -- |
| Query | A whole query, as you'd [compile](./setup/javascript.md#compile) it |
| Definitions | [Definitions](./language.md#variables) alone: the definitions section of a query, or a [prelude](#the-prelude) |
| Conditions, sorting, display | One section of a query, as you'd [compile a query in sections](./setup/rust.md#compile-a-query-in-sections), along with the query's base table: a table of the database, or a [user-defined table](./language.md#user-defined-tables) of the prelude |

The result of a modification is the new text of the code, of the same kind. The locations in an error about the code are within its own text.

## The prelude

Each call takes a **prelude** as well as the code: the text of definitions that many pieces of code share, such as the [definitions you supply for your users](./setup/rust.md#supply-definitions-for-your-users). Pass an empty string for none.

- The prelude's definitions come before the code's own, so where both [define a name](./language.md#defining-a-name-again), the code's definition counts.
- An error in the prelude says so: its section is the prelude, and its location is within the prelude's text.
- **A modification never changes the prelude.** It returns only the new text of the code. To change the prelude, modify it on its own, as code of the kind "definitions", with no prelude. A modification of code that has a prelude assumes that the same modification is made to the prelude.

## Targets

A **target** is something that code can refer to: what a modification renames or removes, and what an analysis lists as the code's dependencies.

| Kind | Properties | Names |
| -- | -- | -- |
| `schema` | `schema` | A [schema](./language.md#tables-in-other-schemas) other than the current one, along with the schemas nested in it |
| `table` | `schema`, `table` | A table of the database |
| `column` | `schema`, `table`, `column` | A column of a table of the database |
| `constant` | `name` | A [constant](./language.md#variables), `@name = …` |
| `function` | `name` | A [user-defined function](./language.md#user-defined-functions), `@@name = …` |
| `computed-column` | `schema`, `table`, `name` | A [computed column](./language.md#computed-columns), `#table.name = …` |
| `custom-comparison` | `schema`, `table`, `name` | A [custom comparison](./language.md#custom-comparisons), `#table.name:@value = …` |
| `table-definition` | `name` | A [user-defined table](./language.md#user-defined-tables), `#name = #( … )` |

`schema` is the names of a schema, outermost first, and is empty for a table in the current schema. In JSON, a target is an object with its `kind`, as in `{"kind": "column", "schema": [], "table": "issues", "column": "title"}`, or `{"kind": "column", "schema": ["billing"], "table": "invoices", "column": "amount"}` for the column of `#/billing/invoices`. A `schema` that's left out is the current schema.

- **Names are matched as the compiler matches them.** The names of the database, computed columns, custom comparisons, and user-defined tables are matched [flexibly](./language.md#flexible-identifiers), and those of constants and functions exactly.
- **A definition is one at the top of the prelude or of the code**, not one within a subquery or a user-defined table.
- **When the prelude and the code both define a name, the target names the prelude's definition.** The code's definition hides the prelude's, so the code doesn't use the prelude's, and a modification of it leaves the code unchanged. That's what you want when you rename a definition of a shared prelude in every piece of code that uses it: code that has a definition of its own by that name keeps it.
- **A target that names nothing changes nothing**: a column that the table doesn't have, a constant that's defined nowhere.

## Analyze code

An analysis tells you what you ask it for, of three things: the code's **dependencies**, the **columns** of its result, and **dry runs** of modifications. It fails, with the code's error, if the code doesn't compile.

> Each issue, with the usernames of the people who commented on it in the past month

```qd
#issues $#comments{created_at:<1m}.user.username%list
```

Analyzed for its dependencies and its columns, it gives:

```json
{
  "dependencies": [
    {"kind": "table", "schema": [], "table": "comments"},
    {"kind": "table", "schema": [], "table": "issues"},
    {"kind": "table", "schema": [], "table": "users"},
    {"kind": "column", "schema": [], "table": "comments", "column": "created_at"},
    {"kind": "column", "schema": [], "table": "comments", "column": "issue"},
    {"kind": "column", "schema": [], "table": "comments", "column": "user"},
    {"kind": "column", "schema": [], "table": "issues", "column": "id"},
    {"kind": "column", "schema": [], "table": "users", "column": "id"},
    {"kind": "column", "schema": [], "table": "users", "column": "username"}
  ],
  "columns": [
    {
      "type": {"kind": "array", "name": null},
      "alias": null,
      "lineage": {
        "schema": [], "table": "users", "column": "username",
        "functions": [{"cardinality": "aggregate", "name": "list"}]
      },
      "expression": "#comments{created_at:<1m}.user.username%list"
    }
  ]
}
```

### Dependencies

The dependencies are everything that the code refers to:

- **What it names, and what it uses without naming it.** Above, the query names `comments.created_at`, `comments.user` (as `user`), and `users.username`. It also depends on `comments.issue` and `issues.id`, the columns that link the comments to their issue, and on `users.id`, which `user` links to. A path to a table that's reached through another, such as `#labels` from `#issues`, depends on the table between them too (`issue_labels`).
- **What it uses through definitions**, its own and those of its prelude, but not what the prelude's definitions refer to when the code doesn't use them. A definition is listed itself as well, with `definedIn`, which is `"prelude"` or `"code"`: `{"kind": "constant", "name": "recent", "definedIn": "prelude"}`.
- **Its base table**, for a section of a query.
- **Not** built-in functions and constants.

Each is listed once: first the schemas, then the tables, the columns, the constants, the functions, the computed columns, the custom comparisons, and the user-defined tables, each sorted by schema, table, and name. A column comes with its table, and a table in another schema with its schema (and the schemas that it's nested in).

A dependency is a [target](#targets) (with `definedIn`, which a target ignores), so you can give one back as the target of a modification.

### Columns

The columns are those of the code's result, in order: for a pipeline, those of its last stage. Each column that a glob like `$*` stands for is listed on its own, as are the columns of a query without result columns, which shows every column of its table. Code of the kind "definitions" has no result, so its list of columns is empty.

| Property | Meaning |
| -- | -- |
| `type` | `kind` is what kind of value the column holds, as far as the compiler can tell: `"text"`, `"number"`, `"date"`, `"time"` (a date with a time of day, with or without a time zone), `"duration"`, `"boolean"`, `"array"`, `"json"`, or `"unknown"`. `name` is the database's own name for the type, such as `"timestamptz"`, when the column is a column of the database as it is, and otherwise `null`. |
| `alias` | The [alias](./language.md#aliasing-result-columns) that the code gives the column, or `null` |
| `lineage` | The column of the database that the values come from (`schema`, `table`, and `column`), and the `functions` applied to them since, innermost first, each with its `name` and its `cardinality`: `"scalar"` (`\|uppercase`), `"aggregate"` (`%max`), or `"window"`. `null` when the values don't come from one column: arithmetic, a comparison, a [case expression](./language.md#case-expressions), a format string, a literal, or a count of records. |
| `expression` | The column's expression as Querydown code, written compactly, as it would be after the column's `$`. For a column that a glob stands for, it's the path to the column. |

A lineage sees through user-defined functions, computed columns, constants, the earlier stages of a pipeline, and user-defined tables:

> The year of the newest issue of each project

```qd
#issues $project \g $created_at%max -> newest ~~~ $newest|year
```

```json
{
  "type": {"kind": "number", "name": null},
  "alias": null,
  "lineage": {
    "schema": [], "table": "issues", "column": "created_at",
    "functions": [
      {"cardinality": "aggregate", "name": "max"},
      {"cardinality": "scalar", "name": "year"}
    ]
  },
  "expression": "newest|year"
}
```

### Dry runs

A dry run tries a [modification](#modify-code) without making it, and says whether the code would be `"modified"`, `"unchanged"`, or fail with an `"error"`, which it gives. A dry run that fails doesn't make the analysis fail.

> Open issues, with their titles and their authors' usernames

```qd
#issues status:open $title $author.username
```

Dry runs of renaming `users.username`, renaming `users.email`, and removing the table `issues` give:

```json
[
  {"outcome": "modified"},
  {"outcome": "unchanged"},
  {
    "outcome": "error",
    "error": {
      "message": "The query can't do without the table `issues`, which is its base table. (line 1, column 1)",
      "kind": "modification",
      "reason": "The query can't do without the table `issues`, which is its base table.",
      "section": null,
      "span": {"start": {"offset": 0, "line": 1, "column": 1}, "end": {"offset": 7, "line": 1, "column": 8}},
      "labels": [],
      "expected": [],
      "found": null,
      "hint": null
    }
  }
]
```

(That's how JavaScript gives the error. In Rust, it's an `Error`.) Ask for several dry runs at once to find out which of your stored queries a change to the database concerns, before you make it.

## Modify code

A modification is one of these:

| Kind | Properties | What it does |
| -- | -- | -- |
| `rename` | `target`, `name` | [Renames](#rename) what the code refers to |
| `remove` | `target` | [Takes out](#remove) of the code what refers to the target |
| `set-query-annotation` | `annotation` | Sets or removes the [query's annotation](#set-an-annotation) |
| `set-column-annotation` | `column`, `annotation` | Sets or removes the [annotation of a column](#set-an-annotation) |

In JSON, as in `{"kind": "rename", "target": {"kind": "table", "table": "comments"}, "name": "notes"}`.

What a modification gives is either the whole new text of the code, or "unchanged", when the modification doesn't concern the code. However it's made:

- **The code is edited as text.** A modification replaces as little of the code as it can: the names that change, an annotation, the entries that go. Everything else stays as it was written, byte for byte, comments and line breaks included.
- **Names are resolved by the compiler.** The code is compiled, and the modification changes exactly what the compiler found to refer to the target, however it's written (`Due Date`, `due_date`, and `` `Due Date` `` can all name one column) and wherever it is: in a pipeline, a user-defined table, or a definition. A name that only looks the same, such as a column of another table, is left alone.
- **The schema describes the database before the change.** The code has to compile against it, as it does now. Code that doesn't parse or compile can't be modified, and you get its error instead.
- **The result is checked.** The new code is compiled against the database as it will be after the change, with the same modification made to the prelude. A rename has to leave the code referring to the same things as before, each in the same place. When the modification can't be made, it fails with an error of the kind [`modification`](./errors.md#kinds-of-error), which says why, and where in the code.

### Rename

A rename gives the target a new name. Every reference to it in the code is rewritten, and so is the definition itself, when it's a definition written in the code.

| Code | Rename | New code |
| -- | -- | -- |
| `#issues author.username:alice $title $author.( $Username $email )` | column `users.username` to `login` | `#issues author.login:alice $title $author.( $login $email )` |
| `#issues $author.username` | column `users.username` to `user name` | ``#issues $author.`user name` `` |
| `#issues ++#comments{body:crash} $title $#comments` | table `comments` to `notes` | `#issues ++#notes{body:crash} $title $#notes` |
| `#clients $name $#/billing/invoices.amount%sum` | schema `billing` to `accounts` | `#clients $name $#/accounts/invoices.amount%sum` |
| `#issues status:open` | column `issues.status` to `state` | `#issues state:open` |
| `#issues $title $status ~~~ status:open $title` | column `issues.title` to `summary` | `#issues $summary $status ~~~ status:open $summary` |
| `@recent = 1w #issues created_at:<@recent` | constant `recent` to `this_week` | `@this_week = 1w #issues created_at:<@this_week` |

- The new name is only the last name of the target: a table stays in its schema, and a column or a definition on its table.
- The new name is written within backticks where it needs them, and where the name that it replaces had them.
- In a pipeline, a later stage that uses a column by the name it got from the database (`title`, above) follows the rename. It's the same for a query of a user-defined table.
- The code is unchanged when it doesn't refer to the target, and when the new name is the target's own. A glob, such as `$*`, refers to no column by name, so `#users $*` is unchanged when `users.username` is renamed.

A rename fails when:

- **The new name is taken**: by another table of the schema, another column of the table, another definition of the same kind, or what a definition would [take the place of](./language.md#hiding-a-built-in-function-a-column-or-a-table), such as a built-in function. Renaming `issues.title` to `description` fails, as does renaming a function to `lowercase`.
- **The code would mean something else**: renaming `issues.title` to `summary` fails for `#issues.summary = title|uppercase #issues $title`, since `$title` would then name the computed column.

### Remove

A removal adapts the code to the removal of the target, which is about to be taken out of the database (or the prelude): a schema, with the schemas and tables within it; a table, with its columns; a column; or a definition. What refers to the target is taken out of the code, along with what refers to it only through something else that has to go.

| Code | Remove | New code |
| -- | -- | -- |
| `#issues status:open title:crash $id $title` | column `issues.title` | `#issues status:open $id` |
| `#issues ++#comments{body:crash} $id` | column `comments.body` | `#issues ++#comments $id` |
| `#issues [title description]:crash $id` | column `issues.description` | `#issues [title]:crash $id` |
| `#issues $*(description \h)` | column `issues.description` | `#issues $*` |
| `#issues $id $author.( $username $email )` | column `issues.author` | `#issues $id` |
| `#issues ++#labels{name:bug} $title` | table `issue_labels` | `#issues $title` |
| `#clients $name $#/billing/invoices.amount%sum` | schema `billing` | `#clients $name` |
| `#issues $title -> t $id ~~~ t:crash \\t $id` | column `issues.title` | `#issues $id ~~~ $id` |
| `@recent = 1w #issues created_at:<@recent status:open $title` | constant `recent` | `#issues status:open $title` |

What's taken out is the least part of the code that holds a reference to the target, and that can go while leaving code that still makes sense. That's an **entry** of a list:

- a condition: at the top of a query, within `{…}` or `[…]`, in the filter of a `#table{…}`, in a scoped condition set (`author{…}`), or in an expansion (the `description` of `[title description]:crash`);
- a result column (`$…`), or an adjustment of a glob (the `description \h` of `$*(description \h)`);
- a sorting entry: a `\\…` of its own, one within the parentheses of an aggregate function, or one in the definition of a [window](./language.md#window-functions);
- a definition.

And then:

- **An emptied list goes too.** A `#table{…}` filter loses its braces, and a glob its parentheses. A `[…]` set, a scoped condition set, an expansion, and a [nesting group](./language.md#nesting-result-columns) go along with the entry that holds them. A nesting group goes as a whole when its head refers to the target (the `author` of `$author.( $username )`). A subquery or a user-defined table that would be left without its base table or without result columns goes as a whole.
- **A definition that goes takes its uses with it**, and so on. That's true of a definition of the prelude too: when the removal takes a definition out of the prelude, or leaves it unable to compile, the code loses what uses it.
- **What the code uses without naming it counts**: the columns that a path follows a link by, and the tables along the way to a `#table`. Above, removing the table `issue_labels` takes out `++#labels{name:bug}`.
- **What doesn't compile any more goes too.** The new code is compiled against the database without the target. An entry that no longer compiles, though it doesn't refer to the target, such as a later stage of a pipeline that uses a result column that went (the `t:crash` and `\\t` above), is taken out as well.
- **Nothing else changes.** An entry goes with the whitespace that set it apart (or the comma, in a list written with commas). An expression is never rewritten, and a comment after an entry stays where it was:

    > Open issues about crashes, with their IDs and titles

    ```qd
    #issues
      status:open
      title:crash  // crashes
      $id
      $title
    ```

    Without the column `issues.title`, it becomes:

    > Open issues, with their IDs

    ```qd
    #issues
      status:open
      // crashes
      $id
    ```

The code is unchanged when it refers to nothing that goes, and when what refers to the target adapts by itself: a glob (`$*`) and a query without result columns show the columns that are there, and the [default text search](./language.md#default-text-search) searches them. A glob's adjustment that names the column is still taken out. Conditions, sorting, and definitions may be left empty.

A removal fails, with the code at fault located, when the code can't do without the target:

- when it's (or goes along with) the **base table** of the query, of a query of a [union](./language.md#union-of-multiple-queries), or of a section;
- when it's needed by the **last result column** of a query, a stage of its pipeline, a query of a union, or a display section, which without any would show every column of its table instead;
- when the code still wouldn't compile, and taking out what doesn't compile doesn't help, as when the queries of a union would no longer have the same number of result columns.

**A removal changes what the code means**, as it has to. Above, `++#comments{body:crash}`, the issues with a comment about a crash, becomes `++#comments`, the issues with any comment. Check what a removal gives you, or show it to whoever wrote the code.

### Set an annotation

`set-query-annotation` sets the [annotation of a whole query](./language.md#query-level-annotations) (`\\\{…}`), and `set-column-annotation` that of one column of its result (`@{…}`). The `annotation` is an object, as in `{"width": 300}`, or `null` to remove the annotation. `column` is the column's position among the [columns that an analysis lists](#columns), counting from 0.

| Code | Modification | New code |
| -- | -- | -- |
| `#issues $title $author.username @{width:100}` | column 0's to `{"width": 300}` | `#issues $title @{width:300} $author.username @{width:100}` |
| `#issues $title $author.username @{width:100}` | column 1's to `null` | `#issues $title $author.username` |
| `#issues $*` | column 1's to `{"width": 300}` | `#issues $*(title @{width:300})` |
| `#issues status:open` | column 1's to `{"width": 300}` | `#issues status:open $*(title @{width:300})` |
| `#issues $title \\\{view:table}` | the query's to `{"view": "board"}` | `#issues $title \\\{view:board}` |

- A column that a glob stands for gets its annotation as an adjustment of the glob. A query without result columns gets a glob for it.
- A new query annotation goes on a new line at the end of the query.
- In a union, a column's annotation is set in the first query, and removed from the others.
- Only a whole query has a query annotation, and only a whole query or a display section has result columns. Other code fails with an error.
- Setting an annotation to the value that it has leaves the code unchanged.

## Errors

Analysis and modification report the same [errors](./errors.md) as compilation:

- **Code that doesn't parse or compile** gives its syntax error or compile error. When the error is in the prelude, its section is the prelude, and its location is within the prelude's text.
- **A modification that can't be made** gives an error of the kind `modification`, whose message says why. It has a location when a part of the code (as it was before the modification) is at fault, such as the `$title` that a removal would leave without result columns:

    ```text
    The query can't do without the column `issues.title`: `$title` refers to it, and is the last of its query's result columns. (A query without result columns shows every column of its table.)
    ```

## Update stored code after a change to the database

To rename or remove a column, say, in a database whose queries your users have saved:

1. With a compiler (or analyzer) for the schema as it is now, modify each piece of code that uses the column, with its prelude. Use [dry runs](#dry-runs) first if you want to know which pieces of code are concerned.
1. Modify the prelude itself, as code of the kind "definitions", with no prelude.
1. If anything fails, decide what to do before you change the database: change the code by hand, or don't make the change.
1. Save the new code and the new prelude, change the database, and create a new compiler for the new schema.

The order matters: each modification needs the schema from before the change, and the prelude from before the change. To make several changes to the database, make the modifications one change at a time, each with a compiler for the schema as it is before that change.

## What's missing

- **Code that's never compiled isn't followed.** A modification changes what the compiler resolves, and the compiler doesn't resolve an argument that a function ignores, or the columns named in a constant or a function that nothing uses: what such a name means depends on the table where the definition is used. That code is left as it is. A prelude that you modify on its own is such code: nothing uses its constants and functions, so the columns they name aren't renamed or removed. (Its computed columns, custom comparisons, and user-defined tables say which table they're about, so they are.) Code that uses such a definition then refuses the modification, with an error in the prelude, rather than be left with a prelude that it doesn't compile with.
- **A removal deletes entries, and never rewrites an expression**, so some code that compiles afterwards means something rather different: a condition that loses its only filter, as above, or a window or a custom comparison left with nothing to go by.
- **Types are a best guess.** For some columns, the compiler can't tell, and the `kind` is `"unknown"`.
- **There's no modification that moves something**, such as a table to another schema, or a column to another table, and none that adds to the code.
