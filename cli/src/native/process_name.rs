//! Fork: the macOS process name, for `connection::is_agent_browser_process`.

/// The name the kernel keeps for `pid` (the binary's file name, cut to 31
/// characters). Unlike the path `proc_pidpath` reports, it survives an upgrade that
/// deletes the running binary's install directory.
#[cfg(target_os = "macos")]
pub(crate) fn macos_process_name(pid: u32) -> Option<String> {
    let mut buf = [0u8; 64];
    let n = unsafe {
        libc::proc_name(
            pid as i32,
            buf.as_mut_ptr() as *mut libc::c_void,
            buf.len() as u32,
        )
    };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use crate::connection::is_agent_browser_process;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "internal subprocess helper"]
    fn stand_in_helper() {
        // Bound the helper's lifetime even if the parent test panics.
        std::thread::sleep(Duration::from_secs(30));
    }

    /// Kills and reaps the child even when an assertion fails first.
    struct Reaped(Child);

    impl Drop for Reaped {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn a_process_whose_install_dir_was_deleted_is_still_recognized() {
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path().join("light-agent-browser");
        std::fs::create_dir(&install).unwrap();
        // The release binary's name, which `proc_name` returns whole.
        let binary = install.join("agent-browser-darwin-arm64");
        std::fs::copy(std::env::current_exe().unwrap(), &binary).unwrap();
        let helper = "native::process_name::tests::stand_in_helper";
        // Gatekeeper checks a new binary while it starts and kills it if the
        // file disappears meanwhile, so let one run of the copy finish first.
        let listed = Command::new(&binary)
            .args(["--exact", helper, "--list"])
            .output()
            .unwrap();
        assert!(listed.status.success(), "the copied binary did not run");
        let child = Reaped(
            Command::new(&binary)
                .args(["--exact", helper, "--ignored"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let pid = child.0.id();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !is_agent_browser_process(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_dir_all(&install).unwrap();
        assert!(
            is_agent_browser_process(pid),
            "a running agent-browser lost its identity"
        );
    }
}
