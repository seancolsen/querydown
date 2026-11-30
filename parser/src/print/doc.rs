//! The printer's intermediate form: a flat stream of tokens and of the gaps between them.
//!
//! [`lower`](super::lower) turns a syntax tree into a [`Doc`], and a renderer lays the `Doc` out as
//! text. Everything that makes the output *mean* what the tree means is settled by the time a `Doc`
//! exists: which tokens there are (so: where parentheses go, how each name and literal is written),
//! and which of them must not touch. A renderer only chooses the whitespace that each [`Gap`]
//! becomes, and can't change the meaning by its choice. The one renderer so far is [`compact`].

use chumsky::text::Char;

/// A printed syntax tree: its tokens, in order, and the gaps between some of them.
///
/// Two tokens with no gap between them are written directly together. A `Doc` never begins or ends
/// with a gap, and never has two gaps in a row.
#[derive(Debug, Default)]
pub(super) struct Doc {
    pieces: Vec<Piece>,
    /// A gap that has been asked for, and is written when a token follows it.
    pending: Option<Gap>,
}

#[derive(Debug)]
pub(super) enum Piece {
    Token(Token),
    Gap(Gap),
}

/// Text that is always written whole, exactly as it is here: a name, a literal (even a string with
/// spaces in it), an operator, a bracket.
#[derive(Debug)]
pub(super) struct Token {
    pub text: String,
    /// Whether this is a bracket, which has no gap on its inner side.
    bracket: Option<Bracket>,
    /// For a string written as a bare word (see [`Doc::bare_word`]): the quoted form to write
    /// instead, should the token that comes next turn out to continue the word. `None` once that is
    /// settled, as it is for every other token.
    quoted: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bracket {
    Opening,
    Closing,
}

/// Whitespace between two tokens, described by why it's there rather than by what it looks like,
/// which is for a renderer to decide. From the least to the most that it separates:
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Gap {
    /// The two tokens would be read differently if they touched (see [`must_separate`]). A [`Doc`]
    /// puts this in by itself wherever it's needed.
    Needed,
    /// Between the parts of one entry, around the punctuation that joins them: the `=` of a
    /// definition, the `=>` of a function, the `->` of an alias, the `~` of a case, before a result
    /// column's flags. The grammar doesn't require whitespace here, but it reads badly without.
    Inner,
    /// Between two entries of a list: conditions, sorting entries, result columns, arguments, the
    /// variants of a case. This is where a layout that breaks lines would break them.
    Entry,
    /// Between the statements that a query is made of: each definition, the base table and what
    /// applies to it, each `+++` and `~~~` and the query that follows it, and the query annotation.
    Statement,
}

impl Doc {
    /// Adds a token, directly after the last one unless a [gap](Self::gap) was asked for — or
    /// unless the two can't touch, in which case they get a [`Gap::Needed`].
    pub fn token(&mut self, text: impl Into<String>) {
        self.push(Token {
            text: text.into(),
            bracket: None,
            quoted: None,
        });
    }

    /// Adds an opening bracket. Whatever comes next touches it: a gap asked for after it is
    /// dropped, so that the entries of a list can each be written the same way, wherever the list
    /// begins.
    pub fn open(&mut self, text: impl Into<String>) {
        self.push(Token {
            text: text.into(),
            bracket: Some(Bracket::Opening),
            quoted: None,
        });
    }

    /// Adds a closing bracket, which touches whatever came before it: a gap asked for before it is
    /// dropped, like the one after the last entry of a list.
    pub fn close(&mut self, text: impl Into<String>) {
        self.push(Token {
            text: text.into(),
            bracket: Some(Bracket::Closing),
            quoted: None,
        });
    }

    /// Adds a string that stands where a bare word is read as a string: `word` if it can be written
    /// that way, and `quoted` otherwise.
    ///
    /// Which it is depends on the token that follows, because the parser reads a word as part of a
    /// longer expression when what comes next could continue one (see [`continues_bare_word`]). So
    /// the choice is made when that token is added.
    pub fn bare_word(&mut self, word: &str, quoted: String) {
        self.push(Token {
            text: word.to_string(),
            bracket: None,
            quoted: Some(quoted),
        });
    }

    /// Asks for a gap before the next token. Of several gaps asked for in a row, the widest wins.
    /// A gap is dropped when no token follows it or comes before it, and on the inner side of a
    /// bracket.
    pub fn gap(&mut self, gap: Gap) {
        if !self.pieces.is_empty() {
            self.pending = self.pending.max(Some(gap));
        }
    }

    /// Adds everything in `other`, as though it had been added to `self` piece by piece.
    pub fn append(&mut self, other: Doc) {
        for piece in other.pieces {
            match piece {
                Piece::Token(token) => self.push(token),
                // A needed gap is worked out afresh, since the tokens around it may have changed.
                Piece::Gap(Gap::Needed) => {}
                Piece::Gap(gap) => self.gap(gap),
            }
        }
        if let Some(gap) = other.pending {
            self.gap(gap);
        }
    }

