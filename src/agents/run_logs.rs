//! Run logs of `brighella agents`: which background runs have finished (a
//! last line `EXIT N`), with what code and last words, and which seem stuck
//! (no write for long while a process still holds the log open for writing).
//!
//! A run is started as `(cmd; echo "EXIT $?") > run.log 2>&1`; the agent
//! that started it reads the log's end instead of believing it still runs.

use super::{ago, fit, pad, short_path, Proc, Roots};
use regex::Regex;
use serde::Serialize;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Where a run log stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LogState {
    /// No write for longer than `hung_minutes`, a process still holds it.
    Hung,
    /// The last line is `EXIT N`.
    Finished,
    /// No `EXIT` line and nobody holds it: killed, or the run never writes one.
    NoExit,
    /// A process holds it and wrote to it lately.
    Running,
}

impl LogState {
    pub fn as_str(self) -> &'static str {
        match self {
            LogState::Hung => "hung?",
            LogState::Finished => "finished",
            LogState::NoExit => "no EXIT",
            LogState::Running => "running",
        }
    }
}

/// A process that holds a log open for writing.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LogWriter {
    pub pid: u32,
    pub comm: String,
}

/// One run log.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RunLog {
    pub path: PathBuf,
    pub state: LogState,
    /// N of the last line `EXIT N`.
    pub exit: Option<i32>,
    /// Unix time of the last write (mtime).
    pub modified: u64,
    pub quiet_minutes: u64,
    /// The last line with words in it, before `EXIT` (ANSI colours and
    /// carriage-return progress removed).
    pub last_line: Option<String>,
    pub writers: Vec<LogWriter>,
}

/// The files a pattern names: `~/` expanded, `*` within one path component.
/// A folder that is there but cannot be read goes to `errors`.
pub fn expand_glob(pattern: &str, errors: &mut Vec<String>) -> Vec<PathBuf> {
    let p = crate::j2me::expand(pattern);
    let mut found = vec![PathBuf::from(if p.is_absolute() { "/" } else { "." })];
    for comp in p.components() {
        let name = comp.as_os_str().to_string_lossy();
        if matches!(comp, std::path::Component::RootDir) {
            continue;
        }
        let mut next = Vec::new();
        for base in &found {
            if !name.contains('*') {
                next.push(base.join(&*name));
                continue;
            }
            let rd = match std::fs::read_dir(base) {
                Ok(rd) => rd,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    errors.push(format!("{pattern}: {}: {e}", short_path(base)));
                    continue;
                }
            };
            let mut names: Vec<String> = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.') || name.starts_with('.'))
                .filter(|n| crate::vm_stand::glob_match(&name, n))
                .collect();
            names.sort();
            next.extend(names.into_iter().map(|n| base.join(n)));
        }
        found = next;
    }
    found.into_iter().filter(|f| f.is_file()).collect()
}

/// The end of a file, at most `max` bytes, from a line start.
fn tail(path: &Path, max: u64) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let start = len.saturating_sub(max);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    Ok(if start > 0 {
        text.split_once('\n')
            .map_or(String::new(), |(_, r)| r.to_string())
    } else {
        text
    })
}

/// (N of a last line `EXIT N`, the last line with words before it; the
/// trace lines of `sh -x` — `+ echo …` — are not words of the run).
pub fn read_end(text: &str) -> (Option<i32>, Option<String>) {
    let ansi = Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07]*\x07").unwrap();
    let exit = Regex::new(r"^EXIT[ =:]?\s*(-?\d+)$").unwrap();
    let xtrace = Regex::new(r"^\++ ").unwrap();
    let mut lines = text.lines().rev().filter_map(|l| {
        let l = l.rsplit('\r').find(|p| !p.trim().is_empty()).unwrap_or("");
        let l = ansi.replace_all(l, "");
        let l = l.trim();
        (l.chars().any(char::is_alphanumeric) && !xtrace.is_match(l)).then(|| l.to_string())
    });
    match lines.next() {
        None => (None, None),
        Some(last) => match exit.captures(&last).and_then(|c| c[1].parse().ok()) {
            Some(code) => (Some(code), lines.next()),
            None => (None, Some(last)),
        },
    }
}

