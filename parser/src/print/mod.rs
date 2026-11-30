//! Turns syntax trees back into Querydown code.
//!
//! Each function here prints one kind of node, and what it prints parses back to that node:
//!
//! ```
//! use querydown_parser::{parse, print};
//!
//! let query = parse("#issues  status:open,`urgent`\n  $author.( $name )  $title->t").unwrap();
//! let code = print::query(&query);
//! assert_eq!(code, "#issues [status:open `urgent`] $author.name $title -> t");
//! assert_eq!(parse(&code).unwrap(), query);
//! ```
//!
//! # What is printed
//!
//! The code is as compact as it can be while staying readable: it's on one line, with one space
//! between the entries of a list (conditions, result columns, arguments, definitions) and around
//! the punctuation that joins the parts of an entry (` = `, ` => `, ` -> `, the ` ~ ` of a case,
//! before a column's flags), and no other spaces but the few that the grammar needs.
//!
//! A syntax tree records what code means, not how it was written (though each node has a
//! [`Loc`](crate::ast::Loc) that says where). So printing a tree that was parsed doesn't give back
//! the code it was parsed from, but the plainest code that means the same:
//!
//! - **Parentheses** are written only where they're needed: `(a+b)*c`, but `a+b*c`.
//! - **Names** are quoted with backticks only when they have to be: `` `Due Date` ``. That includes
//!   a column whose name alone would be read as text, as a word is where it stands alone as a
//!   condition (`` `open` ``) and on the right of a comparison (``title:`body` ``).
//! - **Strings** are written as bare words where a bare word is read as a string: on the right of
//!   a comparison (`status:open`), and where a word is a condition by itself (`dashboard`).
//!   Otherwise they're within plain quotes: `author.name:"Ada L"`. A string that plain quotes
//!   can't hold is written as a flagged string: `^^Don't say "never"^`, or `^e"two\nlines"` when
//!   it has a line break or another control character in it.
//! - **Shorthands** are written out in full: `a:1,b:2` as `[a:1 b:2]`, and a nesting group
//!   `$author.( $name $email )` as `$author.name $author.email`.
//! - **Numbers** are kept as they were written, and **durations**, **dates**, and **timestamps**
//!   are written with only the parts they need: `1y6m`, `@2024-01-31T08:30`.
//! - **Definitions** are written kind by kind (constants, functions, custom comparisons, computed
//!   columns, tables), which is how a tree keeps them.
//! - **Comments** aren't in the tree, so they aren't printed.
//!
//! # Round trips
//!
//! For every tree `t` that the parser can produce, `parse(print(t)) == t` (trees are compared
//! without their locations), and so printing is idempotent: `print(parse(print(t))) == print(t)`.
//! This holds for each kind of node and its parser: [`query()`] and [`parse`](crate::parse),
//! [`definitions`] and [`parse_definitions`](crate::parse_definitions), [`conditions`] and
//! [`parse_conditions`](crate::parse_conditions), [`sorting`] and
//! [`parse_sorting`](crate::parse_sorting), [`display`] and
//! [`parse_display`](crate::parse_display), and [`table_name`] and
//! [`parse_table_name`](crate::parse_table_name).
//!
//! A tree put together by hand can say what no code says, such as a case expression on the right of
//! a comparison, or a string with both kinds of quote in an annotation. Such a tree is still
//! printed, as the nearest thing that can be written, but it won't parse back to itself.
//!
//! The output never holds a line break, with one exception: a name within backticks, and text in an
//! annotation, can't be escaped, so a line break in one of them is printed as it is.
//!
//! # How it works, and how to build a formatter on it
//!
//! Printing has two steps, kept apart so that there can be more than one way of laying code out:
//!
//! 1. `lower` turns a tree into a `Doc`: a flat stream of tokens, with gaps between some of them.
//!    This is where everything that the grammar demands is worked out: parentheses (from the
//!    precedence of each operator, and from what an expression would otherwise run into), quoting
//!    and escaping, how a string and a column are told apart where they stand, and the full form of
//!    each shorthand. A token is always written whole, and two tokens with no gap between them are
//!    always written together. Where two tokens can't touch without being read as something else
//!    (`a+ ++#b`, `: >>users`), the `Doc` separates them itself.
//! 2. A renderer writes the `Doc` out, choosing the whitespace for each gap. A gap says why it's
//!    there, not what it looks like: it's `Needed` to keep two tokens apart, or it's `Inner` to an
//!    entry, or between one `Entry` of a list and the next, or between two `Statement`s of a query.
//!    The only renderer so far is `compact`, which writes a single space for every gap.
//!
//! A code formatter would be a second renderer, which breaks lines at the `Entry` and `Statement`
//! gaps and indents what follows. It wouldn't have to know anything about precedence or quoting:
//! whatever whitespace it chooses for each gap, the `Doc` means the same. It would need a few
//! things that aren't here yet:
//!
//! - **Groups.** A `Doc` is flat: it marks the brackets of a list (which is how it knows to leave
//!   no gap inside them), but not which entries belong to which list. A formatter that breaks a
//!   list "all or nothing", and indents it, needs each list to be marked as a group. A list in
//!   brackets is lowered between a call to `Doc::open` and one to `Doc::close`, so that's where its
//!   marks would go. The lists that have no brackets (the definitions of a query, what applies to
//!   its base table, the variants of a case, the body of a function) would need marks of their own.
//! - **Comments.** The parser drops them, so a formatter has to find them in the source itself and
//!   put them back among the tokens, using the locations in the tree to work out which node each
//!   comment is beside. (The highlighting lexer, [`highlight`](crate::highlight), already finds
//!   them.)
//! - **What the tree doesn't keep.** The same goes for anything else about how the code was
//!   written that its author would want kept: blank lines, the order of definitions of different
//!   kinds (each has a location, so they can be put back in order), or a nesting group, which the
//!   tree has only as the locations of the groups that each of its entries was in.

