//! The messages of the errors about a modification that can't be made
//! ([`ErrorKind::Modification`](crate::ErrorKind::Modification)), each as an [`Error`] without a
//! location.

use crate::Error;

pub fn empty_name() -> Error {
    Error::modification("The new name is empty.")
}

pub fn name_with_backtick(name: &str) -> Error {
    Error::modification(format!(
        "The new name, {name:?}, has a backtick in it, so it can't be written in Querydown."
    ))
}

/// `kind` is "constant" or "function".
pub fn name_not_plain(kind: &str, name: &str) -> Error {
    Error::modification(format!(
        "`{name}` can't be the name of a {kind}, which is a letter or an underscore followed by \
         letters, digits, and underscores."
    ))
}

pub fn current_schema_has_no_name() -> Error {
    Error::modification("The current schema has no name in Querydown, so it can't be renamed.")
}

pub fn current_schema_not_removable() -> Error {
    Error::modification("The current schema has no name in Querydown, so it can't be removed.")
}

/// For these, `what` is what's being removed, or what goes along with it, as
/// [`Workspace::describe`](super::workspace::Workspace::describe) says: "the column
/// `issues.title`".
pub fn base_table_removed(what: &str) -> Error {
    Error::modification(format!(
        "The query can't do without {what}, which is its base table."
    ))
}

/// `column` is the code of the result column that would go.
pub fn last_column_removed(what: &str, column: &str) -> Error {
    Error::modification(format!(
        "The query can't do without {what}: `{column}` refers to it, and is the last of its \
         query's result columns. (A query without result columns shows every column of its \
         table.)"
    ))
}

/// `code` is the code that refers to what's removed.
pub fn not_removable(what: &str, code: &str) -> Error {
    Error::modification(format!(
        "The code can't do without {what}: `{code}` refers to it, and isn't a part of the code \
         that can be taken out."
    ))
}

pub fn still_refers(what: &str, code: &str) -> Error {
    Error::modification(format!(
        "After the change, `{code}` would still refer to {what}. (This is a bug in Querydown.)"
    ))
}

pub fn removal_unsettled() -> Error {
    Error::modification(
        "The code can't be adapted to the removal: what it no longer compiles without keeps \
         changing. (This is a bug in Querydown.)",
    )
}

/// `what` says what has the name already: "the schema `/sales`", "another column of the table
/// `issues`", and so on.
pub fn name_taken(name: &str, what: &str) -> Error {
    Error::modification(format!(
        "The name `{name}` is taken: it's the name of {what}."
    ))
}

/// A definition can't be given the name of something that it would take the place of.
pub fn name_hides(name: &str, what: &str) -> Error {
    Error::modification(format!(
        "The name `{name}` is taken: it's the name of {what}, which the definition would take the \
         place of."
    ))
}

pub fn builtin_constant(name: &str) -> Error {
    Error::modification(format!(
        "The name `{name}` is taken: `@{name}` is a built-in constant."
    ))
}

pub fn schema_unusable(reason: &Error) -> Error {
    Error::modification(format!(
        "The database's schema wouldn't be valid after the change: {}",
        reason.message
    ))
}

/// The code that a modification produced doesn't parse.
pub fn modified_code_is_invalid(reason: &Error) -> Error {
    Error::modification(format!(
        "The code can't be modified: the result would not be valid Querydown. ({}) This is a bug \
         in Querydown.",
        reason.message
    ))
}

pub fn unreadable_reference(text: &str) -> Error {
    Error::modification(format!(
        "The code can't be modified: the name to change wasn't found in `{text}`. (This is a bug \
         in Querydown.)"
    ))
}

/// `what` is "The code" or "The prelude".
pub fn no_longer_compiles(what: &str, reason: &Error) -> Error {
    let mut error = Error::modification(format!(
        "{what} wouldn't compile after the change: {}",
        reason.message
    ));
    if let Some(hint) = &reason.hint {
        error = error.with_hint(hint.clone());
    }
    error
}

/// For these, `subject` is the code that refers to something (within backticks), or "the code"
/// when it isn't written anywhere, and `verb` is "refer to" for a name, or "use" for what the
/// code depends on without naming it.
pub fn refers_elsewhere(subject: &str, verb: &str, after: &str, before: &str) -> Error {
    Error::modification(format!(
        "After the change, {subject} would {verb} {after} instead of {before}."
    ))
}

pub fn refers_no_longer(subject: &str, verb: &str, before: &str) -> Error {
    Error::modification(format!(
        "After the change, {subject} would no longer {verb} {before}."
    ))
}

pub fn refers_newly(subject: &str, verb: &str, after: &str) -> Error {
    Error::modification(format!(
        "After the change, {subject} would {verb} {after}, which it doesn't now."
    ))
}

pub fn meaning_changes() -> Error {
    Error::modification("After the change, the code would not mean what it does now.")
}

pub fn column_changes(index: usize) -> Error {
    Error::modification(format!(
        "After the change, column {} of the result would not be what it is now.",
        index + 1
    ))
}

pub fn definition_breaks(definition: &str, reason: &Error) -> Error {
    Error::modification(format!(
        "After the change, {definition} would have an error: {}",
        reason.message
    ))
}

/// `what` is "a query's annotation" or "a column's annotation".
pub fn annotation_not_object(what: &str) -> Error {
    Error::modification(format!(
        "The value of {what} must be an object, like `{{width:100}}`."
    ))
}

pub fn no_query_annotation_here(kind: &str) -> Error {
    Error::modification(format!(
        "Only a whole query has an annotation of its own, and this code is {kind}."
    ))
}

pub fn no_columns_here(kind: &str) -> Error {
    Error::modification(format!(
        "Only a whole query, or its result columns, has columns to annotate, and this code is \
         {kind}."
    ))
}

pub fn no_such_column(index: usize, count: usize) -> Error {
    let columns = match count {
        1 => "1 column".to_string(),
        count => format!("{count} columns"),
    };
    Error::modification(format!(
        "The result has {columns}, so there is no column {index} to annotate (the first is \
         column 0)."
    ))
}

pub fn annotation_unwritable() -> Error {
    Error::modification(
        "The annotation can't be written in Querydown: text within it can't hold both kinds of \
         quote (`\"` and `'`), and a number has only digits, with a `-` before them or a `.` \
         among them.",
    )
}

pub fn annotation_not_applied() -> Error {
    Error::modification(
        "The annotation can't be set here without changing the query in some other way. (This is \
         a bug in Querydown.)",
    )
}

pub fn implicit_columns_differ() -> Error {
    Error::modification(
        "The column can't be annotated, because the query has no result columns: it shows the \
         columns of its table as they are, and giving it result columns to annotate (`$*`) would \
         have it show other columns, such as the computed columns that take the place of some. \
         Write the query's result columns out to annotate them.",
    )
}
