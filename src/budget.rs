use anyhow::Result;

use crate::session::SessionRecord;

pub(crate) fn policy(record: &SessionRecord) -> Result<Option<crate::policy::SessionBudget>> {
    crate::policy::load_session_budget_for(
        std::path::Path::new(record.config_context.as_deref().unwrap_or(&record.cwd)),
        record.agent.as_deref(),
        record
            .launch_receipt
            .as_ref()
            .and_then(|receipt| receipt.runner_group.as_deref()),
    )
}
