//! Setting annotations: see [`Modification::SetQueryAnnotation`] and
//! [`Modification::SetColumnAnnotation`].
//!
//! [`Modification::SetQueryAnnotation`]: super::Modification::SetQueryAnnotation
//! [`Modification::SetColumnAnnotation`]: super::Modification::SetColumnAnnotation
//!
//! The trace of the code says where each column of the result comes from (its
//! [`ColumnOrigin`]s), which is where its annotation is, or goes. Once the edits are worked out,
//! the result is compiled, and has to be the same query with the annotations asked for.

use std::collections::HashMap;

use querydown_parser::ast::{
    AnnotationValue, ColumnGlob, ColumnSpec, ExprKind, Loc, PathPartKind, Query,
    ResultColumnStatement, Transformation,
};
use querydown_parser::{parse_display, print};

use crate::compiler::trace::{ColumnOrigin, SourceSpan};
use crate::Error;

use super::edits::EditSet;
use super::workspace::{Applied, Parsed, Workspace};
use super::{msg, Code};

/// What a query's annotation begins with.
const QUERY_ANNOTATION_PREFIX: &str = "\\\\\\";

/// What a column's annotation begins with.
const COLUMN_ANNOTATION_PREFIX: &str = "@";

/// What kind of code `code` is, for a message.
fn kind_of(code: Code) -> &'static str {
    match code {
        Code::Query(_) => "a query",
        Code::Definitions(_) => "definitions",
        Code::Conditions { .. } => "conditions",
        Code::Sorting { .. } => "sorting",
        Code::Display { .. } => "result columns",
    }
}

/// Checks that `annotation` can be written as an annotation of a query or of a column (`what`):
/// that it's an object, and that it's the value that its code is read as.
fn check_value(annotation: Option<&AnnotationValue>, what: &str) -> Result<(), Error> {
    let Some(value) = annotation else {
        return Ok(());
    };
    if !matches!(value, AnnotationValue::Object(_)) {
        return Err(msg::annotation_not_object(what));
    }
    let code = format!("$x {COLUMN_ANNOTATION_PREFIX}{}", print::annotation(value));
    let read =
        parse_display(&code)
            .ok()
            .and_then(|statements| match statements.into_iter().next() {
                Some(ResultColumnStatement::Spec(spec)) => spec.annotation,
                _ => None,
            });
    match read.as_ref() == Some(value) {
        true => Ok(()),
        false => Err(msg::annotation_unwritable()),
    }
}

/// Sets the annotation of the query that is the code of `ws`, or removes it.
pub(super) fn set_query_annotation<'a>(
    ws: &Workspace<'a>,
    annotation: Option<&AnnotationValue>,
) -> Result<Applied<'a>, Error> {
    let Parsed::Query(query) = &ws.parsed else {
        return Err(msg::no_query_annotation_here(kind_of(ws.code)));
    };
    check_value(annotation, "a query's annotation")?;
    let mut edits = ws.edits();
    let source = ws.code.text();
    let written = SourceSpan::of(query.annotation_loc).filter(|span| edits.holds(*span));
    match (annotation, written) {
        (Some(value), _) if query.annotation.as_ref() == Some(value) => {}
        (Some(value), Some(span)) => {
            let code = format!("{QUERY_ANNOTATION_PREFIX}{}", print::annotation(value));
            edits.replace(span.start, span.end, code);
        }
        // On a line of its own, after everything else: a comment may end the last line.
        (Some(value), None) => {
            let code = format!("\n{QUERY_ANNOTATION_PREFIX}{}", print::annotation(value));
            edits.insert(source.trim_end().len(), code);
        }
        (None, Some(span)) => edits.delete_entry(span.start, span.end),
        (None, None) => {}
    }
    check_result(ws, &edits, |expected| {
        expected.query_annotation = annotation.cloned();
    })?;
    Ok(Applied { edits })
}

