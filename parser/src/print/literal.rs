//! How names and literals are written: when a name needs backticks, which quotes a string gets and
//! what is escaped in it, and how a duration, a date, or a timestamp is spelled.

use std::fmt::Write;

use chumsky::text::Char;

use crate::ast::{Date, Duration, TableName, Timestamp};
use crate::tokens::*;

/// Whether `name` can be written as it is, without backticks: it begins with a letter or an
/// underscore, and has only letters, digits, and underscores after that. (This is what the parser
/// reads as a name; see `db_identifier` in `parser::utils`.)
pub(super) fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ident_start()) && chars.all(|c| c.is_ident_continue())
}

/// Whether `text` is a bare word: one that is read as a string, rather than as the name of a
/// column, where it stands alone as a condition or after a `!`. That's a word of ASCII letters and
/// digits that begins with a letter. (See `bare_word` in `parser::expr::condition_set`.)
pub(super) fn is_bare_word(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric())
}

pub(super) fn identifier(name: &str) -> String {
    match is_identifier(name) {
        true => name.to_string(),
        false => quoted_identifier(name),
    }
}

pub(super) fn quoted_identifier(name: &str) -> String {
    format!("{DB_IDENTIFIER_QUOTE}{name}{DB_IDENTIFIER_QUOTE}")
}

pub(super) fn table_name(name: &TableName) -> String {
    let mut out = String::new();
    for schema in &name.schema {
        out.push(TABLE_SCHEMA_SEPARATOR);
        out.push_str(&identifier(schema));
    }
    if name.has_schema() {
        out.push(TABLE_SCHEMA_SEPARATOR);
    }
    out.push_str(&identifier(&name.name));
    out
}

/// The quote characters that a flagged string is given, in order of preference. (The parser also
/// accepts `/`, which is left out so that no output can ever hold the start of a comment.)
const QUOTES: [char; 5] = ['"', '\'', '^', '#', '|'];

