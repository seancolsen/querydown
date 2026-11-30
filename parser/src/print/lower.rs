//! Turns a syntax tree into the tokens that it's written as (a [`Doc`]).
//!
//! The tree records what a query means, not how it was written: it has no parentheses, and the
//! parser reads the same characters differently depending on where they stand. So this is where the
//! grammar is read backwards. For each node, it works out
//!
//! - whether it needs parentheses, from the precedence of what's around it ([`Level`]) and from
//!   what it would otherwise run into ([`Ctx::open`], [`entry_expr`], [`side`]);
//! - how a string and a column name are told apart where it stands ([`Mode`], [`Ctx::term`]); and
//! - the form that stands for what the parser desugars: a nesting group is written out flat, and
//!   the `,` shorthand as the `[ ]` that it stands for.
//!
//! The doc comment on each function names the grammar rule that it's the reverse of.

use crate::ast::*;
use crate::tokens::*;

use super::doc::{compact, Doc, Gap};
use super::literal::{self, Part};

/// How a bare word is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// As the name of a column. This is how it's read everywhere but on the right of a comparison.
    Columns,
    /// As a string. This is how it's read on the right-hand side of a comparison, however deep
    /// within it: in its parentheses, its condition sets, the arguments of its functions. It ends
    /// at the left-hand side of a comparison nested there, and in what a formatted string
    /// interpolates. (This is the parser's "string mode"; see `parser::expr::expr`.)
    Strings,
}

/// How tightly an expression holds together: the precedence of its outermost operator, from the
/// loosest to the tightest. An expression is parenthesized where a tighter one is called for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    /// A negation (`!a`) or a comparison (`a:b`). Neither can be an operand of anything but a `!`.
    Whole,
    /// `a+b`, `a-b`
    Sum,
    /// `a*b`, `a/b`
    Product,
    /// A function applied through a pipe: `a|f`, `a%f`, and an aggregate by itself, `%count`.
    Pipe,
    /// Anything self-contained: a literal, a path, a call `@@f(a)`, anything within brackets.
    Atom,
}

/// Where an expression stands, as far as that decides how it's written.
#[derive(Debug, Clone, Copy)]
struct Ctx {
    mode: Mode,
    /// Whether an expression that's nothing but a bare word is a search term here (a string), and
    /// not the name of a column: true of a condition by itself and of what a `!` negates. Elsewhere
    /// a word is a column, and a string has to be quoted. (Only [`Mode::Columns`] needs to know:
    /// in [`Mode::Strings`], a word is a string anyway.)
    term: bool,
    /// The loosest expression that can be written here without parentheses.
    level: Level,
    /// Whether an expression with no end of its own can be written here without parentheses. A case
    /// expression ends with its fallback value, which goes on for as far as it can, so in
    /// `(? a ~ 1 ~~ 2)+3` the parentheses keep the `+3` out of the fallback. This is false wherever
    /// an operator follows the expression.
    open: bool,
}

impl Ctx {
    /// A whole expression by itself: within parentheses, as an argument, after a `$` or a `\\`, as
    /// the value of a definition.
    fn whole(mode: Mode) -> Self {
        Ctx {
            mode,
            term: false,
            level: Level::Whole,
            open: true,
        }
    }

    /// A condition: an entry of a condition set, where a bare word is a search term.
    fn condition(mode: Mode) -> Self {
        Ctx {
            term: true,
            ..Ctx::whole(mode)
        }
    }

    /// An operand that an operator follows.
    fn operand(self, level: Level) -> Self {
        Ctx {
            term: false,
            level,
            open: false,
            ..self
        }
    }

    /// An operand that ends the expression it's in.
    fn last_operand(self, level: Level) -> Self {
        Ctx {
            term: false,
            level,
            ..self
        }
    }
}

fn level_of(expr: &Expr) -> Level {
    use ExprKind::*;
    match &expr.kind {
        Not(_) | Comparison(_) | FunctionArg(_) => Level::Whole,
        Sum(..) | Difference(..) => Level::Sum,
        Product(..) | Quotient(..) => Level::Product,
        Call(call) if call.syntax == CallSyntax::Piped => Level::Pipe,
        AnonymousFunctionCall(_) => Level::Pipe,
        _ => Level::Atom,
    }
}

// -------------------------------------------------------------------------------------------------
// Queries
// -------------------------------------------------------------------------------------------------

