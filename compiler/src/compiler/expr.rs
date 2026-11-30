use querydown_parser::ast::*;

use crate::{
    errors::msg,
    schema::{
        chain::Chain,
        links::{Link, LinkToOne},
        Table, ValueType,
    },
    sql::expr::build::*,
    sql::tree::{CtePurpose, SqlExpr},
    Error,
};

use super::{
    comparisons::{convert_comparison, is_literal_value},
    constants::{
        DEFAULT_TEXT_SEARCH_COMPARISON_NAME, VAR_FALSE, VAR_INFINITY, VAR_NOW, VAR_NULL, VAR_TRUE,
    },
    functions::{convert_anonymous_function_call, convert_call},
    paths::{clarify_path, clarify_record_path, ClarifiedPathTail},
    scope::{Env, Expansion, Scope},
    temporal::{now_operand, reconcile, TemporalZone},
    trace::{DefinitionKind, RefTarget},
    typing::infer_type,
};

/// Convert a Querydown expression to an SQL expression.
///
/// An error that arises while converting the expression and isn't otherwise located (by something
/// more specific within it) is located at the expression.
pub fn convert_expr(expr: Expr, scope: &mut Scope) -> Result<SqlExpr, Error> {
    let loc = expr.loc;
    convert_expr_kind(expr.kind, loc, scope).map_err(|err| err.or_at(loc))
}

fn convert_expr_kind(kind: ExprKind, loc: Loc, scope: &mut Scope) -> Result<SqlExpr, Error> {
    match kind {
        ExprKind::Number(n) => Ok(SqlExpr::atom(n)),
        ExprKind::Date(d) => Ok(SqlExpr::atom(scope.options.dialect.date(&d))),
        ExprKind::Timestamp(t) => Ok(SqlExpr::atom(scope.options.dialect.timestamp(&t))),
        ExprKind::Duration(d) => Ok(SqlExpr::atom(scope.options.dialect.duration(&d))),
        ExprKind::String(s) => Ok(SqlExpr::atom(scope.options.dialect.quote_string(&s))),
        ExprKind::FormatString(parts) => convert_format_string(parts, scope),
        ExprKind::Variable(v) => convert_variable(&v, loc, scope),
        ExprKind::Path(p) => convert_path(p, scope),
        ExprKind::ConditionSet(cs) => convert_condition_set(cs, scope),
        ExprKind::ScopedConditionSet(s) => convert_scoped_condition_set(s, scope),
        ExprKind::HasQuantity(h) => convert_has_quantity(h, loc, scope),
        ExprKind::Case(c) => convert_case(c, scope),
        ExprKind::Call(c) => convert_call(c, scope),
        ExprKind::Product(a, b) => Ok(math::multiply(
            convert_expr(*a, scope)?,
            convert_expr(*b, scope)?,
        )),
        ExprKind::Quotient(a, b) => Ok(math::divide(
            convert_expr(*a, scope)?,
            convert_expr(*b, scope)?,
        )),
        ExprKind::Sum(a, b) => Ok(math::add(
            convert_expr(*a, scope)?,
            convert_expr(*b, scope)?,
        )),
        ExprKind::Difference(a, b) => {
            // Subtracting two temporal values whose zone-ness differs (e.g. `@now` minus a naive
            // `timestamp` column) needs reconciling for dialects that can't mix the two.
            let left_zone = TemporalZone::of(&infer_type(&a, scope));
            let right_zone = TemporalZone::of(&infer_type(&b, scope));
            let left = convert_expr(*a, scope)?;
            let right = convert_expr(*b, scope)?;
            let (left, right) = reconcile(
                (left, left_zone),
                (right, right_zone),
                scope.options.dialect.as_ref(),
            );
            Ok(math::subtract(left, right))
        }
        ExprKind::Comparison(c) => convert_comparison(*c, scope),
        ExprKind::Not(e) => {
            // `!` negates a condition. A literal value isn't one (negating it would be a type
            // error in SQL), and the likeliest cause is a `!` meant for a whole comparison, as in
            // `status:[open !closed]`.
            if is_literal_value(&scope.see_through_variables(&e)) {
                return Err(msg::negated_value());
            }
            Ok(cond::not_true(convert_expr(*e, scope)?))
        }
        ExprKind::Window(w) => super::window::convert_window(w, scope),
        ExprKind::AnonymousFunctionCall(c) => convert_anonymous_function_call(*c, scope),
        ExprKind::Subquery(q) => super::convert_subquery(*q, scope),
        // A function is a value only to the functions that apply it, which never compile it as
        // one.
        ExprKind::FunctionArg(_) => Err(msg::function_arg_not_accepted()),
    }
}

