//! Tests of the printer.
//!
//! - The tests in this file each print code that was parsed, and check exactly what's printed.
//! - [`trees`] prints trees that were put together by hand.
//! - [`generated`] prints thousands of random trees.
//!
//! All of them check the printer's guarantee along with its output: that what's printed parses
//! back to the tree it was printed from, and so prints as itself. (The compiler crate has one more
//! test, of every query in its corpus and in the documentation.)

mod generated;
mod trees;

use std::fmt::Debug;

use crate::ast::*;
use crate::{
    parse, parse_conditions, parse_definitions, parse_display, parse_sorting, parse_table_name,
    print, Error,
};

/// Checks that `tree` prints as code that has no line break in it, that parses back to `tree`, and
/// that prints as itself. Returns the code.
#[track_caller]
fn round_trip<T: PartialEq + Debug>(
    tree: &T,
    parse: impl Fn(&str) -> Result<T, Error>,
    print: impl Fn(&T) -> String,
) -> String {
    let printed = print(tree);
    assert!(
        !printed.contains('\n'),
        "{printed:?} has a line break in it"
    );
    let reparsed = match parse(&printed) {
        Ok(reparsed) => reparsed,
        Err(error) => panic!(
            "what was printed doesn't parse: {}\n\nprinted: {printed}\n\ntree: {tree:?}\n",
            error.message
        ),
    };
    if reparsed != *tree {
        panic!(
            "what was printed parses to a different tree\n\nprinted:   {printed}\nreprinted: \
             {}\n\ntree:     {tree:?}\n\nreparsed: {reparsed:?}\n",
            print(&reparsed)
        );
    }
    assert_eq!(print(&reparsed), printed, "printing isn't idempotent");
    printed
}

/// Checks that `source` is printed as `expected`, and that this round-trips.
#[track_caller]
fn check<T: PartialEq + Debug>(
    source: &str,
    expected: &str,
    parse: impl Fn(&str) -> Result<T, Error>,
    print: impl Fn(&T) -> String,
) {
    let tree = match parse(source) {
        Ok(tree) => tree,
        Err(error) => panic!("{source:?} should parse: {}", error.message),
    };
    let printed = round_trip(&tree, parse, print);
    assert_eq!(printed, expected, "printing {source:?}");
}

/// A whole query.
#[track_caller]
fn q(source: &str, expected: &str) {
    check(source, expected, parse, print::query);
}

/// Conditions.
#[track_caller]
fn c(source: &str, expected: &str) {
    check(source, expected, parse_conditions, print::conditions);
}

/// Sorting entries.
#[track_caller]
fn s(source: &str, expected: &str) {
    check(source, expected, parse_sorting, |tree| print::sorting(tree));
}

/// Result columns.
#[track_caller]
fn d(source: &str, expected: &str) {
    check(source, expected, parse_display, |tree| print::display(tree));
}

/// Definitions.
#[track_caller]
fn f(source: &str, expected: &str) {
    check(source, expected, parse_definitions, print::definitions);
}

/// Parses an expression as it's written after a `$`.
fn parse_expr(source: &str) -> Result<Expr, Error> {
    let mut columns = parse_display(&format!("${source}"))?;
    match (columns.pop(), columns.is_empty()) {
        (Some(ResultColumnStatement::Spec(spec)), true)
            if spec.alias.is_none()
                && spec.annotation.is_none()
                && spec.column_control == ColumnControl::default() =>
        {
            Ok(spec.expr)
        }
        other => panic!("{source:?} isn't one expression: {other:?}"),
    }
}

/// An expression.
#[track_caller]
fn e(source: &str, expected: &str) {
    check(source, expected, parse_expr, print::expr);
}

/// Each of these is printed as it's written.
#[track_caller]
fn same(check: impl Fn(&str, &str), sources: &[&str]) {
    for source in sources {
        check(source, source);
    }
}

// -------------------------------------------------------------------------------------------------
// Literals
// -------------------------------------------------------------------------------------------------

#[test]
fn numbers_are_kept_as_written() {
    same(
        e,
        &[
            "0",
            "5",
            "-5",
            "0.5",
            "-0.25",
            "1.50",
            "-0",
            "123456789012345678901234567890.000000000000000000001",
        ],
    );
}

#[test]
fn dates_and_timestamps() {
    same(
        e,
        &[
            "@2024-01-31",
            "@0001-01-01",
            "@2024-01-31T08:30",
            "@2024-01-31T08:30:15",
            "@2024-01-31T08:30:15.25",
            "@2024-01-31T08:30:00.000001",
            "@2024-01-31T23:59:59.999999",
        ],
    );
    // Seconds that are zero, and zeros that end a fraction, aren't written.
    e("@2024-01-31T08:30:00", "@2024-01-31T08:30");
    e("@2024-01-31T00:00:00.000", "@2024-01-31T00:00");
    e("@2024-01-31T08:30:15.250", "@2024-01-31T08:30:15.25");
}

#[test]
fn durations_are_written_from_the_longest_unit_to_the_shortest() {
    same(
        e,
        &[
            "1y",
            "9m",
            "9min",
            "1.5d",
            "1y2d",
            "1m2min",
            "2y6m1w3d8h9min34.89s",
        ],
    );
    e("2Y6M3D8H9MIN34.89S", "2y6m3d8h9min34.89s");
    e("3d1y", "1y3d");
    e("90min2w", "2w90min");
    e("0.10s", "0.1s");
    e("1.0h", "1h");
    // A part of zero isn't written, unless that's all there is.
    e("1y0m", "1y");
    e("0y", "0s");
    e("0d0h", "0s");
}