    pub fn pieces(&self) -> &[Piece] {
        &self.pieces
    }

    /// The text of the first token, as it stands.
    pub fn first_token(&self) -> Option<&str> {
        self.pieces.iter().find_map(|piece| match piece {
            Piece::Token(token) => Some(token.text.as_str()),
            Piece::Gap(_) => None,
        })
    }

    fn push(&mut self, token: Token) {
        let mut gap = self.pending.take();
        let last = self.pieces.iter_mut().rev().find_map(|piece| match piece {
            Piece::Token(token) => Some(token),
            Piece::Gap(_) => None,
        });
        let mut needed = false;
        if let Some(last) = last {
            let within_brackets =
                last.bracket == Some(Bracket::Opening) || token.bracket == Some(Bracket::Closing);
            if within_brackets {
                gap = None;
            }
            if let Some(quoted) = last.quoted.take() {
                if continues_bare_word(&token.text, gap.is_none()) {
                    last.text = quoted;
                }
            }
            needed = gap.is_none() && must_separate(&last.text, &token.text);
        }
        if let Some(gap) = gap.or(needed.then_some(Gap::Needed)) {
            self.pieces.push(Piece::Gap(gap));
        }
        self.pieces.push(Piece::Token(token));
    }
}

/// Lays a [`Doc`] out on one line, as compactly as it can be written: a single space for every
/// gap, whatever its kind.
pub(super) fn compact(doc: &Doc) -> String {
    let mut out = String::new();
    for piece in doc.pieces() {
        match piece {
            Piece::Token(token) => out.push_str(&token.text),
            Piece::Gap(_) => out.push(' '),
        }
    }
    out
}

/// Whether `next`, written after a bare word (directly after it when `touching`, and otherwise
/// after whitespace), stops the word from being read as a string by itself.
///
/// This is the parser's own rule for a bare word (`bare_word`, in `parser::expr::condition_set`):
/// a word is the start of a longer expression when an operator, a pipe, a path separator, a
/// comparison, or a comma comes next — even after whitespace, and even when the parser then finds
/// that it isn't one after all, as with the `+++` of a union or the `->` of an alias. A `{` or `[`
/// touching the word makes it the head of a scoped comparison. The exceptions are the prefixes
/// `++` and `--` (of "has some" and "has none" conditions) and `%%` (of a window function), each of
/// which begins an expression of its own.
fn continues_bare_word(next: &str, touching: bool) -> bool {
    if touching && next.starts_with(['{', '[']) {
        return true;
    }
    if next == "++" || next == "--" || next.starts_with("%%") {
        return false;
    }
    next.starts_with(['.', '_', '|', '%', '*', '/', '+', '-', ':', '<', ','])
}

/// Whether the tokens `before` and `after`, in that order, need whitespace between them: because
/// written together, they'd be read as something else. Each rule here is a place where the grammar
/// would otherwise read the two tokens as one, or the second as part of the first.
fn must_separate(before: &str, after: &str) -> bool {
    let (Some(last), Some(first)) = (before.chars().next_back(), after.chars().next()) else {
        return false;
    };
    // Two names, or a number and a name, would run together: `1` and `d` into the duration `1d`.
    if last.is_ident_continue() && first.is_ident_continue() {
        return true;
    }
    // A sum of a "has some" condition, `a+ ++#b`, would hold the `+++` that begins a union.
    if last == '+' && first == '+' {
        return true;
    }
    // A division must not begin a comment, `//` or `/*`.
    if last == '/' && (first == '/' || first == '*') {
        return true;
    }
    // A comparison operator would become another: `:` before `>>users` would be read as `:>`.
    if before.starts_with(':') && ['=', '<', '>', '~', '\\'].contains(&first) {
        return true;
    }
    // A timestamp reads a `:`, `+`, or `-` after its time as more of the time, or as a time zone:
    // `@2024-01-31T11:33:5` isn't a comparison with 5, and `…T11:33-12:30` isn't a subtraction.
    if is_timestamp(before) && [':', '+', '-'].contains(&first) {
        return true;
    }
    // A table named with its schema goes on for as long as names follow it, each after a `/`, so
    // dividing by a column needs a space: `#/sales/orders /total`.
    if first == '/' && (before.starts_with("#/") || before.starts_with(">>/")) {
        return true;
    }
    false
}

/// Whether a token is a timestamp literal, like `@2024-01-31T11:33`.
fn is_timestamp(token: &str) -> bool {
    let mut chars = token.chars();
    chars.next() == Some('@')
        && chars.next().is_some_and(|c| c.is_ascii_digit())
        && token.contains('T')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(build: impl FnOnce(&mut Doc)) -> Doc {
        let mut doc = Doc::default();
        build(&mut doc);
        doc
    }

    #[test]
    fn tokens_touch_unless_they_cannot() {
        let touching = doc(|d| {
            d.token("a");
            d.token("+");
            d.token("b");
        });
        assert_eq!(compact(&touching), "a+b");
        for (before, after, expected) in [
            ("1", "d", "1 d"),
            ("a", "b", "a b"),
            ("+", "++", "+ ++"),
            ("+", "--", "+--"),
            ("-", "--", "---"),
            ("-", "-5", "--5"),
            ("/", "/", "/ /"),
            ("/", "*", "/ *"),
            (":", ">>users", ": >>users"),
            (":>", ">>users", ":> >>users"),
            (":", "5", ":5"),
            ("@2024-01-31T11:33", ":", "@2024-01-31T11:33 :"),
            ("@2024-01-31T11:33", "-", "@2024-01-31T11:33 -"),
            ("@2024-01-31", "-", "@2024-01-31-"),
            ("@2024-01-31", ":", "@2024-01-31:"),
            ("#/sales/orders", "/", "#/sales/orders /"),
            (">>/sales/orders", "/", ">>/sales/orders /"),
            ("#orders", "/", "#orders/"),
            ("\"a\"", "b", "\"a\"b"),
        ] {
            let d = doc(|d| {
                d.token(before);
                d.token(after);
            });
            assert_eq!(compact(&d), expected);
        }
    }

    #[test]
    fn a_gap_is_one_space_and_never_at_either_end() {
        let d = doc(|d| {
            d.gap(Gap::Entry);
            d.token("a");
            d.gap(Gap::Inner);
            d.gap(Gap::Statement);
            d.gap(Gap::Entry);
            d.token("b");
            d.gap(Gap::Entry);
        });
        assert_eq!(compact(&d), "a b");
        assert!(matches!(d.pieces()[1], Piece::Gap(Gap::Statement)));
        assert_eq!(d.pieces().len(), 3);
    }

    #[test]
    fn a_bracket_has_no_gap_on_its_inner_side() {
        let d = doc(|d| {
            d.token("f");
            d.open("(");
            d.gap(Gap::Entry);
            d.token("a");
            d.gap(Gap::Entry);
            d.token("b");
            d.gap(Gap::Entry);
            d.close(")");
            d.gap(Gap::Entry);
            d.open("(");
            d.close(")");
        });
        assert_eq!(compact(&d), "f(a b) ()");
        // Appending keeps it so.
        let mut whole = doc(|d| d.open("["));
        whole.gap(Gap::Entry);
        whole.append(d);
        whole.gap(Gap::Entry);
        whole.close("]");
        assert_eq!(compact(&whole), "[f(a b) ()]");
    }

    #[test]
    fn a_bare_word_is_quoted_when_what_follows_would_continue_it() {
        let print = |next: &str, touching: bool| {
            let d = doc(|d| {
                d.bare_word("foo", "\"foo\"".to_string());
                if !touching {
                    d.gap(Gap::Entry);
                }
                d.token(next);
            });
            compact(&d)
        };
        assert_eq!(print("bar", false), "foo bar");
        assert_eq!(print("_bar", false), "\"foo\" _bar");
        assert_eq!(print("+++", false), "\"foo\" +++");
        assert_eq!(print("->", false), "\"foo\" ->");
        assert_eq!(print("-5", false), "\"foo\" -5");
        assert_eq!(print("%count", false), "\"foo\" %count");
        assert_eq!(print("++", false), "foo ++");
        assert_eq!(print("--", false), "foo --");
        assert_eq!(print("%%", false), "foo %%");
        assert_eq!(print("{", false), "foo {");
        assert_eq!(print("{", true), "\"foo\"{");
        assert_eq!(print(")", true), "foo)");
        // A closing bracket touches the word even when a gap was asked for.
        let closed = doc(|d| {
            d.open("{");
            d.bare_word("foo", "\"foo\"".to_string());
            d.gap(Gap::Entry);
            d.close("}");
        });
        assert_eq!(compact(&closed), "{foo}");
        assert_eq!(print("\\s", false), "foo \\s");
        // With nothing after it, it stays a bare word.
        let alone = doc(|d| d.bare_word("foo", "\"foo\"".to_string()));
        assert_eq!(compact(&alone), "foo");
    }

    #[test]
    fn appending_is_the_same_as_adding_each_piece() {
        let mut entry = doc(|d| d.bare_word("foo", "\"foo\"".to_string()));
        entry.gap(Gap::Entry);
        let mut whole = doc(|d| d.token("1"));
        whole.append(entry);
        whole.append(doc(|d| d.token("_bar")));
        // The `1` and the word can't touch; and the word is quoted because of what follows it,
        // which was only known once that was appended.
        assert_eq!(compact(&whole), "1 \"foo\" _bar");
        assert_eq!(whole.first_token(), Some("1"));
    }
}
