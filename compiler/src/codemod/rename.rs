//! Renaming what code refers to: see [`Modification::Rename`].
//!
//! The trace of the code says where each name of the target is written (see
//! [`crate::compiler::trace`] for what's at each reference). Each is replaced with the new name,
//! and so is the name in the definition itself, when a definition written in the code is renamed.
//! Then the result is traced in the world as it is after the rename, and has to mean what the code
//! did (see [`Workspace::check_same_meaning`]).

use std::collections::HashSet;
use std::ops::Range;

use querydown_parser::ast::TableName;
use querydown_parser::print;

use crate::compiler::trace::{DefinitionKind, RefTarget, SourceSpan};
use crate::compiler::{is_builtin_constant, is_builtin_scalar_function};
use crate::schema::edit::SchemaEdit;
use crate::Error;

use super::edits::EditSet;
use super::workspace::{Applied, BaseTable, Subject, Workspace, World};
use super::{msg, Modification, Target};

/// Renames what `target` names to `name`, in the code of `ws`. `modification` is the whole
/// modification, which is made to the prelude too, to check the result.
pub(super) fn rename<'a>(
    ws: &Workspace<'a>,
    modification: &Modification,
    target: &Target,
    name: &str,
) -> Result<Applied<'a>, Error> {
    if matches!(target, Target::Schema { schema } if schema.is_empty()) {
        return Err(msg::current_schema_has_no_name());
    }
    let Some(subject) = ws.subject(target) else {
        return Ok(ws.unchanged());
    };
    let renaming = Renaming::new(ws, subject, name);
    renaming.check_name()?;
    if renaming.old == name {
        return Ok(ws.unchanged());
    }
    renaming.check_collisions()?;
    let mut world = ws.world_after(modification, renaming.schema_edit())?;
    world.base_table = renaming.base_table_after(&world);

    // A new name is written without backticks, if it can be. But a name that's a plain word is
    // read as text where it stands alone as a condition, which the name it replaces may not have
    // been (`is_open` is a column, and `open` is a search term). Then the code no longer means
    // the same, and the name is written within backticks instead: first only where it was
    // misread, and if that isn't enough, everywhere.
    let mut result = renaming.attempt(&world, &Quoting::AsNeeded);
    if renaming.is_named_like_a_column() && print::identifier(name) == name {
        if let Err(Failure { misread, .. }) = &result {
            if !misread.is_empty() {
                let misread = misread.clone();
                result = renaming.attempt(&world, &Quoting::At(misread));
            }
        }
        if result.is_err() {
            result = renaming.attempt(&world, &Quoting::Always);
        }
    }
    match result {
        Ok(edits) => Ok(Applied { edits }),
        Err(failure) => Err(failure.error),
    }
}

/// How a new name is written where it's a name that can be within backticks.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Quoting {
    /// Within backticks if it needs them, or if the name it replaces had them.
    AsNeeded,
    /// Likewise, and within backticks at these places in the code, too.
    At(HashSet<SourceSpan>),
    /// Within backticks.
    Always,
}

/// Why an attempt at renaming didn't work out.
struct Failure {
    error: Error,
    /// Where the new name is written in the code but isn't read as the name of what's renamed
    /// (given by where the old name is).
    misread: HashSet<SourceSpan>,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Failure {
            error,
            misread: HashSet::new(),
        }
    }
}

struct Renaming<'w, 'a> {
    ws: &'w Workspace<'a>,
    subject: Subject,
    /// The new name.
    name: &'w str,
    /// The name as it is: the last name of a schema, or the name of a table, a column, or a
    /// definition.
    old: String,
}

impl<'w, 'a> Renaming<'w, 'a> {
    fn new(ws: &'w Workspace<'a>, subject: Subject, name: &'w str) -> Self {
        let schema = ws.schema();
        let old = match &subject {
            Subject::Schema(path) => path.last().cloned().unwrap_or_default(),
            Subject::Table(id) => schema.tables[id].name.clone(),
            Subject::Column(table, column) => schema
                .column(*table, *column)
                .map(|column| column.name.clone())
                .unwrap_or_default(),
            Subject::Definition(index) => ws.definitions[*index].name.clone(),
        };
        Renaming {
            ws,
            subject,
            name,
            old,
        }
    }

    /// The kind of definition that's being renamed, if it's one.
    fn definition_kind(&self) -> Option<DefinitionKind> {
        match self.subject {
            Subject::Definition(index) => Some(self.ws.definitions[index].kind),
            _ => None,
        }
    }

