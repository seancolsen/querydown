//! Static type inference for expressions.
//!
//! [`infer_type`] performs a best-effort, compile-time classification of the [`ValueType`] an
//! expression will produce, without actually compiling it to SQL. It is deliberately shallow:
//! anything it can't confidently classify becomes [`ValueType::Unknown`].
//!
//! Two features rely on it:
//!
//! - The match operator (`:`) uses it to decide between case-insensitive "contains" (for text) and
//!   exact equality.
//! - The date/duration comparison magic (see [`super::comparisons`]) uses it to recognize both sides
//!   of a `date:<duration` comparison.
//!
//! Crucially, the inference propagates through function calls (built-in, user-defined, and
//! anonymous), arithmetic, `CASE` expressions, window functions, and variables — so a datetime run
//! through `max` is still recognized as a datetime, for example.

use querydown_parser::ast::{
    AnonymousFunctionCall, Call, Case, Expr, ExprKind, FunctionArg, FunctionDimension, PathPart,
    WindowFn,
};

use crate::{
    compiler::{
        constants::{VAR_FALSE, VAR_INFINITY, VAR_NOW, VAR_NULL, VAR_TRUE},
        expr::resolve_computed_column,
        functions::{bind_assignments, bind_params, element_type, TypeRule},
        paths::{clarify_path, ClarifiedPathTail},
        scope::{Expansion, Scope},
        temporal::now_has_tz,
        window::window_fn_return_type,
    },
    schema::{Table, ValueType},
    sql::expr::SqlExpr,
};

/// Best-effort classification of the [`ValueType`] that `expr` will produce. Returns
/// [`ValueType::Unknown`] for anything that can't be confidently classified.
///
/// This takes `&mut Scope` (rather than `&Scope`) because resolving the body of a user-defined or
/// anonymous function call requires temporarily binding its parameters, mirroring how the expression
/// would actually be compiled.
pub fn infer_type(expr: &Expr, scope: &mut Scope) -> ValueType {
    // Inferring a type resolves names only to look at what they are, and not always in the way
    // that compiling them does. So when the query is being traced, none of it is recorded: what
    // the expression refers to is recorded when it's compiled.
    let _mute = scope.recorder().mute();
    match &expr.kind {
        ExprKind::Number(_) => ValueType::Number,
        ExprKind::Date(_) => ValueType::Date,
        // A timestamp literal has no time zone.
        ExprKind::Timestamp(_) => ValueType::Time { has_tz: false },
        ExprKind::String(_) | ExprKind::FormatString(_) => ValueType::Text,
        ExprKind::Duration(_) => ValueType::Duration,
        ExprKind::Variable(name) => infer_variable(name, scope),
        ExprKind::Path(parts) => infer_path(parts, scope),
        ExprKind::ConditionSet(_)
        | ExprKind::ScopedConditionSet(_)
        | ExprKind::HasQuantity(_)
        | ExprKind::Comparison(_)
        | ExprKind::Not(_) => ValueType::Boolean,
        ExprKind::Case(case) => infer_case(case, scope),
        ExprKind::Call(call) => infer_call(call, scope),
        ExprKind::Product(a, b) => product_type(infer_type(a, scope), infer_type(b, scope)),
        ExprKind::Quotient(a, b) => quotient_type(infer_type(a, scope), infer_type(b, scope)),
        ExprKind::Sum(a, b) => sum_type(infer_type(a, scope), infer_type(b, scope)),
        ExprKind::Difference(a, b) => difference_type(infer_type(a, scope), infer_type(b, scope)),
        ExprKind::Window(window) => infer_window(window, scope),
        ExprKind::AnonymousFunctionCall(call) => infer_anonymous_function_call(call, scope),
        // A scalar subquery's type would require inferring the type of its single result column,
        // which we don't attempt.
        ExprKind::Subquery(_) => ValueType::Unknown,
        // A function isn't a value. (What it returns is inferred where it's applied.)
        ExprKind::FunctionArg(_) => ValueType::Unknown,
    }
}

