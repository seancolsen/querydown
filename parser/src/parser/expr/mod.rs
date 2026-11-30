mod case;
mod comparison;
mod condition_set;
mod date;
mod duration;
mod flagged_string;
mod has_quantity;
mod number;
mod path;
mod pipe;
mod scoped_comparison;
mod window;

pub use comparison::operator as comparison_operator;
pub use condition_set::condition_entry;
pub use path::{path, path_to_one};

use chumsky::{prelude::*, text::*};

use crate::ast::*;
use crate::highlight::{Token, TokenKind};
use crate::labels;
use crate::parser::utils::*;
use crate::tokens::*;

use self::{
    case::case,
    comparison::{comparison, left_comparison_side, right_comparison_side},
    condition_set::condition_set,
    date::date_or_timestamp,
    duration::duration,
    flagged_string::flagged_string,
    has_quantity::has_quantity,
    number::number,
    pipe::pipe,
    scoped_comparison::scoped_comparison,
    window::window,
};

pub fn expr<'src>() -> impl Psr<'src, Expr> {
    // A bit about how this works:
    //
    // - `prec` is short for "precedence".
    //
    // - `prec_atom` is the highest precedence rule. These kinds of expressions can be parsed
    //   unambiguously because they are entirely self-contained, for example, a string. Some of
    //   these expressions also include other expressions, e.g. `parenthetical`, and in that case,
    //   we pass the recursive rule to the sub-parser so that it can parse its own sub-expressions
    //   using the most generalized expression parser which includes rules for all levels of
    //   precedence.
    //
    // - As we move to lower precedence rules, we build them up by composing the higher precedence
    //   rules.
    //
    // - In total, it's a circular system of composition. The lower precedence rules compose the
    //   higher precedence rules, and the highest precedence rule recursively composes the lowest
    //   precedence rule.
    //
    // I took this approach from [Chumsky's example code][1].
    //
    // [1]: https://github.com/zesterer/chumsky/blob/0.9/examples/foo.rs#L33
    //
    // There are actually *two* such circular systems here, built as a pair of mutually recursive
    // parsers:
    //
    // - The **identifier-mode** chain (`id_*`), in which a bare (unquoted) word is a column
    //   reference. This is the default mode and the parser returned to callers.
    //
    // - The **string-mode** chain (`str_*`), in which a bare word — at any depth — is a string
    //   literal instead. This mode applies to the entire right-hand side of a comparison, so that
    //   e.g. `title:~[color colour]` searches for the literal text "color" or "colour" rather than
    //   referencing columns named `color`/`colour`. See `comparison_rhs_value` for the rationale.
    //
    // The two chains are identical in structure and differ only in how a bare word resolves at the
    // atom level. They meet at the `comparison` rule, which is shared by both: a comparison's left
    // side is always parsed in identifier mode and its right side always in string mode, regardless
    // of which mode the comparison itself appears in. That shared rule is what makes the two chains
    // mutually recursive. (A formatted string's interpolations return to identifier mode too: see
    // `flagged_string`.)
    //
    // The mutual recursion is built from two nested `recursive` calls — string mode inside
    // identifier mode — rather than with `Recursive::declare`. A declared parser that refers to
    // itself holds a strong reference to itself, forming a reference cycle that leaks the whole
    // parser (hundreds of kilobytes) every time `expr()` is called, i.e. on every parse. The handles
    // that `recursive` passes to its closure are weak, so no cycle forms. The one strong reference to
    // the string-mode parser lives in the identifier-mode parser's comparison rule, which keeps it
    // alive for as long as the identifier-mode parser itself.

    // Each precedence level is `.boxed()` to type-erase it. Chumsky combinator types grow
    // multiplicatively as they nest, and this parser nests deeply; without these boxing
    // "firewalls" the fully monomorphized type — and rustc's memory use compiling it — balloons
    // far enough to OOM the build. Boxing is semantically transparent and also speeds up compiles.
    recursive(|id| {
        // --- Identifier-mode chain: a bare word is a column reference. ---
        let id_atom = located(choice((
            // `duration` is tried before `number` because both begin with a digit. A duration
            // requires a trailing unit (e.g. `6m`), so a unit-less number like `6` falls through.
            duration().map(ExprKind::Duration),
            number().map(ExprKind::Number),
            date_or_timestamp(),
            string().map(ExprKind::String),
            flagged_string(id.clone()),
            // `function_call` is tried before `variable` because both begin with `@`; the `@@`
            // prefix of a call would otherwise be misread as the start of a `@`-prefixed variable.
            function_call(id.clone()),
            variable().map(ExprKind::Variable),
            window(id.clone()),
            // `scoped_comparison` is tried before `path` because both begin with a path; they
            // diverge only at the condition set that must immediately follow a scoped comparison's
            // head. When no such condition set follows, this falls through to a plain `path`.
            scoped_comparison(id.clone()),
            path(id.clone()).map(ExprKind::Path),
            has_quantity(id.clone()).map(ExprKind::HasQuantity),
            case(id.clone()).map(ExprKind::Case),
            condition_set(id.clone()).map(ExprKind::ConditionSet),
            parenthetical(id.clone()),
        )))
        .labelled(labels::VALUE)
        .boxed();
        let id_pipe = pipe(id_atom.clone(), id.clone()).boxed();
        let id_multiplication = multiplication(id_pipe).boxed();
        let id_addition = addition(id_multiplication).boxed();

        // The string-mode chain's top-level atoms, built inside its `recursive` closure (where its
        // weak self-handle is available) and handed out for the identifier-mode comparison rule.
        let mut str_parts = None;

        let string_mode = recursive(|string_mode| {
            // --- String-mode chain: a bare word — at any depth — is a string literal. ---
            //
            // This mirrors the identifier-mode chain above in every respect except its atom: bare
            // words resolve via `comparison_rhs_value` (string literal) instead of `path` (column
            // reference), and every sub-parser recurses back into this same string-mode chain so
            // the behavior holds at any depth. `case` and `window` are omitted because neither is
            // meaningful as a comparison value.
            let str_atom = located(choice((
                // See the ordering note on `id_atom` above: `duration` before `number`.
                duration().map(ExprKind::Duration),
                number().map(ExprKind::Number),
                date_or_timestamp(),
                string().map(ExprKind::String),
                // An interpolation reads bare words as column references, so it is given the
                // identifier-mode parser even here.
                flagged_string(id.clone()),
                // See the ordering note on `id_atom` above: `function_call` before `variable`.
                function_call(string_mode.clone()),
                variable().map(ExprKind::Variable),
                comparison_rhs_value(string_mode.clone()),
                has_quantity(string_mode.clone()).map(ExprKind::HasQuantity),
                condition_set(string_mode.clone()).map(ExprKind::ConditionSet),
                parenthetical(string_mode.clone()),
            )))
            .labelled(labels::VALUE)
            .boxed();
            let str_pipe = pipe(str_atom.clone(), string_mode.clone()).boxed();
            let str_multiplication = multiplication(str_pipe).boxed();
            let str_addition = addition(str_multiplication).boxed();
            str_parts = Some((str_atom.clone(), str_addition.clone()));

            // The shared comparison rule, drawing its left side from the identifier-mode chain
            // and its right side from the string-mode chain. This is the point at which the two
            // chains meet.
            let comparison_expr = located(
                comparison(
                    left_comparison_side(id.clone(), id_atom.clone(), id_addition.clone()),
                    right_comparison_side(string_mode.clone(), str_atom, str_addition.clone()),
                )
                .map(|c| ExprKind::Comparison(Box::new(c))),
            )
            .boxed();
            or_string_shorthand(negation(comparison_expr.or(str_addition)).boxed()).boxed()
        });

        // `recursive` calls its closure immediately, so the parts have been set.
        let (str_atom, str_addition) = str_parts.expect("string-mode parts were built");
        // The same comparison rule, for identifier mode. It is given the (strong) `string_mode`
        // handle, which is what keeps the string-mode parser alive.
        let comparison_expr = located(
            comparison(
                left_comparison_side(id.clone(), id_atom, id_addition.clone()),
                right_comparison_side(string_mode, str_atom, str_addition),
            )
            .map(|c| ExprKind::Comparison(Box::new(c))),
        )
        .boxed();
        or_condition_set(negation(comparison_expr.or(id_addition)).boxed()).boxed()
    })
}