    /// Whether the name can be written within backticks. (The name of a constant or a function
    /// can't.)
    fn can_quote(&self) -> bool {
        !matches!(
            self.definition_kind(),
            Some(DefinitionKind::Constant | DefinitionKind::Function)
        )
    }

    /// Checks that the new name can be written.
    fn check_name(&self) -> Result<(), Error> {
        if self.name.is_empty() {
            return Err(msg::empty_name());
        }
        if self.can_quote() {
            return match self.name.contains('`') {
                true => Err(msg::name_with_backtick(self.name)),
                false => Ok(()),
            };
        }
        if print::identifier(self.name) != self.name {
            let kind = match self.definition_kind() {
                Some(DefinitionKind::Function) => "function",
                _ => "constant",
            };
            return Err(msg::name_not_plain(kind, self.name));
        }
        Ok(())
    }

    /// Checks that the new name isn't taken already: by something of the same kind in the same
    /// place, or — for a definition — by what the definition would take the place of under that
    /// name.
    ///
    /// (Whether the new name of something of the database is taken by a definition, which would
    /// then take its place, depends on whether the code uses it, so that's left to the check of
    /// the result.)
    fn check_collisions(&self) -> Result<(), Error> {
        let ws = self.ws;
        let options = ws.options();
        let schema = ws.schema();
        let name = self.name;
        let same = |other: &str| options.is_same_name(other, name);
        match &self.subject {
            Subject::Schema(path) => {
                let parent = &path[..path.len() - 1];
                let taken = schema.namespace.schema(parent).is_some_and(|namespace| {
                    namespace
                        .schemas
                        .keys()
                        .any(|other| *other != self.old && same(other))
                });
                match taken {
                    true => Err(msg::name_taken(name, "another schema")),
                    false => Ok(()),
                }
            }
            Subject::Table(id) => {
                let table = &schema.tables[id];
                let taken = schema
                    .namespace
                    .schema(&table.schema)
                    .is_some_and(|namespace| {
                        namespace
                            .tables
                            .iter()
                            .any(|(other, other_id)| other_id != id && same(other))
                    });
                match taken {
                    true => Err(msg::name_taken(name, "another table of the schema")),
                    false => Ok(()),
                }
            }
            Subject::Column(table_id, column_id) => {
                let table = &schema.tables[table_id];
                let taken = table
                    .columns
                    .values()
                    .any(|other| other.id != *column_id && same(&other.name));
                match taken {
                    true => Err(msg::name_taken(
                        name,
                        &format!("another column of the table `{}`", table.written_name()),
                    )),
                    false => Ok(()),
                }
            }
            Subject::Definition(index) => self.check_definition_collisions(*index),
        }
    }

    fn check_definition_collisions(&self, index: usize) -> Result<(), Error> {
        let ws = self.ws;
        let options = ws.options();
        let schema = ws.schema();
        let name = self.name;
        let definition = &ws.definitions[index];
        let kind = definition.kind;
        // The names of constants and functions are matched exactly.
        let same = |other: &str| match kind {
            DefinitionKind::Constant | DefinitionKind::Function => other == name,
            _ => options.is_same_name(other, name),
        };
        // Another definition of the same kind (in the prelude or in the code) that has the name.
        // Those that this one replaces are renamed along with it.
        let replaced = ws.replaced_by(index);
        let other = ws.definitions.iter().enumerate().find(|(i, other)| {
            *i != index
                && !replaced.contains(i)
                && other.kind == kind
                && other.table == definition.table
                && same(&other.name)
        });
        let table = definition.table.map(|id| &schema.tables[&id]);
        let on_table = table.map_or(String::new(), |table| {
            format!(" of the table `{}`", table.written_name())
        });
        if let Some((_, other)) = other {
            let what = match kind {
                DefinitionKind::Constant => "another constant".to_string(),
                DefinitionKind::Function => "another function".to_string(),
                DefinitionKind::ComputedColumn => format!("another computed column{on_table}"),
                DefinitionKind::CustomComparison => {
                    format!("another custom comparison{on_table}")
                }
                DefinitionKind::TableDefinition => "another user-defined table".to_string(),
            };
            let error = msg::name_taken(name, &what);
            return Err(ws.located(error, SourceSpan::of(other.name_loc)));
        }
        // What the definition would take the place of, which it doesn't take the place of now.
        match kind {
            DefinitionKind::Constant => {
                if is_builtin_constant(name) {
                    return Err(msg::builtin_constant(name));
                }
            }
            DefinitionKind::Function => {
                if is_builtin_scalar_function(name) {
                    return Err(msg::name_hides(name, "a built-in function"));
                }
            }
            DefinitionKind::ComputedColumn | DefinitionKind::CustomComparison => {
                if let Some(table) = table {
                    let hidden = schema.find_column(options, table, name);
                    let hidden_now = schema.find_column(options, table, &self.old);
                    let is_new = match (hidden, hidden_now) {
                        (Some(hidden), Some(now)) => hidden.id != now.id,
                        (hidden, _) => hidden.is_some(),
                    };
                    if is_new {
                        let what = format!("a column{on_table}");
                        return Err(msg::name_hides(name, &what));
                    }
                }
            }
            DefinitionKind::TableDefinition => {
                let hidden = schema.find_table(options, &TableName::new(name));
                let hidden_now = schema.find_table(options, &TableName::new(self.old.as_str()));
                let is_new = match (hidden, hidden_now) {
                    (Some(hidden), Some(now)) => hidden.id != now.id,
                    (hidden, _) => hidden.is_some(),
                };
                if is_new {
                    return Err(msg::name_hides(name, "a table of the database"));
                }
            }
        }
        Ok(())
    }