/// A whole query (`query`), or with `annotated` false, one within `#( )` (`query_body`).
pub(super) fn query(doc: &mut Doc, query: &Query, annotated: bool) {
    definitions(doc, &query.definitions);
    doc.gap(Gap::Statement);
    base_table(doc, &query.base_table);
    // The first stage applies to the base table. The queries of a union come before the stages
    // that apply to its result.
    let mut stages = query.transformations.iter();
    if let Some(first) = stages.next() {
        transformation(doc, first);
    }
    for member in &query.unions {
        doc.gap(Gap::Statement);
        doc.token(UNION_DELIMITER);
        doc.gap(Gap::Inner);
        base_table(doc, &member.base_table);
        transformation(doc, &member.transformation);
    }
    for stage in stages {
        doc.gap(Gap::Statement);
        doc.token(TRANSFORMATION_DELIMITER);
        transformation(doc, stage);
    }
    if let (true, Some(value)) = (annotated, &query.annotation) {
        doc.gap(Gap::Statement);
        doc.token(QUERY_ANNOTATION_PREFIX);
        annotation(doc, value);
    }
}

fn base_table(doc: &mut Doc, table: &TableName) {
    doc.token(format!("{TABLE_SIGIL}{}", literal::table_name(table)));
}

/// What applies to a base table, or to the stage before (`transformation`): each condition, sorting
/// entry, and result column, after a gap.
fn transformation(doc: &mut Doc, transformation: &Transformation) {
    doc.gap(Gap::Entry);
    conditions(doc, &transformation.conditions);
    doc.gap(Gap::Entry);
    sorting(doc, &transformation.sorting);
    doc.gap(Gap::Entry);
    result_columns(doc, &transformation.result_columns);
}

/// The conditions of a query (`conditions`): the entries of an `AND` condition set, without its
/// braces. Conditions joined by `OR` are written as the one condition that they amount to.
pub(super) fn conditions(doc: &mut Doc, conditions: &ConditionSet) {
    match conditions.conjunction {
        Conjunction::And => exprs(doc, &conditions.entries, Ctx::condition(Mode::Columns)),
        Conjunction::Or => condition_set(doc, conditions, Mode::Columns),
    }
}

// -------------------------------------------------------------------------------------------------
// Definitions
// -------------------------------------------------------------------------------------------------

/// The definitions before a base table (`definitions`). The tree keeps them by kind, and they're
/// written kind by kind, which is the order that the parser gives back.
pub(super) fn definitions(doc: &mut Doc, definitions: &Definitions) {
    for constant in &definitions.constants {
        doc.gap(Gap::Statement);
        doc.token(format!("{CONST_SIGIL}{}", constant.name));
        assign(doc);
        expr(doc, &constant.expr, Ctx::whole(Mode::Columns));
    }
    for function_def in &definitions.functions {
        doc.gap(Gap::Statement);
        doc.token(format!("{FUNCTION_SIGIL}{}", function_def.name));
        assign(doc);
        function(doc, &function_def.params, &function_def.body, Mode::Columns);
    }
    for comparison in &definitions.custom_comparisons {
        doc.gap(Gap::Statement);
        base_table(doc, &comparison.table);
        doc.token(PATH_SEPARATOR);
        doc.token(literal::identifier(&comparison.name));
        doc.token(operator(&comparison.operator));
        doc.token(format!("{CONST_SIGIL}{}", comparison.param));
        assign(doc);
        expr(doc, &comparison.body, Ctx::whole(Mode::Columns));
    }
    for column in &definitions.computed_columns {
        doc.gap(Gap::Statement);
        base_table(doc, &column.table);
        doc.token(PATH_SEPARATOR);
        doc.token(literal::identifier(&column.name));
        assign(doc);
        expr(doc, &column.expr, Ctx::whole(Mode::Columns));
    }
    for table in &definitions.tables {
        doc.gap(Gap::Statement);
        doc.token(format!("{TABLE_SIGIL}{}", literal::identifier(&table.name)));
        assign(doc);
        subquery(doc, &table.query);
    }
}

/// The ` = ` of a definition.
fn assign(doc: &mut Doc) {
    doc.gap(Gap::Inner);
    doc.token(DEFINITION_ASSIGN);
    doc.gap(Gap::Inner);
}

/// A query within `#( )` (`table_subquery`).
fn subquery(doc: &mut Doc, subquery: &Query) {
    doc.open(format!("{TABLE_SIGIL}{EXPR_PAREN_L}"));
    query(doc, subquery, false);
    doc.close(EXPR_PAREN_R);
}

/// A function without its name: its parameters, its arrow, and its body (`function_literal`), as in
/// a function definition, an anonymous function, and a function given as an argument.
fn function(doc: &mut Doc, params: &[String], body: &FunctionBody, mode: Mode) {
    for param in params {
        doc.token(format!("{CONST_SIGIL}{param}"));
        doc.gap(Gap::Entry);
    }
    doc.gap(Gap::Inner);
    doc.token(FUNCTION_ARROW);
    doc.gap(Gap::Inner);
    for assignment in &body.assignments {
        doc.token(format!("{CONST_SIGIL}{}", assignment.name));
        assign(doc);
        expr(doc, &assignment.expr, Ctx::whole(mode));
        doc.gap(Gap::Entry);
    }
    // The value of the last assignment comes right before the function's result.
    let follows_expr = !body.assignments.is_empty();
    entry_expr(doc, &body.expr, Ctx::whole(mode), follows_expr);
}

