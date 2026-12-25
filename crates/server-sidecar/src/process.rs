// crates/server/src/sidecar/process.rs
//! Process utilities: port cleanup and sidecar directory discovery.

use std::path::PathBuf;
#[cfg(not(windows))]
use std::process::{Command, Stdio};

use super::error::SidecarError;

/// Windows has no `lsof`, `ps` or `kill`: `netstat`, `tasklist` and `taskkill`
/// ship with it. A listener's remote address ends in `:0` in every language.
#[cfg(windows)]
pub mod windows_port {
    use std::process::Command;

    fn run(program: &str, args: &[&str]) -> String {
        Command::new(program)
            .args(args)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    }

    /// Process ids listening on a TCP port, without duplicates.
    pub fn listeners(port: u16) -> Vec<String> {
        parse_listeners(&run("netstat", &["-ano"]), port)
    }

    pub(super) fn parse_listeners(netstat: &str, port: u16) -> Vec<String> {
        let suffix = format!(":{port}");
        let mut pids: Vec<String> = netstat
            .lines()
            .filter_map(
                |line| match line.split_whitespace().collect::<Vec<_>>()[..] {
                    ["TCP", local, remote, _, pid]
                        if local.ends_with(&suffix) && remote.ends_with(":0") =>
                    {
                        Some(pid.to_string())
                    }
                    _ => None,
                },
            )
            .collect();
        pids.sort();
        pids.dedup();
        pids
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn only_listeners_on_the_exact_port_are_returned() {
            let netstat = "\
  Proto  Local Address      Foreign Address    State        PID
  TCP    127.0.0.1:3001     0.0.0.0:0          LISTENING    10
  TCP    [::1]:3001         [::]:0             ABHÖREN      10
  TCP    127.0.0.1:13001    0.0.0.0:0          LISTENING    11
  TCP    127.0.0.1:3001     127.0.0.1:50000    ESTABLISHED  12
  UDP    0.0.0.0:3001       *:*                             13
";
            assert_eq!(super::parse_listeners(netstat, 3001), ["10"]);
        }

        #[test]
        fn only_our_own_helper_counts_as_a_stale_sidecar() {
            use super::is_sidecar_command;
            assert!(is_sidecar_command(
                r"node D:\Git\claude-view\sidecar\dist\index.js"
            ));
            assert!(!is_sidecar_command(
                r"node D:\Git\my-app\node_modules\next\dist\bin\next"
            ));
            assert!(!is_sidecar_command(""));
        }

        #[test]
        fn finds_this_process_by_port_and_name() {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let me = std::process::id().to_string();
            assert_eq!(super::listeners(port), [me.clone()]);
            assert!(super::program_name(&me).ends_with(".exe"));
            assert!(super::command_line(&me).contains(".exe"));
            assert_eq!(super::program_name("4000000"), "");
        }
    }

    /// Lowercase program name of a process, empty when it is gone.
    pub fn program_name(pid: &str) -> String {
        let row = run(
            "tasklist",
            &["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"],
        );
        // A missing process prints a message without quotes.
        row.trim()
            .strip_prefix('"')
            .and_then(|rest| rest.split('"').next())
            .unwrap_or_default()
            .to_lowercase()
    }

    /// Full command line of a process, empty when it is gone or not readable.
    pub(super) fn command_line(pid: &str) -> String {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

        let Ok(pid) = pid.parse::<Pid>() else {
            return String::new();
        };
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
        );
        system.process(pid).map_or_else(String::new, |process| {
            process
                .cmd()
                .join(std::ffi::OsStr::new(" "))
                .to_string_lossy()
                .into_owned()
        })
    }

    pub(super) fn is_sidecar_command(command: &str) -> bool {
        command.replace('\\', "/").contains("sidecar/dist/index.js")
    }

    /// End a process and everything it started.
    pub fn kill_tree(pid: &str) {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", pid])
            .output();
    }
}

/// Kill stale node/sidecar processes holding a TCP port.
///
/// Only kills a sidecar (`node .../sidecar/dist/index.js`). Leaves other apps
/// alone, including other Node servers on the same port.
#[cfg(windows)]
pub(crate) fn kill_port_holder(port: u16) {
    for pid in windows_port::listeners(port) {
        if pid == std::process::id().to_string() {
            continue;
        }
        if windows_port::is_sidecar_command(&windows_port::command_line(&pid)) {
            tracing::info!(pid, port, "Killing stale sidecar process");
            windows_port::kill_tree(&pid);
        } else {
            tracing::warn!(
                pid,
                port,
                "Another program uses the sidecar port, so chat cannot start. \
                 Stop it, or set SIDECAR_PORT to a free port"
            );
        }
    }
}

/// Kill stale node/sidecar processes holding a TCP port.
///
/// Only kills processes whose command name contains "node" (sidecar runs
/// via `node dist/index.js`). Leaves other apps alone.
#[cfg(not(windows))]
pub(crate) fn kill_port_holder(port: u16) {
    let output = Command::new("lsof")
        .args(["-ti", &format!(":{port}")])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();

    let pids = match output {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).to_string(),
        _ => return,
    };

    let my_pid = std::process::id().to_string();
    for pid in pids.split_whitespace() {
        if pid == my_pid {
            continue;
        }
        // Only kill node processes (sidecar runs as `node dist/index.js`)
        let is_node = Command::new("ps")
            .args(["-p", pid, "-o", "comm="])
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .to_lowercase()
                    .contains("node")
            })
            .unwrap_or(false);
        if is_node {
            tracing::info!(pid, port, "Killing stale node process on sidecar port");
            let _ = Command::new("kill").args(["-9", pid]).status();
        } else {
            tracing::warn!(pid, port, "Non-node process on sidecar port, skipping");
        }
    }
}

/// Locate the sidecar directory.
///
/// Priority:
/// 1. `SIDECAR_DIR` env var (set by npx-cli)
/// 2. `./sidecar/` relative to the binary (npx distribution)
/// 3. `./sidecar/` relative to CWD (dev mode: `cargo run` from repo root)
pub(crate) fn find_sidecar_dir() -> Result<PathBuf, SidecarError> {
    // 1. Explicit env var
    if let Ok(dir) = std::env::var("SIDECAR_DIR") {
        let p = PathBuf::from(&dir);
        if p.exists() {
            return Ok(p);
        }
        tracing::warn!(sidecar_dir = %dir, "SIDECAR_DIR set but directory does not exist");
    }

    // 2. Binary-relative (npx distribution)
    if let Ok(exe) = std::env::current_exe()
        && let Ok(canonical) = dunce::canonicalize(exe)
        && let Some(exe_dir) = canonical.parent()
    {
        let bin_sidecar = exe_dir.join("sidecar");
        if bin_sidecar.join("dist/index.js").exists() {
            return Ok(bin_sidecar);
        }
    }

    // 3. CWD-relative (dev mode)
    let cwd_sidecar = PathBuf::from("sidecar");
    if cwd_sidecar.join("dist/index.js").exists() {
        return Ok(cwd_sidecar);
    }

    Err(SidecarError::SidecarDirNotFound)
}
