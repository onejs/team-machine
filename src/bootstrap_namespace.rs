//! detect a destroyed login bootstrap without making a service lookup that can hang.

/// a dead bootstrap send right is local process damage, not a host DNS outage.
/// do not infer this from a failed service lookup: a sandbox or a stopped
/// service can refuse one while the namespace itself remains healthy.
pub(crate) fn is_dead() -> bool {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            static bootstrap_port: libc::mach_port_t;
            static mach_task_self_: libc::mach_port_t;
            fn mach_port_type(
                task: libc::mach_port_t,
                name: libc::mach_port_t,
                kind: *mut libc::c_uint,
            ) -> libc::kern_return_t;
        }
        const MACH_PORT_TYPE_DEAD_NAME: libc::c_uint = 1 << 20;
        // safety: libSystem owns the process bootstrap port. mach_port_type
        // inspects this task's right without sending to its former receiver.
        unsafe {
            let port = bootstrap_port;
            if port == 0 || port == u32::MAX {
                return true;
            }
            let mut kind = 0;
            mach_port_type(mach_task_self_, port, &mut kind) == 0
                && kind & MACH_PORT_TYPE_DEAD_NAME != 0
        }
    }
    #[cfg(not(target_os = "macos"))]
    false
}

pub(crate) fn recovery_message(session: &str) -> String {
    format!(
        "This session's macOS login bootstrap namespace was destroyed, usually by console logout. \
         Its child processes can lose directory services, DNS and simulator services even while \
         fresh processes on the machine work. This observation does not establish a machine outage. \
         Preserve your work and use `tm session respawn {session} --resume` through the local daemon \
         to continue the native conversation in a fresh process context. \
         If no native conversation is available, use `tm session respawn {session} --handoff <file>`. \
         This is a system notice with no reply address. Do not restart machine services to repair this session."
    )
}

/// a resumed wrapper starts in a fresh namespace, so a notice a previous
/// process of this session left unread describes a process that is gone. the
/// running wrapper does this, so mail survives a launch that never starts.
pub(crate) fn drop_previous_notices(scope: &str, session: &str) {
    let Ok(unread) = crate::mailbox::read_unread(scope, session) else {
        return;
    };
    let stale: Vec<u64> = unread
        .iter()
        .filter(|message| message.from == "system:bootstrap")
        .map(|message| message.seq)
        .collect();
    if !stale.is_empty() {
        let _ = crate::mailbox::consume_seqs(scope, session, &stale);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    // losing the bootstrap receive right must read as dead. only a disposable
    // child loses it, so the real login namespace and sessions are untouched.
    #[test]
    fn destroyed_bootstrap_port_reads_dead() {
        if std::env::var_os("TM_BOOTSTRAP_PROBE_CHILD").is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .env("TM_BOOTSTRAP_PROBE_CHILD", "1")
                .args([
                    "--exact",
                    "bootstrap_namespace::tests::destroyed_bootstrap_port_reads_dead",
                ])
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        assert!(!is_dead());
        unsafe extern "C" {
            static mut bootstrap_port: libc::mach_port_t;
            static mach_task_self_: libc::mach_port_t;
            fn mach_port_allocate(task: u32, right: u32, name: *mut u32) -> i32;
            fn mach_port_insert_right(task: u32, name: u32, right: u32, disposition: u32) -> i32;
            fn mach_port_mod_refs(task: u32, name: u32, right: u32, delta: i32) -> i32;
        }
        unsafe {
            let task = mach_task_self_;
            let mut port = 0;
            assert_eq!(mach_port_allocate(task, 1, &mut port), 0);
            assert_eq!(mach_port_insert_right(task, port, port, 20), 0);
            bootstrap_port = port;
            assert!(!is_dead());
            assert_eq!(mach_port_mod_refs(task, port, 1, -1), 0);
            assert!(is_dead());
        }
    }
}