    /// The change that the rename is to the database, if it's one.
    fn schema_edit(&self) -> Option<SchemaEdit<'_>> {
        let schema = self.ws.schema();
        let name = self.name;
        match &self.subject {
            Subject::Schema(path) => Some(SchemaEdit::RenameSchema { schema: path, name }),
            Subject::Table(id) => {
                let table = &schema.tables[id];
                Some(SchemaEdit::RenameTable {
                    schema: &table.schema,
                    table: &table.name,
                    name,
                })
            }
            Subject::Column(table_id, _) => {
                let table = &schema.tables[table_id];
                Some(SchemaEdit::RenameColumn {
                    schema: &table.schema,
                    table: &table.name,
                    column: &self.old,
                    name,
                })
            }
            Subject::Definition(_) => None,
        }
    }

    /// The name that the base table of a section has in `world`, if it has another there than
    /// the one the section was given with. The base table isn't written in the section's code,
    /// so no edit renames it.
    fn base_table_after(&self, world: &World) -> Option<TableName> {
        match self.ws.base_table()? {
            // A rename keeps every table's id.
            BaseTable::Real(id) => {
                let table = world.schema.as_ref()?.tables.get(&id)?;
                Some(table.qualified_name())
            }
            BaseTable::Defined(index) => match self.subject {
                Subject::Definition(renamed) if renamed == index => Some(TableName::new(self.name)),
                _ => None,
            },
        }
    }

    /// The new name, as it's written in place of `old_text`, which is within the reference at
    /// `at` (or is the name in a definition, where a name can only be a name).
    fn written(&self, old_text: &str, quoting: &Quoting, at: Option<SourceSpan>) -> String {
        if !self.can_quote() {
            return self.name.to_owned();
        }
        let quoted = match quoting {
            Quoting::AsNeeded => false,
            Quoting::At(spans) => at.is_some_and(|span| spans.contains(&span)),
            Quoting::Always => at.is_some(),
        };
        match quoted || old_text.starts_with('`') {
            true => print::quoted_identifier(self.name),
            false => print::identifier(self.name),
        }
    }

    /// Whether what's being renamed is named where a plain word may be read as text instead: a
    /// column, a computed column, or a custom comparison.
    fn is_named_like_a_column(&self) -> bool {
        match self.subject {
            Subject::Column(..) => true,
            Subject::Definition(_) => matches!(
                self.definition_kind(),
                Some(DefinitionKind::ComputedColumn | DefinitionKind::CustomComparison)
            ),
            Subject::Schema(_) | Subject::Table(_) => false,
        }
    }

    /// Whether a reference to `target` is one to what's being renamed, where that's something
    /// that's named like a column.
    fn names_it_like_a_column(&self, target: RefTarget) -> bool {
        match (&self.subject, target) {
            (Subject::Column(table, column), RefTarget::Column(t, c)) => {
                (*table, *column) == (t, c)
            }
            (Subject::Definition(index), RefTarget::Definition(id)) => {
                self.ws.definitions[*index].id == id
                    && matches!(
                        id.kind,
                        DefinitionKind::ComputedColumn | DefinitionKind::CustomComparison
                    )
            }
            _ => false,
        }
    }

    /// The edits that rename every reference to the subject in the code, and the subject itself,
    /// if it's a definition written in the code.
    fn edits(&self, quoting: &Quoting) -> Result<EditSet<'a>, Error> {
        let ws = self.ws;
        let schema = ws.schema();
        let mut edits = ws.edits();
        for reference in &ws.trace.references {
            // An implicit reference isn't located at a name of what it refers to, and what's
            // in the prelude isn't the code's to change.
            let Some(span) = reference.span().filter(|span| edits.holds(*span)) else {
                continue;
            };
            if reference.implicit {
                continue;
            }
            let text = edits.text(span);
            let whole = || Some(0..text.len());
            let range = match (&self.subject, reference.target) {
                // The table is in the schema (or in one within it), so its name is written
                // with the schema's.
                (Subject::Schema(path), RefTarget::Table(id))
                    if schema.tables[&id].schema.starts_with(path) =>
                {
                    let names = schema.tables[&id].schema.len() + 1;
                    table_name_part(text, names, path.len() - 1)
                }
                (Subject::Table(table), RefTarget::Table(id)) if *table == id => {
                    let names = schema.tables[&id].schema.len() + 1;
                    table_name_part(text, names, names - 1)
                }
                (Subject::Column(table, column), RefTarget::Column(t, c))
                    if (*table, *column) == (t, c) =>
                {
                    whole()
                }
                (Subject::Definition(index), RefTarget::Definition(id))
                    if ws.definitions[*index].id == id =>
                {
                    match id.kind {
                        DefinitionKind::Constant => variable_name(text, &self.old),
                        DefinitionKind::Function => function_name(text, &self.old),
                        DefinitionKind::ComputedColumn | DefinitionKind::CustomComparison => {
                            whole()
                        }
                        DefinitionKind::TableDefinition => table_name_part(text, 1, 0),
                    }
                }
                _ => continue,
            };
            let Some(range) = range else {
                return Err(msg::unreadable_reference(text).at(reference.loc));
            };
            let new = self.written(&text[range.clone()], quoting, Some(span));
            edits.replace(span.start + range.start, span.start + range.end, new);
        }
        if let Subject::Definition(index) = self.subject {
            // The definitions that this one replaces keep its name, so that they stay replaced.
            let mut renamed = ws.replaced_by(index);
            renamed.push(index);
            for index in renamed {
                let span = SourceSpan::of(ws.definitions[index].name_loc);
                if let Some(span) = span.filter(|span| edits.holds(*span)) {
                    // Where a name is defined, it can only be a name.
                    let new = self.written(edits.text(span), quoting, None);
                    edits.replace(span.start, span.end, new);
                }
            }
        }
        Ok(edits)
    }

    /// Works out the edits, with the new name written as `quoting` says, and checks that the
    /// code they give compiles in `world` and means what the code means now.
    fn attempt(&self, world: &World, quoting: &Quoting) -> Result<EditSet<'a>, Failure> {
        let ws = self.ws;
        let edits = self.edits(quoting)?;
        let retraced = ws.retrace(world, &edits)?;
        let after = retraced
            .trace
            .map_err(|error| ws.compile_failure(error, world, &edits))?;
        if let Err(error) = ws.check_same_meaning(world, &edits, &after) {
            // Where the code named what's renamed, and no longer does.
            let misread = ws
                .lost_references(world, &edits, &after)
                .into_iter()
                .filter(|reference| {
                    !reference.implicit && self.names_it_like_a_column(reference.target)
                })
                .filter_map(|reference| reference.span())
                .filter(|span| edits.holds(*span))
                .collect();
            return Err(Failure { error, misread });
        }
        Ok(edits)
    }
}

