//! Edits to the text of a piece of code.
//!
//! A code mod changes code by replacing parts of its text, and leaves the rest as it is, byte for
//! byte: the comments, the spacing, the line breaks. An [`EditSet`] collects the replacements to
//! make to one text (that of a whole query, or of one section), and makes them all at once.
//!
//! The parts to replace are found from the locations in the syntax tree, which are in the text as
//! it is before any edit. So is every offset given to an `EditSet`. [`EditSet::map_back`] turns an
//! offset in the edited text into one in the original, to say where in the code that the caller
//! knows something is.

use querydown_parser::error::Section;

use crate::compiler::trace::SourceSpan;
use crate::Error;

/// The replacement of a range of bytes of the text with other text. A range that's empty inserts
/// the text, and text that's empty deletes the range.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Edit {
    start: usize,
    end: usize,
    text: String,
    /// For the deletion of an entry (see [`EditSet::delete_entry`]): where the entry itself is,
    /// without the whitespace that goes with it.
    entry: Option<(usize, usize)>,
}

/// Which end of a span an offset is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bound {
    Start,
    End,
}

/// The edits to make to one text. See the [module documentation](self).
///
/// The edits mustn't overlap. Two that do are a bug in the code mod that made them, so rather than
/// write over one another, they make [`EditSet::apply`] fail. (An insertion may be next to another
/// edit, and what's inserted at one place, in several edits, goes in the order of the edits.)
#[derive(Debug, Clone)]
pub(crate) struct EditSet<'a> {
    section: Option<Section>,
    source: &'a str,
    /// In order of where they start, and then of where they end.
    edits: Vec<Edit>,
    /// Whether an edit was refused, for overlapping another or for not being within the text.
    conflict: bool,
}

impl<'a> EditSet<'a> {
    /// No edits to `source`, which is the text of `section` (or of a whole query, for `None`).
    pub fn new(section: Option<Section>, source: &'a str) -> Self {
        EditSet {
            section,
            source,
            edits: Vec::new(),
            conflict: false,
        }
    }

