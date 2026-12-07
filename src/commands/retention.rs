use anyhow::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetentionRequest {
    Status { json: bool },
    Plan { json: bool },
    Apply { plan_id: String, json: bool },
}

pub fn run(request: RetentionRequest) -> Result<i32> {
    match request {
        RetentionRequest::Status { json } => {
            let plan = crate::retention::refresh_report()?;
            let report = crate::retention::report_snapshot();
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_report(&report, Some(&plan.plan_id));
            }
        }
        RetentionRequest::Plan { json } => {
            let plan = crate::retention::refresh_report()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&plan)?);
            } else {
                print_plan(&plan);
            }
        }
        RetentionRequest::Apply { plan_id, json } => {
            let after = crate::retention::apply_reviewed_plan(&plan_id)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&after)?);
            } else {
                println!(
                    "applied reviewed retention plan {plan_id}; reclaimed history and armed future sweeps"
                );
                print_plan(&after);
            }
        }
    }
    Ok(0)
}

fn print_report(report: &crate::retention::RetentionReport, plan_id: Option<&str>) {
    let policy = report.policy.as_ref();
    println!(
        "PTY retention: {}{}{}",
        if report.armed { "armed" } else { "UNARMED" },
        if report.over_budget() {
            " [PTY:OVER-BUDGET]"
        } else {
            ""
        },
        if report.has_error() {
            " [PTY:REAPER-ERROR]"
        } else {
            ""
        }
    );
    println!(
        "policy: {} day(s), {} MiB; total={} bytes (live={} / ended={})",
        policy.map(|policy| policy.retention_days).unwrap_or(0),
        policy.map(|policy| policy.disk_budget_mb).unwrap_or(0),
        report.total_bytes,
        report.live_bytes,
        report.ended_bytes,
    );
    println!(
        "plan: {} victim(s), {} bytes reclaimable; protected live={} fresh={}",
        report.planned_victim_count,
        report.planned_reclaim_bytes,
        report.protected_live_count,
        report.protected_fresh_count,
    );
    if let Some(plan_id) = plan_id.or(report.plan_id.as_deref()) {
        println!("plan_id: {plan_id}");
    }
    println!(
        "last_sweep: {}; last_result: {} victim(s), {} bytes reclaimed",
        report
            .last_sweep_at_ms
            .map(crate::timeutil::format_timestamp_utc)
            .unwrap_or_else(|| "never".to_string()),
        report.last_reclaimed_count,
        report.last_reclaimed_bytes,
    );
    if let Some(error) = report.last_error.as_deref() {
        println!("last_error: {error}");
    }
}

fn print_plan(plan: &crate::retention::RetentionPlan) {
    println!("retention plan {}", plan.plan_id);
    println!(
        "policy: {} day(s) AND {} MiB; total={} bytes, over_budget={} bytes",
        plan.policy.retention_days,
        plan.policy.disk_budget_mb,
        plan.total_bytes,
        plan.over_budget_bytes,
    );
    println!(
        "victims: {} oldest-ended log(s), {} bytes to reclaim",
        plan.victim_count, plan.reclaim_bytes
    );
    println!(
        "protected: live={} fresh(<5m)={}; oldest_retained={}",
        plan.protected_live_count,
        plan.protected_fresh_count,
        plan.oldest_retained_at_ms
            .map(crate::timeutil::format_timestamp_utc)
            .unwrap_or_else(|| "none".to_string()),
    );
    println!(
        "dry-run only; apply requires: tm retention apply {}",
        plan.plan_id
    );
}