/// Where one of the names is in the name of a table as it's written, with its `#`: for
/// `#/sales/orders`, which has two names, that's `sales` (name 0) or `orders` (name 1). A name
/// that's within backticks is given with them. `None` if `text` isn't a table's name of `names`
/// names.
fn table_name_part(text: &str, names: usize, index: usize) -> Option<Range<usize>> {
    let mut position = text.strip_prefix('#').map(|_| 1)?;
    let qualified = text[position..].starts_with('/');
    let mut parts = Vec::new();
    loop {
        if qualified {
            position += text[position..].strip_prefix('/').map(|_| 1)?;
        }
        let rest = &text[position..];
        let length = match rest.strip_prefix('`') {
            // A name within backticks has no backtick in it, and may have a `/`.
            Some(inner) => inner.find('`')? + 2,
            None => rest.find('/').unwrap_or(rest.len()),
        };
        if length == 0 {
            return None;
        }
        parts.push(position..position + length);
        position += length;
        if position == text.len() {
            break;
        }
        if !qualified {
            return None;
        }
    }
    (parts.len() == names).then(|| parts.swap_remove(index))
}

/// The offset after the whitespace and the comments that begin `text` at `position`.
pub(super) fn skip_padding(text: &str, mut position: usize) -> usize {
    loop {
        let rest = &text[position..];
        if let Some(c) = rest.chars().next().filter(|c| c.is_whitespace()) {
            position += c.len_utf8();
        } else if rest.starts_with("//") {
            position += rest.find('\n').unwrap_or(rest.len());
        } else if rest.starts_with("/*") {
            // Block comments nest.
            let mut depth = 0usize;
            let mut length = 0;
            while let Some(c) = rest[length..].chars().next() {
                if rest[length..].starts_with("/*") {
                    depth += 1;
                    length += 2;
                } else if rest[length..].starts_with("*/") {
                    depth -= 1;
                    length += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    length += c.len_utf8();
                }
            }
            position += length;
        } else {
            return position;
        }
    }
}