    /// The text that the edits are made to.
    pub fn source(&self) -> &'a str {
        self.source
    }

    pub fn section(&self) -> Option<Section> {
        self.section
    }

    /// These edits, as edits to the text of `section`. (The definitions of a prelude are in the
    /// `Definitions` section while they're the code being modified, and in the `Prelude` section
    /// while they're the prelude of other code.)
    pub fn in_section(mut self, section: Option<Section>) -> Self {
        self.section = section;
        self
    }

    pub fn is_empty(&self) -> bool {
        self.edits.is_empty() && !self.conflict
    }

    /// Whether `span` is a part of the text that these edits are made to, rather than of another
    /// section's (such as the prelude's, which a code mod never edits).
    pub fn holds(&self, span: SourceSpan) -> bool {
        span.section == self.section
            && span.start <= span.end
            && span.end <= self.source.len()
            && self.source.is_char_boundary(span.start)
            && self.source.is_char_boundary(span.end)
    }

    /// The text at `span`, which this [holds](Self::holds).
    pub fn text(&self, span: SourceSpan) -> &'a str {
        &self.source[span.start..span.end]
    }

    /// Replaces the bytes from `start` to `end` with `text`. Replacing text with the same text is
    /// no edit at all, and neither is an edit that's there already.
    pub fn replace(&mut self, start: usize, end: usize, text: impl Into<String>) {
        self.add(start, end, text.into(), None);
    }

    fn add(&mut self, start: usize, end: usize, text: String, entry: Option<(usize, usize)>) {
        let in_source = start <= end
            && end <= self.source.len()
            && self.source.is_char_boundary(start)
            && self.source.is_char_boundary(end);
        if !in_source {
            self.conflict = true;
            return;
        }
        if self.source[start..end] == text {
            return;
        }
        let edit = Edit {
            start,
            end,
            text,
            entry,
        };
        if self.edits.contains(&edit) {
            return;
        }
        if self
            .edits
            .iter()
            .any(|other| edit.start < other.end && other.start < edit.end)
        {
            self.conflict = true;
            return;
        }
        let index = self
            .edits
            .partition_point(|other| (other.start, other.end) <= (edit.start, edit.end));
        self.edits.insert(index, edit);
    }

    /// Inserts `text` before the byte at `offset`.
    pub fn insert(&mut self, offset: usize, text: impl Into<String>) {
        self.replace(offset, offset, text);
    }

    /// Deletes the bytes from `start` to `end`, and nothing else. To take out something that's
    /// set apart from what's around it by whitespace, use [`EditSet::delete_entry`].
    pub fn delete(&mut self, start: usize, end: usize) {
        self.replace(start, end, "");
    }

    /// Deletes the bytes from `start` to `end`, which are an entry of some list (a condition, a
    /// result column, an annotation after a column), along with the whitespace that set it apart:
    ///
    /// - An entry that has its lines to itself goes with those lines.
    /// - An entry with code before it on its line goes with the whitespace before it, and one
    ///   that begins its line (or comes right after an opening bracket) with the whitespace after
    ///   it — but never a line break, so that a `//` comment never comes to swallow what followed
    ///   the entry.
    /// - What was on either side of the entry stays apart: where nothing else would separate the
    ///   two, a space does.
    ///
    /// Entries that are deleted next to one another go as one, so that the whitespace between them
    /// (which each would otherwise take with it) goes too.
    pub fn delete_entry(&mut self, start: usize, end: usize) {
        if start > end || end > self.source.len() {
            self.conflict = true;
            return;
        }
        let (mut start, mut end) = (start, end);
        loop {
            let (from, to, _) = entry_removal(self.source, start, end);
            // Only whitespace is deleted along with an entry, so two deletions of entries that
            // overlap have nothing but whitespace between the entries.
            let neighbour = self
                .edits
                .iter()
                .position(|other| other.entry.is_some() && from < other.end && other.start < to);
            let Some(index) = neighbour else {
                break;
            };
            let (other_start, other_end) = self.edits.remove(index).entry.unwrap_or_default();
            start = start.min(other_start);
            end = end.max(other_end);
        }
        let (from, to, text) = entry_removal(self.source, start, end);
        self.add(from, to, text.to_string(), Some((start, end)));
    }

    /// Whether an edit changes any of `span`, which is a part of the text of this set's section.
    pub fn touches(&self, span: SourceSpan) -> bool {
        span.section == self.section
            && self.edits.iter().any(|edit| {
                (edit.start < span.end && span.start < edit.end)
                    || (edit.start == edit.end && span.start < edit.start && edit.start < span.end)
            })
    }

    /// Whether an edit replaces the whole of `span` (which isn't empty), a part of the text of this
    /// set's section: whether what's there is gone.
    pub fn removes(&self, span: SourceSpan) -> bool {
        span.section == self.section
            && span.start < span.end
            && self
                .edits
                .iter()
                .any(|edit| edit.start <= span.start && span.end <= edit.end)
    }

    /// The text with every edit made.
    ///
    /// # Errors
    ///
    /// Fails if two of the edits overlapped, or one wasn't within the text.
    pub fn apply(&self) -> Result<String, Error> {
        if self.conflict {
            return Err(Error::modification(
                "The code can't be modified, because two of the changes to make to it overlap. \
                 (This is a bug in Querydown.)",
            ));
        }
        let mut out = String::with_capacity(self.source.len());
        let mut position = 0;
        for edit in &self.edits {
            out.push_str(&self.source[position..edit.start]);
            out.push_str(&edit.text);
            position = edit.end;
        }
        out.push_str(&self.source[position..]);
        Ok(out)
    }

    /// The offset in the original text of what's at `offset` in the edited text, where `offset`
    /// is the given end of a span. An offset within the text that an edit put in maps to the
    /// matching end of what the edit replaced, so that a span of the edited text maps to the
    /// least span of the original that covers what it came from.
    pub fn map_back(&self, offset: usize, bound: Bound) -> usize {
        // How much longer the edited text is than the original, up to the current edit.
        let mut delta: isize = 0;
        let offset = offset as isize;
        for edit in &self.edits {
            let new_start = edit.start as isize + delta;
            let new_end = new_start + edit.text.len() as isize;
            match bound {
                Bound::Start => {
                    if offset < new_start {
                        break;
                    }
                    if offset < new_end {
                        return edit.start;
                    }
                }
                Bound::End => {
                    if offset <= new_start {
                        break;
                    }
                    if offset <= new_end {
                        return edit.end;
                    }
                }
            }
            delta += edit.text.len() as isize - (edit.end - edit.start) as isize;
        }
        (offset - delta).clamp(0, self.source.len() as isize) as usize
    }

    /// The span of the original text that `span` of the edited text came from. See
    /// [`EditSet::map_back`].
    pub fn span_back(&self, span: SourceSpan) -> SourceSpan {
        let start = self.map_back(span.start, Bound::Start);
        let end = self.map_back(span.end, Bound::End);
        SourceSpan {
            section: span.section,
            start,
            end: end.max(start),
        }
    }
}