/// Which processes hold which of `paths` open for writing (`/proc/PID/fd`
/// links, the access mode from `fdinfo`).
pub fn writers(
    roots: &Roots,
    procs: &[Proc],
    paths: &[PathBuf],
) -> HashMap<PathBuf, Vec<LogWriter>> {
    let mut out: HashMap<PathBuf, Vec<LogWriter>> = HashMap::new();
    if paths.is_empty() {
        return out;
    }
    for p in procs {
        let dir = roots.proc.join(p.pid.to_string());
        // pre-review: allow swallowed-failure — the process ended meanwhile, or is
        // another user's (no access): it holds none of our logs we could tell.
        let Ok(rd) = std::fs::read_dir(dir.join("fd")) else {
            continue;
        };
        for e in rd.flatten() {
            // pre-review: allow swallowed-failure — the descriptor was closed meanwhile.
            let Ok(target) = std::fs::read_link(e.path()) else {
                continue;
            };
            if !paths.contains(&target) {
                continue;
            }
            // pre-review: allow swallowed-failure — the descriptor was closed meanwhile.
            let Ok(info) = std::fs::read_to_string(dir.join("fdinfo").join(e.file_name())) else {
                continue;
            };
            let flags = info
                .lines()
                .find_map(|l| l.strip_prefix("flags:"))
                .and_then(|f| u32::from_str_radix(f.trim(), 8).ok());
            if flags.is_some_and(|f| f & 3 != 0) {
                let list = out.entry(target).or_default();
                if !list.iter().any(|w| w.pid == p.pid) {
                    list.push(LogWriter {
                        pid: p.pid,
                        comm: p.comm.clone(),
                    });
                }
            }
        }
    }
    out
}

/// Every log the patterns name, at `now` (Unix seconds), and what could not
/// be read (a folder of a pattern, a log): such a log is not taken for one
/// that ended without `EXIT`.
pub fn scan(
    patterns: &[String],
    hung_minutes: u64,
    roots: &Roots,
    procs: &[Proc],
    now: u64,
) -> (Vec<RunLog>, Vec<String>) {
    let mut errors = Vec::new();
    let mut paths: Vec<PathBuf> = Vec::new();
    for pat in patterns {
        for f in expand_glob(pat, &mut errors) {
            let f = std::fs::canonicalize(&f).unwrap_or(f);
            if !paths.contains(&f) {
                paths.push(f);
            }
        }
    }
    let held = writers(roots, procs, &paths);
    let mut logs = Vec::new();
    for path in paths {
        let read = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .and_then(|m| Ok((m, tail(&path, 64 * 1024)?)));
        let (modified, text) = match read {
            Ok(r) => r,
            Err(e) => {
                errors.push(format!("{}: {e}", short_path(&path)));
                continue;
            }
        };
        let modified = modified
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let quiet_minutes = now.saturating_sub(modified) / 60;
        let (exit, last_line) = read_end(&text);
        let writers = held.get(&path).cloned().unwrap_or_default();
        let state = match (exit, writers.is_empty()) {
            (Some(_), _) => LogState::Finished,
            (None, true) => LogState::NoExit,
            (None, false) if quiet_minutes > hung_minutes => LogState::Hung,
            (None, false) => LogState::Running,
        };
        logs.push(RunLog {
            path,
            state,
            exit,
            modified,
            quiet_minutes,
            last_line,
            writers,
        });
    }
    logs.sort_by_key(|l| (l.state, l.quiet_minutes));
    (logs, errors)
}

/// The section of the table: runs that ended in the last `finished_hours`,
/// the running ones, a warning for each that seems stuck, and what could
/// not be read.
pub fn render(
    logs: &[RunLog],
    errors: &[String],
    finished_hours: u64,
    hung_minutes: u64,
) -> String {
    let mut out = render_logs(logs, finished_hours, hung_minutes);
    for e in errors {
        out.push_str(&fit(&format!("run logs: can't read {e}"), 120, false));
        out.push('\n');
    }
    out
}