/// Where the name is in the text of a reference to the constant `name`: `@name`, perhaps within
/// parentheses (which belong to the location of the expression they're around).
fn variable_name(text: &str, name: &str) -> Option<Range<usize>> {
    let mut position = skip_padding(text, 0);
    while text[position..].starts_with('(') {
        position = skip_padding(text, position + 1);
    }
    let rest = text[position..].strip_prefix('@')?;
    let start = position + 1;
    let ends = rest
        .strip_prefix(name)?
        .chars()
        .next()
        .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
    ends.then(|| start..start + name.len())
}

/// Where the name is in the text of a call of the function `name`: at its end, after the sigil
/// (`|name`, `@@name`).
fn function_name(text: &str, name: &str) -> Option<Range<usize>> {
    let start = text.len().checked_sub(name.len())?;
    (text.is_char_boundary(start) && &text[start..] == name && start > 0).then(|| start..text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(text: &str, names: usize, index: usize) -> Option<&str> {
        table_name_part(text, names, index).map(|range| &text[range])
    }

    #[test]
    fn the_names_of_a_table_are_found_as_written() {
        assert_eq!(part("#issues", 1, 0), Some("issues"));
        assert_eq!(part("#`open issues`", 1, 0), Some("`open issues`"));
        assert_eq!(part("#/sales/orders", 2, 0), Some("sales"));
        assert_eq!(part("#/sales/orders", 2, 1), Some("orders"));
        assert_eq!(part("#/`a/b`/main/`order lines`", 3, 0), Some("`a/b`"));
        assert_eq!(part("#/`a/b`/main/`order lines`", 3, 1), Some("main"));
        assert_eq!(
            part("#/`a/b`/main/`order lines`", 3, 2),
            Some("`order lines`")
        );
        // Not the name of a table, or not of so many names.
        assert_eq!(part("issues", 1, 0), None);
        assert_eq!(part("#issues", 2, 0), None);
        assert_eq!(part("#/sales/orders", 1, 0), None);
        assert_eq!(part("#issues/2", 1, 0), None);
        assert_eq!(part("#", 1, 0), None);
        assert_eq!(part("#`issues", 1, 0), None);
    }

    #[test]
    fn the_name_of_a_constant_is_found_within_parentheses_and_comments() {
        let name = |text: &'static str| variable_name(text, "cutoff").map(|range| &text[range]);
        assert_eq!(variable_name("@cutoff", "cutoff"), Some(1..7));
        assert_eq!(variable_name("( @cutoff )", "cutoff"), Some(3..9));
        assert_eq!(
            variable_name(
                "(( // not @cutoff\n /* nor /* @cutoff */ */ @cutoff ))",
                "cutoff"
            ),
            Some(44..50)
        );
        assert_eq!(name("(@cutoff)"), Some("cutoff"));
        // Another constant.
        assert_eq!(variable_name("@cutoff_date", "cutoff"), None);
        assert_eq!(variable_name("cutoff", "cutoff"), None);
    }

    #[test]
    fn the_name_of_a_function_ends_its_call() {
        assert_eq!(function_name("|shout", "shout"), Some(1..6));
        assert_eq!(function_name("| /* loudly */ shout", "shout"), Some(15..20));
        assert_eq!(function_name("@@shout", "shout"), Some(2..7));
        assert_eq!(function_name("|whisper", "shout"), None);
        assert_eq!(function_name("shout", "shout"), None);
    }
}