/// Whether `c` is whitespace that isn't a line break.
fn is_inline_space(c: char) -> bool {
    c.is_whitespace() && c != '\n' && c != '\r'
}

/// What to replace, and with what, to take the entry from `start` to `end` out of `source`: see
/// [`EditSet::delete_entry`].
fn entry_removal(source: &str, start: usize, end: usize) -> (usize, usize, &'static str) {
    let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = source[end..].find('\n').map_or(source.len(), |i| end + i);
    let before = &source[line_start..start];
    // The rest of the line, without the `\r` of a `\r\n` line break.
    let after = source[end..line_end]
        .strip_suffix('\r')
        .unwrap_or(&source[end..line_end]);
    let space_before = before.len() - before.trim_end_matches(is_inline_space).len();
    let space_after = after.len() - after.trim_start_matches(is_inline_space).len();
    let nothing_before = before.trim().is_empty();
    let nothing_after = after.trim().is_empty();

    if nothing_before && nothing_after {
        // The entry has its lines to itself, so they go: with the line break before them, or,
        // on the first line, with the one after them.
        if line_start == 0 {
            let through = (line_end + 1).min(source.len());
            return (0, through, "");
        }
        let mut from = line_start - 1;
        if source[..from].ends_with('\r') {
            from -= 1;
        }
        return (from, end + after.len(), "");
    }
    if nothing_before {
        return (start, end + space_after, "");
    }
    if nothing_after {
        return (start - space_before, end + after.len(), "");
    }
    let left = before.trim_end_matches(is_inline_space).chars().next_back();
    let right = after.trim_start_matches(is_inline_space).chars().next();
    let opens = matches!(left, Some('(' | '[' | '{'));
    let closes = matches!(right, Some(')' | ']' | '}'));
    if opens {
        (start, end + space_after, "")
    } else if space_after > 0 || closes {
        (start - space_before, end, "")
    } else if space_before > 0 {
        (start, end, "")
    } else {
        (start, end, " ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edits(source: &str) -> EditSet<'_> {
        EditSet::new(None, source)
    }

    #[test]
    fn edits_are_made_together_and_the_rest_is_kept() {
        let source = "#issues  status:open // which\n  $title\t$author.username";
        let at = |text: &str| {
            let start = source.find(text).unwrap();
            (start, start + text.len())
        };
        let mut set = edits(source);
        // In any order.
        let (start, end) = at("title");
        set.replace(start, end, "name");
        let (start, end) = at("issues");
        set.replace(start, end, "tickets");
        set.insert(source.len(), " $id");
        let (start, end) = at("status:open");
        set.delete(start, end);
        assert_eq!(
            set.apply().unwrap(),
            "#tickets   // which\n  $name\t$author.username $id"
        );
        assert!(!set.is_empty());
    }

    #[test]
    fn an_edit_that_changes_nothing_is_no_edit() {
        let mut set = edits("#issues $title");
        set.replace(1, 7, "issues");
        set.insert(3, "");
        assert!(set.is_empty());
        assert_eq!(set.apply().unwrap(), "#issues $title");
        // The same edit twice is one edit.
        set.replace(1, 7, "tickets");
        set.replace(1, 7, "tickets");
        assert_eq!(set.apply().unwrap(), "#tickets $title");
    }

    #[test]
    fn insertions_at_one_place_keep_their_order() {
        let mut set = edits("ab");
        set.insert(1, "1");
        set.insert(1, "2");
        // An insertion may be right before or right after another edit.
        set.replace(1, 2, "B");
        set.insert(2, "!");
        assert_eq!(set.apply().unwrap(), "a12B!");
    }

    #[test]
    fn overlapping_edits_are_refused() {
        let mut set = edits("#issues $title");
        set.replace(1, 7, "tickets");
        set.replace(5, 9, "x");
        let error = set.apply().unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::Modification);
        // So is an insertion within what another edit replaces,
        let mut set = edits("#issues $title");
        set.replace(1, 7, "tickets");
        set.insert(3, "x");
        assert!(set.apply().is_err());
        // an edit that isn't within the text,
        let mut set = edits("#issues");
        set.replace(5, 9, "x");
        assert!(set.apply().is_err());
        // and one that would split a character.
        let mut set = edits("é");
        set.replace(1, 2, "x");
        assert!(set.apply().is_err());
    }

    #[test]
    fn a_span_belongs_to_the_text_of_its_section() {
        let set = EditSet::new(Some(Section::Display), "$title");
        let span = |section, start, end| SourceSpan {
            section,
            start,
            end,
        };
        assert!(set.holds(span(Some(Section::Display), 1, 6)));
        assert_eq!(set.text(span(Some(Section::Display), 1, 6)), "title");
        assert!(!set.holds(span(Some(Section::Prelude), 1, 6)));
        assert!(!set.holds(span(None, 1, 6)));
        assert!(!set.holds(span(Some(Section::Display), 1, 7)));
        let set = set.in_section(Some(Section::Prelude));
        assert!(set.holds(span(Some(Section::Prelude), 1, 6)));
    }

    #[test]
    fn offsets_in_the_edited_text_map_back_to_the_original() {
        // 0         1         2
        // 0123456789012345678901234
        // #issues status:open $title
        let source = "#issues status:open $title";
        let mut set = edits(source);
        set.replace(1, 7, "t"); // shorter
        set.replace(8, 14, "the_status"); // longer
        set.insert(19, " $id");
        let edited = set.apply().unwrap();
        assert_eq!(edited, "#t the_status:open $id $title");
        let back = |start: usize, end: usize| {
            let span = set.span_back(SourceSpan {
                section: None,
                start,
                end,
            });
            &source[span.start..span.end]
        };
        let find = |text: &str| {
            let start = edited.find(text).unwrap();
            (start, start + text.len())
        };
        let (start, end) = find("#t");
        assert_eq!(back(start, end), "#issues");
        let (start, end) = find("t ");
        assert_eq!(back(start, end), "issues ");
        // Any part of what an edit put in is the whole of what it replaced.
        let (start, end) = find("_st");
        assert_eq!(back(start, end), "status");
        let (start, end) = find("the_status:open");
        assert_eq!(back(start, end), "status:open");
        let (start, end) = find("open");
        assert_eq!(back(start, end), "open");
        // What was inserted came from nowhere.
        let (start, end) = find("$id");
        assert_eq!(back(start, end), "");
        let (start, end) = find("$title");
        assert_eq!(back(start, end), "$title");
        assert_eq!(set.map_back(edited.len(), Bound::End), source.len());
        assert_eq!(set.map_back(0, Bound::Start), 0);
    }

    /// `source` without the entry written between `<` and `>`.
    fn without(marked: &str) -> String {
        let start = marked.find('<').unwrap();
        let end = marked.find('>').unwrap() - 1;
        let source = marked.replacen('<', "", 1).replacen('>', "", 1);
        let mut set = edits(&source);
        set.delete_entry(start, end);
        set.apply().unwrap()
    }

    #[test]
    fn an_entry_goes_with_the_whitespace_that_set_it_apart() {
        // In the middle of a line, with the space before it.
        assert_eq!(without("$title <@{a:1}> $id"), "$title $id");
        assert_eq!(without("$title  <@{a:1}>\t$id"), "$title\t$id");
        // At the end of a line, with the space around it.
        assert_eq!(without("$title <@{a:1}>  \n$id"), "$title\n$id");
        assert_eq!(without("$title <@{a:1}>"), "$title");
        // At the start of a line, with the space after it.
        assert_eq!(without("#issues\n  <a:1> b:2\n$id"), "#issues\n  b:2\n$id");
        // With its own line.
        assert_eq!(without("#issues\n  <a:1>\n  b:2"), "#issues\n  b:2");
        assert_eq!(without("#issues\r\n  <a:1>  \r\n  b:2"), "#issues\r\n  b:2");
        assert_eq!(without("<a:1>\nb:2"), "b:2");
        assert_eq!(without("<a:1>"), "");
        assert_eq!(without("#issues\n<a:1>"), "#issues");
        // Several lines of its own.
        assert_eq!(
            without("#issues\n  <{a:1\n   b:2}>\n  $id"),
            "#issues\n  $id"
        );
    }

    #[test]
    fn a_comment_never_swallows_what_followed_an_entry() {
        assert_eq!(
            without("$title // the title\n  <@{a:1}> $id"),
            "$title // the title\n  $id"
        );
        assert_eq!(
            without("$title // the title\n  <@{a:1}>\n$id"),
            "$title // the title\n$id"
        );
        assert_eq!(
            without("$title <@{a:1}> // the title\n$id"),
            "$title // the title\n$id"
        );
    }

    #[test]
    fn what_was_around_an_entry_stays_apart() {
        assert_eq!(without("$title<@{a:1}>$id"), "$title $id");
        assert_eq!(without("$title <@{a:1}>$id"), "$title $id");
        assert_eq!(without("$title<@{a:1}> $id"), "$title $id");
        // Brackets need nothing between them and what they hold.
        assert_eq!(without("$*(id <@{a:1}>)"), "$*(id)");
        assert_eq!(without("$*(id<@{a:1}>)"), "$*(id)");
        assert_eq!(without("{<a:1> b:2}"), "{b:2}");
        assert_eq!(without("{ <a:1> b:2 }"), "{ b:2 }");
        assert_eq!(without("{ a:1 <b:2> }"), "{ a:1 }");
        assert_eq!(without("{<a:1>}"), "{}");
    }

    /// `source` without the entries written between `<` and `>`, deleted in the order given.
    fn without_all(marked: &str, order: &[usize]) -> String {
        let source = marked.replace(['<', '>'], "");
        let mut entries = Vec::new();
        let mut offset = 0;
        let mut start = 0;
        for c in marked.chars() {
            match c {
                '<' => start = offset,
                '>' => entries.push((start, offset)),
                c => offset += c.len_utf8(),
            }
        }
        let mut set = edits(&source);
        for index in order {
            let (start, end) = entries[*index];
            set.delete_entry(start, end);
        }
        set.apply().unwrap()
    }

    #[test]
    fn entries_side_by_side_go_as_one() {
        // Each would take the whitespace between them, so they'd overlap.
        for order in [[0, 1], [1, 0]] {
            assert_eq!(without_all("<a:1> <b:2> c:3", &order), "c:3");
            assert_eq!(without_all("#t <a:1> <b:2> c:3", &order), "#t c:3");
            assert_eq!(without_all("#t <a:1> <b:2>", &order), "#t");
            assert_eq!(without_all("<a:1>\n<b:2>\nc:3", &order), "c:3");
            assert_eq!(
                without_all("#t\n  <a:1>\n  <b:2>\n  c:3", &order),
                "#t\n  c:3"
            );
            assert_eq!(without_all("#t\n  <a:1> <b:2>\n  c:3", &order), "#t\n  c:3");
            assert_eq!(without_all("{<a:1> <b:2> c:3}", &order), "{c:3}");
            assert_eq!(without_all("{c:3 <a:1> <b:2>}", &order), "{c:3}");
        }
        // A comment between them stays.
        assert_eq!(
            without_all("#t\n  <a:1> // one\n  <b:2>\n  c:3", &[0, 1]),
            "#t\n  // one\n  c:3"
        );
        // So do entries apart from one another.
        assert_eq!(without_all("<a:1> c:3 <b:2>", &[1, 0]), "c:3");
        assert_eq!(without_all("<a:1> <b:2> c:3 <d:4>", &[1, 2, 0]), "c:3");
    }

    #[test]
    fn what_edits_touch_and_remove_is_known() {
        let mut set = EditSet::new(Some(Section::Prelude), "@a = 1\n@b = 2\n@c = 3");
        set.delete_entry(7, 13);
        set.replace(19, 20, "4");
        let span = |start, end| SourceSpan {
            section: Some(Section::Prelude),
            start,
            end,
        };
        assert_eq!(set.apply().unwrap(), "@a = 1\n@c = 4");
        assert!(set.removes(span(7, 13)));
        assert!(set.removes(span(8, 9)));
        assert!(!set.removes(span(0, 6)));
        assert!(!set.removes(span(14, 20)));
        assert!(set.touches(span(14, 20)));
        assert!(set.touches(span(19, 20)));
        assert!(!set.touches(span(14, 19)));
        assert!(!set.touches(span(0, 6)));
        // In another section's text.
        assert!(!set.touches(SourceSpan {
            section: None,
            start: 7,
            end: 13
        }));
    }
}