/// Compiles a format string (`^f"Hello {username}!"`) to SQL `concat`, which converts each
/// interpolated value to text and treats a NULL as empty text.
fn convert_format_string(
    parts: Vec<FormatStringPart>,
    scope: &mut Scope,
) -> Result<SqlExpr, Error> {
    let args = parts
        .into_iter()
        .map(|part| match part {
            FormatStringPart::Text(text) => {
                Ok(SqlExpr::atom(scope.options.dialect.quote_string(&text)))
            }
            FormatStringPart::Expr(expr) => convert_expr(expr, scope),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(strings::concat(args))
}

/// Compiles the variable named `variable` (without its `@`), which is written at `loc`.
fn convert_variable(variable: &str, loc: Loc, scope: &mut Scope) -> Result<SqlExpr, Error> {
    let sql = match variable {
        VAR_NOW => now_operand(scope.options.dialect.as_ref()).0,
        VAR_INFINITY => value::infinity(),
        VAR_TRUE => value::true_(),
        VAR_FALSE => value::false_(),
        VAR_NULL => value::null(),
        // A user-defined variable (constant or function parameter): inline its bound expression,
        // which means what it meant where it was written.
        name => {
            return match scope.lookup_variable(name) {
                Some(binding) => {
                    scope.record_variable(loc, &binding);
                    scope.convert_binding(name, &binding)
                }
                None => Err(msg::unknown_variable(name)),
            };
        }
    };
    Ok(SqlExpr::atom(sql.to_string()))
}

fn convert_path(parts: Vec<PathPart>, scope: &mut Scope) -> Result<SqlExpr, Error> {
    let prefixed_parts = scope.prefixed(&parts);
    // If the path names a computed column, substitute its definition, evaluated relative to the
    // table that hosts it (the head of the path).
    if let Some((head_parts, expr, expansion)) = resolve_computed_column(&prefixed_parts, scope)? {
        let _guard = scope.enter_expansion(expansion)?;
        return convert_definition(expr, head_parts, scope);
    }
    let clarified_path = clarify_path(prefixed_parts, scope)?;
    match (clarified_path.head, clarified_path.tail) {
        (None, None) => Ok(SqlExpr::empty()),
        (None, Some(ClarifiedPathTail::Column(column_name))) => {
            let table_name = scope.get_base_alias().to_owned();
            Ok(scope.table_column_expr(&table_name, &column_name))
        }
        (Some(chain_to_one), None) => {
            let (truncated_chain_to_one_opt, last_link) = chain_to_one.with_last_link_broken_off();
            let table_name = match truncated_chain_to_one_opt {
                Some(truncated_chain_to_one) => scope.join_chain_to_one(&truncated_chain_to_one),
                None => scope.get_base_alias().to_owned(),
            };
            let column_reference = last_link.get_start();
            let column_name = scope.schema.get_referenced_column_name(&column_reference);
            Ok(scope.table_column_expr(&table_name, &column_name))
        }
        (Some(chain_to_one), Some(ClarifiedPathTail::Column(column_name))) => {
            let table_name = scope.join_chain_to_one(&chain_to_one);
            Ok(scope.table_column_expr(&table_name, &column_name))
        }
        (_, Some(ClarifiedPathTail::ChainToMany((_, Some(column_name), _)))) => Err(
            msg::path_to_many_with_column_name_and_no_agg_fn(&column_name),
        ),
        (head, Some(ClarifiedPathTail::ChainToMany((chain_to_many, None, _)))) => {
            scope.join_chain_to_many(&head, chain_to_many, None, CtePurpose::AggregateValue)
        }
    }
}

/// If `parts` names a computed column, returns the head of the path (the parts that lead to the
/// table hosting the computed column) together with the computed column's expression and the
/// [`Expansion`] identifying it (with which to guard its expansion against cycles). A computed column
/// takes the place of a real column of the same name.
pub(super) fn resolve_computed_column(
    parts: &[PathPart],
    scope: &Scope,
) -> Result<Option<(Vec<PathPart>, Expr, Expansion)>, Error> {
    // Only a trailing plain column can name a computed column.
    let Some((
        PathPart {
            kind: PathPartKind::Column(name),
            loc,
        },
        head_parts,
    )) = parts.split_last()
    else {
        return Ok(None);
    };
    // Determine the table hosting the computed column. Only the base table (empty head) or a single
    // related record reachable via the head can host one.
    let table = if head_parts.is_empty() {
        scope.get_base_table()
    } else {
        let clarified = clarify_path(head_parts.to_vec(), scope)?;
        match (clarified.head, clarified.tail) {
            (Some(chain_to_one), None) => scope
                .schema
                .tables
                .get(&chain_to_one.get_ending_table_id())
                .unwrap(),
            _ => return Ok(None),
        }
    };
    // A computed column takes the place of a real column of the same name.
    scope.record_computed_column(*loc, table.id, name);
    Ok(scope.get_computed_column(table.id, name).map(|expr| {
        let expansion = Expansion::ComputedColumn {
            table_id: table.id,
            table: table.written_name(),
            column: name.clone(),
        };
        (head_parts.to_vec(), expr.clone(), expansion)
    }))
}

/// Converts an expression with `path_prefix` temporarily set, restoring the previous prefix
/// afterward (which, unlike [`Scope::with_path_prefix`], supports nesting).
pub(super) fn convert_expr_with_path_prefix(
    expr: Expr,
    path_prefix: Vec<PathPart>,
    scope: &mut Scope,
) -> Result<SqlExpr, Error> {
    let saved = std::mem::replace(&mut scope.path_prefix, path_prefix);
    let result = convert_expr(expr, scope);
    scope.path_prefix = saved;
    result
}

/// Converts the expression of a definition (a computed column's, or a custom comparison's body),
/// evaluated relative to the table that hosts it, which `path_prefix` leads to. A definition sees
/// the constants, but none of the variables of wherever it's used — except those in `env`, when
/// given (a custom comparison's parameter).
pub(super) fn convert_definition(
    expr: Expr,
    path_prefix: Vec<PathPart>,
    scope: &mut Scope,
) -> Result<SqlExpr, Error> {
    let env = scope.globals();
    convert_definition_with_env(expr, path_prefix, env, scope)
}

pub(super) fn convert_definition_with_env(
    expr: Expr,
    path_prefix: Vec<PathPart>,
    env: Env,
    scope: &mut Scope,
) -> Result<SqlExpr, Error> {
    // The definition isn't within whichever scoped condition set it's used in.
    let saved_loc = std::mem::replace(&mut scope.scoped_path_loc, Loc::NONE);
    let result = scope.with_env(env, |scope| {
        convert_expr_with_path_prefix(expr, path_prefix, scope)
    });
    scope.scoped_path_loc = saved_loc;
    result
}

/// Compiles a scoped condition set (`issue{title:dashboard}`) by evaluating its condition set with
/// the scope's path prefix extended by the scoped path. Every entry — a comparison, a bare default
/// text search, a nested scope, and so on — is then compiled exactly as it would be at the top level
/// of the related table, because path resolution ([`convert_path`]) and default text search
/// ([`convert_default_text_search`]) both consult that prefix.
///
/// The prefix is *extended* rather than replaced so that nested scopes compose:
/// `issue{project{name:x}}` scopes `name:x` to `issue.project`.
fn convert_scoped_condition_set(
    scoped: ScopedConditionSet,
    scope: &mut Scope,
) -> Result<SqlExpr, Error> {
    let extended_prefix = scope.prefixed(&scoped.path);
    let path_loc = match (scoped.path.first(), scoped.path.last()) {
        (Some(first), Some(last)) => first.loc.to(last.loc),
        _ => Loc::NONE,
    };
    let condition_set = ExprKind::ConditionSet(scoped.condition_set).into();
    let saved_loc = std::mem::replace(&mut scope.scoped_path_loc, path_loc);
    let result = convert_expr_with_path_prefix(condition_set, extended_prefix, scope);
    scope.scoped_path_loc = saved_loc;
    result
}

pub fn convert_condition_set(
    condition_set: ConditionSet,
    scope: &mut Scope,
) -> Result<SqlExpr, Error> {
    let conditions = condition_set
        .entries
        .into_iter()
        .map(|entry| convert_condition_set_entry(entry, scope))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(cmp::condition_set(conditions, &condition_set.conjunction))
}

/// Compiles a single boolean condition-set entry.
///
/// A bare string standing alone as a boolean condition is a default text search term. The parser
/// produces this for an unquoted bare word as well as a quoted string (see the `condition_entry`
/// parser). A format string is a search term too, for the text it produces. A backtick-quoted
/// identifier remains an `ExprKind::Path` and so is treated as an
/// ordinary column reference here.
///
/// A `!`-prefixed search term (`!backend`) arrives as an `ExprKind::Not` wrapping the string. The `Not`
/// layers are peeled recursively so the search interpretation still reaches the inner term (and
/// repeated negation like `!!backend` works). Every other entry — including `Not` of a non-search
/// expression such as a negated column or condition set — falls through to `convert_expr` unchanged.
///
/// A variable bound to a string (e.g. a constant, `@term = "backend"`) is a search term too, since
/// a variable stands for whatever it's bound to. Any other literal value — a number, a date, a
/// timestamp, or a duration — isn't a condition at all, and is reported as an error rather than handed to the
/// database to reject.
fn convert_condition_set_entry(entry: Expr, scope: &mut Scope) -> Result<SqlExpr, Error> {
    let loc = entry.loc;
    let form = match &entry.kind {
        ExprKind::Variable(_) => Some(scope.see_through_variables(&entry)),
        _ => None,
    };
    let literal_kind = match form.as_ref().map_or(&entry.kind, |form| &form.kind) {
        ExprKind::Number(_) => Some("number"),
        ExprKind::Date(_) => Some("date"),
        ExprKind::Timestamp(_) => Some("timestamp"),
        ExprKind::Duration(_) => Some("duration"),
        _ => None,
    };
    if let Some(literal_kind) = literal_kind {
        return Err(msg::literal_as_condition(literal_kind).at(loc));
    }
    let is_search_term =
        |kind: &ExprKind| matches!(kind, ExprKind::String(_) | ExprKind::FormatString(_));
    match entry.kind {
        kind if is_search_term(&kind) => convert_default_text_search(kind, loc, scope),
        // The variable itself is the term, so that it's compiled in its own context.
        kind @ ExprKind::Variable(_) if form.is_some_and(|form| is_search_term(&form.kind)) => {
            convert_default_text_search(kind, loc, scope)
        }
        ExprKind::Not(inner) => Ok(cond::not_true(convert_condition_set_entry(*inner, scope)?)),
        kind => convert_expr(Expr::new(kind, loc), scope),
    }
    .map_err(|err| err.or_at(loc))
}

/// Compiles a default text search for `term` (a string, a format string, or a variable bound to
/// one) against the scope's current table — the base table, or,
/// when a [scoped condition set](convert_scoped_condition_set) is being compiled, the related table
/// the scope points at. If that table has a `__querydown_default_text_search` custom comparison
/// defined, that comparison configures the search. Otherwise the search is an `OR` across all of the
/// table's text-like columns, each matched against `term` with the type-aware match operator
/// (case-insensitive "contains").
///
/// The search lands on the scoped table's columns (e.g. `issue{dashboard}` searches `issue.title`,
/// `issue.description`, …). Those are the table's real columns, even where a computed column or a
/// custom comparison takes the place of one of them, since the search isn't written in terms of
/// their names.
///
/// The expressions synthesized for the search are all located at the search term, `loc`.
fn convert_default_text_search(
    term: ExprKind,
    loc: Loc,
    scope: &mut Scope,
) -> Result<SqlExpr, Error> {
    let term = Expr::new(term, loc);
    let (table, chain_to_table) = get_prefix_table(scope)?;
    let table_id = table.id;
    let table_name = table.written_name();

    // A custom comparison with the reserved name lets the schema author configure the search. It
    // flows back through the ordinary comparison machinery, which applies the scope's
    // `path_prefix`.
    if scope
        .get_custom_comparison(table_id, DEFAULT_TEXT_SEARCH_COMPARISON_NAME)
        .is_some()
    {
        // The comparison's name isn't written at the search term.
        scope
            .recorder()
            .synthesize(loc, DefinitionKind::CustomComparison);
        let name = DEFAULT_TEXT_SEARCH_COMPARISON_NAME.to_string();
        let path = vec![PathPart::new(PathPartKind::Column(name), loc)];
        let comparison = Comparison {
            left: ComparisonSide::Expr(Expr::new(ExprKind::Path(path), loc)),
            operator: Operator::Match,
            right: ComparisonSide::Expr(term),
        };
        return convert_comparison(comparison, scope);
    }

    // Otherwise, search every text-like column of the table, in column order, as the match operator
    // would: case-insensitive "contains", except that an empty string matches only an empty value
    // (since every value contains it).
    let mut text_columns: Vec<(usize, String)> = table
        .columns
        .values()
        .filter(|column| column.r#type == ValueType::Text)
        .map(|column| (column.id, column.name.clone()))
        .collect();
    text_columns.sort_by_key(|(id, _)| *id);
    if text_columns.is_empty() {
        return Err(msg::no_default_text_search_columns(&table_name));
    }
    // The search names no columns, so it refers only to the table (if it's one of the database).
    if scope.schema.tables.contains_key(&table_id) {
        scope
            .recorder()
            .record(loc, RefTarget::Table(table_id), true);
    }
    let table_alias = match chain_to_table {
        Some(chain) => scope.join_chain_to_one(&chain),
        None => scope.get_base_alias().to_owned(),
    };
    let is_empty =
        matches!(&scope.see_through_variables(&term).kind, ExprKind::String(s) if s.is_empty());
    let term = convert_expr(term, scope)?;
    let conditions: Vec<SqlExpr> = text_columns
        .into_iter()
        .map(|(_, column_name)| {
            let column = scope.table_column_expr(&table_alias, &column_name);
            match is_empty {
                true => cmp::eq(column, term.clone()),
                false => scope.options.dialect.text_contains(column, term.clone()),
            }
        })
        .collect();
    Ok(cmp::condition_set(conditions, &Conjunction::Or))
}

/// The table that the scope's current `path_prefix` resolves to: the base table when there is no
/// prefix, or the single related record the prefix leads to. Used to scope a default text search to
/// the right table. Errors (at the prefix) if the prefix does not lead to exactly one related record
/// (e.g. it ends at a column, or traverses a to-many relationship). Also returns the chain of links
/// that the prefix follows, if it isn't empty.
fn get_prefix_table<'a>(scope: &'a Scope) -> Result<(&'a Table, Option<Chain<LinkToOne>>), Error> {
    if scope.path_prefix.is_empty() {
        return Ok((scope.get_base_table(), None));
    }
    // The prefix may have been assembled from paths written in different places (e.g. a scope in
    // the query, and another within the definition of a computed column used inside it), so its
    // first and last parts don't delimit anything. The innermost scope's path is what's at fault.
    let prefix_loc = scope.scoped_path_loc;
    let clarified = clarify_record_path(scope.path_prefix.clone(), scope)?;
    match (clarified.head, clarified.tail) {
        (Some(chain_to_one), None) => {
            let table = scope
                .schema
                .tables
                .get(&chain_to_one.get_ending_table_id())
                .unwrap();
            Ok((table, Some(chain_to_one)))
        }
        _ => Err(msg::scope_is_not_a_single_related_record().at(prefix_loc)),
    }
}

fn convert_case(case: Case, scope: &mut Scope) -> Result<SqlExpr, Error> {
    let mut variants = Vec::with_capacity(case.variants.len());
    for variant in case.variants {
        let condition = convert_expr(variant.condition, scope)?;
        let value = convert_expr(variant.value, scope)?;
        variants.push((condition, value));
    }
    let fallback = convert_expr(*case.fallback, scope)?;
    Ok(cond::case(variants, fallback))
}

/// Compiles `++path` or `--path` (written at `loc`) as a comparison of the count of related records.
fn convert_has_quantity(
    has_quantity: HasQuantity,
    loc: Loc,
    scope: &mut Scope,
) -> Result<SqlExpr, Error> {
    let operator = match has_quantity.quantity {
        Quantity::AtLeastOne => Operator::Gt,
        Quantity::Zero => Operator::Eq,
    };
    let comparison = Comparison {
        left: ComparisonSide::Expr(Expr::new(ExprKind::Path(has_quantity.path_parts), loc)),
        operator,
        right: ComparisonSide::Expr(Expr::zero()),
    };
    convert_comparison(comparison, scope)
}