// -------------------------------------------------------------------------------------------------
// Sorting and result columns
// -------------------------------------------------------------------------------------------------

/// Standalone sorting entries (`sorting`), each written out in full: `\\project.name`, never the
/// group `\\project.( \\name )` that it may have been written in.
pub(super) fn sorting(doc: &mut Doc, sorting: &[SortExpr]) {
    for sort in sorting {
        doc.token(SORT_EXPR_PREFIX);
        expr(doc, &sort.expr, Ctx::whole(Mode::Columns));
        let flags = sort_flags(&sort.direction, &sort.nulls_sort);
        if !flags.is_empty() {
            doc.gap(Gap::Inner);
            doc.token(format!("{COLUMN_CONTROL_FLAGS_PREFIX}{flags}"));
        }
        doc.gap(Gap::Entry);
    }
}

/// The letters `d` (descending) and `n` (nulls first), for whichever of them applies.
fn sort_flags(direction: &SortDirection, nulls_sort: &NullsSort) -> String {
    let mut flags = String::new();
    if *direction == SortDirection::Desc {
        flags.push(COLUMN_CONTROL_FLAG_DESC);
    }
    if *nulls_sort == NullsSort::First {
        flags.push(COLUMN_CONTROL_FLAG_NULLS_FIRST);
    }
    flags
}

/// Result column statements (`result_columns`), each written out in full, never in a nesting group
/// (but see [`column_glob`]).
pub(super) fn result_columns(doc: &mut Doc, statements: &[ResultColumnStatement]) {
    for statement in statements {
        result_column(doc, statement);
        doc.gap(Gap::Entry);
    }
}

pub(super) fn result_column(doc: &mut Doc, statement: &ResultColumnStatement) {
    doc.token(COLUMN_SPEC_PREFIX);
    match statement {
        ResultColumnStatement::Spec(spec) => {
            column_spec(doc, spec, false);
        }
        ResultColumnStatement::Glob(glob) => column_glob(doc, glob),
    }
}

/// A column spec (`column_spec`): an expression, and then its alias, flags, and annotation. Returns
/// whether it ends with its expression, having none of the others.
///
/// `follows_expr` says whether it comes right after another spec that ends with its expression, as
/// one adjustment of a glob may come after another.
pub(super) fn column_spec(doc: &mut Doc, spec: &ColumnSpec, follows_expr: bool) -> bool {
    entry_expr(doc, &spec.expr, Ctx::whole(Mode::Columns), follows_expr);
    let mut ends_with_expr = true;
    if let Some(alias) = &spec.alias {
        doc.gap(Gap::Inner);
        doc.token(COLUMN_ALIAS_PREFIX);
        doc.gap(Gap::Inner);
        doc.token(literal::identifier(alias));
        ends_with_expr = false;
    }
    if let Some(flags) = column_flags(&spec.column_control) {
        doc.gap(Gap::Inner);
        doc.token(flags);
        ends_with_expr = false;
    }
    if let Some(value) = &spec.annotation {
        doc.gap(Gap::Inner);
        doc.token(CONST_SIGIL);
        annotation(doc, value);
        ends_with_expr = false;
    }
    ends_with_expr
}

/// The flags of a result column (`column_control`), e.g. `\s2dg1h`: sorting first, with its
/// position, direction, and nulls; then grouping, with its position; then partitioning and hiding.
/// (A number counts for the `s` or `g` before it, which is why each follows its own letter.)
fn column_flags(control: &ColumnControl) -> Option<String> {
    let mut flags = String::new();
    if let Some(sort) = &control.sort {
        flags.push(COLUMN_CONTROL_FLAG_SORT);
        if let Some(ordinal) = sort.ordinal {
            flags.push_str(&ordinal.to_string());
        }
        flags.push_str(&sort_flags(&sort.direction, &sort.nulls_sort));
    }
    if let Some(group) = &control.group {
        flags.push(COLUMN_CONTROL_FLAG_GROUP);
        if let Some(ordinal) = group.ordinal {
            flags.push_str(&ordinal.to_string());
        }
    }
    if control.is_partition_by {
        flags.push(COLUMN_CONTROL_FLAG_PARTITION);
    }
    if control.is_hidden {
        flags.push(COLUMN_CONTROL_FLAG_HIDE);
    }
    (!flags.is_empty()).then(|| format!("{COLUMN_CONTROL_FLAGS_PREFIX}{flags}"))
}