/// Whether a character is written as an escape sequence, so that the output has no line breaks or
/// invisible characters in it.
fn is_escaped(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// A string literal: within plain quotes when it can be, and otherwise as a flagged string.
///
/// - `"text"`, or `'text'` for text with a `"` in it.
/// - `^^text^` (or with `#` or `|` for the quotes) for text with both kinds of quote in it. Like a
///   plain string, this is raw: a backslash is just a backslash.
/// - `^e"text"`, with escape sequences, for text with a line break, a tab, or another control
///   character in it, and for text that has every one of the quote characters in it.
pub(super) fn string(text: &str) -> String {
    if !text.chars().any(is_escaped) {
        if let Some(quote) = QUOTES.into_iter().find(|quote| !text.contains(*quote)) {
            let flagged = ![STRING_QUOTE_DOUBLE, STRING_QUOTE_SINGLE].contains(&quote);
            let prefix = match flagged {
                true => STRING_FLAGS_PREFIX.to_string(),
                false => String::new(),
            };
            return format!("{prefix}{quote}{text}{quote}");
        }
    }
    flagged_string(&[Part::Text(text)])
}

/// A piece of a string that may have expressions interpolated in it.
pub(super) enum Part<'a> {
    Text(&'a str),
    /// The printed code of an interpolated expression.
    Code(String),
}

/// A flagged string that needs its flags: `f` when it has interpolated expressions, and `e` when
/// its text has to be escaped.
pub(super) fn flagged_string(parts: &[Part]) -> String {
    let texts = || {
        parts.iter().filter_map(|part| match part {
            Part::Text(text) => Some(*text),
            Part::Code(_) => None,
        })
    };
    let format = parts.iter().any(|part| matches!(part, Part::Code(_)));
    // An interpolated expression may hold the quote character, but the text can't, unless escaped.
    let free_quote = QUOTES
        .into_iter()
        .find(|quote| !texts().any(|text| text.contains(*quote)));
    let escape = free_quote.is_none() || texts().any(|text| text.chars().any(is_escaped));
    let quote = free_quote.unwrap_or(STRING_QUOTE_DOUBLE);

    let mut out = String::from(STRING_FLAGS_PREFIX);
    if format {
        out.push(STRING_FLAG_FORMAT);
    }
    if escape {
        out.push(STRING_FLAG_ESCAPE);
    }
    out.push(quote);
    for part in parts {
        match part {
            Part::Text(text) => {
                for c in text.chars() {
                    match c {
                        STRING_INTERPOLATION_L | STRING_INTERPOLATION_R if format => {
                            out.extend([c, c]);
                        }
                        _ if !escape => out.push(c),
                        STRING_ESCAPE => out.extend([STRING_ESCAPE, STRING_ESCAPE]),
                        '\n' => out.push_str("\\n"),
                        '\t' => out.push_str("\\t"),
                        '\r' => out.push_str("\\r"),
                        _ if c == quote => out.extend([STRING_ESCAPE, c]),
                        _ if is_escaped(c) => write!(out, "\\u{{{:x}}}", c as u32).unwrap(),
                        _ => out.push(c),
                    }
                }
            }
            Part::Code(code) => {
                out.push(STRING_INTERPOLATION_L);
                // `{{` would be a literal brace, not an interpolated condition set.
                if code.starts_with(STRING_INTERPOLATION_L) {
                    out.push(' ');
                }
                out.push_str(code);
                out.push(STRING_INTERPOLATION_R);
            }
        }
    }
    out.push(quote);
    out
}

/// A duration literal: each part that isn't zero, from years down to seconds, e.g. `1y6m` or
/// `2h30min`. A duration of no time at all is `0s`.
pub(super) fn duration(duration: &Duration) -> String {
    let parts = [
        (duration.years, "y"),
        (duration.months, "m"),
        (duration.weeks, "w"),
        (duration.days, "d"),
        (duration.hours, "h"),
        (duration.minutes, "min"),
        (duration.seconds, "s"),
    ];
    let mut out = String::new();
    for (value, unit) in parts {
        if value != 0.0 {
            // A float is displayed with as many digits as it takes to read it back exactly, and
            // never with an exponent.
            write!(out, "{value}{unit}").unwrap();
        }
    }
    match out.is_empty() {
        true => "0s".to_string(),
        false => out,
    }
}

pub(super) fn date(date: &Date) -> String {
    format!("{CONST_SIGIL}{}", date.to_iso())
}

/// A timestamp literal, without the seconds when they're zero: `@2024-01-31T08:30`.
pub(super) fn timestamp(timestamp: &Timestamp) -> String {
    let time = &timestamp.time;
    let mut out = format!(
        "{CONST_SIGIL}{}T{:02}:{:02}",
        timestamp.date.to_iso(),
        time.hour,
        time.minute
    );
    if time.second != 0 || time.microsecond != 0 {
        write!(out, ":{:02}", time.second).unwrap();
    }
    if time.microsecond != 0 {
        let fraction = format!("{:06}", time.microsecond);
        write!(out, ".{}", fraction.trim_end_matches('0')).unwrap();
    }
    out
}

/// Text in an annotation, where a string can be written as a bare name, and otherwise is raw and
/// within plain quotes. (An annotation has no flagged strings, so text with both kinds of quote in
/// it can't be written there at all, and the parser never produces one.)
pub(super) fn annotation_text(text: &str) -> String {
    if is_identifier(text) {
        return text.to_string();
    }
    let quote = match text.contains(STRING_QUOTE_DOUBLE) {
        true => STRING_QUOTE_SINGLE,
        false => STRING_QUOTE_DOUBLE,
    };
    format!("{quote}{text}{quote}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_quoted_only_when_needed() {
        for bare in [
            "title",
            "_private",
            "due_date2",
            "group",
            "café",
            "名前",
            "T11",
        ] {
            assert_eq!(identifier(bare), bare);
        }
        for quoted in ["Due Date", "", "2fast", "a-b", "a.b", "#x", "a\"b", "é x"] {
            assert_eq!(identifier(quoted), format!("`{quoted}`"));
        }
        assert_eq!(quoted_identifier("title"), "`title`");
    }

    #[test]
    fn bare_words_are_ascii_letters_and_digits() {
        for word in ["open", "v2", "A"] {
            assert!(is_bare_word(word));
        }
        for other in ["", "is_open", "2fast", "café", "a b", "_x"] {
            assert!(!is_bare_word(other));
        }
    }

    #[test]
    fn table_names() {
        assert_eq!(table_name(&TableName::new("issues")), "issues");
        assert_eq!(table_name(&TableName::new("order lines")), "`order lines`");
        let schema = vec!["archive".to_string(), "main db".to_string()];
        assert_eq!(
            table_name(&TableName::in_schema(schema, "orders")),
            "/archive/`main db`/orders"
        );
    }

    #[test]
    fn strings_take_the_plainest_quotes_that_work() {
        assert_eq!(string(""), r#""""#);
        assert_eq!(string("foo bar"), r#""foo bar""#);
        assert_eq!(string("can't"), r#""can't""#);
        assert_eq!(string(r#"say "hi""#), r#"'say "hi"'"#);
        assert_eq!(string(r#"don't say "hi""#), r#"^^don't say "hi"^"#);
        assert_eq!(string(r#"'"^"#), r#"^#'"^#"#);
        assert_eq!(string(r#"'"^#"#), r#"^|'"^#|"#);
        // Raw strings keep their backslashes and braces as they are.
        assert_eq!(string(r"v\d+ {x}"), r#""v\d+ {x}""#);
        assert_eq!(string(r#"\"'"#), r#"^^\"'^"#);
    }

    #[test]
    fn strings_that_cannot_be_raw_are_escaped() {
        assert_eq!(string("a\nb"), r#"^e"a\nb""#);
        assert_eq!(string("a\tb\r"), r#"^e"a\tb\r""#);
        assert_eq!(string("a\\\nb"), r#"^e"a\\\nb""#);
        assert_eq!(
            string("\u{0}\u{1b}\u{85}\u{2028}"),
            r#"^e"\u{0}\u{1b}\u{85}\u{2028}""#
        );
        // The quote is one that the text doesn't have, when there is one.
        assert_eq!(string("say \"hi\"\n"), r#"^e'say "hi"\n'"#);
        assert_eq!(string("\"'\n"), "^e^\"'\\n^");
        // Text with every quote character in it.
        assert_eq!(string(r#"'"^#|"#), r#"^e"'\"^#|""#);
        assert_eq!(string("'\"^#|\\\n"), r#"^e"'\"^#|\\\n""#);
    }

    #[test]
    fn formatted_strings() {
        use Part::*;
        let code = |code: &str| Code(code.to_string());
        assert_eq!(
            flagged_string(&[Text("Hello "), code("name"), Text("!")]),
            r#"^f"Hello {name}!""#
        );
        assert_eq!(flagged_string(&[code("a"), code("b")]), r#"^f"{a}{b}""#);
        // Braces in the text are doubled, and an expression can't begin with one.
        assert_eq!(
            flagged_string(&[Text("{}"), code("{a b}"), Text("}")]),
            r#"^f"{{}}{ {a b}}}}""#
        );
        // The quote is chosen for the text: the code may hold it.
        assert_eq!(
            flagged_string(&[Text("say \""), code("a|concat(\"'\")")]),
            r#"^f'say "{a|concat("'")}'"#
        );
        assert_eq!(
            flagged_string(&[Text("a\\b\n"), code("x"), Text("{")]),
            r#"^fe"a\\b\n{x}{{""#
        );
        assert_eq!(flagged_string(&[Text("a\\b"), code("x")]), r#"^f"a\b{x}""#);
        assert_eq!(
            flagged_string(&[Text(r#"'"^#|"#), code("x")]),
            r#"^fe"'\"^#|{x}""#
        );
    }

    #[test]
    fn durations() {
        let d = |years, months, weeks, days, hours, minutes, seconds| Duration {
            years,
            months,
            weeks,
            days,
            hours,
            minutes,
            seconds,
        };
        assert_eq!(duration(&Duration::default()), "0s");
        assert_eq!(duration(&d(1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0)), "1y");
        assert_eq!(
            duration(&d(2.0, 6.0, 1.0, 3.0, 8.0, 9.0, 34.89)),
            "2y6m1w3d8h9min34.89s"
        );
        assert_eq!(duration(&d(0.0, 1.0, 0.0, 0.0, 0.0, 2.0, 0.0)), "1m2min");
        assert_eq!(duration(&d(2.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5)), "2.5y0.5s");
        // Never an exponent, however large or small.
        assert_eq!(
            duration(&d(1e21, 0.0, 0.0, 0.0, 0.0, 0.0, 1e-7)),
            "1000000000000000000000y0.0000001s"
        );
    }

    #[test]
    fn dates_and_timestamps() {
        let day = Date {
            year: 987,
            month: 1,
            day: 31,
        };
        assert_eq!(date(&day), "@0987-01-31");
        let at = |hour, minute, second, microsecond| {
            timestamp(&Timestamp {
                date: Date {
                    year: 2024,
                    month: 11,
                    day: 2,
                },
                time: crate::ast::TimeOfDay {
                    hour,
                    minute,
                    second,
                    microsecond,
                },
            })
        };
        assert_eq!(at(8, 30, 0, 0), "@2024-11-02T08:30");
        assert_eq!(at(0, 0, 0, 0), "@2024-11-02T00:00");
        assert_eq!(at(8, 30, 15, 0), "@2024-11-02T08:30:15");
        assert_eq!(at(8, 30, 15, 250_000), "@2024-11-02T08:30:15.25");
        assert_eq!(at(8, 30, 0, 1), "@2024-11-02T08:30:00.000001");
    }

    #[test]
    fn annotation_text_is_bare_when_it_is_a_name() {
        assert_eq!(annotation_text("timeElapsed"), "timeElapsed");
        assert_eq!(annotation_text("true"), "true");
        assert_eq!(annotation_text("YYYY-MM-DD"), r#""YYYY-MM-DD""#);
        assert_eq!(annotation_text(""), r#""""#);
        assert_eq!(annotation_text("100"), r#""100""#);
        assert_eq!(annotation_text(r#"say "hi""#), r#"'say "hi"'"#);
    }
}
