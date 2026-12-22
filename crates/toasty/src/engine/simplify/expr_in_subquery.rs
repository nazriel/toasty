use toasty_core::stmt;

use crate::engine::simplify::Simplify;

impl Simplify<'_> {
    pub(super) fn simplify_expr_in_subquery(
        &self,
        expr: &stmt::ExprInSubquery,
    ) -> Option<stmt::Expr> {
        // A `WITH` clause may carry side effects that must still run.
        if expr.query.with.is_some() {
            return None;
        }

        // `x in (empty_query)` → `false`, `x not in (empty_query)` → `true`
        if self.stmt_query_is_empty(&expr.query) {
            return Some(stmt::Expr::from(expr.negated));
        }

        // `x [not] in (select t.c from (values (null), ...) as t)` → `null`:
        // no element of a set of NULLs compares equal to anything, as
        // `x = t.c` over the same derived table simplifies to `null`.
        if let stmt::ExprSet::Select(select) = &expr.query.body
            && select.filter.expr.is_none()
            && let stmt::Returning::Project(projection) = &select.returning
        {
            let column = match projection {
                stmt::Expr::Record(record) if record.len() == 1 => &record[0],
                projection => projection,
            };

            if self
                .scope(&select.source)
                .is_always_null_derived_column(column)
            {
                return Some(stmt::Expr::null());
            }
        }

        None
    }
}