/// A glob (`column_glob`), after its `$`: `*`, `author.*`, or with adjustments, `*(id \h)`.
///
/// Written by itself, a glob can only follow a path to one record: columns and `>>tables`. Within a
/// nesting group, though, it takes the group's path before its own, which can be any path. So a
/// glob after any other kind of path is written in a group: `#comments.($*)`.
fn column_glob(doc: &mut Doc, glob: &ColumnGlob) {
    let to_one = |part: &PathPart| !matches!(part.kind, PathPartKind::TableWithMany(_));
    let grouped = !glob.head.iter().all(to_one);
    if grouped {
        path(doc, &glob.head, Mode::Columns);
        doc.token(PATH_SEPARATOR);
        doc.open(RESULT_COLUMNS_NESTING_BRACE_L);
        doc.token(COLUMN_SPEC_PREFIX);
    } else {
        for part in &glob.head {
            path_part(doc, part, Mode::Columns);
            doc.token(PATH_SEPARATOR);
        }
    }
    doc.token(COLUMN_GLOB);
    if !glob.specs.is_empty() {
        doc.open(COLUMN_GLOB_ADJUSTMENT_BRACE_L);
        let mut follows_expr = false;
        for spec in &glob.specs {
            follows_expr = column_spec(doc, spec, follows_expr);
            doc.gap(Gap::Entry);
        }
        doc.close(COLUMN_GLOB_ADJUSTMENT_BRACE_R);
    }
    if grouped {
        doc.close(RESULT_COLUMNS_NESTING_BRACE_R);
    }
}

// -------------------------------------------------------------------------------------------------
// Annotations
// -------------------------------------------------------------------------------------------------

/// A value in the annotation sub-language (`value`, in `parser::annotation`).
pub(super) fn annotation(doc: &mut Doc, value: &AnnotationValue) {
    match value {
        AnnotationValue::Null => doc.token(format!("{CONST_SIGIL}{LITERAL_NULL}")),
        AnnotationValue::Bool(true) => doc.token(format!("{CONST_SIGIL}{LITERAL_TRUE}")),
        AnnotationValue::Bool(false) => doc.token(format!("{CONST_SIGIL}{LITERAL_FALSE}")),
        AnnotationValue::Number(number) => doc.token(number.as_str()),
        AnnotationValue::String(text) => doc.token(literal::annotation_text(text)),
        AnnotationValue::Array(items) => {
            doc.open(CONDITION_SET_OR_BRACE_L);
            for item in items {
                annotation(doc, item);
                doc.gap(Gap::Entry);
            }
            doc.close(CONDITION_SET_OR_BRACE_R);
        }
        AnnotationValue::Object(entries) => {
            doc.open(CONDITION_SET_AND_BRACE_L);
            for (key, value) in entries {
                doc.token(literal::annotation_text(key));
                doc.token(ANNOTATION_KEY_VALUE_SEPARATOR);
                annotation(doc, value);
                doc.gap(Gap::Entry);
            }
            doc.close(CONDITION_SET_AND_BRACE_R);
        }
    }
}

// -------------------------------------------------------------------------------------------------
// Expressions
// -------------------------------------------------------------------------------------------------

/// An expression by itself, as after a `$` (`expr`).
pub(super) fn whole_expr(doc: &mut Doc, e: &Expr) {
    expr(doc, e, Ctx::whole(Mode::Columns));
}

/// An expression where it stands, within parentheses if it needs them there.
fn expr(doc: &mut Doc, e: &Expr, ctx: Ctx) {
    let is_case = matches!(e.kind, ExprKind::Case(_));
    if level_of(e) < ctx.level || (is_case && !ctx.open) {
        parenthesized(doc, e, ctx.mode);
    } else {
        bare(doc, e, ctx);
    }
}

/// An expression within parentheses (`parenthetical`), which can hold any expression.
fn parenthesized(doc: &mut Doc, e: &Expr, mode: Mode) {
    doc.open(EXPR_PAREN_L);
    bare(doc, e, Ctx::whole(mode));
    doc.close(EXPR_PAREN_R);
}