/// The type of `a + b`. Addition preserves the type of its left operand, so `date + duration` stays
/// a date. The exception is a duration on the left of a date (`1w + due_date`), which is a date too.
pub(super) fn sum_type(a: ValueType, b: ValueType) -> ValueType {
    if a == ValueType::Duration && b.is_temporal() {
        b
    } else {
        a
    }
}

/// The type of `a - b`. Like addition, subtraction preserves the type of its left operand
/// (`date - duration` is a date), except that the difference between two dates or times isn't a
/// date: it's a duration, or — between two plain dates, in both Postgres and DuckDB — a whole
/// number of days.
pub(super) fn difference_type(a: ValueType, b: ValueType) -> ValueType {
    match (&a, &b) {
        (ValueType::Date, ValueType::Date) => ValueType::Number,
        _ if a.is_temporal() && b.is_temporal() => ValueType::Duration,
        _ => a,
    }
}

/// The type of `a * b`: a number, unless a duration is being scaled.
fn product_type(a: ValueType, b: ValueType) -> ValueType {
    if a == ValueType::Duration || b == ValueType::Duration {
        ValueType::Duration
    } else {
        ValueType::Number
    }
}

/// The type of `a / b`: a number, unless a duration is being scaled.
fn quotient_type(a: ValueType, b: ValueType) -> ValueType {
    if a == ValueType::Duration && b != ValueType::Duration {
        ValueType::Duration
    } else {
        ValueType::Number
    }
}

fn infer_variable(name: &str, scope: &mut Scope) -> ValueType {
    match name {
        VAR_NOW => ValueType::Time {
            has_tz: now_has_tz(scope.options.dialect.as_ref()),
        },
        VAR_TRUE | VAR_FALSE => ValueType::Boolean,
        VAR_INFINITY => ValueType::Number,
        VAR_NULL => ValueType::Unknown,
        // A user-defined constant or a function parameter: infer the type of its bound expression,
        // in the context it was written in (as in compilation; see `Scope::convert_binding`). A
        // constant defined in terms of itself is reported as an error by compilation; here, just
        // stop.
        _ => match scope.lookup_variable(name) {
            Some(binding) => match binding.sql_type() {
                // A parameter bound to SQL (e.g. an element of an array), whose type is known.
                Some(value_type) => value_type,
                None => scope
                    .inspect_binding(&binding, infer_type)
                    .unwrap_or(ValueType::Unknown),
            },
            None => ValueType::Unknown,
        },
    }
}

fn infer_path(parts: &[PathPart], scope: &mut Scope) -> ValueType {
    // Mirror `convert_path`: apply the scope's path prefix, then resolve a computed column (whose
    // definition is an arbitrary expression) before falling back to clarifying the path to a column.
    let prefixed_parts = scope.prefixed(parts);
    match resolve_computed_column(&prefixed_parts, scope) {
        Ok(Some((head_parts, expr, expansion))) => {
            // A self-referential computed column is reported as an error by compilation; here,
            // just stop.
            let Ok(_guard) = scope.enter_expansion(expansion) else {
                return ValueType::Unknown;
            };
            // A definition sees the constants, but none of the variables of wherever it's used.
            let globals = scope.globals();
            return scope.with_env(globals, |scope| {
                infer_with_path_prefix(&expr, head_parts, scope)
            });
        }
        Ok(None) => {}
        Err(_) => return ValueType::Unknown,
    }
    let Ok(clarified) = clarify_path(prefixed_parts, scope) else {
        return ValueType::Unknown;
    };
    let ending_table_column_type =
        |scope: &Scope, table_id, column_name: &str| match scope.schema.tables.get(&table_id) {
            Some(table) => column_type(scope, table, column_name),
            None => ValueType::Unknown,
        };
    match (clarified.head, clarified.tail) {
        (None, Some(ClarifiedPathTail::Column(column_name))) => {
            column_type(scope, scope.get_base_table(), &column_name)
        }
        (Some(chain_to_one), Some(ClarifiedPathTail::Column(column_name))) => {
            ending_table_column_type(scope, chain_to_one.get_ending_table_id(), &column_name)
        }
        // The column reached at the end of a to-many chain (e.g. `#comments.created_at`). Aggregating
        // it preserves this type, which is what lets `#comments.created_at%max` be recognized as a
        // datetime.
        (_, Some(ClarifiedPathTail::ChainToMany((chain, Some(column_name), _)))) => {
            let Some(table) = scope.schema.tables.get(&chain.get_ending_table_id()) else {
                return ValueType::Unknown;
            };
            match scope.get_computed_column(table.id, &column_name).cloned() {
                // A computed column at the end of a to-many chain (e.g. `#issues.stage`) has the type
                // of its definition, evaluated in the context of the table hosting it.
                Some(expr) => {
                    let expansion = Expansion::ComputedColumn {
                        table_id: table.id,
                        table: table.written_name(),
                        column: column_name,
                    };
                    let Ok(_guard) = scope.enter_expansion(expansion) else {
                        return ValueType::Unknown;
                    };
                    let globals = scope.globals();
                    let mut host_scope = scope.spawn(table);
                    host_scope.with_env(globals, |scope| infer_type(&expr, scope))
                }
                _ => column_type(scope, table, &column_name),
            }
        }
        _ => ValueType::Unknown,
    }
}

