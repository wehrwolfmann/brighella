//! Running the tools: a process group of its own, a time limit, output to a log,
//! silent (no sound devices) — as `j2me-check` runs them.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The environment every child gets: no sound, no session bus.
pub fn quiet_env() -> Vec<(&'static str, String)> {
    vec![
        ("PULSE_SERVER", "none".into()),
        ("ALSA_CONFIG_PATH", "/dev/null".into()),
        ("AUDIODEV", "null".into()),
        ("SDL_AUDIODRIVER", "dummy".into()),
    ]
}

/// Runs `argv` with stdout and stderr into `log`; kills the whole group at the
/// limit. The exit code, `None` when it was killed or did not start.
pub fn run_logged(
    argv: &[String],
    cwd: Option<&Path>,
    env: &[(&str, String)],
    log: &Path,
    limit: Duration,
) -> Option<i32> {
    use std::os::unix::process::CommandExt;
    let logf = std::fs::File::create(log).ok()?;
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(logf.try_clone().map(Stdio::from).unwrap_or(Stdio::null()))
        .stderr(logf)
        .process_group(0);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    for (k, v) in quiet_env() {
        cmd.env(k, v);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::write(log, format!("{}: {e}\n", argv[0]));
            return None;
        }
    };
    let t = Instant::now();
    loop {
        if let Ok(Some(s)) = child.try_wait() {
            return s.code();
        }
        if t.elapsed() > limit {
            // SAFETY: kill(2) on the group the child leads (process_group(0)).
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