/// An expression that begins an entry of a list: one of several expressions that are written one
/// after another with only whitespace between them.
///
/// `follows_expr` says whether the entry before it ends with an expression. If so, this one mustn't
/// begin with anything that could carry that expression on: after `a:1`, a `-5` would make it
/// `a:1-5`, and a `%count` would make it `a:1%count`. Such an entry is parenthesized.
fn entry_expr(doc: &mut Doc, e: &Expr, ctx: Ctx, follows_expr: bool) {
    let mut entry = Doc::default();
    expr(&mut entry, e, ctx);
    let continues = |token: &str| {
        let mut chars = token.chars();
        match (chars.next(), chars.next()) {
            // A negative number, where a subtraction could be.
            (Some(EXPR_MINUS), Some(digit)) => digit.is_ascii_digit(),
            // An aggregate function by itself, where one could be applied. (A window function,
            // `%%( … )`, is told apart by the parser.)
            (Some(COMPOSITION_PIPE_AGGREGATE), Some(next)) => next != COMPOSITION_PIPE_AGGREGATE,
            _ => false,
        }
    };
    if follows_expr && entry.first_token().is_some_and(continues) {
        doc.open(EXPR_PAREN_L);
        doc.append(entry);
        doc.close(EXPR_PAREN_R);
    } else {
        doc.append(entry);
    }
}

/// A list of expressions with whitespace between them: conditions, or arguments.
fn exprs(doc: &mut Doc, entries: &[Expr], ctx: Ctx) {
    for (index, entry) in entries.iter().enumerate() {
        entry_expr(doc, entry, ctx, index > 0);
        doc.gap(Gap::Entry);
    }
}

/// An expression without parentheses of its own.
fn bare(doc: &mut Doc, e: &Expr, ctx: Ctx) {
    let mode = ctx.mode;
    match &e.kind {
        ExprKind::Number(number) => doc.token(number.as_str()),
        ExprKind::Date(date) => doc.token(literal::date(date)),
        ExprKind::Timestamp(timestamp) => doc.token(literal::timestamp(timestamp)),
        ExprKind::Duration(duration) => doc.token(literal::duration(duration)),
        ExprKind::String(text) => string(doc, text, ctx),
        ExprKind::FormatString(parts) => {
            let parts: Vec<Part> = parts.iter().map(format_string_part).collect();
            doc.token(literal::flagged_string(&parts));
        }
        ExprKind::Variable(name) => doc.token(format!("{CONST_SIGIL}{name}")),
        ExprKind::Path(parts) => match parts.as_slice() {
            [PathPart {
                kind: PathPartKind::Column(name),
                ..
            }] => column(doc, name, ctx),
            _ => path(doc, parts, mode),
        },
        ExprKind::ConditionSet(set) => condition_set(doc, set, mode),
        ExprKind::ScopedConditionSet(scoped) => {
            path(doc, &scoped.path, mode);
            // The condition set must touch the path. If the path ends with a table that has no
            // conditions of its own, they're written as none, `#comments{}{ … }`, or else the set
            // would be read as that table's conditions.
            if let Some(PathPartKind::TableWithMany(table)) = scoped.path.last().map(|p| &p.kind) {
                if table.condition_set == ConditionSet::default() {
                    doc.open(CONDITION_SET_AND_BRACE_L);
                    doc.close(CONDITION_SET_AND_BRACE_R);
                }
            }
            condition_set(doc, &scoped.condition_set, mode);
        }
        ExprKind::HasQuantity(has_quantity) => {
            doc.token(match has_quantity.quantity {
                Quantity::AtLeastOne => HAS_QUANTITY_AT_LEAST_ONE,
                Quantity::Zero => HAS_QUANTITY_ZERO,
            });
            path(doc, &has_quantity.path_parts, mode);
        }
        ExprKind::Case(case) => {
            doc.token(CASE_BEGIN);
            for (index, variant) in case.variants.iter().enumerate() {
                doc.gap(Gap::Inner);
                // A condition comes right after the value of the variant before it.
                entry_expr(doc, &variant.condition, Ctx::whole(mode), index > 0);
                doc.gap(Gap::Inner);
                doc.token(CASE_VARIANT_SEPARATOR);
                doc.gap(Gap::Inner);
                expr(doc, &variant.value, Ctx::whole(mode));
                doc.gap(Gap::Entry);
            }
            doc.gap(Gap::Entry);
            doc.token(CASE_FALLBACK);
            doc.gap(Gap::Inner);
            expr(doc, &case.fallback, Ctx::whole(mode));
        }
        ExprKind::Call(call) => self::call(doc, call, ctx),
        ExprKind::Product(a, b) => binary(doc, a, EXPR_TIMES, b, Level::Product, ctx),
        ExprKind::Quotient(a, b) => binary(doc, a, EXPR_DIVIDE, b, Level::Product, ctx),
        ExprKind::Sum(a, b) => binary(doc, a, EXPR_PLUS, b, Level::Sum, ctx),
        ExprKind::Difference(a, b) => binary(doc, a, EXPR_MINUS, b, Level::Sum, ctx),
        ExprKind::Comparison(comparison) => {
            side(doc, &comparison.left, Mode::Columns, false);
            doc.token(operator(&comparison.operator));
            side(doc, &comparison.right, Mode::Strings, ctx.open);
        }
        ExprKind::Not(negated) => {
            doc.token(NEGATE);
            // A bare word after a `!` is a search term, as it is when it's a condition by itself.
            let ctx = Ctx {
                term: true,
                level: Level::Whole,
                ..ctx
            };
            expr(doc, negated, ctx);
        }
        ExprKind::Window(window) => self::window(doc, window, mode),
        ExprKind::AnonymousFunctionCall(call) => {
            // `x|(@a => @a*2)(3)`: the first argument is piped in, and any others follow.
            let mut args = call.args.iter();
            if let Some(piped) = args.next() {
                expr(doc, piped, ctx.operand(Level::Pipe));
            }
            doc.token(COMPOSITION_PIPE_SCALAR);
            doc.open(EXPR_PAREN_L);
            function(doc, &call.params, &call.body, mode);
            doc.close(EXPR_PAREN_R);
            if !args.as_slice().is_empty() {
                arguments(doc, args.as_slice(), mode);
            }
        }
        ExprKind::FunctionArg(function_arg) => {
            function(doc, &function_arg.params, &function_arg.body, mode);
        }
        ExprKind::Subquery(query) => subquery(doc, query),
    }
}