#[test]
fn strings_get_the_plainest_quotes_that_hold_them() {
    same(
        e,
        &[
            r#""""#,
            r#""foo""#,
            r#""two words""#,
            r#""can't""#,
            r#"'say "hi"'"#,
            r#"^^Don't say "never"^"#,
            r#"^#'"^#"#,
            r#"^|'"^#|"#,
            // Strings are raw: these are a backslash and braces.
            r#""v\d+ {x} \n""#,
            r#""//not a comment /* nor this */""#,
        ],
    );
    e("'foo'", r#""foo""#);
    e(r#"^"foo""#, r#""foo""#);
    e(r#"^/v\d+/"#, r#""v\d+""#);
    e(r#"^|say "can't"|"#, r#"^^say "can't"^"#);
    e(r#"^e'Don\'t say "never"'"#, r#"^^Don't say "never"^"#);
    e(r#"^e"caf\u{e9} \\ \"""#, r#"'café \ "'"#);
}

#[test]
fn strings_with_control_characters_are_escaped() {
    same(
        e,
        &[
            r#"^e"a\nb""#,
            r#"^e"\t\r\\""#,
            r#"^e"\u{0}\u{1b}\u{7f}\u{85}\u{2028}\u{2029}""#,
            r#"^e'say "hi"\n'"#,
            r#"^e^'"\n^"#,
            r#"^e"'\"^#|""#,
            r#"^e"'\"^#|\\\n""#,
        ],
    );
    // A string written over several lines.
    e("\"a\nb\"", r#"^e"a\nb""#);
    e("'a\tb'", r#"^e"a\tb""#);
    e("^^it's\n\"x\"^", r#"^e^it's\n"x"^"#);
    // Other escapes that needn't be.
    e(r#"^e"\u{e9}\u{1F600}\n""#, "^e\"é😀\\n\"");
}

#[test]
fn formatted_strings() {
    same(
        e,
        &[
            r#"^f"Hello {username}!""#,
            r#"^f"{a}{b}""#,
            r#"^f"{{{a}}} {{}}""#,
            // The code within the braces can hold the string's quote, and another string.
            r#"^f"{status|concat("!")}""#,
            r#"^f"{^f"{a}"}""#,
            r#"^f'say "{x}"'"#,
            r#"^f^it's "{x}"^"#,
            r#"^fe"a\n{x}\\""#,
            r#"^fe"'\"^#|{x}""#,
            // Raw, without the `e` flag.
            r#"^f"a\n{x}""#,
        ],
    );
    e(r#"^f'{ a + b } items'"#, r#"^f"{a+b} items""#);
    e(r#"^ef"{a}\t""#, r#"^fe"{a}\t""#);
    e(r#"^fe"\{{a}\}""#, r#"^f"{{{a}}}""#);
    // A condition set can't touch the brace that opens an interpolation: `{{` is a literal brace.
    e(r#"^f"{ {a b} }""#, r#"^f"{ {a b}}""#);
    e(r#"^f"{issue{a}}""#, r#"^f"{issue{a}}""#);
    // With nothing interpolated, it's a plain string.
    e(r#"^f"plain {{text}}""#, r#""plain {text}""#);
}

#[test]
fn bare_words_within_a_formatted_string_are_columns() {
    same(
        c,
        &[
            r#"description:^f"see {title}""#,
            r#"description:^f"{title:x} {"title"} {!title} {!`title`}""#,
        ],
    );
}

#[test]
fn variables() {
    same(e, &["@x", "@null", "@true", "@_tmp", "@café", "@v2"]);
}

// -------------------------------------------------------------------------------------------------
// Names and paths
// -------------------------------------------------------------------------------------------------

#[test]
fn names_are_quoted_only_when_needed() {
    same(
        e,
        &[
            "title",
            "_private",
            "due_date2",
            "group",
            "café",
            "`Due Date`",
            "`2fast`",
            "`a-b`",
            "`a.b`",
            "``",
            "a.`b c`.d",
            "#`order lines`",
            "#`order lines`(`line no`)",
            ">>`my users`.name",
        ],
    );
    e("`title`", "title");
    e("`a`.`b`", "a.b");
    e("#`issues`", "#issues");
}

#[test]
fn paths() {
    same(
        e,
        &[
            "author.name",
            "a.b.c",
            "#comments",
            "#comments(user)",
            "#comments{body:x}",
            "#comments[body:x body:y]",
            "#comments(user){body:x}.id%max",
            "author.#comments.id%count",
            ">>users.name",
            "a.>>users.#comments.`x y`",
            "#blocks(blocker).blocking.title%list",
            "#comments{#likes{user:1}}",
        ],
    );
    e("author .name", "author.name");
    e("#comments( user )", "#comments(user)");
    e(
        "#comments{ body:x  !spam }.id%max",
        "#comments{body:x !spam}.id%max",
    );
    // A table with no conditions is written without any. (But `[]` isn't the same as none.)
    e("#comments{}", "#comments");
    e("#comments{}.id", "#comments.id");
    e("#comments[]", "#comments[]");
}

#[test]
fn tables_in_other_schemas() {
    same(
        e,
        &[
            "#/sales/orders",
            "#/sales/orders.total%sum",
            "#/archive/main/orders(buyer){total:>5}",
            ">>/sales/customers.name",
            "#/`my schema`/`order lines`",
            "#/``/x",
        ],
    );
    same(
        q,
        &[
            "#/sales/orders $id",
            "#/sales/orders +++ #/archive/`old orders`",
        ],
    );
    // A table named with its schema goes on through every `/name`, so dividing it by a name needs
    // a space. A plain name ends at a `/`.
    e("#/sales/orders / total", "#/sales/orders /total");
    e("#/sales/orders / 2", "#/sales/orders /2");
    e(">>/sales/orders.total / tax", ">>/sales/orders.total/tax");
    e("#orders / total", "#orders/total");
    e("#/sales/orders * 2", "#/sales/orders*2");
}

// -------------------------------------------------------------------------------------------------
// Conditions
// -------------------------------------------------------------------------------------------------

#[test]
fn condition_sets() {
    same(
        c,
        &[
            "{a:1 b:2}",
            "[a:1 b:2]",
            "{}",
            "[]",
            "{[a:1 {b:2 c:3}] d:4}",
            "a:1 [b:2 c:3] d:4",
        ],
    );
    c("{ a:1\n  b:2 }", "{a:1 b:2}");
    // An entry is a set of its own even when it's the only one.
    c("{{a:1}}", "{{a:1}}");
}

#[test]
fn the_or_shorthand_is_written_as_the_set_it_stands_for() {
    c("a:1,b:2", "[a:1 b:2]");
    c("a:1 , b:2 , c:3", "[a:1 b:2 c:3]");
    c("a:1,b:2 c:3", "[a:1 b:2] c:3");
    c("foo,bar", "[foo bar]");
    c("foo,!bar,`baz`", "[foo !bar `baz`]");
    c("!a:1,b:2", "[!a:1 b:2]");
    c("1+2,3", "[1+2 3]");
    c("{a:1,b:2}", "{[a:1 b:2]}");
    c("[a:1,b:2]", "[[a:1 b:2]]");
    e("a,b", "[a b]");
    e("(a:1,b:2)|not", "[a:1 b:2]|not");
    // On the right of a comparison too.
    c("a:x,y", "[a:x y]");
    c("a:(x,y)", "a:([x y])");
    c("a:[x,y z]", "a:[[x y] z]");
}

#[test]
fn a_word_that_is_a_condition_by_itself_is_a_search_term() {
    // A bare word is a string, so a string that can be a bare word is written as one.
    same(c, &["foo", "foo bar v2", "{foo bar}", "[foo bar]"]);
    c(r#""foo""#, "foo");
    c("'foo' ^^bar^", "foo bar");
    // Any other string is quoted.
    same(
        c,
        &[
            r#""two words""#,
            r#""is_open""#,
            r#""café""#,
            r#""2fast""#,
            r#""""#,
        ],
    );
    // And a column whose name is a word is quoted too, so as not to be a string.
    same(c, &["`foo`", "{`foo` bar}", "[`a` `b`]"]);
    // A name that isn't a word is a column as it is.
    same(c, &["is_open", "café", "_x", "a.b", "{is_open}"]);
    c("`is_open` `café` `a`.`b`", "is_open café a.b");
}

#[test]
fn a_word_is_a_search_term_in_every_condition_set() {
    same(
        e,
        &[
            "{foo `bar`}",
            "#comments{foo `bar`}",
            "issue{foo `bar`}",
            "++#comments{foo `bar`}",
            "{foo}|not",
            "@@f({foo `bar`})",
        ],
    );
    // Even within the right-hand side of a comparison (where a name that isn't a word is one too).
    same(
        c,
        &[
            "a:#comments{foo `bar`}",
            "a:({foo is_open `bar`})",
            "a:@@f({foo `bar`})",
        ],
    );
}

#[test]
fn a_word_that_is_not_a_condition_by_itself_is_a_column() {
    // After a `$`, as an argument, within parentheses, as an operand: a word is a column, and a
    // string is quoted.
    same(
        e,
        &[
            "foo",
            r#""foo""#,
            "foo|f",
            r#""foo"|f"#,
            "@@f(foo \"foo\")",
            "foo|f(foo \"foo\")",
            "foo+\"foo\"",
            "foo:1",
            "\"foo\":1",
            "[foo \"foo\"]:1",
            "? foo ~ foo ~~ foo",
            "? \"foo\" ~ \"foo\" ~~ \"foo\"",
            "%%(foo\\p \"foo\"\\s)%f(foo \"foo\")",
            "^f\"{foo}{\"foo\"}\"",
            "x|(@a => foo)",
            "x|(@a => \"foo\")",
        ],
    );
    e("`foo`", "foo");
    e("(foo)", "foo");
    e("(\"foo\")", "\"foo\"");
    same(s, &["\\\\foo", "\\\\\"foo\""]);
    same(
        f,
        &["@x = foo", "@x = \"foo\"", "#t.c = foo", "@@f = @a => foo"],
    );
    // The conditions in parentheses are still just one expression.
    c("(foo)", "`foo`");
    c("(\"foo\")", "foo");
}

#[test]
fn a_word_is_quoted_when_what_follows_it_would_continue_it() {
    // The parser takes a word followed by what looks like more of an expression to be the start
    // of one, so there the string needs its quotes. (And the bare word is a column.)
    c("\"foo\" _bar:1", "\"foo\" _bar:1");
    c("foo _bar:1", "`foo` _bar:1");
    q("#a \"foo\" +++ #b", "#a \"foo\" +++ #b");
    q("#a foo +++ #b", "#a `foo` +++ #b");
    q("#a foo ~~~ $x", "#a foo ~~~ $x");
    q("#a foo \\\\x $y", "#a foo \\\\x $y");
    q("@x = #( #a foo ) #b", "@x = #(#a foo) #b");
    // What follows starts an expression of its own.
    same(
        c,
        &[
            "foo ++#x",
            "foo --#x",
            "foo ++bar",
            "foo %%(a\\p)%rank:1",
            "foo {a}",
            "foo [a]",
            "foo (-5)",
            "foo (%count)",
            "foo \"b r\"",
            "foo @x",
            "foo #x",
            "foo ? a ~ 1 ~~ 2",
            "foo !bar",
        ],
    );
    c("foo -- >>t", "foo -->>t");
}

#[test]
fn negation() {
    same(
        c,
        &[
            "!foo",
            "!!foo",
            "!`foo`",
            "!!`foo`",
            "!is_open",
            "!\"two words\"",
            "!a:1",
            "!a.b",
            "!a|f",
            "!a+1",
            "!{a b}",
            "!++#comments",
            "!issue{a}",
            "!(!a):1",
            "!-5",
        ],
    );
    c("! foo", "!foo");
    c("!\"foo\"", "!foo");
    c("!(foo)", "!`foo`");
    c("!(a:1)", "!a:1");
    c("!(a+1)", "!a+1");
    // A `!` takes in a whole comparison, so it's parenthesized as an operand.
    same(
        e,
        &[
            "(!a)+1",
            "(!a):1",
            "(!a)|f",
            "1+(!a)",
            "a:(!b)",
            "x:(!a)..(!b)",
        ],
    );
    // After a `!`, a word is a search term wherever the `!` stands.
    same(
        e,
        &[
            "!foo",
            "!`foo`",
            "@@f(!foo !`foo` foo)",
            "(!foo)|f",
            "? !foo ~ !`foo` ~~ !foo",
            "[!foo !`foo`]:1",
        ],
    );
    // What follows the word can make it a column, though.
    d("$!\"foo\" -> x", "$!\"foo\" -> x");
    d("$!foo -> x", "$!`foo` -> x");
    same(d, &["$!foo", "$!foo \\s", "$!foo @{a:1}", "$!foo $!bar"]);
    same(e, &["%%(!foo\\p)%f", "^f\"{!foo}\""]);
}

#[test]
fn scoped_condition_sets() {
    same(
        c,
        &[
            "issue{title:dashboard}",
            "issue[title:x description:x]",
            "issue.project{dashboard `open`}",
            "`my issue`{a}",
            ">>users{x}",
            "issue{}",
            "issue[]",
            "issue{a}|not",
            // The set belongs to the table, with no set after it.
            "#comments{a}",
            "#comments{a}{b}",
            "#comments(user)[a]{b}",
            // A table with no conditions has to say so, to be followed by a scoped set.
            "#comments{}{b}",
            "#comments{}[b]",
            "#comments(user){}{}",
            "issue.#comments{}{b}",
        ],
    );
    // With a space, they're two conditions.
    c("issue {a}", "issue {a}");
    c("issue.project {a}", "issue.project {a}");
    c("#comments {a}", "#comments {a}");
}

#[test]
fn has_some_and_has_none() {
    same(
        c,
        &[
            "++#comments",
            "--#labels{name:bug}",
            "++author.#comments",
            "--blocker",
            "++>>users",
            "++`a b`",
            "++#comments%count",
        ],
    );
    c("++ #comments -- #labels", "++#comments --#labels");
    same(
        e,
        &[
            "a+ ++#x", "a+--#x", "a-++#x", "a---#x", "a---b", "a*++#x", "a:++#x", "a:--#x",
        ],
    );
    e("a + ++#x", "a+ ++#x");
    e("a - --#x", "a---#x");
}

// -------------------------------------------------------------------------------------------------
// Operators
// -------------------------------------------------------------------------------------------------

#[test]
fn arithmetic_is_parenthesized_by_precedence() {
    same(
        e,
        &[
            "1+2",
            "1-2",
            "1*2",
            "1/2",
            "1+2*3",
            "1*2+3",
            "(1+2)*3",
            "1*(2+3)",
            "1-2-3",
            "1-(2-3)",
            "1-(2+3)",
            "1+(2-3)",
            "1+(2+3)",
            "1/2/3",
            "1/(2/3)",
            "1/(2*3)",
            "1*(2/3)",
            "1*(2*3)",
            "1/2*3",
            "(1+2)/(3-4)",
            "a|f+b|g*c%max",
            "(a+b)|f",
            "(a*b)|f",
            "(a+b)%max",
            "(a*b)%max",
            "(a/b)%f(1)",
            "(a:1)|f",
            "(a:1)%max",
            "(!a)%max",
            "a+b|f",
            "a*b%max",
            "(a|f+b)|g",
            "(a*b)|(@x => @x)",
        ],
    );
    e("1 + 2 * 3 - 4 / 5", "1+2*3-4/5");
    e("((1+2))+(3)", "1+2+3");
    e("(1*2)+(3*4)", "1*2+3*4");
    e("(a|f)|g", "a|f|g");
    e("((a))", "a");
}

#[test]
fn negative_numbers() {
    same(
        e,
        &[
            "-5",
            "a--5",
            "a+-5",
            "a*-5",
            "a/-5",
            "-5-a",
            "-5|abs",
            "-5%max",
            "a:-5",
            "a:>-5",
            "a:<-5",
            "-5:a",
            "a:-5..-1",
            "a:-5<..<-1",
            "@@f(-5)",
            "a|f(-5)",
            "{-5}",
            "[-5 a]",
            "? -5 ~ -5 ~~ -5",
            "!-5",
        ],
    );
    e("a - -5", "a--5");
    e("a - 5", "a-5");
    e("(-5)", "-5");
}

#[test]
fn comparisons() {
    same(
        c,
        &[
            "a:b",
            "a:=b",
            "a:==b",
            "a:>1",
            "a:>=1",
            "a:<1",
            "a:<=1",
            "a:~~\"x%\"",
            "a:~b",
            "a:~\"^v\\d+$\"",
            "a:\\c~b",
            "a:\\m~b",
            "a:\\s~b",
            "a:\\cms~b",
            "a.b|f:c",
            "a+1:b+1",
            "1:1",
            "@x:@y",
            "\"a\":\"b c\"",
        ],
    );
    c("a : b", "a:b");
    c("a :\\smc~ b", "a:\\cms~b");
    // A comparison within a comparison.
    same(
        c,
        &[
            "(a:1):2",
            "a:(b:1)",
            "(a:1):(b:2)",
            "(a:1)+2:3",
            "a:(b:1)+2",
        ],
    );
    c("(a:1)", "a:1");
    // An operator can't run into what comes after it.
    same(
        c,
        &[
            "a: >>users.x",
            "a:> >>users.x",
            "a:>= >>users.x",
            "a:== >>users.x",
        ],
    );
    c("a:[>>users.x]", "a:[>>users.x]");
    // A timestamp would take a `:`, `+`, or `-` after it for part of the time, or a time zone.
    same(
        c,
        &[
            "@2024-01-31T11:33 :5",
            "@2024-01-31T11:33 :x",
            "@2024-01-31T11:33:05 :5",
            "@2024-01-31T11:33 -12:30",
            "@2024-01-31T11:33 +1d:x",
            "@2024-01-31T11:33*2",
            "@2024-01-31:5",
            "@2024-01-31-12:30",
            "@2024-01-31-1d",
            "x:@2024-01-31T11:33..@2024-02-01T00:00",
        ],
    );
}

#[test]
fn bare_words_on_the_right_of_a_comparison_are_strings() {
    // So a string that's a name is written bare, and a column is quoted.
    same(
        c,
        &[
            "a:open",
            "a:is_open",
            "a:_x",
            "a:café",
            "a:T11",
            "a:min",
            "a:`open`",
            "a:`is_open`",
            "a:`Due Date`",
            "a:b.c",
            "a:#comments",
            "a: >>users.name",
            "a:\"two words\"",
            "a:\"5\"",
            "a:\"1d\"",
            "a:\"\"",
            "a:\"a.b\"",
            "a:5",
            "a:1d",
            "a:@x",
        ],
    );
    c("a:\"open\"", "a:open");
    c("a:'is_open'", "a:is_open");
    c("a:(open)", "a:open");
    c("a:`a`.`b`", "a:a.b");
    // At any depth: in arguments, parentheses, sets, operands, and function bodies.
    same(
        c,
        &[
            "a:foo|concat(bar `baz` \"b z\")",
            "a:@@concat(foo `bar`)",
            "a:foo+`bar`",
            "a:(foo+`bar`)*2",
            "a:[foo `bar`]",
            "a:{foo `bar`}",
            "a:([foo `bar`])",
            "a:foo..bar",
            "a:`foo`<..<`bar`",
            "a:[!foo !`foo`]",
            "a:x|(@p => foo+`bar`)",
            "a:x|map(@p => foo+`bar`)",
            "a:x%list(foo \\\\`bar`)",
            "a:++#foo{bar `baz` is_open}",
        ],
    );
    c("a:(!foo)", "a:(!foo)");
    // The left of a comparison is read as columns again, even within the right of another.
    same(
        c,
        &[
            "a:(foo:bar)",
            "a:(\"foo\":`bar`)",
            "a:([foo \"foo\"]:bar)",
            "a:(foo..\"foo\":bar)",
            "a:[foo:bar baz]",
            "a:@@f(foo:bar baz)",
        ],
    );
    // A path isn't a bare word, and what a `++` or `--` is about is always a path.
    same(c, &["a:foo.bar", "a:++foo", "a:--`foo bar`.baz"]);
}

#[test]
fn expansions() {
    same(
        c,
        &[
            "[a b]:1",
            "{a b}:>1",
            "a:[x y]",
            "a:{x \"y z\"}",
            "[a b]:[1 2]",
            "{a b}:{x y}",
            "a:[]",
            "{}:1",
            "[a \"b\" `c d` e.f]:x",
            "a:[x `y` \"y z\" e.f 5]",
            "[a+1 b|f c:1]:[x+1 y|f z:1]",
            "[[a b] {c}]:1",
        ],
    );
    c("[ a  b ] : [ 1  2 ]", "[a b]:[1 2]");
    // A set that isn't an expansion is parenthesized, and so is anything else that begins with
    // one, since a set that begins a side of a comparison is read as an expansion there and then.
    same(
        c,
        &[
            "([a b]):1",
            "a:([x y])",
            "({a}):({b})",
            "([a b]|f):1",
            "a:([x y]|f)",
            "([a b]+1):2",
            "a:([x y]+1)",
            "a:({x}|f+1)",
            "x:([a b])..5",
            "x:([a b]|f)..5",
            "([a b])..5:x",
            "x:5..[a b]",
        ],
    );
    c("(([a b])|f):1", "([a b]|f):1");
    c("x:5..([a b])", "x:5..[a b]");
    // Not an expansion, so no parentheses.
    same(
        c,
        &["issue{a}:1", "a:#c{x}", "!{a}:1", "a+[b c]:1", "a:x+[b c]"],
    );
}

#[test]
fn ranges() {
    same(
        c,
        &[
            "x:1..5",
            "x:1<..5",
            "x:1..<5",
            "x:1<..<5",
            "x:a..m",
            "x:`a`..`m`",
            "x:a.b..c.d",
            "x:@a..@b",
            "x:1.5..2.5",
            "x:@2024-01-01..@2024-12-31",
            "x:1d..2w",
            "x:\"a b\"..\"c d\"",
            "1..5:x",
            "a..b:x",
            "a.b<..<`c d`:x",
            "\"a\"..\"m\":x",
            "1..5:1..5",
            "x:@@f(1)..@@f(2)",
            "x:({a})..{b}",
            "x:#c..#d{e}",
        ],
    );
    c("x: 1 .. 5", "x:1..5");
    c("x:1 < .. < 5", "x:1<..<5");
    // A bound is one value, so anything with an operator in it is parenthesized.
    same(
        c,
        &[
            "x:(1+2)..(3*4)",
            "x:(a|f)..(b%max)",
            "x:(%count)..(%count)",
            "x:(a:1)..(!b)",
            "(a+1)..(b|f):x",
            "(? a ~ 1 ~~ 2)..(? b ~ 1 ~~ 2):x",
        ],
    );
    c("x:(1)..(a.b)", "x:1..a.b");
}

#[test]
fn case_expressions() {
    same(
        e,
        &[
            "? a ~ b ~~ c",
            "? a:1 ~ \"one\" a:2 ~ \"two\" ~~ \"other\"",
            "? a ~ 1 b ~ 2 c ~ 3 ~~ 4",
            "? !a ~ {b c} ~~ [d]",
            // A case within a case.
            "? ? a ~ 1 ~~ 2 ~ 3 ~~ 4",
            "? a ~ ? b ~ 1 ~~ 2 ~~ 3",
            "? a ~ 1 ~~ ? b ~ 2 ~~ 3",
            "? a ~ ? b ~ 1 ~~ 2 c ~ 3 ~~ 4",
        ],
    );
    e("?a:1~\"x\"~~\"y\"", "? a:1 ~ \"x\" ~~ \"y\"");
    e("? a ~ 1\n  b ~ 2\n  ~~ 3", "? a ~ 1 b ~ 2 ~~ 3");
    q("#a $? a ~ 1 ~~ 2 ~~~ $x", "#a $? a ~ 1 ~~ 2 ~~~ $x");
}

#[test]
fn a_case_is_parenthesized_where_something_would_run_into_its_fallback() {
    // The fallback goes on for as far as it can: `? a ~ 1 ~~ 2+3` falls back to `2+3`.
    same(
        e,
        &[
            "? a ~ 1 ~~ 2+3",
            "(? a ~ 1 ~~ 2)+3",
            "3+? a ~ 1 ~~ 2",
            "3+(? a ~ 1 ~~ 2)+2",
            "3*(? a ~ 1 ~~ 2)-1",
            "3-4*? a ~ 1 ~~ 2",
            "(? a ~ 1 ~~ 2)|upper",
            "(? a ~ 1 ~~ 2)%max",
            "(? a ~ 1 ~~ 2):x",
            "(? a ~ 1 ~~ 2)..5:x",
            "!? a ~ 1 ~~ 2",
            "(!? a ~ 1 ~~ 2)+1",
            "@@f(? a ~ 1 ~~ 2 ? b ~ 1 ~~ 2)",
            "{? a ~ 1 ~~ 2 b}",
        ],
    );
    e("(3+(? a ~ 1 ~~ 2))+2", "3+(? a ~ 1 ~~ 2)+2");
    e("3+(? a ~ 1 ~~ 2)", "3+? a ~ 1 ~~ 2");
    e("(? a ~ 1 ~~ 2)", "? a ~ 1 ~~ 2");
    e("? a ~ 1 ~~ (2+3)", "? a ~ 1 ~~ 2+3");
    d("$(? a ~ 1 ~~ 2) -> x \\s", "$? a ~ 1 ~~ 2 -> x \\s");
    s("\\\\(? a ~ 1 ~~ 2) \\d", "\\\\? a ~ 1 ~~ 2 \\d");
}

// -------------------------------------------------------------------------------------------------
// Functions
// -------------------------------------------------------------------------------------------------

#[test]
fn function_calls() {
    same(
        e,
        &[
            "a|upper",
            "a|round(2)",
            "a|f(1 \"x\" b @c)",
            "a|f|g(1)|h",
            "@@max(a 0)",
            "@@now()",
            "@@f(@@g() a|h)",
            "a|f(b|g(c|h))",
            "\"x\"|f",
            "1|f",
            "{a b}|f",
            "#comments|f",
        ],
    );
    e("a | upper", "a|upper");
    e("a|upper()", "a|upper");
    e("a|f( 1  2 )", "a|f(1 2)");
    e("@@max( a  0 )", "@@max(a 0)");
}

#[test]
fn aggregate_functions() {
    same(
        e,
        &[
            "%count",
            "a%max",
            "#comments.id%count",
            "x%percentile(0.5)",
            "x%f(1 \"a\" b)",
            "#labels.name%list(\\\\name)",
            "#labels.name%list(\\\\name \\d)",
            "#labels.name%list(\\\\name \\n \\\\id \\dn)",
            "x%list(\\s)",
            "x%list(\\sd)",
            "x%list(\\sn)",
            "x%list(\\sdn)",
            "x%list(\\\\a \\s)",
            "x%list(\\\\a%min+1 \\d \\sd)",
            "%count(\\s)",
            "%list(\\\\name \\d)",
            "%count|abs",
            "%count%max",
            "a%max|f%min",
            "%count+1",
            "1+%count",
            "a:%count",
            "%count:>5",
        ],
    );
    e("a % max", "a%max");
    e("a%max()", "a%max");
    e("%count()", "%count");
    e("x%list( \\\\ name  \\nd )", "x%list(\\\\name \\dn)");
    // The values are written before the sorting.
    e("x%list(\\\\a \\d 5 \\sd 6)", "x%list(5 6 \\\\a \\d \\sd)");
    // After whitespace, a `%f` is applied to what's before it.
    e("@@f(-5 %count)", "@@f(-5%count)");
    c("a:1 %count", "a:1%count");
}

#[test]
fn window_functions() {
    same(
        e,
        &[
            "%%(project\\p created_at\\s)%row_number",
            "%%(project\\p created_at\\sd)%lag(status 1 \"none\")",
            "%%()%row_number",
            "%%(a\\p)%rank",
            "%%(a\\s)%rank",
            "%%(a\\p b\\p c\\s d\\sdn e\\sn)%f",
            "%%(a+1\\p b|f\\s)%sum(amount*2)",
            "%%(a\\p)%f|g",
            "%%(a\\p)%f+1",
            "%%(a\\p)%f:1",
            "%%(-5\\p %count\\p -5\\s %count\\s)%f(-5)",
            "%%(? a ~ 1 ~~ 2\\p)%f",
        ],
    );
    // An entry without a flag is partitioned by, and so is written with `\p`.
    e(
        "%%( project  created_at \\sd )%rank",
        "%%(project\\p created_at\\sd)%rank",
    );
    e("%%(a \\h b \\g)%rank", "%%(a\\p b\\p)%rank");
    // The entries to partition by come first, and those to order by are in their order.
    e("%%(a\\s b\\p)%f", "%%(b\\p a\\s)%f");
    e("%%(a\\s2 b\\s1 c\\s)%f", "%%(b\\s a\\s c\\s)%f");
    e("%%(a\\p)%f()", "%%(a\\p)%f");
    c("%%(project\\p)%row_number:1", "%%(project\\p)%row_number:1");
}

#[test]
fn anonymous_functions() {
    same(
        e,
        &[
            "x|(@a => @a*2)",
            "x|(@a @b => @a+@b)(3)",
            "x|(@a @b => @s = @a+@b @s*2)(3)",
            "x|(@a => @b = 1 @c = @b @c)",
            "x|(@a => @a)|f",
            "(x+1)|(@a => @a)",
            "x|(@a => ? @a ~ 1 ~~ 2)",
            "x|(@a => @a|(@b => @b))",
            "x|(@a => @a)(@b => @b)",
        ],
    );
    e("x | ( @a  @b => @a + @b )(3)", "x|(@a @b => @a+@b)(3)");
    e("x|(@a=>@a)()", "x|(@a => @a)");
}

#[test]
fn functions_as_arguments() {
    same(
        e,
        &[
            "tags|map(@t => @t*2)",
            "tags|filter(@e @i => @x = @i @x*2)",
            "@@filter(tags @e => @e:>0)",
            "@@reduce(tags 0 @a @e => @a+@e)",
            "@@f(@a => @a @b => @b)",
            "@@f(@a => @a 5)",
            "@@f(@a => @a @b)",
            // A variable before a function would be one of its parameters.
            "@@f((@a) @e => @e)",
            "@@f(@a (@b) @e => @e)",
            "x|f((@a) @e => @e)",
            "@@f(@a @b)",
            "@@f(@a+1 @e => @e)",
        ],
    );
    e("@@f((@a) (@b))", "@@f(@a @b)");
    e("@@f(@a @e => @e)", "@@f(@a @e => @e)");
}

// -------------------------------------------------------------------------------------------------
// Lists of expressions
// -------------------------------------------------------------------------------------------------

#[test]
fn an_entry_that_would_continue_the_one_before_is_parenthesized() {
    // After an expression, a `-5` would be subtracted from it, and a `%f` applied to it.
    same(
        c,
        &[
            "a:1 (-5)",
            "a (%count)",
            "a (%count:>2)",
            "a (-5:b)",
            "{a:1 (-5)}",
            "[a (%count) (%count) b]",
            "-5 (-5)",
            "%count (%count)",
            "#c{a (-5)}",
            "x{a (-5)}",
            "[a (-5)]:1",
            "a:[1 (-5)]",
            // These begin an expression of their own, and need no parentheses.
            "a %%(b\\p)%f",
            "a --#x",
            "a ++#x",
            "a -->>t",
        ],
    );
    c("a:1 ((-5))", "a:1 (-5)");
    c("(-5) (%count)", "-5 (%count)");
    c("a (-5+1)", "a (-5+1)");
    c("a ((%count)+1)", "a (%count+1)");
    same(
        e,
        &[
            "@@f(a (-5) (%count))",
            "a|f(-5 (-5))",
            "x%f(1 (-5) (%count))",
            "%%(a\\p)%f(1 (-5))",
            "? a ~ 1 (-5) ~ 2 (%count) ~ 3 ~~ -5",
            "x|(@a => @b = 1 (-5))",
            "x|(@a => @b = 1 @c = -5 (%count))",
            "x|(@a => -5)",
            "x|f(@a => 1 (-5))",
            "x|(@a => @a)(1 (-5))",
        ],
    );
    same(f, &["@@f = @a => @b = 1 (-5)", "@@f = @a => -5"]);
    // In a glob, only an adjustment that ends with its expression can be continued.
    same(d, &["$*(a (-5) b \\h -5 c -> d -5 e @{x:1} %count)"]);
}

// -------------------------------------------------------------------------------------------------
// Result columns and sorting
// -------------------------------------------------------------------------------------------------

#[test]
fn result_columns() {
    same(
        d,
        &[
            "$title",
            "$title $author.name $#comments",
            "$title -> name",
            "$title -> `My Name`",
            "$a+b -> total",
            "$%count",
            "$-5",
            "$\"text\"",
            "$(a+b)*2",
            "${a b}",
            "$[a b]:1 -> any",
            "$a:1",
        ],
    );
    d("$ title", "$title");
    d("$title->name", "$title -> name");
    d("$title -> `name`", "$title -> name");
    d("$id\n$title", "$id $title");
}

#[test]
fn result_column_flags() {
    same(
        d,
        &[
            "$a \\s",
            "$a \\sd",
            "$a \\sn",
            "$a \\sdn",
            "$a \\s2",
            "$a \\s2d",
            "$a \\s10dn",
            "$a \\g",
            "$a \\g1",
            "$a \\h",
            "$a \\p",
            "$a \\sg",
            "$a \\s1g2",
            "$a \\sdg",
            "$a \\s1dng2ph",
            "$a \\gph",
            "$a -> b \\s",
            "$a -> b \\s @{x:1}",
            "$a \\h @{x:1}",
            "$a @{x:1}",
        ],
    );
    d("$a\\s", "$a \\s");
    d("$a \\ds", "$a \\sd");
    d("$a \\nds", "$a \\sdn");
    d("$a \\sd2", "$a \\s2d");
    d("$a \\g2s1", "$a \\s1g2");
    d("$a \\hpgs", "$a \\sgph");
    d("$a \\s0 \n", "$a \\s0");
    // A direction without sorting says nothing.
    d("$a \\d", "$a");
    d("$a \\3n", "$a");
    d("$a->b\\s@{x:1}", "$a -> b \\s @{x:1}");
}

#[test]
fn globs() {
    same(
        d,
        &[
            "$*",
            "$author.*",
            "$a.b.*",
            "$>>users.*",
            "$a.>>users.`b c`.*",
            "$*(id \\h)",
            "$*(id \\h title -> t created_at \\sd @{w:1})",
            "$author.*(name \\s)",
            "$*(a+1 -> b)",
            "$* $author.* $id",
        ],
    );
    d("$ *", "$*");
    d("$*( id \\h  title )", "$*(id \\h title)");
    d("$*()", "$*");
}

#[test]
fn nesting_groups_are_written_out_flat() {
    d(
        "$author.( $name $email -> e \\s )",
        "$author.name $author.email -> e \\s",
    );
    d("$a.( $b.( $c $d ) $e )", "$a.b.c $a.b.d $a.e");
    d("$a.( $* $b.( $*(id \\h) ) )", "$a.* $a.b.*(id \\h)");
    d(
        "$a.( $b|upper $c+1 $!`d` $++#e $f:1 $g|(@x => @x) )",
        "$a.b|upper $a.c+1 $!a.d $++a.#e $a.f:1 $a.g|(@x => @x)",
    );
    d("$a.( $#c.id%max )", "$a.#c.id%max");
    d("$a.()", "");
    s(
        "\\\\project.( \\\\name \\\\id \\d )",
        "\\\\project.name \\\\project.id \\d",
    );
    s(
        "\\\\a.( \\\\b.( \\\\c ) \\\\d|f \\n )",
        "\\\\a.b.c \\\\a.d|f \\n",
    );
}

#[test]
fn a_glob_after_a_table_with_many_records_is_written_in_a_group() {
    // Only a group can put a glob after a path that isn't to one record.
    d("$#comments.( $* )", "$#comments.($*)");
    d("$#comments{x}.( $*(id \\h) )", "$#comments{x}.($*(id \\h))");
    d("$a.( $#c(u).( $b.* ) )", "$a.#c(u).b.($*)");
    d("$#c.( $* $id )", "$#c.($*) $#c.id");
}

#[test]
fn sorting() {
    same(
        s,
        &[
            "\\\\a",
            "\\\\a \\d",
            "\\\\a \\n",
            "\\\\a \\dn",
            "\\\\a \\\\b \\d \\\\c",
            "\\\\a+b \\d",
            "\\\\#comments.created_at%max \\dn",
            "\\\\%count",
            "\\\\-5",
            "\\\\a:1",
            "\\\\!foo \\d",
        ],
    );
    s("\\\\ a", "\\\\a");
    s("\\\\a\\d", "\\\\a \\d");
    s("\\\\a \\nd", "\\\\a \\dn");
    s("\\\\a \\dd", "\\\\a \\d");
    s("\\\\a\n\\\\b", "\\\\a \\\\b");
}

// -------------------------------------------------------------------------------------------------
// Annotations
// -------------------------------------------------------------------------------------------------

#[test]
fn annotations() {
    same(
        d,
        &[
            "$a @{}",
            "$a @{width:100}",
            "$a @{width:100 formatter:timeElapsed}",
            "$a @{n:-2.5 z:0 big:123456789012345678901234567890.5}",
            "$a @{a:@true b:@false c:@null}",
            "$a @{a:true b:null}",
            "$a @{format:\"YYYY-MM-DD\" label:\"it's\" other:'say \"hi\"'}",
            "$a @{empty:\"\" digits:\"100\"}",
            "$a @{\"my key\":1 \"\":2 'a\"b':3 café:4 _x:5}",
            "$a @{list:[] nested:[1 [2 [a \"b c\"]] {k:v}]}",
            "$a @{a:{b:{c:{}}}}",
            "$a @{a:[-1 -2]}",
        ],
    );
    d(
        "$a @{ width : 100\n  formatter:'timeElapsed' }",
        "$a @{width:100 formatter:timeElapsed}",
    );
    d("$a @{'width':100 \"k\":\"v\"}", "$a @{width:100 k:v}");
    same(
        q,
        &[
            "#a \\\\\\{}",
            "#a \\\\\\{view:table columns:[a b] wide:@true}",
            "#a x:1 \\\\y \\d $z @{w:1} \\\\\\{a:1}",
            "#a \\\\y \\\\\\{a:1}",
            "#a foo \\\\\\{a:1}",
            "#a +++ #b ~~~ $x \\\\\\{a:1}",
        ],
    );
    q("#a\n\\\\\\{ a : 1 }\n", "#a \\\\\\{a:1}");
}

// -------------------------------------------------------------------------------------------------
// Definitions
// -------------------------------------------------------------------------------------------------

#[test]
fn constants() {
    same(
        f,
        &[
            "@x = 5",
            "@cutoff = @2024-01-01",
            "@x = a+b*2",
            "@x = \"text\"",
            "@x = @y",
            "@x = #issues",
            "@x = #comments(user){a}.id%max",
            "@x = #(#issues $%count)",
            "@x = #(#issues status:open \\\\id \\d $id ~~~ $%count)",
            "@x = #(@y = 1 #issues a:@y $%count)",
            "@x = 1 @y = 2 @z = @x+@y",
            "@x = ? a ~ 1 ~~ 2 @y = -5 @z = %count",
            "@café = 1",
        ],
    );
    f("@x=5", "@x = 5");
    f("@x = #( #issues\n  $%count )", "@x = #(#issues $%count)");
    f("@x = (5)", "@x = 5");
}

#[test]
fn functions() {
    same(
        f,
        &[
            "@@double = @v => @v*2",
            "@@plus = @a @b => @a+@b",
            "@@f = @a @b => @s = @a+@b @t = @s*2 @t-1",
            "@@f = @a => @b = @a @b",
            "@@f = @a => ? @a ~ 1 ~~ 2",
            "@@f = @a => @a @@g = @b => @b",
            "@@f = @a => @a|g(@x => @x)",
            "@@f = @a => foo:bar",
        ],
    );
    f("@@double=@v=>@v*2", "@@double = @v => @v*2");
    f(
        "@@f = @a\n  @b =>\n  @c = 1\n  @c",
        "@@f = @a @b => @c = 1 @c",
    );
}

#[test]
fn computed_columns_and_custom_comparisons() {
    same(
        f,
        &[
            "#users.age = birth_date|age|years|floor",
            "#users.`full name` = first|concat(\" \" last)",
            "#/hr/`staff members`.age = 1",
            "#t.a = 1 #t.b = a+1",
            "#issues.comment:@x = ++#comments{body:@x}",
            "#issues.comment:=@x = 1",
            "#issues.comment:==@x = 1",
            "#issues.comment:>@x = 1",
            "#issues.comment:>=@x = 1",
            "#issues.comment:<@x = 1",
            "#issues.comment:<=@x = 1",
            "#issues.comment:~@x = 1",
            "#issues.comment:~~@x = 1",
            "#issues.comment:\\cs~@x = 1",
            "#/a/b.`c d`:@x = e:@x",
        ],
    );
    f("#users.age=1", "#users.age = 1");
    f("#issues.comment: @x = 1", "#issues.comment:@x = 1");
}

#[test]
fn user_defined_tables() {
    same(
        f,
        &[
            "#open = #(#issues status:open $id)",
            "#`my table` = #(#a)",
            "#t = #(@x = 1 #u = #(#a) #u b:@x)",
            "#t = #(#a +++ #b ~~~ $x)",
            "#t = #(#a) #u = #(#t)",
        ],
    );
    f(
        "#open = #( #issues\n  status:open )",
        "#open = #(#issues status:open)",
    );
    q(
        "#open = #( #issues foo ) #open bar",
        "#open = #(#issues foo) #open bar",
    );
}

#[test]
fn definitions_are_written_kind_by_kind() {
    f(
        "#t = #(#a) #a.b = 1 #a.c:@x = 1 @@f = @x => @x @c = 1 #a.d = 2 @d = 2",
        "@c = 1 @d = 2 @@f = @x => @x #a.c:@x = 1 #a.b = 1 #a.d = 2 #t = #(#a)",
    );
    f("", "");
    f(" // nothing\n", "");
}

// -------------------------------------------------------------------------------------------------
// Queries
// -------------------------------------------------------------------------------------------------

#[test]
fn queries() {
    same(
        q,
        &[
            "#issues",
            "#`my table`",
            "#issues status:open",
            "#issues \\\\id",
            "#issues $id",
            "#issues status:open dashboard \\\\created_at \\d \\\\id $id $title -> name \\s",
            "@me = 7 #issues author:@me",
            "@@f = @a => @a #t.c = 1 #issues $c|f",
            "#issues -5",
            "#issues %count:>1",
            "#issues {a b}",
            "#issues a+1:2",
        ],
    );
    q("  #issues  ", "#issues");
    q("#issues\n  status:open\n  $id\n", "#issues status:open $id");
    q("#issues{a}", "#issues {a}");
}

#[test]
fn comments_are_not_printed() {
    q(
        "// Open\n#issues /* a table */ status:open // not closed\n  $id /* a /* nested */ one */",
        "#issues status:open $id",
    );
    c("a:1 // why\n b:2", "a:1 b:2");
}

#[test]
fn pipelines_and_unions() {
    same(
        q,
        &[
            "#a ~~~ $x",
            "#a $id ~~~ id:>5 \\\\id $id ~~~ $%count",
            "#a ~~~",
            "#a ~~~ ~~~ $x",
            "#a +++ #b",
            "#a x:1 $y +++ #b x:2 $y +++ #c \\\\z $y",
            "#a +++ #b ~~~ $x",
            "#a $x +++ #/s/b $x ~~~ \\\\x ~~~ $x",
            "#a a+1 +++ #b",
            "#a a+ ++#b +++ #c",
        ],
    );
    q("#a\n~~~\n$x", "#a ~~~ $x");
    q("#a +++#b", "#a +++ #b");
    q("#a a:1+++#b", "#a a:1 +++ #b");
}

// -------------------------------------------------------------------------------------------------
// The other functions
// -------------------------------------------------------------------------------------------------

#[test]
fn table_names_round_trip() {
    for (source, expected) in [
        ("issues", "issues"),
        ("`issues`", "issues"),
        ("`order lines`", "`order lines`"),
        ("/sales/orders", "/sales/orders"),
        (" /archive/`main db`/`orders` ", "/archive/`main db`/orders"),
    ] {
        check(source, expected, parse_table_name, print::table_name);
    }
}

#[test]
fn one_result_column() {
    let columns = parse_display("$title -> t \\s @{w:1} $author.*(id \\h)").unwrap();
    let printed: Vec<String> = columns.iter().map(print::result_column).collect();
    assert_eq!(printed, ["$title -> t \\s @{w:1}", "$author.*(id \\h)"]);
    let ResultColumnStatement::Spec(spec) = &columns[0] else {
        panic!("expected a spec");
    };
    assert_eq!(print::column_spec(spec), "title -> t \\s @{w:1}");
    let ResultColumnStatement::Glob(glob) = &columns[1] else {
        panic!("expected a glob");
    };
    assert_eq!(print::column_spec(&glob.specs[0]), "id \\h");
}

#[test]
fn an_expression_is_printed_as_it_is_written_after_a_dollar() {
    // The same string is a bare word among the conditions, but not by itself.
    let conditions = parse_conditions("foo `bar` !baz a:b").unwrap();
    assert_eq!(print::conditions(&conditions), "foo `bar` !baz a:b");
    let printed: Vec<String> = conditions.entries.iter().map(print::expr).collect();
    assert_eq!(printed, ["\"foo\"", "bar", "!baz", "a:b"]);
}