/// Sets the annotation of the column at `column` of the result of the code of `ws`, or removes
/// it.
pub(super) fn set_column_annotation<'a>(
    ws: &Workspace<'a>,
    column: usize,
    annotation: Option<&AnnotationValue>,
) -> Result<Applied<'a>, Error> {
    if !matches!(ws.code, Code::Query(_) | Code::Display { .. }) {
        return Err(msg::no_columns_here(kind_of(ws.code)));
    }
    check_value(annotation, "a column's annotation")?;
    let Some(traced) = ws.trace.columns.get(column) else {
        return Err(msg::no_such_column(column, ws.trace.columns.len()));
    };
    let written = Written::of(&ws.parsed);
    // Whether a result column is added, to a query that has none.
    let mut adds_glob = false;
    let mut edits = ws.edits();
    for (member, origin) in traced.origins.iter().enumerate() {
        // A column of a union has an origin in each of its queries, and the annotation that
        // counts is that of the last query that has one. So the first query is given the
        // annotation, and the others lose theirs.
        let wanted = annotation.filter(|_| member == 0);
        match origin {
            ColumnOrigin::Spec {
                loc,
                annotation_loc,
            } => set_on_spec(&mut edits, &written, *loc, *annotation_loc, wanted)?,
            ColumnOrigin::Glob {
                statement_loc,
                glob_loc,
                specs_loc,
                column,
                adjustment,
            } => match (adjustment, wanted) {
                (Some((loc, annotation_loc)), Some(_)) => {
                    set_on_spec(&mut edits, &written, *loc, *annotation_loc, wanted)?
                }
                // A glob may have more than one adjustment for a column, and when the
                // annotation of one is gone, that of another counts. So they all go.
                (Some((loc, annotation_loc)), None) => {
                    let adjustments = SourceSpan::of(*statement_loc)
                        .and_then(|span| written.globs.get(&span))
                        .map(|glob| adjustments_of(ws, glob, column))
                        .unwrap_or_default();
                    match adjustments.is_empty() {
                        true => set_on_spec(&mut edits, &written, *loc, *annotation_loc, None)?,
                        false => {
                            for spec in adjustments {
                                set_on_spec(
                                    &mut edits,
                                    &written,
                                    spec.loc,
                                    spec.annotation_loc,
                                    None,
                                )?;
                            }
                        }
                    }
                }
                (None, Some(value)) => {
                    let adjustment = adjustment_for(column, value);
                    add_adjustment(&mut edits, *glob_loc, *specs_loc, &adjustment)?;
                }
                (None, None) => {}
            },
            ColumnOrigin::Implicit { column } => {
                if let Some(value) = wanted {
                    let glob = format!("$*({})", adjustment_for(column, value));
                    add_result_column(ws, &mut edits, member, &glob)?;
                    adds_glob = true;
                }
            }
        }
    }
    let checked = check_result(ws, &edits, |expected| {
        if let Some(expected) = expected.column_annotations.get_mut(column) {
            *expected = annotation.cloned();
        }
    });
    match checked {
        // A query that has no result columns doesn't always show what `$*` shows.
        Err(error) if adds_glob && error.kind == crate::ErrorKind::Modification => {
            Err(msg::implicit_columns_differ())
        }
        Err(error) => Err(error),
        Ok(()) => Ok(Applied { edits }),
    }
}

/// What's written in the result columns of the code.
#[derive(Default)]
struct Written<'p> {
    /// The annotations, each by where it's written.
    annotations: HashMap<SourceSpan, &'p AnnotationValue>,
    /// The globs, each by where its statement is written.
    globs: HashMap<SourceSpan, &'p ColumnGlob>,
}

impl<'p> Written<'p> {
    fn of(parsed: &'p Parsed) -> Self {
        let mut written = Written::default();
        match parsed {
            Parsed::Query(query) => written.add_query(query),
            Parsed::Section(section) => written.add_statements(&section.display),
            Parsed::Definitions(_) => {}
        }
        written
    }

    fn add_query(&mut self, query: &'p Query) {
        let stages = query.transformations.iter();
        let members = query.unions.iter().map(|member| &member.transformation);
        for transformation in stages.chain(members) {
            self.add_statements(&transformation.result_columns);
        }
    }