/// A binary operation (`binary`), which groups to the left: `a-b-c` is `(a-b)-c`. So its left
/// operand may be as loose as it is, and its right operand must be tighter.
fn binary(doc: &mut Doc, left: &Expr, op: char, right: &Expr, level: Level, ctx: Ctx) {
    let tighter = match level {
        Level::Sum => Level::Product,
        _ => Level::Pipe,
    };
    expr(doc, left, ctx.operand(level));
    doc.token(op);
    expr(doc, right, ctx.last_operand(tighter));
}

/// A string, written as a bare word where one is read as a string and it can be one, and otherwise
/// as a string literal.
fn string(doc: &mut Doc, text: &str, ctx: Ctx) {
    match ctx.mode {
        // `comparison_rhs_value`: any name is a string.
        Mode::Strings if literal::is_identifier(text) => doc.token(text),
        // `bare_word`: only a word of ASCII letters and digits is, and only when nothing after it
        // makes it part of something longer.
        Mode::Columns if ctx.term && literal::is_bare_word(text) => {
            doc.bare_word(text, literal::string(text));
        }
        _ => doc.token(literal::string(text)),
    }
}

/// A reference to a column of the base table: a path of only its name. It's written within
/// backticks where the name alone would be read as a string.
fn column(doc: &mut Doc, name: &str, ctx: Ctx) {
    let reads_as_string = match ctx.mode {
        Mode::Strings => true,
        Mode::Columns => ctx.term && literal::is_bare_word(name),
    };
    doc.token(match reads_as_string {
        true => literal::quoted_identifier(name),
        false => literal::identifier(name),
    });
}

/// An interpolated expression is always read with bare words as columns (`flagged_string`).
fn format_string_part(part: &FormatStringPart) -> Part<'_> {
    match part {
        FormatStringPart::Text(text) => Part::Text(text),
        FormatStringPart::Expr(e) => {
            let mut code = Doc::default();
            expr(&mut code, e, Ctx::whole(Mode::Columns));
            Part::Code(compact(&code))
        }
    }
}

/// A path (`path`): its parts, with a `.` between them.
fn path(doc: &mut Doc, parts: &[PathPart], mode: Mode) {
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            doc.token(PATH_SEPARATOR);
        }
        path_part(doc, part, mode);
    }
}

fn path_part(doc: &mut Doc, part: &PathPart, mode: Mode) {
    match &part.kind {
        PathPartKind::Column(name) => doc.token(literal::identifier(name)),
        PathPartKind::TableWithOne(table) => doc.token(format!(
            "{PATH_TO_TABLE_WITH_ONE_PREFIX}{}",
            literal::table_name(table)
        )),
        PathPartKind::TableWithMany(table) => {
            base_table(doc, &table.table);
            if let Some(column) = &table.linking_column {
                doc.open(TABLE_WITH_MANY_COLUMN_BRACE_L);
                doc.token(literal::identifier(column));
                doc.close(TABLE_WITH_MANY_COLUMN_BRACE_R);
            }
            // `#comments{}` is the same as `#comments`, but `#comments[]` isn't.
            if table.condition_set != ConditionSet::default() {
                condition_set(doc, &table.condition_set, mode);
            }
        }
    }
}

/// A condition set within its braces (`condition_set`): `{ }` for `AND`, `[ ]` for `OR`. The `,`
/// shorthand for `OR` is written this way too.
fn condition_set(doc: &mut Doc, set: &ConditionSet, mode: Mode) {
    set_of(doc, set, Ctx::condition(mode));
}

