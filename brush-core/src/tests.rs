//! Shell test conditional expressions

use crate::{ExecutionParameters, Shell, error, extendedtests, extensions};

/// Evaluate the given test expression within the provided shell and
/// execution context. Returns true if the expression evaluates to true,
/// false otherwise.
///
/// # Arguments
///
/// * `expr` - The test expression to evaluate.
/// * `shell` - The shell context in which to evaluate the expression.
/// * `params` - The execution parameters to use during evaluation.
pub async fn eval_expr(
    expr: &brush_parser::ast::TestExpr,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<bool, error::Error> {
    match expr {
        brush_parser::ast::TestExpr::False => Ok(false),
        brush_parser::ast::TestExpr::Literal(s) => Ok(!s.is_empty()),
        // Like bash, both sides are always evaluated, so an invalid operand on either side is
        // reported even when the other side decides the result.
        brush_parser::ast::TestExpr::And(left, right) => {
            let left = Box::pin(eval_expr(left, shell, params)).await?;
            let right = Box::pin(eval_expr(right, shell, params)).await?;
            Ok(left && right)
        }
        brush_parser::ast::TestExpr::Or(left, right) => {
            let left = Box::pin(eval_expr(left, shell, params)).await?;
            let right = Box::pin(eval_expr(right, shell, params)).await?;
            Ok(left || right)
        }
        brush_parser::ast::TestExpr::Not(expr) => {
            Ok(!Box::pin(eval_expr(expr, shell, params)).await?)
        }
        brush_parser::ast::TestExpr::Parenthesized(expr) => {
            Box::pin(eval_expr(expr, shell, params)).await
        }
        brush_parser::ast::TestExpr::UnaryTest(op, operand) => {
            extendedtests::apply_unary_predicate_to_str(op, operand, shell, params).await
        }
        brush_parser::ast::TestExpr::BinaryTest(op, left, right) => {
            extendedtests::apply_binary_predicate_to_strs(op, left.as_str(), right.as_str(), shell)
        }
    }
}
