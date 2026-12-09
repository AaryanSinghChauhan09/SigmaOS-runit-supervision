//! runit supervision model — service directories (`run`, `log/run`,
//! `check`, `finish`), runsvdir scanning, `sv` status/control commands,
//! and svlogd log config.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A supervised service directory.
#[derive(Debug, Clone, Default)]
pub struct Service {
    /// Directory name (service name).
    pub name: String,
    /// Path to service dir.
    pub dir: PathBuf,
    /// Has executable `run` script.
    pub has_run: bool,
    /// Has `check` script (runs before start).
    pub has_check: bool,
    /// Has `finish` script (runs after stop).
    pub has_finish: bool,
    /// Has `log/` subdir → svlogd logging.
    pub has_log: bool,
    /// `log/run` exists.
    pub has_log_run: bool,
    /// down file present → service not auto-started.
    pub down: bool,
    /// `want`/`check` custom data.
    pub custom: BTreeMap<String, String>,
}

/// `sv` status of a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// runsv not running for it.
    Down,
    /// Finished run script successfully, waiting.
    Finished,
    /// Currently running.
    Run,
    /// Paused (sv pause).
    Pause,
    /// Check script running / starting.
    Check,
}

/// Result of `sv <command>` on a service.
#[derive(Debug, Clone, PartialEq)]
pub struct SvResult {
    pub ok: bool,
    pub message: String,
}

/// Inspect a service directory on disk.
pub fn inspect_service(dir: &Path) -> Service {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut s = Service {
        name,
        dir: dir.to_path_buf(),
        ..Default::default()
    };
    let exec = |p: &Path| {
        p.exists()
            && std::fs::metadata(p)
                .map(|m| {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        m.permissions().mode() & 0o111 != 0
                    }
                    #[cfg(not(unix))]
                    {
                        true
                    }
                })
                .unwrap_or(false)
    };
    s.has_run = exec(&s.dir.join("run"));
    s.has_check = exec(&s.dir.join("check"));
    s.has_finish = exec(&s.dir.join("finish"));
    s.has_log = s.dir.join("log").is_dir();
    s.has_log_run = exec(&s.dir.join("log").join("run"));
    s.down = s.dir.join("down").exists();
    s
}

/// Scan a service root (`/etc/svd`, `/var/service`, custom) for services.
/// Returns sorted by directory name (runsvdir lexical order).
pub fn scan_services(root: &Path) -> Vec<Service> {
    let mut svcs = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir()
                && !p
                    .file_name()
                    .map(|n| n.to_string_lossy().starts_with('.'))
                    .unwrap_or(false)
            {
                let s = inspect_service(&p);
                if s.has_run || s.has_log {
                    svcs.push(s);
                }
            }
        }
    }
    svcs.sort_by(|a, b| a.name.cmp(&b.name));
    svcs
}

/// runsvdir service set: scan + mark which are supervised.
/// `runsvdir` starts all dirs with a `run` script unless `down` file.
pub fn supervised_set(root: &Path) -> Vec<Service> {
    scan_services(root)
        .into_iter()
        .filter(|s| s.has_run && !s.down)
        .collect()
}

/// Simulate `sv <cmd> <service>` control command.
/// Commands: up, down, restart, reload, pause, cont, exit, force-restart, force-exit, term, hangup.
pub fn sv_command(status: Status, cmd: &str, has_run: bool) -> SvResult {
    if !has_run {
        return SvResult {
            ok: false,
            message: "service has no run script".into(),
        };
    }
    match cmd {
        "up" => match status {
            Status::Down | Status::Finished => SvResult {
                ok: true,
                message: "started".into(),
            },
            _ => SvResult {
                ok: true,
                message: "already running".into(),
            },
        },
        "down" => SvResult {
            ok: true,
            message: "stopped (down file written)".into(),
        },
        "restart" => SvResult {
            ok: true,
            message: "restarting".into(),
        },
        "force-restart" => SvResult {
            ok: true,
            message: "force restarting".into(),
        },
        "reload" => SvResult {
            ok: true,
            message: "sent HUP".into(),
        },
        "pause" => SvResult {
            ok: true,
            message: "paused".into(),
        },
        "cont" => SvResult {
            ok: true,
            message: "continued".into(),
        },
        "exit" => SvResult {
            ok: true,
            message: "runsv exiting".into(),
        },
        "force-exit" => SvResult {
            ok: true,
            message: "force exiting".into(),
        },
        "term" | "hangup" => SvResult {
            ok: true,
            message: format!("sent {}", cmd.to_uppercase()),
        },
        _ => SvResult {
            ok: false,
            message: format!("unknown command '{cmd}'"),
        },
    }
}

/// `sv status <service>` output line (runsv format):
/// `run: svc: (pid) 0s; svlogd: ...` approximated.
pub fn status_line(name: &str, status: Status, pid: Option<u32>, uptime_s: u64) -> String {
    let state = match status {
        Status::Run => "run",
        Status::Down => "down",
        Status::Finished => "finish",
        Status::Pause => "pause",
        Status::Check => "check",
    };
    match (status, pid) {
        (Status::Run, Some(p)) => format!("run: {name}: (pid {p}) {uptime_s}s"),
        _ => format!("{state}: {name}: {state}"),
    }
}