fn render_logs(logs: &[RunLog], finished_hours: u64, hung_minutes: u64) -> String {
    let shown: Vec<&RunLog> = logs
        .iter()
        .filter(|l| {
            matches!(l.state, LogState::Hung | LogState::Running)
                || l.quiet_minutes < finished_hours * 60
        })
        .collect();
    let mut out = String::from("\n");
    if shown.is_empty() {
        out.push_str(&format!(
            "run logs: none ended in the last {finished_hours}h, none running ({} watched)\n",
            logs.len()
        ));
        return out;
    }
    out.push_str(&format!(
        "{} {:<8} {:>4} {:>7} {}\n",
        pad("RUN LOG", 40),
        "STATE",
        "EXIT",
        "QUIET",
        "LAST LINE"
    ));
    for l in &shown {
        out.push_str(&format!(
            "{} {:<8} {:>4} {:>7} {}\n",
            pad(&fit(&short_path(&l.path), 40, true), 40),
            l.state.as_str(),
            l.exit.map_or("-".into(), |e| e.to_string()),
            ago(Some(l.quiet_minutes)),
            fit(
                l.last_line.as_deref().unwrap_or("-"),
                120 - 40 - 8 - 4 - 7 - 4,
                false
            )
        ));
    }
    for l in shown.iter().filter(|l| l.state == LogState::Hung) {
        let who: Vec<String> = l
            .writers
            .iter()
            .map(|w| format!("{} ({})", w.pid, w.comm))
            .collect();
        let line = format!(
            "possibly hung: {} — no write for {} (over {hung_minutes}m), held by {}",
            fit(&short_path(&l.path), 40, true),
            ago(Some(l.quiet_minutes)),
            who.join(", ")
        );
        out.push_str(&fit(&line, 120, false));
        out.push('\n');
    }
    let hidden = logs.len() - shown.len();
    if hidden > 0 {
        out.push_str(&format!(
            "… and {hidden} logs that ended over {finished_hours}h ago\n"
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn scratch(name: &str) -> PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-run-logs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn set_mtime(p: &Path, unix: u64) {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(unix);
        std::fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    fn proc_holding(root: &Path, pid: u32, comm: &str, files: &[(&Path, &str)]) -> Proc {
        let d = root.join(pid.to_string());
        std::fs::create_dir_all(d.join("fd")).unwrap();
        std::fs::create_dir_all(d.join("fdinfo")).unwrap();
        for (i, (f, flags)) in files.iter().enumerate() {
            let fd = (i + 3).to_string();
            symlink(f, d.join("fd").join(&fd)).unwrap();
            std::fs::write(
                d.join("fdinfo").join(&fd),
                format!("pos:\t0\nflags:\t{flags}\nmnt_id:\t1\n"),
            )
            .unwrap();
        }
        Proc {
            pid,
            ppid: 1,
            comm: comm.into(),
            cmdline: vec![comm.into()],
            cwd: None,
            exe: None,
            cgroup: String::new(),
            started_s: 0.0,
        }
    }

    #[test]
    fn the_end_of_a_log_exit_and_last_words() {
        assert_eq!(
            read_end("Compiling a\ntest result: FAILED. 3 passed; 1 failed\n\nEXIT 4\n"),
            (
                Some(4),
                Some("test result: FAILED. 3 passed; 1 failed".into())
            )
        );
        // Colours, progress after \r, separator lines and blank tails are skipped.
        assert_eq!(
            read_end("\x1b[1;32m   Finished\x1b[0m release\n50%\r100% done\n-----\n  \nEXIT=0\n\n"),
            (Some(0), Some("100% done".into()))
        );
        assert_eq!(
            read_end("running step 3\n"),
            (None, Some("running step 3".into()))
        );
        assert_eq!(read_end("EXIT: -9\n"), (Some(-9), None));
        // A script run with sh -x: its trace of the echo is not the last line.
        assert_eq!(
            read_end("  passed: 184 of 223\n+ echo 'EXIT 4'\nEXIT 4\n"),
            (Some(4), Some("passed: 184 of 223".into()))
        );
        assert_eq!(read_end("++ inner\n"), (None, None));
        // EXIT in the middle is not the end.
        assert_eq!(read_end("EXIT 0\nagain\n"), (None, Some("again".into())));
        assert_eq!(read_end(""), (None, None));
    }

    /// Four logs: finished with 4, a running one, a hung one (held, quiet
    /// for an hour), one that stopped without EXIT; a reader (`tail -f`,
    /// flags O_RDONLY) does not count as a writer; an old finished log is
    /// counted, not listed.
    #[test]
    fn finished_running_hung_and_stopped_logs() {
        let root = scratch("states");
        let proc_root = root.join("proc");
        let now = 1_800_000_000;
        let mut paths = Vec::new();
        for (name, text, age_min) in [
            ("all/run.log", "test result: FAILED. 1 failed\nEXIT 4\n", 35),
            ("build/run.log", "Compiling foo v1\n", 1),
            ("stuck/run.log", "waiting for the VM\n", 61),
            ("killed/run.log", "Compiling bar\n", 20),
            ("old/run.log", "ok\nEXIT 0\n", 60 * 30),
            ("read/run.log", "step 2\n", 90),
        ] {
            let p = root.join("runs").join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            set_mtime(&p, now - age_min * 60);
            paths.push(std::fs::canonicalize(&p).unwrap());
        }
        let procs = vec![
            proc_holding(&proc_root, 100, "cargo", &[(&paths[1], "0100001")]),
            proc_holding(&proc_root, 200, "qemu-system-x86", &[(&paths[2], "02102")]),
            proc_holding(&proc_root, 300, "tail", &[(&paths[5], "0100000")]),
        ];
        let roots = Roots {
            proc: proc_root.clone(),
            sys: root.join("sys"),
        };
        let pattern = format!("{}/runs/*/run.log", root.display());
        let (logs, errors) = scan(&[pattern.clone(), pattern], 30, &roots, &procs, now);
        assert_eq!(logs.len(), 6, "a log named twice is one");
        let by = |n: &str| logs.iter().find(|l| l.path.ends_with(n)).unwrap();
        let f = by("all/run.log");
        assert_eq!(
            (f.state, f.exit, f.quiet_minutes),
            (LogState::Finished, Some(4), 35)
        );
        assert_eq!(
            f.last_line.as_deref(),
            Some("test result: FAILED. 1 failed")
        );
        assert_eq!(by("build/run.log").state, LogState::Running);
        let h = by("stuck/run.log");
        assert_eq!(h.state, LogState::Hung);
        assert_eq!(
            h.writers,
            vec![LogWriter {
                pid: 200,
                comm: "qemu-system-x86".into()
            }]
        );
        assert_eq!(by("killed/run.log").state, LogState::NoExit);
        assert_eq!(
            by("read/run.log").state,
            LogState::NoExit,
            "a reader is not a writer"
        );
        let t = render(&logs, &errors, 12, 30);
        for l in t.lines() {
            assert!(l.chars().count() <= 120, "{l}");
        }
        assert!(
            t.contains("finished    4     35m test result: FAILED. 1 failed"),
            "{t}"
        );
        assert!(t.contains("\npossibly hung: …"), "{t}");
        assert!(
            t.contains(
                "stuck/run.log — no write for 61m (over 30m), held by 200 (qemu-system-x86)\n"
            ),
            "{t}"
        );
        assert!(t.contains("… and 1 logs that ended over 12h ago"), "{t}");
        assert!(!t.contains("old/run.log"), "{t}");
        // The hung one comes first.
        assert!(
            t.find("stuck/run.log").unwrap() < t.find("all/run.log").unwrap(),
            "{t}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn globs_and_nothing_recent() {
        let root = scratch("glob");
        for f in ["a/run.log", "b/run.log", "b/other.log", ".hidden/run.log"] {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "x\nEXIT 0\n").unwrap();
        }
        let got = expand_glob(&format!("{}/*/run.log", root.display()), &mut vec![]);
        assert_eq!(got, vec![root.join("a/run.log"), root.join("b/run.log")]);
        assert_eq!(
            expand_glob(&format!("{}/b/*.log", root.display()), &mut vec![]).len(),
            2
        );
        assert!(expand_glob(&format!("{}/none/*.log", root.display()), &mut vec![]).is_empty());
        let roots = Roots {
            proc: root.join("noproc"),
            sys: root.join("nosys"),
        };
        let (logs, errors) = scan(
            &[format!("{}/a/run.log", root.display())],
            30,
            &roots,
            &[],
            u64::MAX / 2,
        );
        assert_eq!(
            render(&logs, &errors, 12, 30),
            "\nrun logs: none ended in the last 12h, none running (1 watched)\n"
        );
        // A folder and a log that cannot be read are said so, not skipped.
        use std::os::unix::fs::PermissionsExt;
        let locked = root.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        let secret = root.join("a/secret.log");
        std::fs::write(&secret, "x\n").unwrap();
        let mode = |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m));
        mode(&locked, 0o000).unwrap();
        mode(&secret, 0o000).unwrap();
        if std::fs::read_dir(&locked).is_err() {
            // (as root everything can be read: nothing to see then)
            let (logs, errors) = scan(
                &[
                    format!("{}/locked/*.log", root.display()),
                    secret.display().to_string(),
                ],
                30,
                &roots,
                &[],
                u64::MAX / 2,
            );
            assert!(logs.is_empty());
            assert_eq!(errors.len(), 2, "{errors:?}");
            assert!(
                errors[0].contains("locked: Permission denied"),
                "{errors:?}"
            );
            let t = render(&logs, &errors, 12, 30);
            assert!(t.contains("\nrun logs: can't read "), "{t}");
            assert!(t.contains("secret.log: Permission denied"), "{t}");
        }
        mode(&locked, 0o755).unwrap();
        mode(&secret, 0o644).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }
}