mod doc;
mod literal;
mod lower;
#[cfg(test)]
mod tests;

use crate::ast::{
    AnnotationValue, ColumnSpec, ConditionSet, Definitions, Expr, Query, ResultColumnStatement,
    SortExpr, TableName,
};

use doc::{compact, Doc};

/// Prints what `build` writes.
fn print(build: impl FnOnce(&mut Doc)) -> String {
    let mut doc = Doc::default();
    build(&mut doc);
    compact(&doc)
}

/// Prints a whole query: its definitions, its base table, each stage of its pipeline and each query
/// of its union, and its annotation.
///
/// ```
/// # use querydown_parser::{parse, print};
/// let query = parse("@me = 7\n#issues author:@me \\\\created_at \\d $id ~~~ $%count").unwrap();
/// assert_eq!(
///     print::query(&query),
///     r"@me = 7 #issues author:@me \\created_at \d $id ~~~ $%count"
/// );
/// ```
pub fn query(query: &Query) -> String {
    print(|doc| lower::query(doc, query, true))
}

/// Prints the definitions that come before a base table (or that make up a prelude), as
/// [`parse_definitions`](crate::parse_definitions) reads them.
///
/// The tree keeps definitions by kind, so that's the order they're printed in: constants,
/// functions, custom comparisons, computed columns, and then tables.
///
/// ```
/// # use querydown_parser::{parse_definitions, print};
/// let definitions = parse_definitions("#users.age = birth_date|age|years  @cutoff = 30").unwrap();
/// assert_eq!(
///     print::definitions(&definitions),
///     "@cutoff = 30 #users.age = birth_date|age|years"
/// );
/// ```
pub fn definitions(definitions: &Definitions) -> String {
    print(|doc| lower::definitions(doc, definitions))
}

/// Prints the conditions of a query, as [`parse_conditions`](crate::parse_conditions) reads them:
/// the entries of the condition set, without braces around them.
///
/// The conditions of a query are always joined by `AND`. A set joined by `OR` is printed as the
/// one condition that it amounts to, within `[ ]`.
///
/// ```
/// # use querydown_parser::{parse_conditions, print};
/// let conditions = parse_conditions("status:open  dashboard  ++#comments").unwrap();
/// assert_eq!(print::conditions(&conditions), "status:open dashboard ++#comments");
/// ```
pub fn conditions(conditions: &ConditionSet) -> String {
    print(|doc| lower::conditions(doc, conditions))
}

/// Prints standalone sorting entries, as [`parse_sorting`](crate::parse_sorting) reads them.
///
/// ```
/// # use querydown_parser::{parse_sorting, print};
/// let sorting = parse_sorting(r"\\project.( \\name \\id \d )").unwrap();
/// assert_eq!(print::sorting(&sorting), r"\\project.name \\project.id \d");
/// ```
pub fn sorting(sorting: &[SortExpr]) -> String {
    print(|doc| lower::sorting(doc, sorting))
}