// ---------- svlogd ----------

/// svlogd config from `log/run` arguments.
#[derive(Debug, Clone, Default)]
pub struct LogConfig {
    /// `-b` block size (default 1000000).
    pub block_size: u64,
    /// `-t` seconds between rotation (default 3600).
    pub rotate_secs: u64,
    /// `-c` processes per rotation.
    pub processes_per_rotation: u32,
    /// `-l`/`L` size limits.
    pub size_limit: Option<u64>,
    /// `-v` verbose.
    pub verbose: bool,
    /// log dir.
    pub log_dir: Option<String>,
    /// `svlogd -tt` timestamps.
    pub timestamps: bool,
}

/// Parse `svlogd` arguments (as found in `log/run`).
pub fn parse_svlod_args(args: &[&str]) -> LogConfig {
    let mut c = LogConfig::default();
    let mut i = 0;
    // skip leading binary name if present
    if args.first() == Some(&"svlogd") {
        i = 1;
    }
    while i < args.len() {
        match args[i] {
            "-b" => {
                i += 1;
                c.block_size = args
                    .get(i)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1_000_000);
            }
            "-t" => {
                i += 1;
                c.rotate_secs = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(3600);
            }
            "-c" => {
                i += 1;
                c.processes_per_rotation = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(1);
            }
            "-l" | "-L" => {
                i += 1;
                c.size_limit = args.get(i).and_then(|v| v.parse().ok());
            }
            "-tt" => c.timestamps = true,
            "-v" | "-V" => c.verbose = true,
            "-d" => {
                // don't daemonize — skip next? -d takes dir
                i += 1;
                c.log_dir = args.get(i).map(|s| s.to_string());
            }
            other if other.starts_with('-') => {}
            other => {
                if c.log_dir.is_none() {
                    c.log_dir = Some(other.to_string());
                }
            }
        }
        i += 1;
    }
    c
}

/// Does `check` script need to pass before `run` starts?
pub fn check_gates_start(has_check: bool, check_exit: Option<i32>) -> bool {
    !has_check || check_exit == Some(0)
}

/// `finish` runs after run exits — gets exit code + signal.
pub fn finish_invoked(has_finish: bool) -> bool {
    has_finish
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn svc_dir(root: &Path, name: &str, files: &[&str]) -> PathBuf {
        let d = root.join(name);
        fs::create_dir_all(&d).unwrap();
        for f in files {
            let p = d.join(f);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        d
    }

    #[test]
    fn inspect_service_dir() {
        let tmp = std::env::temp_dir().join(format!("runit-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        svc_dir(&tmp, "nginx", &["run", "check", "finish", "log/run"]);
        let s = inspect_service(&tmp.join("nginx"));
        assert!(s.has_run && s.has_check && s.has_finish && s.has_log && s.has_log_run);
        assert!(!s.down);
        // down file
        fs::write(tmp.join("nginx/down"), "").unwrap();
        let s2 = inspect_service(&tmp.join("nginx"));
        assert!(s2.down);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scan_and_supervise() {
        let tmp = std::env::temp_dir().join(format!("runit-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        svc_dir(&tmp, "b-svc", &["run"]);
        svc_dir(&tmp, "a-svc", &["run", "down"]);
        svc_dir(&tmp, "c-norun", &["readme"]); // no run → skipped
        let svcs = scan_services(&tmp);
        assert_eq!(svcs.len(), 2);
        // lexical order
        assert_eq!(svcs[0].name, "a-svc");
        assert_eq!(svcs[1].name, "b-svc");
        let sup = supervised_set(&tmp);
        assert_eq!(sup.len(), 1);
        assert_eq!(sup[0].name, "b-svc"); // a-svc has down
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sv_commands() {
        assert!(sv_command(Status::Down, "up", true).ok);
        assert!(sv_command(Status::Run, "restart", true).ok);
        assert!(!sv_command(Status::Run, "bogus", true).ok);
        assert!(!sv_command(Status::Run, "up", false).ok);
        let r = sv_command(Status::Run, "term", true);
        assert!(r.message.contains("TERM"));
    }

    #[test]
    fn status_line_format() {
        let l = status_line("nginx", Status::Run, Some(1234), 42);
        assert!(l.contains("nginx"));
        assert!(l.contains("1234"));
        let l2 = status_line("db", Status::Down, None, 0);
        assert!(l2.contains("down"));
    }

    #[test]
    fn svlogd_args() {
        let c = parse_svlod_args(&[
            "svlogd",
            "-tt",
            "-b",
            "500000",
            "-t",
            "86400",
            "/var/log/svc",
        ]);
        assert!(c.timestamps);
        assert_eq!(c.block_size, 500_000);
        assert_eq!(c.rotate_secs, 86400);
        assert_eq!(c.log_dir.as_deref(), Some("/var/log/svc"));
        let c2 = parse_svlod_args(&[]);
        assert_eq!(c2.block_size, 0); // default 0 in struct; real default applied by svlogd
        assert!(!c2.timestamps);
    }

    #[test]
    fn check_and_finish() {
        assert!(check_gates_start(false, None));
        assert!(check_gates_start(true, Some(0)));
        assert!(!check_gates_start(true, Some(1)));
        assert!(finish_invoked(true));
        assert!(!finish_invoked(false));
    }
}