/// Negates an expression with a `!` prefix, producing [`ExprKind::Not`]. This binds more loosely
/// than comparison (so `!foo:2` negates the whole comparison) but more tightly than the comma
/// shorthand. The prefix may be repeated, e.g. `!!foo`. When no `!` is present, the expression
/// passes through unchanged, so this rule is transparent. Each `Not` is located from its `!` to the
/// end of the expression it negates.
fn negation<'src>(e: impl Psr<'src, Expr>) -> impl Psr<'src, Expr> {
    with_loc(just(NEGATE))
        .then_ignore(pad())
        .repeated()
        .foldr(e, |(_, bang), expr| {
            let loc = bang.to(expr.loc);
            Expr::new(ExprKind::Not(Box::new(expr)), loc)
        })
}

/// One operand of the comma "OR" shorthand: either a bare word or a general expression. A bare word
/// is held as a string so it can be resolved differently depending on whether it stands alone (a
/// column reference) or is part of a multi-operand `OR` (a default text search term).
enum OrOperand {
    Bare(condition_set::BareWord),
    Expr(Expr),
}

impl OrOperand {
    /// How a bare word resolves when it is the _sole_ operand (no comma): as a column reference,
    /// exactly as if it had been parsed as a path. This keeps a lone bare word — e.g. a result
    /// column `$foo` or a sort expression `\\foo` — a column reference rather than a search term.
    fn into_lone_expr(self) -> Expr {
        match self {
            OrOperand::Bare(bare) => {
                let part = PathPart::new(PathPartKind::Column(bare.word), bare.loc);
                Expr::new(ExprKind::Path(vec![part]), bare.loc)
            }
            OrOperand::Expr(expr) => expr,
        }
    }

    /// How a bare word resolves when it is _one of several_ comma-separated operands: as a default
    /// text search term (an `ExprKind::String`), the same as a bare word standing alone in a boolean
    /// condition.
    fn into_or_entry(self) -> Expr {
        match self {
            OrOperand::Bare(bare) => Expr::new(ExprKind::String(bare.word), bare.loc),
            OrOperand::Expr(expr) => expr,
        }
    }
}

/// Joins comma-separated expressions into an "OR" condition set, e.g. `foo:1,bar:2`. This is the
/// lowest-precedence operator in the language. A single expression with no trailing comma is passed
/// through unchanged, so this rule is transparent when no comma is present.
///
/// Each operand is boolean, so a bare word operand of a multi-operand `OR` is a default text search
/// term (e.g. `foo,bar` searches for "foo" or "bar"). A bare word that turns out to stand alone
/// remains a column reference, so this rule is transparent for non-condition uses like a result
/// column `$foo`.
fn or_condition_set<'src>(e: impl Psr<'src, Expr>) -> impl Psr<'src, Expr> {
    let operand = choice((
        condition_set::bare_search_operand().map(OrOperand::Bare),
        // A `!`-prefixed bare word is an unambiguous negated search term, so it resolves the same
        // way whether it stands alone (`!backend`) or is one of several comma operands
        // (`foo,!bar`). It is tried before the general `e` rule, which would otherwise read the bare
        // word as a (negated) column reference rather than a search term.
        condition_set::negated_search_operand().map(OrOperand::Expr),
        e.map(OrOperand::Expr),
    ));
    operand
        .clone()
        .then(
            just(CONDITION_SET_OR_SHORTHAND)
                .padded_by(pad())
                .ignore_then(operand)
                .repeated()
                .collect::<Vec<OrOperand>>(),
        )
        // `try_map_with` (rather than `map`) so that the bare words' marks are recorded even where
        // the output is discarded; see `mark`.
        .try_map_with(|(first, rest), extra| {
            // Only now is it known how each bare word resolves, so only now can it be marked.
            let kind = match rest.is_empty() {
                true => TokenKind::Column,
                false => TokenKind::SearchTerm,
            };
            for operand in std::iter::once(&first).chain(&rest) {
                if let OrOperand::Bare(bare) = operand {
                    extra.state().marks.push(Token {
                        kind,
                        span: bare.span.into_range(),
                    });
                }
            }
            Ok(if rest.is_empty() {
                first.into_lone_expr()
            } else {
                let entries = std::iter::once(first)
                    .chain(rest)
                    .map(OrOperand::into_or_entry)
                    .collect();
                Expr::new(
                    ExprKind::ConditionSet(ConditionSet::via_or(entries)),
                    loc(extra),
                )
            })
        })
}

