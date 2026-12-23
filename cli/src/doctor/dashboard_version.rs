//! Fork: the doctor's check of the running dashboard. One from another
//! version cannot reach the sessions' stream servers, which require a token it
//! does not send.

use super::{Check, Status};

pub(super) fn check(pid: u32) -> Check {
    let config = crate::read_dashboard_config();
    if config.as_ref().is_some_and(|c| c.runs_this_version()) {
        return Check::new(
            "daemon.dashboard",
            "Daemons",
            Status::Pass,
            format!("Dashboard server running (pid {pid})"),
        );
    }
    let problem = match config.and_then(|c| c.version) {
        Some(_) => format!("version mismatch with CLI {}", env!("CARGO_PKG_VERSION")),
        None => "its version could not be verified".to_string(),
    };
    Check::new(
        "daemon.dashboard",
        "Daemons",
        Status::Warn,
        format!("Dashboard server running (pid {pid}) ({problem})"),
    )
    .with_fix(format!(
        "agent-browser dashboard stop, then agent-browser dashboard start with the options it was started with. {}",
        crate::dashboard_kill_hint(pid)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::EnvGuard;

    fn check_with(config: Option<&str>) -> Check {
        let guard = EnvGuard::new(&["AGENT_BROWSER_SOCKET_DIR", "XDG_RUNTIME_DIR"]);
        let dir = tempfile::tempdir().unwrap();
        guard.set("AGENT_BROWSER_SOCKET_DIR", dir.path().to_str().unwrap());
        guard.remove("XDG_RUNTIME_DIR");
        if let Some(config) = config {
            std::fs::write(dir.path().join("dashboard.config"), config).unwrap();
        }
        check(4242)
    }

    #[test]
    fn a_dashboard_from_another_or_unknown_version_is_flagged() {
        let current = format!(
            r#"{{"port":4848,"allowed_origins":[],"version":"{}"}}"#,
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(check_with(Some(&current)).status, Status::Pass);
        for (config, label) in [
            (
                Some(r#"{"port":4848,"allowed_origins":[],"version":"0.0.1"}"#),
                "version mismatch",
            ),
            (
                Some(r#"{"port":4848,"allowed_origins":[]}"#),
                "could not be verified",
            ),
            (None, "could not be verified"),
        ] {
            let check = check_with(config);
            assert_eq!(check.status, Status::Warn, "{config:?}");
            assert!(
                check.message.contains(label),
                "{config:?}: {}",
                check.message
            );
            let fix = check.fix.unwrap_or_default();
            assert!(fix.contains("options it was started with"), "{fix}");
            assert!(
                fix.contains("process 4242 is still agent-browser (check with 'ps -p 4242'"),
                "{fix}"
            );
        }
    }
}