fn set_of(doc: &mut Doc, set: &ConditionSet, entry: Ctx) {
    let (open, close) = match set.conjunction {
        Conjunction::And => (CONDITION_SET_AND_BRACE_L, CONDITION_SET_AND_BRACE_R),
        Conjunction::Or => (CONDITION_SET_OR_BRACE_L, CONDITION_SET_OR_BRACE_R),
    };
    doc.open(open);
    exprs(doc, &set.entries, entry);
    doc.close(close);
}

/// One side of a comparison (`left_comparison_side`, `right_comparison_side`). Bare words are read
/// as columns on the left and as strings on the right, whatever the comparison itself is within.
///
/// A side that begins with a `{` or `[` is read as an expansion, there and then. So any other
/// expression that begins with one, like `([a b])|f`, is parenthesized.
fn side(doc: &mut Doc, side: &ComparisonSide, mode: Mode, open: bool) {
    let begins_with_set = |doc: &Doc| {
        let is_set =
            |token: &str| token.starts_with([CONDITION_SET_AND_BRACE_L, CONDITION_SET_OR_BRACE_L]);
        doc.first_token().is_some_and(is_set)
    };
    let whole = Ctx::whole(mode);
    match side {
        ComparisonSide::Expr(e) => {
            let ctx = Ctx {
                level: Level::Sum,
                open,
                ..whole
            };
            let mut written = Doc::default();
            expr(&mut written, e, ctx);
            match begins_with_set(&written) {
                true => parenthesized(doc, e, mode),
                false => doc.append(written),
            }
        }
        // The entries of an expansion are values to compare, not conditions.
        ComparisonSide::Expansion(set) => set_of(doc, set, whole),
        // (`range`) Each bound is an atom.
        ComparisonSide::Range(range) => {
            let lower_ctx = whole.operand(Level::Atom);
            let mut lower = Doc::default();
            expr(&mut lower, &range.lower.expr, lower_ctx);
            match begins_with_set(&lower) {
                true => parenthesized(doc, &range.lower.expr, mode),
                false => doc.append(lower),
            }
            if range.lower.exclusivity == Exclusivity::Exclusive {
                doc.token(COMPARISON_RANGE_BOUND_EXCLUSIVE);
            }
            doc.token(COMPARISON_RANGE_BOUND_SEPARATOR);
            if range.upper.exclusivity == Exclusivity::Exclusive {
                doc.token(COMPARISON_RANGE_BOUND_EXCLUSIVE);
            }
            let upper_ctx = Ctx {
                level: Level::Atom,
                open,
                ..whole
            };
            expr(doc, &range.upper.expr, upper_ctx);
        }
    }
}

/// A comparison operator (`operator`, in `parser::expr::comparison`).
fn operator(operator: &Operator) -> String {
    match operator {
        Operator::Eq => COMPARE_EQ_CASE_SENSITIVE.to_string(),
        Operator::EqCi => COMPARE_EQ.to_string(),
        Operator::Gt => COMPARE_GT.to_string(),
        Operator::Gte => COMPARE_GTE.to_string(),
        Operator::Lt => COMPARE_LT.to_string(),
        Operator::Lte => COMPARE_LTE.to_string(),
        Operator::Like => COMPARE_LIKE.to_string(),
        Operator::Match => COMPARE_MATCH.to_string(),
        Operator::RegexMatch(flags) => {
            let mut letters = String::new();
            for (set, letter) in [
                (flags.case_sensitive, REGEX_FLAG_CASE_SENSITIVE),
                (flags.multiline, REGEX_FLAG_MULTILINE),
                (flags.dot_all, REGEX_FLAG_DOT_ALL),
            ] {
                if set {
                    letters.push(letter);
                }
            }
            match letters.is_empty() {
                true => COMPARE_REGEX.to_string(),
                // `:\cm~`: the flags go between the `:` and the `~`.
                false => {
                    let tilde = &COMPARE_REGEX[COMPARE_MATCH.len()..];
                    format!("{COMPARE_MATCH}{REGEX_FLAGS_PREFIX}{letters}{tilde}")
                }
            }
        }
    }
}

