use crate::{
    Result,
    engine::{exec::Exec, mir},
};
use toasty_core::{
    driver::{ExecResponse, Rows},
    stmt,
};

impl Exec<'_> {
    pub(super) async fn exec_count_rows(
        &mut self,
        action: &mir::CountRows,
    ) -> Result<ExecResponse> {
        let response = self.vars.load(action.input).await?;

        // The input is a write sent without a RETURNING clause, so the driver
        // reports an affected-row count. Should a write report its rows
        // instead (one per affected record), they are counted, as `Repeat`
        // counts them. Deletes the planner folds to a constant (`LIMIT 0`)
        // never reach this node.
        let count = match response.values {
            Rows::Count(count) => count,
            Rows::Value(stmt::Value::List(rows)) => rows.len() as u64,
            Rows::Value(value) => {
                return Err(toasty_core::Error::invalid_result(format!(
                    "counted write expected a row count, got {value:?}"
                )));
            }
            Rows::Stream(mut rows) => {
                let mut count = 0;
                while let Some(row) = rows.next().await {
                    row?;
                    count += 1;
                }
                count
            }
        };

        Ok(ExecResponse::from_rows(Rows::Value(stmt::Value::U64(
            count,
        ))))
    }
}