    fn add_statements(&mut self, statements: &'p [ResultColumnStatement]) {
        for statement in statements {
            match statement {
                ResultColumnStatement::Spec(spec) => self.add_spec(spec),
                ResultColumnStatement::Glob(glob) => {
                    glob.specs.iter().for_each(|spec| self.add_spec(spec));
                    if let Some(span) = SourceSpan::of(glob.statement_loc) {
                        self.globs.insert(span, glob);
                    }
                }
            }
        }
    }

    fn add_spec(&mut self, spec: &'p ColumnSpec) {
        if let (Some(span), Some(value)) = (SourceSpan::of(spec.annotation_loc), &spec.annotation) {
            self.annotations.insert(span, value);
        }
    }
}

/// The adjustments of `glob` for the column `column` of the table that it lists (which is named
/// as the table spells it).
fn adjustments_of<'p>(ws: &Workspace, glob: &'p ColumnGlob, column: &str) -> Vec<&'p ColumnSpec> {
    let names_column = |spec: &&ColumnSpec| match &spec.expr.kind {
        ExprKind::Path(parts) => match parts.as_slice() {
            [part] => match &part.kind {
                PathPartKind::Column(name) => ws.options().is_same_name(column, name),
                _ => false,
            },
            _ => false,
        },
        _ => false,
    };
    glob.specs.iter().filter(names_column).collect()
}

/// Where `loc` is in the code that `edits` are made to.
fn span_in(edits: &EditSet, loc: Loc) -> Result<SourceSpan, Error> {
    SourceSpan::of(loc)
        .filter(|span| edits.holds(*span))
        .ok_or_else(msg::annotation_not_applied)
}

/// The code of an annotation of a column.
fn annotation_code(value: &AnnotationValue) -> String {
    format!("{COLUMN_ANNOTATION_PREFIX}{}", print::annotation(value))
}

/// The adjustment of a glob that gives the column `column` the annotation `value`.
fn adjustment_for(column: &str, value: &AnnotationValue) -> String {
    format!("{} {}", print::identifier(column), annotation_code(value))
}

/// Sets (or removes) the annotation of the column spec written at `loc`, whose annotation is
/// written at `annotation_loc` (if it has one).
fn set_on_spec(
    edits: &mut EditSet,
    written: &Written,
    loc: Loc,
    annotation_loc: Loc,
    wanted: Option<&AnnotationValue>,
) -> Result<(), Error> {
    let spec = span_in(edits, loc)?;
    let existing = SourceSpan::of(annotation_loc);
    match (wanted, existing) {
        (Some(value), Some(span)) => {
            if written.annotations.get(&span) != Some(&value) {
                let span = span_in(edits, annotation_loc)?;
                edits.replace(span.start, span.end, annotation_code(value));
            }
        }
        // An annotation is the last thing in a spec.
        (Some(value), None) => edits.insert(spec.end, format!(" {}", annotation_code(value))),
        (None, Some(_)) => {
            let span = span_in(edits, annotation_loc)?;
            edits.delete_entry(span.start, span.end);
        }
        (None, None) => {}
    }
    Ok(())
}

/// Adds `adjustment` to the glob written at `glob_loc`, whose adjustments are written at
/// `specs_loc` (if it has any): after them, or as the first.
fn add_adjustment(
    edits: &mut EditSet,
    glob_loc: Loc,
    specs_loc: Loc,
    adjustment: &str,
) -> Result<(), Error> {
    if SourceSpan::of(specs_loc).is_none() {
        let glob = span_in(edits, glob_loc)?;
        edits.insert(glob.end, format!("({adjustment})"));
        return Ok(());
    }
    let specs = span_in(edits, specs_loc)?;
    // Before the closing parenthesis.
    let close = specs.end - 1;
    let inside = &edits.source()[specs.start + 1..close];
    let separated = inside.is_empty() || inside.ends_with(char::is_whitespace);
    let separator = if separated { "" } else { " " };
    edits.insert(close, format!("{separator}{adjustment}"));
    Ok(())
}