/// The string-mode counterpart to [`or_condition_set`], used on the right-hand side of a comparison.
/// It joins comma-separated expressions into an "OR" condition set in the same way, but needs none of
/// the bare-word special-casing: in string mode a bare word is already a string literal at the atom
/// level (see `comparison_rhs_value`), so a lone operand and a multi-operand entry resolve
/// identically. A single expression with no trailing comma passes through unchanged.
fn or_string_shorthand<'src>(e: impl Psr<'src, Expr>) -> impl Psr<'src, Expr> {
    e.clone()
        .then(
            just(CONDITION_SET_OR_SHORTHAND)
                .padded_by(pad())
                .ignore_then(e)
                .repeated()
                .collect::<Vec<Expr>>(),
        )
        .map_with(|(first, rest), extra| {
            if rest.is_empty() {
                first
            } else {
                let entries = std::iter::once(first).chain(rest).collect();
                Expr::new(
                    ExprKind::ConditionSet(ConditionSet::via_or(entries)),
                    loc(extra),
                )
            }
        })
}

/// The constructor of a binary operator's [`ExprKind`], e.g. [`ExprKind::Sum`].
type BinaryKind = fn(Box<Expr>, Box<Expr>) -> ExprKind;

fn operator<'src>(c: char, expr_enum_constructor: BinaryKind) -> impl Psr<'src, BinaryKind> {
    mark(TokenKind::Operator, just(c))
        .padded_by(pad())
        .to(expr_enum_constructor)
}

fn variable<'src>() -> impl Psr<'src, String> {
    just(CONST_SIGIL).ignore_then(
        ident()
            .map(|s: &str| s.to_string())
            .labelled(labels::VARIABLE_NAME),
    )
}

/// Parses a direct function call, written with the `@@` sigil, e.g. `@@max(due_date|age|days 0)`.
/// This applies a (built-in or user-defined) scalar function without using a pipe. The arguments are
/// space-separated (no commas) and enclosed in parentheses; the parentheses are required even for a
/// call with no arguments.
fn function_call<'src>(args_expr: impl Psr<'src, Expr> + 'src) -> impl Psr<'src, ExprKind> {
    let args = pipe::call_argument(args_expr)
        .padded_by(pad())
        .repeated()
        .collect::<Vec<Expr>>()
        .delimited_by(
            just(COMPOSITION_ARGUMENT_BRACE_L),
            just(COMPOSITION_ARGUMENT_BRACE_R),
        );
    with_loc(
        exactly(FUNCTION_SIGIL).ignore_then(mark(
            TokenKind::Function,
            ident()
                .map(|s: &str| s.to_string())
                .labelled(labels::FUNCTION_NAME),
        )),
    )
    .then(args)
    .map(|((name, name_loc), args)| {
        ExprKind::Call(Call {
            name,
            name_loc,
            dimension: FunctionDimension::Scalar,
            syntax: CallSyntax::Standalone,
            args,
            order_by: vec![],
        })
    })
}

fn string<'src>() -> impl Psr<'src, String> {
    quoted(STRING_QUOTE_SINGLE).or(quoted(STRING_QUOTE_DOUBLE))
}

/// The bare-word atom of the string-mode chain: an unquoted word here is interpreted as a string
/// literal rather than a column reference. This matches the behavior users expect from tools like
/// GitHub, where e.g. `description:title` searches for the literal text "title". To refer to a column
/// on the right-hand side, the identifier can either be quoted with backticks (e.g. `` `title` ``) or
/// written as a multi-part path (e.g. `foo.bar`).
///
/// Because the whole right-hand side of a comparison is parsed in string mode, this applies to bare
/// words at *any* depth there — inside expansions (`title:~[color colour]`), pipe arguments
/// (`title:foo|concat(bar)`), parentheses, ranges, and so on — not just to a bare word standing
/// alone. Everywhere outside the right-hand side of a comparison, and within a formatted string's
/// interpolations (`title:^f"Re: {subject}"`), bare words continue to be parsed as column
/// references.
///
/// A bare word is treated as a string only when it stands alone. If it is the head of a longer path
/// (e.g. `foo.bar`), the whole path is parsed as a column reference instead. The `..` of a range is
/// not a path separator, so the bounds of `title:a..m` are both strings.
fn comparison_rhs_value<'src>(expr: impl Psr<'src, Expr>) -> impl Psr<'src, ExprKind> {
    let path_separator = just(PATH_SEPARATOR).then(just(PATH_SEPARATOR).not());
    let bare_string = mark(TokenKind::String, ident())
        .then_ignore(pad().then(path_separator).not())
        .map(|s: &str| ExprKind::String(s.to_string()));
    choice((bare_string, path(expr).map(ExprKind::Path)))
}

/// A parenthesized expression. Its location (given by the caller) includes the parentheses.
fn parenthetical<'src>(e: impl Psr<'src, Expr>) -> impl Psr<'src, ExprKind> {
    // (A `fn` item rather than a closure, for the reason given in `utils`.)
    fn kind(expr: Expr) -> ExprKind {
        expr.kind
    }
    e.padded_by(pad())
        .delimited_by(just(EXPR_PAREN_L), just(EXPR_PAREN_R))
        .map(kind)
}

/// Folds a left-associative chain of binary operations, locating each from the start of its left
/// operand to the end of its right.
fn binary<'src>(e: impl Psr<'src, Expr>, op: impl Psr<'src, BinaryKind>) -> impl Psr<'src, Expr> {
    // (A `fn` item rather than a closure, for the reason given in `utils`.)
    fn apply(lhs: Expr, (f, rhs): (BinaryKind, Expr)) -> Expr {
        let loc = lhs.loc.to(rhs.loc);
        Expr::new(f(Box::new(lhs), Box::new(rhs)), loc)
    }
    e.clone().foldl(op.then(e).repeated(), apply)
}

fn multiplication<'src>(e: impl Psr<'src, Expr>) -> impl Psr<'src, Expr> {
    let op = choice((
        operator(EXPR_TIMES, ExprKind::Product),
        operator(EXPR_DIVIDE, ExprKind::Quotient),
    ));
    binary(e, op)
}

fn addition<'src>(e: impl Psr<'src, Expr>) -> impl Psr<'src, Expr> {
    // A `+` that begins a `+++` union delimiter ends the query before it rather than adding to it.
    let plus = mark(
        TokenKind::Operator,
        just(EXPR_PLUS).and_is(exactly(UNION_DELIMITER).not()),
    )
    .padded_by(pad())
    .to(ExprKind::Sum as BinaryKind);
    let op = choice((plus, operator(EXPR_MINUS, ExprKind::Difference)));
    binary(e, op)
}

#[cfg(test)]
mod tests {
    use crate::ast::*;
    use chumsky::prelude::*;

    use super::expr;