/// A function call: `@@f(a b)` (`function_call`), `a|f(b)`, `a%f(b)`, or `%f` (`pipe`).
fn call(doc: &mut Doc, call: &Call, ctx: Ctx) {
    let mode = ctx.mode;
    let name = &call.name;
    let (piped, args) = match (&call.syntax, call.args.split_first()) {
        (CallSyntax::Piped, Some((piped, args))) => (Some(piped), args),
        _ => (None, &call.args[..]),
    };
    match (&call.dimension, piped) {
        (FunctionDimension::Aggregate, _) if call.syntax == CallSyntax::Piped => {
            if let Some(piped) = piped {
                expr(doc, piped, ctx.operand(Level::Pipe));
            }
            doc.token(format!("{COMPOSITION_PIPE_AGGREGATE}{name}"));
            aggregate_parentheses(doc, args, &call.order_by, mode);
        }
        (FunctionDimension::Scalar, Some(piped)) => {
            expr(doc, piped, ctx.operand(Level::Pipe));
            doc.token(format!("{COMPOSITION_PIPE_SCALAR}{name}"));
            if !args.is_empty() {
                arguments(doc, args, mode);
            }
        }
        // A call with `@@`, whose parentheses are required. (Also how a call that the parser never
        // produces is written: a scalar function piped nothing, or a standalone aggregate.)
        _ => {
            doc.token(format!("{FUNCTION_SIGIL}{name}"));
            arguments(doc, args, mode);
        }
    }
}

/// The arguments of a scalar function, in their parentheses (`call_argument`): values, and
/// functions written without parentheses of their own, `@e => @e:>0`.
fn arguments(doc: &mut Doc, args: &[Expr], mode: Mode) {
    doc.open(COMPOSITION_ARGUMENT_BRACE_L);
    for (index, arg) in args.iter().enumerate() {
        let before_function = matches!(
            args.get(index + 1).map(|next| &next.kind),
            Some(ExprKind::FunctionArg(_))
        );
        match &arg.kind {
            // A variable right before a function would be read as a parameter of it.
            ExprKind::Variable(_) if before_function => parenthesized(doc, arg, mode),
            _ => entry_expr(doc, arg, Ctx::whole(mode), index > 0),
        }
        doc.gap(Gap::Entry);
    }
    doc.close(COMPOSITION_ARGUMENT_BRACE_R);
}

/// The parentheses after an aggregate function (`aggregate_parens`), which hold its value arguments
/// and then its sorting entries. They're left out when they'd be empty.
fn aggregate_parentheses(doc: &mut Doc, args: &[Expr], order_by: &[AggregateSortExpr], mode: Mode) {
    if args.is_empty() && order_by.is_empty() {
        return;
    }
    doc.open(COMPOSITION_ARGUMENT_BRACE_L);
    exprs(doc, args, Ctx::whole(mode));
    for sort in order_by {
        doc.gap(Gap::Entry);
        let flags = sort_flags(&sort.direction, &sort.nulls_sort);
        match &sort.key {
            // `\s`, `\sd`: sorted by the value that's aggregated.
            AggregateSortKey::Value => doc.token(format!(
                "{COLUMN_CONTROL_FLAGS_PREFIX}{COLUMN_CONTROL_FLAG_SORT}{flags}"
            )),
            // `\\name \d`: sorted by another expression.
            AggregateSortKey::Expr(e) => {
                doc.token(SORT_EXPR_PREFIX);
                expr(doc, e, Ctx::whole(mode));
                if !flags.is_empty() {
                    doc.gap(Gap::Inner);
                    doc.token(format!("{COLUMN_CONTROL_FLAGS_PREFIX}{flags}"));
                }
            }
        }
    }
    doc.close(COMPOSITION_ARGUMENT_BRACE_R);
}

/// A window function (`window`): `%%(account\p date\sd)%sum(amount)`. Each entry of the window has
/// its flag, `\p` for an expression to partition by (which is what an entry without a flag is too)
/// or `\s` for one to order by, directly after it.
fn window(doc: &mut Doc, window: &WindowFn, mode: Mode) {
    doc.token(WINDOW_DEFINITION_PREFIX);
    doc.open(WINDOW_DEFINITION_BRACE_L);
    for partition in &window.partition_by {
        expr(doc, partition, Ctx::whole(mode));
        doc.token(format!(
            "{COLUMN_CONTROL_FLAGS_PREFIX}{COLUMN_CONTROL_FLAG_PARTITION}"
        ));
        doc.gap(Gap::Entry);
    }
    for sort in &window.order_by {
        expr(doc, &sort.expr, Ctx::whole(mode));
        let flags = sort_flags(&sort.direction, &sort.nulls_sort);
        doc.token(format!(
            "{COLUMN_CONTROL_FLAGS_PREFIX}{COLUMN_CONTROL_FLAG_SORT}{flags}"
        ));
        doc.gap(Gap::Entry);
    }
    doc.close(WINDOW_DEFINITION_BRACE_R);
    doc.token(format!("{COMPOSITION_PIPE_AGGREGATE}{}", window.function));
    if !window.args.is_empty() {
        doc.open(COMPOSITION_ARGUMENT_BRACE_L);
        exprs(doc, &window.args, Ctx::whole(mode));
        doc.close(COMPOSITION_ARGUMENT_BRACE_R);
    }
}
