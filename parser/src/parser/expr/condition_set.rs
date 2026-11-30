use chumsky::{prelude::*, text::Char};

use crate::ast::*;
use crate::highlight::TokenKind;
use crate::parser::utils::*;
use crate::tokens::*;

use super::path::path_to_one;

/// Characters that, when one immediately follows a bare word, mean the word is the start of a larger
/// expression (a path, pipe, aggregate, arithmetic operator, or comparison operator) or part of a
/// longer identifier — rather than a standalone search term. All comparison operators begin with
/// `:`, and the range operator begins with `.` (or with `<`, when the range excludes its lower
/// bound, as in `a<..5:x`), so the leading character of each suffices. The underscore is included
/// because a bare search word is strictly alphanumeric, so an underscore marks a longer (non-search)
/// identifier.
const OPERAND_CONTINUATION_CHARS: &str = "._|%*/+-:<";

/// Like [`OPERAND_CONTINUATION_CHARS`], but also treats the comma "OR" shorthand as a continuation.
/// A condition-set _entry_ defers a comma run to the comma operator (see [`condition_entry`]), so a
/// bare word immediately followed by a comma is not consumed here as a lone search term.
const ENTRY_CONTINUATION_CHARS: &str = "._|%*/+-:<,";

/// Parses a boolean condition set (`{ ... }` for `AND`, `[ ... ]` for `OR`). Its entries may be bare
/// **default text search** terms (see [`condition_entry`]).
pub fn condition_set<'src>(expr: impl Psr<'src, Expr>) -> impl Psr<'src, ConditionSet> {
    set_of_entries(condition_entry(expr))
}

/// Parses a condition set used as a comparison **expansion** (e.g. the `[ ... ]` in
/// `title:~[color colour]`). Unlike a boolean condition set, its entries are plain values fed into
/// a comparison rather than default text search terms. How a bare word entry resolves therefore
/// follows the side it appears on: the caller supplies an identifier-mode `expr` for a left-side
/// expansion (bare word is a column reference) or a string-mode `expr` for a right-side expansion
/// (bare word is a string literal). See `comparison_rhs_value` for the rationale.
pub fn expansion_set<'src>(expr: impl Psr<'src, Expr>) -> impl Psr<'src, ConditionSet> {
    set_of_entries(expr)
}

/// Parses a single entry of a boolean condition set: either a bare default text search term or a
/// general expression. The search term is tried first so that a lone bare word becomes a search term
/// rather than a column reference. A bare word immediately followed by a comma is left for the comma
/// "OR" shorthand to handle (see the `or_condition_set` parser), which keeps each of its operands
/// search-aware.
pub fn condition_entry<'src>(expr: impl Psr<'src, Expr>) -> impl Psr<'src, Expr> {
    choice((
        located(
            mark(TokenKind::SearchTerm, bare_word(ENTRY_CONTINUATION_CHARS)).map(ExprKind::String),
        ),
        expr,
    ))
}

/// A bare word parsed by [`bare_search_operand`], whose meaning is decided by the caller.
pub struct BareWord {
    pub word: String,
    /// The word's span, with which the caller records its highlighting mark.
    pub span: SimpleSpan,
    pub loc: Loc,
}

/// Parses a bare word used as an operand of the comma "OR" shorthand, returning the raw word and its
/// location. Unlike [`condition_entry`]'s search term, a trailing comma does _not_ disqualify it — the
/// comma is the operand separator. Whether the word becomes a search term or a column reference is
/// decided by the caller, depending on whether it stands alone or is part of a multi-operand `OR`
/// (see `or_condition_set`), so the caller also records its highlighting mark.
pub fn bare_search_operand<'src>() -> impl Psr<'src, BareWord> {
    bare_word(OPERAND_CONTINUATION_CHARS).map_with(|word, extra| BareWord {
        word,
        span: extra.span(),
        loc: loc(extra),
    })
}

/// Parses a `!`-prefixed bare word as a *negated* default text search term, e.g. `!backend` finds
/// records that do _not_ contain "backend". The `!` prefix may be repeated (`!!backend`), each layer
/// wrapping the term in another [`ExprKind::Not`].
///
/// Unlike [`bare_search_operand`], the negation makes the intent unambiguous — a `!`-prefixed word is
/// always a search term, never a column reference — so this yields a fully resolved [`Expr`] rather
/// than deferring that decision to the caller. (To negate a *column* reference instead, backtick-quote
/// it: `` !`is_blocked` ``.) A word immediately followed by a continuation character (e.g. `!foo:2`)
/// is not matched here; it is left for the general negation rule, which negates the larger expression.
pub fn negated_search_operand<'src>() -> impl Psr<'src, Expr> {
    let term = located(
        mark(TokenKind::SearchTerm, bare_word(OPERAND_CONTINUATION_CHARS)).map(ExprKind::String),
    );
    with_loc(just(NEGATE))
        .then_ignore(pad())
        .repeated()
        .at_least(1)
        .foldr(term, |(_, bang), e| {
            let loc = bang.to(e.loc);
            Expr::new(ExprKind::Not(Box::new(e)), loc)
        })
}

