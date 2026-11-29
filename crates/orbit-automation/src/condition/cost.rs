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
    match &expr.expr {
        Expr::Comprehension(comprehension) => {
            let elements = list_bound(&comprehension.iter_range, context);
            let body = estimate(&comprehension.loop_cond, context)
                .saturating_add(estimate(&comprehension.loop_step, context));
            1u64.saturating_add(estimate(&comprehension.iter_range, context))
                .saturating_add(estimate(&comprehension.accu_init, context))
                .saturating_add(elements.saturating_mul(body))
                .saturating_add(estimate(&comprehension.result, context))
        }
        _ => children(expr).into_iter().fold(1u64, |total, child| {
            total.saturating_add(estimate(child, context))
        }),
    }
}

/// The most elements a list-typed expression can hold. A fact path reads its
/// real length; a literal its element count; a `map` or `filter` result at
/// most its range; a concatenation the sum; anything else the largest of its
/// operands. A path that cannot be read holds none (the evaluation is then
/// unknown on its own).
fn list_bound(expr: &IdedExpr, context: &Context<'_, '_>) -> u64 {
    match &expr.expr {
        Expr::List(list) => list.elements.len() as u64,
        Expr::Comprehension(comprehension) => list_bound(&comprehension.iter_range, context),
        Expr::Call(call) if call.func_name == "_+_" && call.target.is_none() => {
            call.args.iter().fold(0u64, |total, arg| {
                total.saturating_add(list_bound(arg, context))
            })
        }
        _ if path_of(expr).is_some() => match Value::resolve(expr, context) {
            Ok(Value::List(list)) => list.len() as u64,
            _ => 0,
        },
        _ => children(expr)
            .into_iter()
            .map(|child| list_bound(child, context))
            .max()
            .unwrap_or(0),
    }
}