/// Prints result column statements, as [`parse_display`](crate::parse_display) reads them.
///
/// ```
/// # use querydown_parser::{parse_display, print};
/// let display = parse_display("$title->name\\s $author.( $* ) $%count @{width:100}").unwrap();
/// assert_eq!(
///     print::display(&display),
///     r"$title -> name \s $author.* $%count @{width:100}"
/// );
/// ```
pub fn display(statements: &[ResultColumnStatement]) -> String {
    print(|doc| lower::result_columns(doc, statements))
}

/// Prints one result column statement, with its `$`: either a column, with its alias, flags, and
/// annotation, or a glob.
pub fn result_column(statement: &ResultColumnStatement) -> String {
    print(|doc| lower::result_column(doc, statement))
}

/// Prints a column spec without a `$`: an expression, with its alias, flags, and annotation. This
/// is what comes after the `$` of a result column, and it's an adjustment within the parentheses of
/// a glob, like the `id \h` of `$*(id \h)`.
pub fn column_spec(spec: &ColumnSpec) -> String {
    print(|doc| {
        lower::column_spec(doc, spec, false);
    })
}

/// Prints an expression as it's written where bare words are read as columns: everywhere but on
/// the right-hand side of a comparison. This is how a result column's expression is written after
/// its `$`.
///
/// A string is printed within quotes, even one that could be a bare word if it stood alone as a
/// condition: [`conditions`] prints it that way.
///
/// ```
/// # use querydown_parser::{parse_display, print, ast::ResultColumnStatement};
/// let display = parse_display("$ ( price + tax ) * #lines{ status : shipped }.qty %sum").unwrap();
/// let ResultColumnStatement::Spec(spec) = &display[0] else { unreachable!() };
/// assert_eq!(print::expr(&spec.expr), "(price+tax)*#lines{status:shipped}.qty%sum");
/// ```
pub fn expr(expr: &Expr) -> String {
    print(|doc| lower::whole_expr(doc, expr))
}

/// Prints the name of a table as it's written after a `#`, without the `#`: `issues`, or
/// `/sales/orders` for a table in another schema. Each name is quoted with backticks if it needs to
/// be. This is what [`parse_table_name`](crate::parse_table_name) reads.
///
/// ```
/// # use querydown_parser::{ast::TableName, print};
/// let table = TableName::in_schema(vec!["sales".to_string()], "order lines");
/// assert_eq!(print::table_name(&table), "/sales/`order lines`");
/// ```
pub fn table_name(name: &TableName) -> String {
    literal::table_name(name)
}

/// Prints the name of a table or a column, quoted with backticks only if it has to be: when it
/// isn't a letter or an underscore followed by letters, digits, and underscores.
///
/// A name that needs no quotes is still read as text, rather than as a column, in two places:
/// where it stands alone as a condition (if it's a word of only ASCII letters and digits), and on
/// the right-hand side of a comparison. The functions that print expressions quote a column's name
/// there. To write a name where you don't know how a bare word would be read, use
/// [`quoted_identifier`].
///
/// ```
/// # use querydown_parser::print;
/// assert_eq!(print::identifier("due_date"), "due_date");
/// assert_eq!(print::identifier("Due Date"), "`Due Date`");
/// ```
pub fn identifier(name: &str) -> String {
    literal::identifier(name)
}

/// Prints the name of a table or a column within backticks, whether or not it needs them. A quoted
/// name is always read as a name, wherever a table or a column can be named.
///
/// (The names of constants, functions, and parameters can't be quoted.)
///
/// ```
/// # use querydown_parser::print;
/// assert_eq!(print::quoted_identifier("open"), "`open`");
/// ```
pub fn quoted_identifier(name: &str) -> String {
    literal::quoted_identifier(name)
}

/// Prints an annotation's value, in Querydown's JSON-like notation: `{width:100 tags:[a "b c"]}`.
///
/// This is only the value. A column's annotation has a `@` before it, and a query's has `\\\`.
///
/// ```
/// # use querydown_parser::{ast::AnnotationValue, print};
/// let value = AnnotationValue::Object(vec![
///     ("width".to_string(), AnnotationValue::Number("100".to_string())),
///     ("pinned".to_string(), AnnotationValue::Bool(true)),
///     ("label".to_string(), AnnotationValue::String("Due date".to_string())),
/// ]);
/// assert_eq!(print::annotation(&value), r#"{width:100 pinned:@true label:"Due date"}"#);
/// ```
pub fn annotation(value: &AnnotationValue) -> String {
    print(|doc| lower::annotation(doc, value))
}