/// A bare word — an unquoted, letter-initial, strictly-alphanumeric identifier — that stands alone,
/// i.e. is not immediately followed by any of `continuation_chars`. This mirrors the way a bare word
/// on the right-hand side of a comparison is read as a string literal (see `comparison_rhs_value`);
/// a backtick-quoted identifier is a column reference, not a bare word, so it is not matched here.
fn bare_word<'src>(continuation_chars: &'static str) -> impl Psr<'src, String> {
    let word = any()
        .filter(|c: &char| c.is_ascii_alphabetic())
        .then(
            any()
                .filter(|c: &char| c.is_ascii_alphanumeric())
                .repeated(),
        )
        .to_slice()
        .map(|s: &str| s.to_string());
    // A has-quantity prefix (`++#comments`, `--#labels`) begins with `+`/`-`, the same characters as
    // the arithmetic operators, but it starts a *separate* condition rather than continuing the word
    // into a sum or difference. It is recognized by the path that follows it: the right operand of a
    // `+`/`-` can never begin with a second `+` or `-` followed by a path, so this is unambiguous —
    // whereas e.g. `foo --1` (i.e. `foo - -1`) remains arithmetic.
    let has_quantity_prefix = choice((
        exactly(HAS_QUANTITY_AT_LEAST_ONE),
        exactly(HAS_QUANTITY_ZERO),
    ))
    .then(pad())
    .then(choice((
        just(TABLE_SIGIL).ignored(),
        path_to_one().ignored(),
    )));
    // Likewise, `%%` begins a window function (`%%(project\p)%row_number`), which is a separate
    // condition, whereas a single `%` pipes the word into an aggregate function (`foo %max`).
    let window_prefix = exactly(WINDOW_DEFINITION_PREFIX);
    let continuation = any()
        .filter(move |c: &char| continuation_chars.contains(*c))
        .and_is(has_quantity_prefix.not())
        .and_is(window_prefix.not());
    // A condition-set brace *immediately* following the word (no space) marks a scoped comparison
    // (`issue{...}` / `issue[...]`, see `scoped_comparison`), so the word is not a lone search term
    // but the head of a larger expression. Unlike the `continuation` check, this deliberately does
    // not allow padding before the brace: a *spaced* brace (`issue {...}`) keeps the word standalone.
    let scoped_comparison_brace = one_of([CONDITION_SET_AND_BRACE_L, CONDITION_SET_OR_BRACE_L]);
    // The word must be the whole of the name it's in. A name can hold characters that a bare word
    // can't (an underscore, or a letter beyond ASCII), and such a name isn't a bare word: `café` is
    // the one name, never the word `caf` followed by the name `é`.
    let rest_of_name = any().filter(|c: &char| c.is_ident_continue());
    word.then_ignore(rest_of_name.not())
        .then_ignore(pad().then(continuation).not())
        .then_ignore(scoped_comparison_brace.not())
}

fn set_of_entries<'src>(entry: impl Psr<'src, Expr>) -> impl Psr<'src, ConditionSet> {
    choice((
        specific_condition_set(Conjunction::And, entry.clone()),
        specific_condition_set(Conjunction::Or, entry),
    ))
}

fn specific_condition_set<'src>(
    conjunction: Conjunction,
    entry: impl Psr<'src, Expr>,
) -> impl Psr<'src, ConditionSet> {
    let (brace_l, brace_r) = match conjunction {
        Conjunction::And => (CONDITION_SET_AND_BRACE_L, CONDITION_SET_AND_BRACE_R),
        Conjunction::Or => (CONDITION_SET_OR_BRACE_L, CONDITION_SET_OR_BRACE_R),
    };
    entry
        .padded_by(pad())
        .repeated()
        .collect::<Vec<Expr>>()
        .delimited_by(just(brace_l), just(brace_r))
        .map(move |entries| ConditionSet {
            conjunction,
            entries,
        })
}

#[cfg(test)]
mod tests {
    use chumsky::prelude::*;

    use crate::ast::*;
    use crate::parser::expr::expr;

    use super::condition_set;

    fn entries(source: &str) -> Vec<ExprKind> {
        let set = condition_set(expr())
            .then_ignore(end())
            .parse(source)
            .into_result()
            .unwrap_or_else(|errors| panic!("{source:?} should parse: {errors:?}"));
        set.entries.into_iter().map(|entry| entry.kind).collect()
    }

    fn column(name: &str) -> ExprKind {
        ExprKind::Path(vec![PathPartKind::Column(name.to_string()).into()])
    }

    #[test]
    fn a_bare_word_is_the_whole_of_its_name() {
        // A word of ASCII letters and digits is a search term.
        assert_eq!(
            entries("{cafe}"),
            vec![ExprKind::String("cafe".to_string())]
        );
        // A name that holds anything else is a column reference, and is never split into a search
        // term and the rest of the name.
        assert_eq!(entries("{café}"), vec![column("café")]);
        assert_eq!(entries("{caféteria}"), vec![column("caféteria")]);
        assert_eq!(entries("{is_open}"), vec![column("is_open")]);
        assert_eq!(
            entries("{!café}"),
            vec![ExprKind::Not(Box::new(column("café").into()))]
        );
        let ExprKind::Comparison(comparison) = &entries("{café:1}")[0] else {
            panic!("expected a comparison");
        };
        assert_eq!(comparison.left, ComparisonSide::Expr(column("café").into()));
    }

    #[test]
    fn a_bare_word_can_be_the_lower_bound_of_a_range() {
        // Whether or not the range includes the bound, the word is a column, as on the left-hand
        // side of any comparison.
        for source in ["{a..5:x}", "{a<..5:x}", "{a <..< 5:x}", "{!a<..5:x}"] {
            let entry = entries(source).remove(0);
            let entry = match entry {
                ExprKind::Not(negated) => negated.kind,
                entry => entry,
            };
            let ExprKind::Comparison(comparison) = entry else {
                panic!("expected a comparison in {source:?}");
            };
            let ComparisonSide::Range(range) = &comparison.left else {
                panic!("expected a range in {source:?}");
            };
            assert_eq!(range.lower.expr.kind, column("a"), "in {source:?}");
        }
    }
}
