//! The per-evaluation cost bound (`docs/design/condition-triggers/2_design.md`
//! §4). The `cel` evaluator exposes no budget, so Orbit prices an expression
//! against the facts it will read before evaluating it. Cost counts AST nodes,
//! with each comprehension's body charged once per element of the list it
//! ranges over. An expression priced over [`MAX_EVALUATION_COST`] is not
//! evaluated and reads as `unknown`, which never fires.

use cel::common::ast::Expr;
use cel::{Context, IdedExpr, Value};

use super::ast::{children, path_of};

/// Most cost units one evaluation may spend. A unit is one AST node visited;
/// a comprehension body is visited once per element. The load-time limits (200
/// nodes, 2 nested comprehensions) bound the shape, and this bounds the facts:
/// a task with a very long tag or dependency list over a nested comprehension
/// exceeds it.
pub const MAX_EVALUATION_COST: u64 = 10_000;

/// The worst-case cost of evaluating `expr` against `context`, saturating.
pub(crate) fn estimate(expr: &IdedExpr, context: &Context<'_, '_>) -> u64 {
    estimate_with_locals(expr, context, &mut Vec::new())
}

fn estimate_with_locals(
    expr: &IdedExpr,
    context: &Context<'_, '_>,
    locals: &mut Vec<(String, u64)>,
) -> u64 {
    match &expr.expr {
        Expr::Comprehension(comprehension) => {
            let elements = list_bound(&comprehension.iter_range, context, locals);
            let range_cost = estimate_with_locals(&comprehension.iter_range, context, locals);
            let init_cost = estimate_with_locals(&comprehension.accu_init, context, locals);
            let element_bound = list_element_bound(&comprehension.iter_range, context, locals);
            let depth = locals.len();
            locals.push((comprehension.iter_var.clone(), element_bound));
            // An accumulator may change on every iteration; its list size is
            // not generally recoverable from the initial value.
            locals.push((comprehension.accu_var.clone(), MAX_EVALUATION_COST + 1));
            let body =
                estimate_with_locals(&comprehension.loop_cond, context, locals).saturating_add(
                    estimate_with_locals(&comprehension.loop_step, context, locals),
                );
            let result = estimate_with_locals(&comprehension.result, context, locals);
            locals.truncate(depth);
            1u64.saturating_add(range_cost)
                .saturating_add(init_cost)
                .saturating_add(elements.saturating_mul(body))
                .saturating_add(result)
        }
        _ => children(expr).into_iter().fold(1u64, |total, child| {
            total.saturating_add(estimate_with_locals(child, context, locals))
        }),
    }
}

/// The most elements a list-typed expression can hold. Unknown bounds exceed
/// the budget, rather than assuming an unresolved comprehension local is empty.
fn list_bound(expr: &IdedExpr, context: &Context<'_, '_>, locals: &[(String, u64)]) -> u64 {
    match &expr.expr {
        Expr::Ident(name) if locals.iter().rev().any(|(local, _)| local == name) => locals
            .iter()
            .rev()
            .find(|(local, _)| local == name)
            .map_or(MAX_EVALUATION_COST + 1, |(_, bound)| *bound),
        Expr::List(list) => list.elements.len() as u64,
        Expr::Comprehension(comprehension) => {
            list_bound(&comprehension.iter_range, context, locals)
        }
        Expr::Call(call) if call.func_name == "_+_" && call.target.is_none() => {
            call.args.iter().fold(0u64, |total, arg| {
                total.saturating_add(list_bound(arg, context, locals))
            })
        }
        _ if path_of(expr).is_some() => {
            let path = path_of(expr).unwrap_or_default();
            let root = path.split(['.', '[']).next().unwrap_or_default();
            if locals.iter().rev().any(|(name, _)| name == root) {
                MAX_EVALUATION_COST + 1
            } else {
                match Value::resolve(expr, context) {
                    Ok(Value::List(list)) => list.len() as u64,
                    _ => MAX_EVALUATION_COST + 1,
                }
            }
        }
        // Either branch can be taken, so the larger one bounds the result.
        Expr::Call(call) if call.func_name == "_?_:_" && call.target.is_none() => {
            match call.args.as_slice() {
                [_, then, otherwise] => {
                    list_bound(then, context, locals).max(list_bound(otherwise, context, locals))
                }
                _ => MAX_EVALUATION_COST + 1,
            }
        }
        // An index selects one element, so the largest element bounds it. A
        // list whose elements are not visible stays over budget.
        Expr::Call(call) if call.func_name == "_[_]" && call.target.is_none() => {
            match call.args.as_slice() {
                [list, _] => list_element_bound(list, context, locals),
                _ => MAX_EVALUATION_COST + 1,
            }
        }
        // Other operations can produce a longer list than any direct
        // operand's list length.
        _ => MAX_EVALUATION_COST + 1,
    }
}

/// Upper bound for a list-valued element of a comprehension range. Literal
/// lists retain their element expressions, so facts inside them can be priced.
/// For other range shapes, fall back to over-budget without evaluating them.
fn list_element_bound(expr: &IdedExpr, context: &Context<'_, '_>, locals: &[(String, u64)]) -> u64 {
    match &expr.expr {
        Expr::List(list) => list
            .elements
            .iter()
            .map(|element| list_bound(element, context, locals))
            .max()
            .unwrap_or(0),
        Expr::Call(call) if call.func_name == "_+_" && call.target.is_none() => call
            .args
            .iter()
            .map(|arg| list_element_bound(arg, context, locals))
            .max()
            .unwrap_or(0),
        Expr::Call(call) if call.func_name == "_?_:_" && call.target.is_none() => {
            match call.args.as_slice() {
                [_, then, otherwise] => list_element_bound(then, context, locals)
                    .max(list_element_bound(otherwise, context, locals)),
                _ => MAX_EVALUATION_COST + 1,
            }
        }
        _ => MAX_EVALUATION_COST + 1,
    }
}
