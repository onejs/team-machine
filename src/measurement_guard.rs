//! policy `measurement` at the `xcrun` guard (`command_guard.sh`): an agent's
//! `xcrun xctrace` recording runs only inside a quiet or heavy window held by
//! a process above it, and trace analysis runs clamped so it never takes
//! performance cores from the agents beside it. the guard runs what this
//! prints on stdout in front of the real command.

/// `None` for a command this guard does not judge.
pub(crate) fn shim_check(args: &[String]) -> Option<i32> {
    let (name, rest) = args.split_first()?;
    if name != "xcrun" || rest.first().map(String::as_str) != Some("xctrace") {
        return None;
    }
    // a person's own shell is never gated.
    tm_policy::PrivilegeCaller::from_env()?;
    Some(match judge(args) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("xcrun: measurement policy: {error:#}");
            1
        }
    })
}

fn judge(args: &[String]) -> anyhow::Result<i32> {
    let command = args
        .iter()
        .map(|arg| {
            if !arg.is_empty()
                && arg
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || "-_/.:=".contains(ch))
            {
                arg.clone()
            } else {
                format!("'{}'", arg.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let policy = tm_policy::load_measurement_policy_for(&std::env::current_dir()?)?;
    if policy.records(&command)? && !window_held_above() {
        let instead = policy
            .use_instead
            .as_deref()
            .map(|form| {
                format!(
                    "; run it, or the script that calls it, as: {}",
                    form.replace("{command}", &command)
                )
            })
            .unwrap_or_default();
        eprintln!(
            "xcrun: refused for this agent session: `{command}` records a measurement, which runs only inside a quiet or heavy window held above it{instead} (Team Machine guardrail)"
        );
        return Ok(1);
    }
    if let Some(clamp) = policy.analysis_clamp_for(&command)? {
        println!("/usr/sbin/taskpolicy -c {clamp}");
    }
    Ok(0)
}

/// whether a live window grant on this machine is held by a process above
/// this one, or counts one as its workload.
fn window_held_above() -> bool {
    let Ok(state) = crate::windows::snapshot() else {
        return false;
    };
    let above = tm_policy::ancestor_pids();
    state.grants.iter().any(|grant| {
        above.contains(&grant.holder_pid)
            || grant.members.iter().any(|(pid, _)| above.contains(pid))
    })
}