    #[test]
    fn test_parse_expr() {
        let p = |s: &str| {
            expr()
                .then_ignore(end())
                .parse(s)
                .into_result()
                .map_err(|_| ())
        };

        assert_eq!(p("8"), Ok(ExprKind::Number("8".to_string()).into()));
        assert_eq!(
            p("@2000-01-01"),
            Ok(ExprKind::Date(Date {
                year: 2000,
                day: 1,
                month: 1
            })
            .into())
        );
        assert_eq!(
            p("1y"),
            Ok(ExprKind::Duration(Duration {
                years: 1.0,
                ..Default::default()
            })
            .into())
        );
        // A digit-initial token with no unit is a plain number, not a duration.
        assert_eq!(p("6"), Ok(ExprKind::Number("6".to_string()).into()));
        assert_eq!(p("'foo'"), Ok(ExprKind::String("foo".to_string()).into()));
        assert_eq!(p("\"foo\""), Ok(ExprKind::String("foo".to_string()).into()));
        assert_eq!(p("@foo"), Ok(ExprKind::Variable("foo".to_string()).into()));
        assert_eq!(
            p("@null"),
            Ok(ExprKind::Variable("null".to_string()).into())
        );
        assert_eq!(
            p("foo"),
            Ok(ExprKind::Path(vec![PathPartKind::Column("foo".to_string()).into()]).into())
        );
        assert_eq!(
            p("++#foo"),
            Ok(ExprKind::HasQuantity(HasQuantity {
                quantity: Quantity::AtLeastOne,
                path_parts: vec![PathPartKind::TableWithMany(TableWithMany {
                    condition_set_loc: Loc::NONE,
                    linking_column_loc: Loc::NONE,
                    table_loc: Loc::NONE,
                    table: "foo".into(),
                    condition_set: ConditionSet::default(),
                    linking_column: None
                })
                .into()]
            })
            .into())
        );
        assert_eq!(
            p("++#foo{a:2}"),
            Ok(ExprKind::HasQuantity(HasQuantity {
                quantity: Quantity::AtLeastOne,
                path_parts: vec![PathPartKind::TableWithMany(TableWithMany {
                    condition_set_loc: Loc::NONE,
                    linking_column_loc: Loc::NONE,
                    table_loc: Loc::NONE,
                    table: "foo".into(),
                    condition_set: ConditionSet {
                        conjunction: Conjunction::And,
                        entries: vec![ExprKind::Comparison(Box::new(Comparison {
                            left: ComparisonSide::Expr(
                                ExprKind::Path(vec![PathPartKind::Column("a".to_string()).into()])
                                    .into()
                            ),
                            operator: Operator::Match,
                            right: ComparisonSide::Expr(ExprKind::Number("2".to_string()).into()),
                        }))
                        .into()]
                    },
                    linking_column: None
                })
                .into()]
            })
            .into())
        );
        // Within a boolean condition set, a bare word is a default text search term (an
        // `ExprKind::String`), not a column reference. A backtick-quoted identifier would instead be a
        // column reference.
        assert_eq!(
            p("[a b]"),
            Ok(ExprKind::ConditionSet(ConditionSet {
                conjunction: Conjunction::Or,
                entries: vec![
                    ExprKind::String("a".to_string()).into(),
                    ExprKind::String("b".to_string()).into(),
                ]
            })
            .into())
        );
        assert_eq!(
            p("{a b}"),
            Ok(ExprKind::ConditionSet(ConditionSet {
                conjunction: Conjunction::And,
                entries: vec![
                    ExprKind::String("a".to_string()).into(),
                    ExprKind::String("b".to_string()).into(),
                ]
            })
            .into())
        );

        // The comma is shorthand for an "OR" condition set. Each operand is boolean, so a bare word
        // operand is a default text search term (an `ExprKind::String`), not a column reference.
        assert_eq!(
            p("a,b"),
            Ok(ExprKind::ConditionSet(ConditionSet {
                conjunction: Conjunction::Or,
                entries: vec![
                    ExprKind::String("a".to_string()).into(),
                    ExprKind::String("b".to_string()).into(),
                ]
            })
            .into())
        );

        // Whitespace is allowed around the comma, and it joins three or more expressions.
        assert_eq!(
            p("a , b ,c"),
            Ok(ExprKind::ConditionSet(ConditionSet {
                conjunction: Conjunction::Or,
                entries: vec![
                    ExprKind::String("a".to_string()).into(),
                    ExprKind::String("b".to_string()).into(),
                    ExprKind::String("c".to_string()).into(),
                ]
            })
            .into())
        );

        // The comma has lower precedence than comparison, so each comparison becomes its own entry.
        assert_eq!(
            p("foo:1,bar:2"),
            Ok(ExprKind::ConditionSet(ConditionSet {
                conjunction: Conjunction::Or,
                entries: vec![
                    ExprKind::Comparison(Box::new(Comparison {
                        left: ComparisonSide::Expr(
                            ExprKind::Path(vec![PathPartKind::Column("foo".to_string()).into()])
                                .into()
                        ),
                        operator: Operator::Match,
                        right: ComparisonSide::Expr(ExprKind::Number("1".to_string()).into()),
                    }))
                    .into(),
                    ExprKind::Comparison(Box::new(Comparison {
                        left: ComparisonSide::Expr(
                            ExprKind::Path(vec![PathPartKind::Column("bar".to_string()).into()])
                                .into()
                        ),
                        operator: Operator::Match,
                        right: ComparisonSide::Expr(ExprKind::Number("2".to_string()).into()),
                    }))
                    .into(),
                ]
            })
            .into())
        );

        // The comma also has lower precedence than addition.
        assert_eq!(
            p("1+2,3"),
            Ok(ExprKind::ConditionSet(ConditionSet {
                conjunction: Conjunction::Or,
                entries: vec![
                    ExprKind::Sum(
                        Box::new(ExprKind::Number("1".to_string()).into()),
                        Box::new(ExprKind::Number("2".to_string()).into())
                    )
                    .into(),
                    ExprKind::Number("3".to_string()).into(),
                ]
            })
            .into())
        );

        // A trailing comma is not allowed.
        assert!(p("a,").is_err());

        assert_eq!(
            p("5*7"),
            Ok(ExprKind::Product(
                Box::new(ExprKind::Number("5".to_string()).into()),
                Box::new(ExprKind::Number("7".to_string()).into())
            )
            .into())
        );

        assert_eq!(
            p("@a/@b"),
            Ok(ExprKind::Quotient(
                Box::new(ExprKind::Variable("a".to_string()).into()),
                Box::new(ExprKind::Variable("b".to_string()).into())
            )
            .into())
        );

        assert_eq!(
            p("5+7"),
            Ok(ExprKind::Sum(
                Box::new(ExprKind::Number("5".to_string()).into()),
                Box::new(ExprKind::Number("7".to_string()).into())
            )
            .into())
        );

        assert_eq!(
            p("@a-@b"),
            Ok(ExprKind::Difference(
                Box::new(ExprKind::Variable("a".to_string()).into()),
                Box::new(ExprKind::Variable("b".to_string()).into())
            )
            .into())
        );

        assert_eq!(
            p("5 - 7"),
            Ok(ExprKind::Difference(
                Box::new(ExprKind::Number("5".to_string()).into()),
                Box::new(ExprKind::Number("7".to_string()).into())
            )
            .into())
        );

        assert_eq!(
            p("5 -7"),
            Ok(ExprKind::Difference(
                Box::new(ExprKind::Number("5".to_string()).into()),
                Box::new(ExprKind::Number("7".to_string()).into())
            )
            .into())
        );

        // This is two expressions, not one.
        assert!(p("5 (-7)").is_err());

        assert_eq!(
            p("5*7+3"),
            Ok(ExprKind::Sum(
                Box::new(
                    ExprKind::Product(
                        Box::new(ExprKind::Number("5".to_string()).into()),
                        Box::new(ExprKind::Number("7".to_string()).into())
                    )
                    .into()
                ),
                Box::new(ExprKind::Number("3".to_string()).into())
            )
            .into())
        );

        assert_eq!(
            p("3+5*7"),
            Ok(ExprKind::Sum(
                Box::new(ExprKind::Number("3".to_string()).into()),
                Box::new(
                    ExprKind::Product(
                        Box::new(ExprKind::Number("5".to_string()).into()),
                        Box::new(ExprKind::Number("7".to_string()).into())
                    )
                    .into()
                )
            )
            .into())
        );

        assert_eq!(
            p("( 3 + 5 )"),
            Ok(ExprKind::Sum(
                Box::new(ExprKind::Number("3".to_string()).into()),
                Box::new(ExprKind::Number("5".to_string()).into())
            )
            .into())
        );

        assert_eq!(
            p("(3+5)*7"),
            Ok(ExprKind::Product(
                Box::new(
                    ExprKind::Sum(
                        Box::new(ExprKind::Number("3".to_string()).into()),
                        Box::new(ExprKind::Number("5".to_string()).into())
                    )
                    .into()
                ),
                Box::new(ExprKind::Number("7".to_string()).into())
            )
            .into())
        );

        // Comparisons don't fold
        assert!(p("1:2:3").is_err());

        // Nested comparisons can be done via parentheses
        assert_eq!(
            p("(1:2):3"),
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expr(
                    ExprKind::Comparison(Box::new(Comparison {
                        left: ComparisonSide::Expr(ExprKind::Number("1".to_string()).into()),
                        operator: Operator::Match,
                        right: ComparisonSide::Expr(ExprKind::Number("2".to_string()).into()),
                    }))
                    .into()
                ),
                operator: Operator::Match,
                right: ComparisonSide::Expr(ExprKind::Number("3".to_string()).into()),
            }))
            .into())
        );

        assert_eq!(
            p("x:@a..@b"),
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expr(
                    ExprKind::Path(vec![PathPartKind::Column("x".to_string()).into()]).into()
                ),
                operator: Operator::Match,
                right: ComparisonSide::Range(Range {
                    lower: RangeBound {
                        expr: ExprKind::Variable("a".to_string()).into(),
                        exclusivity: Exclusivity::Inclusive,
                    },
                    upper: RangeBound {
                        expr: ExprKind::Variable("b".to_string()).into(),
                        exclusivity: Exclusivity::Inclusive,
                    },
                }),
            }))
            .into())
        );

        assert_eq!(
            p("x:@a<..<@b"),
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expr(
                    ExprKind::Path(vec![PathPartKind::Column("x".to_string()).into()]).into()
                ),
                operator: Operator::Match,
                right: ComparisonSide::Range(Range {
                    lower: RangeBound {
                        expr: ExprKind::Variable("a".to_string()).into(),
                        exclusivity: Exclusivity::Exclusive,
                    },
                    upper: RangeBound {
                        expr: ExprKind::Variable("b".to_string()).into(),
                        exclusivity: Exclusivity::Exclusive,
                    },
                }),
            }))
            .into())
        );

        assert_eq!(
            p("1|a|b(2)|c(3 4)"),
            Ok(ExprKind::Call(Call {
                name_loc: Loc::NONE,
                name: "c".to_string(),
                dimension: FunctionDimension::Scalar,
                syntax: CallSyntax::Piped,
                args: vec![
                    ExprKind::Call(Call {
                        name_loc: Loc::NONE,
                        name: "b".to_string(),
                        dimension: FunctionDimension::Scalar,
                        syntax: CallSyntax::Piped,
                        args: vec![
                            ExprKind::Call(Call {
                                name_loc: Loc::NONE,
                                name: "a".to_string(),
                                dimension: FunctionDimension::Scalar,
                                syntax: CallSyntax::Piped,
                                args: vec![ExprKind::Number("1".to_string()).into()],
                                order_by: vec![],
                            })
                            .into(),
                            ExprKind::Number("2".to_string()).into()
                        ],
                        order_by: vec![],
                    })
                    .into(),
                    ExprKind::Number("3".to_string()).into(),
                    ExprKind::Number("4".to_string()).into(),
                ],
                order_by: vec![],
            })
            .into())
        );

        assert_eq!(
            p("[a b]: 2 + foo * @bar | baz"),
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expansion(ConditionSet {
                    entries: vec![
                        ExprKind::Path(vec![PathPartKind::Column("a".to_string()).into()]).into(),
                        ExprKind::Path(vec![PathPartKind::Column("b".to_string()).into()]).into(),
                    ],
                    conjunction: Conjunction::Or,
                }),
                operator: Operator::Match,
                right: ComparisonSide::Expr(
                    ExprKind::Sum(
                        Box::new(ExprKind::Number("2".to_string()).into()),
                        Box::new(
                            ExprKind::Product(
                                // A bare word on the right-hand side of a comparison is a string literal.
                                Box::new(ExprKind::String("foo".to_string()).into()),
                                Box::new(
                                    ExprKind::Call(Call {
                                        name_loc: Loc::NONE,
                                        name: "baz".to_string(),
                                        dimension: FunctionDimension::Scalar,
                                        syntax: CallSyntax::Piped,
                                        args: vec![ExprKind::Variable("bar".to_string()).into()],
                                        order_by: vec![],
                                    })
                                    .into()
                                ),
                            )
                            .into()
                        ),
                    )
                    .into()
                ),
            }))
            .into())
        );

        // A standalone aggregate `%count` has no `arg0`, so its `args` vector is empty. This is how
        // `count(*)` is written.
        assert_eq!(
            p("%count"),
            Ok(ExprKind::Call(Call {
                name_loc: Loc::NONE,
                name: "count".to_string(),
                dimension: FunctionDimension::Aggregate,
                syntax: CallSyntax::Piped,
                args: vec![],
                order_by: vec![],
            })
            .into())
        );

        // A piped aggregate `created_at%max` carries the piped-in expression as its single argument.
        assert_eq!(
            p("created_at%max"),
            Ok(ExprKind::Call(Call {
                name_loc: Loc::NONE,
                name: "max".to_string(),
                dimension: FunctionDimension::Aggregate,
                syntax: CallSyntax::Piped,
                args: vec![ExprKind::Path(vec![
                    PathPartKind::Column("created_at".to_string()).into()
                ])
                .into()],
                order_by: vec![],
            })
            .into())
        );

        // A `!` prefix on a bare word negates a default text search term (a `String`), mirroring the
        // way a lone bare word is itself a search term. To negate a column reference, backtick-quote
        // it (`` !`foo` ``).
        assert_eq!(
            p("!foo"),
            Ok(ExprKind::Not(Box::new(ExprKind::String("foo".to_string()).into())).into())
        );

        // Backtick-quoting makes the negated operand a column reference rather than a search term.
        assert_eq!(
            p("!`foo`"),
            Ok(ExprKind::Not(Box::new(
                ExprKind::Path(vec![PathPartKind::Column("foo".to_string()).into()]).into()
            ))
            .into())
        );

        // Negation binds more loosely than comparison, so `!foo:2` negates the whole comparison.
        assert_eq!(
            p("!foo:2"),
            Ok(ExprKind::Not(Box::new(
                ExprKind::Comparison(Box::new(Comparison {
                    left: ComparisonSide::Expr(
                        ExprKind::Path(vec![PathPartKind::Column("foo".to_string()).into()]).into()
                    ),
                    operator: Operator::Match,
                    right: ComparisonSide::Expr(ExprKind::Number("2".to_string()).into()),
                }))
                .into()
            ))
            .into())
        );

        // The `!` prefix can be repeated.
        assert_eq!(
            p("!!foo"),
            Ok(ExprKind::Not(Box::new(
                ExprKind::Not(Box::new(ExprKind::String("foo".to_string()).into())).into()
            ))
            .into())
        );

        // Negation binds more tightly than the comma shorthand, so only the first entry is negated.
        assert_eq!(
            p("!foo:1,bar:2"),
            Ok(ExprKind::ConditionSet(ConditionSet {
                conjunction: Conjunction::Or,
                entries: vec![
                    ExprKind::Not(Box::new(
                        ExprKind::Comparison(Box::new(Comparison {
                            left: ComparisonSide::Expr(
                                ExprKind::Path(
                                    vec![PathPartKind::Column("foo".to_string()).into()]
                                )
                                .into()
                            ),
                            operator: Operator::Match,
                            right: ComparisonSide::Expr(ExprKind::Number("1".to_string()).into()),
                        }))
                        .into()
                    ))
                    .into(),
                    ExprKind::Comparison(Box::new(Comparison {
                        left: ComparisonSide::Expr(
                            ExprKind::Path(vec![PathPartKind::Column("bar".to_string()).into()])
                                .into()
                        ),
                        operator: Operator::Match,
                        right: ComparisonSide::Expr(ExprKind::Number("2".to_string()).into()),
                    }))
                    .into(),
                ]
            })
            .into())
        );
    }

    #[test]
    fn test_parse_function_call() {
        let p = |s: &str| {
            expr()
                .then_ignore(end())
                .parse(s)
                .into_result()
                .map_err(|_| ())
        };

        // A direct function call with `@@`: scalar dimension, standalone syntax, space-separated
        // arguments (no commas).
        assert_eq!(
            p("@@max(foo 0)"),
            Ok(ExprKind::Call(Call {
                name_loc: Loc::NONE,
                name: "max".to_string(),
                dimension: FunctionDimension::Scalar,
                syntax: CallSyntax::Standalone,
                args: vec![
                    ExprKind::Path(vec![PathPartKind::Column("foo".to_string()).into()]).into(),
                    ExprKind::Number("0".to_string()).into(),
                ],
                order_by: vec![],
            })
            .into())
        );

        // The parentheses are required, but may be empty for a no-argument call.
        assert_eq!(
            p("@@now()"),
            Ok(ExprKind::Call(Call {
                name_loc: Loc::NONE,
                name: "now".to_string(),
                dimension: FunctionDimension::Scalar,
                syntax: CallSyntax::Standalone,
                args: vec![],
                order_by: vec![],
            })
            .into())
        );

        // Arguments may themselves be pipes.
        assert_eq!(
            p("@@max(foo|bar 0)"),
            Ok(ExprKind::Call(Call {
                name_loc: Loc::NONE,
                name: "max".to_string(),
                dimension: FunctionDimension::Scalar,
                syntax: CallSyntax::Standalone,
                args: vec![
                    ExprKind::Call(Call {
                        name_loc: Loc::NONE,
                        name: "bar".to_string(),
                        dimension: FunctionDimension::Scalar,
                        syntax: CallSyntax::Piped,
                        args: vec![ExprKind::Path(vec![
                            PathPartKind::Column("foo".to_string()).into()
                        ])
                        .into()],
                        order_by: vec![],
                    })
                    .into(),
                    ExprKind::Number("0".to_string()).into(),
                ],
                order_by: vec![],
            })
            .into())
        );
    }

    #[test]
    fn test_parse_anonymous_function() {
        let p = |s: &str| {
            expr()
                .then_ignore(end())
                .parse(s)
                .into_result()
                .map_err(|_| ())
        };

        // An anonymous function applied via a pipe. The piped-in value becomes the sole argument,
        // and the body references the parameter.
        assert_eq!(
            p("foo|(@x => @x * 2)"),
            Ok(
                ExprKind::AnonymousFunctionCall(Box::new(AnonymousFunctionCall {
                    params: vec!["x".to_string()],
                    body: FunctionBody {
                        assignments: vec![],
                        expr: ExprKind::Product(
                            Box::new(ExprKind::Variable("x".to_string()).into()),
                            Box::new(ExprKind::Number("2".to_string()).into()),
                        )
                        .into(),
                    },
                    args: vec![ExprKind::Path(
                        vec![PathPartKind::Column("foo".to_string()).into()]
                    )
                    .into()],
                }))
                .into()
            )
        );

        // An anonymous function may take multiple parameters and contain a local assignment. The
        // piped-in value is the first argument; parenthesized values supply the rest.
        assert_eq!(
            p("foo|(@a @b => @s = @a + @b @s * 2)(3)"),
            Ok(
                ExprKind::AnonymousFunctionCall(Box::new(AnonymousFunctionCall {
                    params: vec!["a".to_string(), "b".to_string()],
                    body: FunctionBody {
                        assignments: vec![Assignment {
                            name: "s".to_string(),
                            expr: ExprKind::Sum(
                                Box::new(ExprKind::Variable("a".to_string()).into()),
                                Box::new(ExprKind::Variable("b".to_string()).into()),
                            )
                            .into(),
                        }],
                        expr: ExprKind::Product(
                            Box::new(ExprKind::Variable("s".to_string()).into()),
                            Box::new(ExprKind::Number("2".to_string()).into()),
                        )
                        .into(),
                    },
                    args: vec![
                        ExprKind::Path(vec![PathPartKind::Column("foo".to_string()).into()]).into(),
                        ExprKind::Number("3".to_string()).into(),
                    ],
                }))
                .into()
            )
        );
    }

    #[test]
    fn test_parse_function_argument() {
        let p = |s: &str| {
            expr()
                .then_ignore(end())
                .parse(s)
                .into_result()
                .map_err(|_| ())
        };
        let var = |name: &str| -> Expr { ExprKind::Variable(name.to_string()).into() };
        let col = |name: &str| -> Expr {
            ExprKind::Path(vec![PathPartKind::Column(name.to_string()).into()]).into()
        };
        let function = |params: &[&str], assignments: Vec<Assignment>, expr: Expr| -> Expr {
            ExprKind::FunctionArg(Box::new(FunctionArg {
                params: params.iter().map(|p| p.to_string()).collect(),
                body: FunctionBody { assignments, expr },
            }))
            .into()
        };
        let call = |name: &str, syntax: CallSyntax, args: Vec<Expr>| -> Expr {
            ExprKind::Call(Call {
                name: name.to_string(),
                name_loc: Loc::NONE,
                dimension: FunctionDimension::Scalar,
                args,
                syntax,
                order_by: vec![],
            })
            .into()
        };
        let times_two = |name: &str| -> Expr {
            ExprKind::Product(
                Box::new(var(name)),
                Box::new(ExprKind::Number("2".to_string()).into()),
            )
            .into()
        };

        // A function given to a piped call, without parentheses of its own. Its body extends to
        // the end of the argument.
        assert_eq!(
            p("tags|map(@t => @t * 2)"),
            Ok(call(
                "map",
                CallSyntax::Piped,
                vec![col("tags"), function(&["t"], vec![], times_two("t"))],
            ))
        );

        // Several parameters, a local assignment, and a standalone call.
        assert_eq!(
            p("@@filter(tags @e @i => @x = @i @x * 2)"),
            Ok(call(
                "filter",
                CallSyntax::Standalone,
                vec![
                    col("tags"),
                    function(
                        &["e", "i"],
                        vec![Assignment {
                            name: "x".to_string(),
                            expr: var("i"),
                        }],
                        times_two("x"),
                    ),
                ],
            ))
        );

        // Variables without an arrow are values, as before.
        assert_eq!(
            p("@@max(@a @b)"),
            Ok(call(
                "max",
                CallSyntax::Standalone,
                vec![var("a"), var("b")]
            ))
        );

        // A function is only an argument: it can't stand by itself.
        assert!(p("@t => @t").is_err());
        assert!(p("tags|some((@t => @t))").is_err());
    }

    #[test]
    fn test_bare_text_on_comparison_rhs_is_a_string() {
        let p = |s: &str| {
            expr()
                .then_ignore(end())
                .parse(s)
                .into_result()
                .map_err(|_| ())
        };

        // A bare word on the left-hand side of a comparison is a column reference, while a bare
        // word on the right-hand side is a string literal.
        assert_eq!(
            p("description:title"),
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expr(
                    ExprKind::Path(vec![PathPartKind::Column("description".to_string()).into()])
                        .into()
                ),
                operator: Operator::Match,
                right: ComparisonSide::Expr(ExprKind::String("title".to_string()).into()),
            }))
            .into())
        );

        // A bare word on the right-hand side behaves identically to a quoted string.
        assert_eq!(p("description:title"), p("description:\"title\""));

        // Backtick-quoting the right-hand side designates it as a column reference instead.
        assert_eq!(
            p("description:`title`"),
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expr(
                    ExprKind::Path(vec![PathPartKind::Column("description".to_string()).into()])
                        .into()
                ),
                operator: Operator::Match,
                right: ComparisonSide::Expr(
                    ExprKind::Path(vec![PathPartKind::Column("title".to_string()).into()]).into()
                ),
            }))
            .into())
        );

        // A multi-part path on the right-hand side remains a column reference, since it is not a
        // bare, standalone word.
        assert_eq!(
            p("description:foo.bar"),
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expr(
                    ExprKind::Path(vec![PathPartKind::Column("description".to_string()).into()])
                        .into()
                ),
                operator: Operator::Match,
                right: ComparisonSide::Expr(
                    ExprKind::Path(vec![
                        PathPartKind::Column("foo".to_string()).into(),
                        PathPartKind::Column("bar".to_string()).into(),
                    ])
                    .into()
                ),
            }))
            .into())
        );

        // The rule applies to other comparison operators too, not just match.
        assert_eq!(
            p("status:=open"),
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expr(
                    ExprKind::Path(vec![PathPartKind::Column("status".to_string()).into()]).into()
                ),
                operator: Operator::EqCi,
                right: ComparisonSide::Expr(ExprKind::String("open".to_string()).into()),
            }))
            .into())
        );

        // The case-sensitive equality operator `:==` parses to `Eq`.
        assert_eq!(
            p("status:==open"),
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expr(
                    ExprKind::Path(vec![PathPartKind::Column("status".to_string()).into()]).into()
                ),
                operator: Operator::Eq,
                right: ComparisonSide::Expr(ExprKind::String("open".to_string()).into()),
            }))
            .into())
        );
    }

    #[test]
    fn test_bare_words_as_range_bounds() {
        let p = |s: &str| {
            expr()
                .then_ignore(end())
                .parse(s)
                .into_result()
                .map_err(|_| ())
        };
        let range = |lower: ExprKind, lower_exclusivity, upper: ExprKind, upper_exclusivity| {
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expr(
                    ExprKind::Path(vec![PathPartKind::Column("title".to_string()).into()]).into(),
                ),
                operator: Operator::Match,
                right: ComparisonSide::Range(Range {
                    lower: RangeBound {
                        expr: lower.into(),
                        exclusivity: lower_exclusivity,
                    },
                    upper: RangeBound {
                        expr: upper.into(),
                        exclusivity: upper_exclusivity,
                    },
                }),
            }))
            .into())
        };
        let string = |s: &str| ExprKind::String(s.to_string());
        use Exclusivity::*;

        // The `..` of a range isn't a path separator, so a bare word before it is a string literal
        // like any other bare word on the right-hand side.
        assert_eq!(
            p("title:a..m"),
            range(string("a"), Inclusive, string("m"), Inclusive)
        );
        assert_eq!(
            p("title:a<..<m"),
            range(string("a"), Exclusive, string("m"), Exclusive)
        );
        assert_eq!(p("title:a .. m"), p("title:a..m"));
        assert_eq!(p("title:a..m"), p("title:'a'..'m'"));
        // A bound that is a multi-part path is still a column reference.
        assert_eq!(
            p("title:a.b..m"),
            range(
                ExprKind::Path(vec![
                    PathPartKind::Column("a".to_string()).into(),
                    PathPartKind::Column("b".to_string()).into(),
                ]),
                Inclusive,
                string("m"),
                Inclusive
            )
        );
    }

    #[test]
    fn test_regex_flags() {
        let operator = |s: &str| match expr().then_ignore(end()).parse(s).into_result() {
            Ok(Expr {
                kind: ExprKind::Comparison(c),
                ..
            }) => Ok(c.operator),
            other => Err(format!("{other:?}")),
        };
        let flags = |case_sensitive, multiline, dot_all| {
            Ok(Operator::RegexMatch(RegexFlags {
                case_sensitive,
                multiline,
                dot_all,
            }))
        };
        assert_eq!(operator("a:~x"), flags(false, false, false));
        assert_eq!(operator(r"a:\c~x"), flags(true, false, false));
        assert_eq!(operator(r"a:\m~x"), flags(false, true, false));
        assert_eq!(operator(r"a:\s~x"), flags(false, false, true));
        // In any order, and with the right-hand side still read as a bare string.
        assert_eq!(operator(r"a:\smc~ x"), flags(true, true, true));
        // `:~~` is the LIKE operator, to which flags don't apply; nor is there an `i` flag.
        assert_eq!(operator("a:~~x"), Ok(Operator::Like));
        assert!(operator(r"a:\c~~x").is_err());
        assert!(operator(r"a:\i~x").is_err());
    }

    #[test]
    fn test_bare_text_on_comparison_rhs_is_a_string_at_any_depth() {
        let p = |s: &str| {
            expr()
                .then_ignore(end())
                .parse(s)
                .into_result()
                .map_err(|_| ())
        };

        // Bare words inside an expansion set on the right-hand side are string literals, so the
        // unquoted form is equivalent to quoting each term.
        assert_eq!(
            p("title:~[color colour]"),
            p("title:~[\"color\" \"colour\"]")
        );
        assert_eq!(
            p("title:~[color colour]"),
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expr(
                    ExprKind::Path(vec![PathPartKind::Column("title".to_string()).into()]).into()
                ),
                operator: Operator::RegexMatch(RegexFlags::default()),
                right: ComparisonSide::Expansion(ConditionSet {
                    conjunction: Conjunction::Or,
                    entries: vec![
                        ExprKind::String("color".to_string()).into(),
                        ExprKind::String("colour".to_string()).into(),
                    ],
                }),
            }))
            .into())
        );

        // Bare words within a pipe on the right-hand side — both the piped-in value and the extra
        // arguments — are string literals.
        assert_eq!(
            p("title:foo|concat(bar)"),
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expr(
                    ExprKind::Path(vec![PathPartKind::Column("title".to_string()).into()]).into()
                ),
                operator: Operator::Match,
                right: ComparisonSide::Expr(
                    ExprKind::Call(Call {
                        name_loc: Loc::NONE,
                        name: "concat".to_string(),
                        dimension: FunctionDimension::Scalar,
                        syntax: CallSyntax::Piped,
                        args: vec![
                            ExprKind::String("foo".to_string()).into(),
                            ExprKind::String("bar".to_string()).into(),
                        ],
                        order_by: vec![],
                    })
                    .into()
                ),
            }))
            .into())
        );

        // The same pipe *outside* a comparison treats bare words as column references, illustrating
        // that the string-mode behavior is confined to the right-hand side.
        assert_eq!(
            p("status|concat(title)"),
            Ok(ExprKind::Call(Call {
                name_loc: Loc::NONE,
                name: "concat".to_string(),
                dimension: FunctionDimension::Scalar,
                syntax: CallSyntax::Piped,
                args: vec![
                    ExprKind::Path(vec![PathPartKind::Column("status".to_string()).into()]).into(),
                    ExprKind::Path(vec![PathPartKind::Column("title".to_string()).into()]).into(),
                ],
                order_by: vec![],
            })
            .into())
        );

        // Bare words inside parentheses on the right-hand side are string literals too.
        assert_eq!(p("title:(foo)"), p("title:foo"),);

        // A nested comparison on the right-hand side resets to identifier mode for *its* left side:
        // the left side of a comparison is always a column reference, even within another
        // comparison's right side, while its own right side remains a string literal.
        assert_eq!(
            p("description:(title:foo)"),
            Ok(ExprKind::Comparison(Box::new(Comparison {
                left: ComparisonSide::Expr(
                    ExprKind::Path(vec![PathPartKind::Column("description".to_string()).into()])
                        .into()
                ),
                operator: Operator::Match,
                right: ComparisonSide::Expr(
                    ExprKind::Comparison(Box::new(Comparison {
                        left: ComparisonSide::Expr(
                            ExprKind::Path(vec![PathPartKind::Column("title".to_string()).into()])
                                .into()
                        ),
                        operator: Operator::Match,
                        right: ComparisonSide::Expr(ExprKind::String("foo".to_string()).into()),
                    }))
                    .into()
                ),
            }))
            .into())
        );
    }
}