/// The offset after the last thing located by `locs`.
fn end_of(locs: impl IntoIterator<Item = Loc>) -> Option<usize> {
    locs.into_iter()
        .filter_map(SourceSpan::of)
        .map(|span| span.end)
        .max()
}

/// Where everything written in `transformation` is.
fn locs_of(transformation: &Transformation) -> Vec<Loc> {
    let mut locs: Vec<Loc> = Vec::new();
    locs.extend(transformation.conditions.entries.iter().map(|e| e.loc));
    for sort in &transformation.sorting {
        locs.push(sort.loc);
        locs.extend(sort.group_locs.iter().copied());
    }
    for statement in &transformation.result_columns {
        match statement {
            ResultColumnStatement::Spec(spec) => {
                locs.push(spec.loc);
                locs.extend(spec.group_locs.iter().copied());
            }
            ResultColumnStatement::Glob(glob) => {
                locs.push(glob.statement_loc);
                locs.extend(glob.group_locs.iter().copied());
            }
        }
    }
    locs
}

/// Adds `statement` on a line of its own, after everything that comes before `limit`: a comment
/// may end the last line.
fn add_on_new_line(edits: &mut EditSet, limit: usize, statement: &str) {
    let source = edits.source();
    let end = source[..limit].trim_end().len();
    let before = if end == 0 { "" } else { "\n" };
    // What comes next begins with the whitespace that was there, if there was any.
    let after = if end == limit && limit < source.len() {
        "\n"
    } else {
        ""
    };
    edits.insert(end, format!("{before}{statement}{after}"));
}

/// Adds the result column `statement` to the query of the union at `member` (or to the query,
/// if it has no union) of the last stage of the code: the stage has no result columns that show,
/// so there's nothing to add it to.
fn add_result_column(
    ws: &Workspace,
    edits: &mut EditSet,
    member: usize,
    statement: &str,
) -> Result<(), Error> {
    let source = edits.source();
    let query = match &ws.parsed {
        Parsed::Query(query) => query,
        // The result columns are the whole of the code, and it has none.
        Parsed::Section(_) => {
            add_on_new_line(edits, source.len(), statement);
            return Ok(());
        }
        Parsed::Definitions(_) => return Err(msg::annotation_not_applied()),
    };
    let stages = query.transformations.len();
    let (base_table_loc, transformation) = if stages > 1 {
        (Loc::NONE, query.transformations.last())
    } else if member == 0 {
        (query.base_table_loc, query.transformations.first())
    } else {
        let member = query
            .unions
            .get(member - 1)
            .ok_or_else(msg::annotation_not_applied)?;
        (member.base_table_loc, Some(&member.transformation))
    };
    let mut locs = vec![base_table_loc];
    locs.extend(transformation.map(locs_of).unwrap_or_default());
    match end_of(locs) {
        // Right after the last thing in the stage, and so before any comment that follows it.
        Some(end) => edits.insert(end, format!(" {statement}")),
        // The stage has nothing in it. It's the last stage, so it ends where the query's
        // annotation begins, or where the code ends.
        None => {
            let limit = SourceSpan::of(query.annotation_loc).map_or(source.len(), |s| s.start);
            add_on_new_line(edits, limit, statement);
        }
    }
    Ok(())
}

/// Checks that the code with `edits` made to it compiles to the query that the code compiles to
/// now, with the annotations that it has now but for what `change` changes.
fn check_result(
    ws: &Workspace,
    edits: &EditSet,
    change: impl FnOnce(&mut crate::CompileResult),
) -> Result<(), Error> {
    if edits.is_empty() {
        return Ok(());
    }
    let mut expected = ws.compile()?;
    change(&mut expected);
    let Ok(result) = ws.recompile(edits) else {
        return Err(msg::annotation_not_applied());
    };
    let same = result.sql == expected.sql
        && result.column_annotations == expected.column_annotations
        && result.query_annotation == expected.query_annotation;
    match same {
        true => Ok(()),
        false => Err(msg::annotation_not_applied()),
    }
}