/// Resolves the [`ValueType`] of `column_name` within `table`, using the scope's identifier
/// resolution to match the name the same way the compiler does.
fn column_type(scope: &Scope, table: &Table, column_name: &str) -> ValueType {
    scope
        .options
        .resolve_identifier(&table.column_lookup, column_name)
        .and_then(|id| table.columns.get(id))
        .map(|column| column.r#type.clone())
        .unwrap_or(ValueType::Unknown)
}

/// Infers the type of `expr` with `path_prefix` temporarily in effect, restoring the previous prefix
/// afterward. Mirrors [`super::expr::convert_expr_with_path_prefix`], used when a computed column's
/// definition must be evaluated relative to its host table.
fn infer_with_path_prefix(expr: &Expr, path_prefix: Vec<PathPart>, scope: &mut Scope) -> ValueType {
    let saved = std::mem::replace(&mut scope.path_prefix, path_prefix);
    let result = infer_type(expr, scope);
    scope.path_prefix = saved;
    result
}

/// A `CASE` expression's type is the common type of all its result values (each variant's value plus
/// the fallback). If they don't all agree, the type is [`ValueType::Unknown`].
fn infer_case(case: &Case, scope: &mut Scope) -> ValueType {
    let mut types = Vec::with_capacity(case.variants.len() + 1);
    for variant in &case.variants {
        types.push(infer_type(&variant.value, scope));
    }
    types.push(infer_type(case.fallback.as_ref(), scope));
    unify_types(types)
}

fn infer_call(call: &Call, scope: &mut Scope) -> ValueType {
    let rule = match call.dimension {
        FunctionDimension::Scalar => {
            // A user-defined function takes the place of a built-in function of the same name. Its
            // return type is the type of its (inlined) body.
            if let Some(def) = scope.get_user_function(&call.name).cloned() {
                // This mirrors `convert_user_function_call`.
                let globals = scope.globals();
                let Ok(env) = bind_params(&def.name, def.params, call.args.clone(), globals, scope)
                else {
                    return ValueType::Unknown;
                };
                // A recursive function is reported as an error by compilation; here, just stop.
                let Ok(_guard) = scope.enter_expansion(Expansion::Function(def.name.clone()))
                else {
                    return ValueType::Unknown;
                };
                let env = bind_assignments(def.body.assignments, env, scope);
                return scope.with_env(env, |scope| infer_type(&def.body.expr, scope));
            } else if let Some(func) = scope.get_scalar_function(&call.name) {
                func.return_type.clone()
            } else {
                return ValueType::Unknown;
            }
        }
        FunctionDimension::Aggregate => match scope.get_aggregate_function(&call.name) {
            Some(func) => func.return_type.clone(),
            None => return ValueType::Unknown,
        },
    };
    apply_type_rule(&rule, &call.args, scope)
}

/// Infers the return type of an anonymous function by binding its parameters and local
/// assignments, then inferring the type of its body — mirroring how the function is inlined during
/// compilation (see `convert_anonymous_function_call`).
fn infer_anonymous_function_call(call: &AnonymousFunctionCall, scope: &mut Scope) -> ValueType {
    let Ok(env) = bind_params(
        "(anonymous)",
        call.params.clone(),
        call.args.clone(),
        scope.env(),
        scope,
    ) else {
        return ValueType::Unknown;
    };
    let env = bind_assignments(call.body.assignments.clone(), env, scope);
    scope.with_env(env, |scope| infer_type(&call.body.expr, scope))
}

/// Infers the type of what `function` returns when it's applied to the elements of `array` (and
/// optionally, their positions), as by `map`. This mirrors how the function is compiled: its
/// parameters stand for values of known types.
fn infer_function_arg_result(array: &Expr, function: &FunctionArg, scope: &mut Scope) -> ValueType {
    let param_types = [element_type(array, scope), ValueType::Number];
    let mut env = scope.env();
    for (param, value_type) in function.params.iter().zip(param_types) {
        env = scope.bind_sql(&env, param.clone(), SqlExpr::empty(), value_type);
    }
    let env = bind_assignments(function.body.assignments.clone(), env, scope);
    scope.with_env(env, |scope| infer_type(&function.body.expr, scope))
}

fn infer_window(window: &WindowFn, scope: &mut Scope) -> ValueType {
    match window_fn_return_type(&window.function) {
        Some(rule) => apply_type_rule(&rule, &window.args, scope),
        None => ValueType::Unknown,
    }
}

/// Resolves a [`TypeRule`] against a call's arguments to a concrete [`ValueType`].
fn apply_type_rule(rule: &TypeRule, args: &[Expr], scope: &mut Scope) -> ValueType {
    match rule {
        TypeRule::Fixed(value_type) => value_type.clone(),
        TypeRule::SameAsArg(index) => match args.get(*index) {
            Some(arg) => infer_type(arg, scope),
            None => ValueType::Unknown,
        },
        TypeRule::UnifyArgs => {
            let types: Vec<ValueType> = args.iter().map(|arg| infer_type(arg, scope)).collect();
            unify_types(types)
        }
        TypeRule::ArrayOf(rule) => ValueType::Array(Box::new(apply_type_rule(rule, args, scope))),
        TypeRule::ElementOf(rule) => match apply_type_rule(rule, args, scope) {
            ValueType::Array(element) => *element,
            _ => ValueType::Unknown,
        },
        TypeRule::FunctionArgResult(index) => match (args.first(), args.get(*index)) {
            (Some(array), Some(function)) => match &function.kind {
                ExprKind::FunctionArg(function) => {
                    infer_function_arg_result(array, function, scope)
                }
                _ => ValueType::Unknown,
            },
            _ => ValueType::Unknown,
        },
        TypeRule::Sum | TypeRule::Difference => match args {
            [a, b] => {
                let (a, b) = (infer_type(a, scope), infer_type(b, scope));
                match rule {
                    TypeRule::Sum => sum_type(a, b),
                    _ => difference_type(a, b),
                }
            }
            _ => ValueType::Unknown,
        },
    }
}

/// Reduces a set of types to their common type: the shared type if every entry agrees, otherwise
/// [`ValueType::Unknown`]. An empty set, or any [`ValueType::Unknown`] entry, yields `Unknown`.
fn unify_types(types: impl IntoIterator<Item = ValueType>) -> ValueType {
    let mut iter = types.into_iter();
    let Some(first) = iter.next() else {
        return ValueType::Unknown;
    };
    if first == ValueType::Unknown {
        return ValueType::Unknown;
    }
    for next in iter {
        if next != first {
            return ValueType::Unknown;
        }
    }
    first
}
