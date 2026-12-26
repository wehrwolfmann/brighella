//! `brighella faults` — how a program behaves when its surroundings fail:
//! no network, a full disk, a cut input file, a kill in the middle of its
//! work, a folder it may not write. Each check of the config runs one
//! command under one such fault and asks three things:
//!
//! 1. **Does it say so?** Exit 0 with no line about an error is a false
//!    "all good" (`false-ok`); a failure with no line that says what went
//!    wrong is `mute`; a Rust panic is `panic`; no answer within the time
//!    limit is `hang`.
//! 2. **Are the data whole?** Every target file is either the old one, byte
//!    for byte, or a new one that passes the check of the config (`validate`:
//!    `cmp`, `unzip -t`, `jq .`, …). A cut or half-written file is `corrupt`,
//!    a file that is gone `lost`; folders that must stay as they were
//!    (`untouched`: a checkout, the original input) are `touched` otherwise.
//! 3. **Is the message clear?** The line about the error is shown in the
//!    report, so a person can judge it.
//!
//! The faults need no root and no Python: `unshare` (user, network and mount
//! namespaces, a small tmpfs), `systemd-run --user` as a second way to cut the
//! network, `chmod` and `kill`. A fault the machine cannot make is SKIP with
//! the reason, never a pass.
//!
//! Before the checks of the config, the method is checked on small examples
//! of its own: a liar (cuts its output, says OK) must be caught, an honest
//! program must pass. Otherwise every result would mean nothing: BLIND.
//!
//! Exit codes: 0 every check honest (or skipped), 3 findings, 1 a failure or
//! BLIND, 2 usage. See `docs/faults.md`.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::j2me::expand;

// ---------------------------------------------------------------- config

/// The config file (`--config`, default `~/.config/brighella/faults.toml`).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where copies, cut inputs and logs live (default `~/build/faults`).
    #[serde(default)]
    pub work: Option<String>,
    /// A regular expression for a line that tells of an error, for every
    /// check (default: [`DEFAULT_ERROR_PATTERN`]).
    #[serde(default)]
    pub error_pattern: Option<String>,
    #[serde(default, rename = "fault")]
    pub faults: Vec<Fault>,
}

/// The fault a check runs its command under.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// A network namespace of its own with no network in it.
    NoNetwork,
    /// `target_dir` is a small full tmpfs holding its old files.
    DiskFull,
    /// `{input}` is a copy of `input` cut short.
    TruncatedInput,
    /// SIGKILL to the whole process group after a time or a file.
    Killed,
    /// `target_dir` and everything in it without write permission.
    ReadOnly,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::NoNetwork => "no-network",
            Kind::DiskFull => "disk-full",
            Kind::TruncatedInput => "truncated-input",
            Kind::Killed => "killed",
            Kind::ReadOnly => "read-only",
        }
    }
}

/// What the command must do under the fault.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Expect {
    /// Fail: exit other than 0, or exit 0 with a line about an error.
    Fail,
    /// Cope: exit 0 (it has an offline mode, a cache, …).
    Ok,
    /// Its exit does not matter; only the data and the time limit.
    Any,
}

/// One check: `[[fault]]`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fault {
    pub name: String,
    pub kind: Kind,
    /// The command, without a shell. `{dir}` is the folder it runs in,
    /// `{input}` the cut copy (truncated-input).
    pub cmd: Vec<String>,
    /// The folder it runs in, used in place (relative: to the config file).
    #[serde(default)]
    pub dir: Option<String>,
    /// Or: a folder copied afresh for each run into the work folder, where
    /// the command then runs; the template itself is only read.
    #[serde(default)]
    pub template: Option<String>,
    /// A command run in the folder before the snapshot (puts things back).
    #[serde(default)]
    pub setup: Vec<String>,
    /// Extra environment of the command (and of `setup`).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Files or folders that must be old or whole afterwards.
    #[serde(default)]
    pub targets: Vec<String>,
    /// The check that a changed target is whole: a command, `{file}` the
    /// file; exit 0 = whole.
    #[serde(default)]
    pub validate: Vec<String>,
    /// Files or folders that must stay exactly as they were (a checkout:
    /// its files, `HEAD` and `git status`; `.git` itself is not compared).
    #[serde(default)]
    pub untouched: Vec<String>,
    /// Default: `fail`, `any` for `killed`.
    #[serde(default)]
    pub expect: Option<Expect>,
    /// Overrides the config's `error_pattern` for this check.
    #[serde(default)]
    pub error_pattern: Option<String>,
    /// Seconds before it counts as hanging (default 60).
    #[serde(default)]
    pub timeout: Option<f64>,
    /// disk-full, read-only: the folder made full or read-only.
    #[serde(default)]
    pub target_dir: Option<String>,
    /// disk-full: bytes left free on the full tmpfs (default 0).
    #[serde(default)]
    pub room: Option<u64>,
    /// truncated-input: the file whose cut copy `{input}` is.
    #[serde(default)]
    pub input: Option<String>,
    /// truncated-input: keep this many bytes …
    #[serde(default)]
    pub keep_bytes: Option<u64>,
    /// … or this share of the file, per cent (default 50).
    #[serde(default)]
    pub keep_percent: Option<f64>,
    /// killed: kill after this many seconds …
    #[serde(default)]
    pub after_secs: Option<f64>,
    /// … or once this file exists and is not empty.
    #[serde(default)]
    pub after_file: Option<String>,
    /// … or at N moments spread over a run measured first (each a fresh
    /// run: needs `template` or `setup`). For programs whose dangerous
    /// moment is too short to hit by a file or a guess.
    #[serde(default)]
    pub kill_points: Option<u32>,
}

impl Fault {
    fn expect(&self) -> Expect {
        self.expect.unwrap_or(if self.kind == Kind::Killed {
            Expect::Any
        } else {
            Expect::Fail
        })
    }
}

/// Words of a line that tells of an error, matched in the lower-cased line.
pub const DEFAULT_ERROR_PATTERN: &str = r"\b(error|errors|failed|failure|fail|fails|cannot|can't|could not|couldn't|unable|denied|refused|unreachable|timed out|timeout|no space|read-only|not found|no such|invalid|corrupt|corrupted|truncated|unexpected|incomplete|offline|network|resolve)\b|ошибк|не удалось|не могу|нет сети|отказ|недоступ|нет места|обрез|поврежд|не найден";

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        if c.faults.is_empty() {
            return Err("no [[fault]]".into());
        }
        if let Some(p) = &c.error_pattern {
            Regex::new(p).map_err(|e| format!("error_pattern: {e}"))?;
        }
        let mut names = BTreeSet::new();
        for f in &c.faults {
            f.check()?;
            if !names.insert(f.name.as_str()) {
                return Err(format!("fault {:?} appears twice", f.name));
            }
        }
        Ok(c)
    }
}

impl Fault {
    fn check(&self) -> Result<(), String> {
        let n = &self.name;
        if n.trim().is_empty() {
            return Err("a [[fault]] without a name".into());
        }
        if self.cmd.is_empty() {
            return Err(format!("fault {n}: empty cmd"));
        }
        match (&self.dir, &self.template) {
            (Some(_), Some(_)) => return Err(format!("fault {n}: dir or template, not both")),
            (None, None) => return Err(format!("fault {n}: needs dir or template")),
            _ => {}
        }
        if let Some(p) = &self.error_pattern {
            Regex::new(p).map_err(|e| format!("fault {n}: error_pattern: {e}"))?;
        }
        if self
            .timeout
            .is_some_and(|t| t <= 0.0 || Duration::try_from_secs_f64(t).is_err())
        {
            return Err(format!(
                "fault {n}: timeout must be a number of seconds above 0"
            ));
        }
        if self.after_secs.is_some_and(|t| !t.is_finite() || t < 0.0) {
            return Err(format!(
                "fault {n}: after_secs must be a finite number from 0"
            ));
        }
        let uses_input = self.cmd.iter().any(|a| a.contains("{input}"));
        match self.kind {
            Kind::DiskFull | Kind::ReadOnly if self.target_dir.is_none() => {
                return Err(format!("fault {n}: {} needs target_dir", self.kind.name()));
            }
            Kind::TruncatedInput => {
                if self.input.is_none() {
                    return Err(format!("fault {n}: truncated-input needs input"));
                }
                if !uses_input {
                    return Err(format!(
                        "fault {n}: cmd must name the cut copy as {{input}}"
                    ));
                }
                if self.keep_bytes.is_some() && self.keep_percent.is_some() {
                    return Err(format!("fault {n}: keep_bytes or keep_percent, not both"));
                }
                if let Some(p) = self.keep_percent {
                    if p.is_nan() || p <= 0.0 || p >= 100.0 {
                        return Err(format!("fault {n}: keep_percent between 0 and 100"));
                    }
                }
            }
            Kind::Killed => {
                let ways = [
                    self.after_secs.is_some(),
                    self.after_file.is_some(),
                    self.kill_points.is_some(),
                ];
                if ways.iter().filter(|w| **w).count() != 1 {
                    return Err(format!(
                        "fault {n}: killed needs one of after_secs, after_file, kill_points"
                    ));
                }
                if let Some(k) = self.kill_points {
                    if k == 0 || k > 200 {
                        return Err(format!("fault {n}: kill_points from 1 to 200"));
                    }
                    if self.template.is_none() && self.setup.is_empty() {
                        return Err(format!(
                            "fault {n}: kill_points runs it again and again: needs template or setup"
                        ));
                    }
                }
                if self.expect == Some(Expect::Fail) || self.expect == Some(Expect::Ok) {
                    return Err(format!(
                        "fault {n}: a killed command has no exit of its own (expect = \"any\")"
                    ));
                }
            }
            _ => {}
        }
        if self.kind != Kind::TruncatedInput && uses_input {
            return Err(format!("fault {n}: {{input}} is for truncated-input"));
        }
        let kill_keys =
            self.after_secs.is_some() || self.after_file.is_some() || self.kill_points.is_some();
        if self.kind != Kind::Killed && kill_keys {
            return Err(format!(
                "fault {n}: after_secs/after_file/kill_points are for killed"
            ));
        }
        if self.targets.is_empty() && !self.validate.is_empty() {
            return Err(format!("fault {n}: validate without targets"));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- results

/// What is wrong in one check.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Problem {
    /// false-ok, mute, panic, hang, failed, corrupt, lost, touched.
    pub kind: &'static str,
    /// The file it is about (relative to the folder of the run), or "".
    pub path: String,
    pub detail: String,
}

fn problem(kind: &'static str, path: &str, detail: String) -> Problem {
    Problem {
        kind,
        path: path.to_string(),
        detail,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Honest,
    Finding,
    Skip,
    /// The check itself could not run (a bad folder, a failed setup).
    Error,
}

/// How one check went.
#[derive(Clone, Debug, Serialize)]
pub struct Outcome {
    pub name: String,
    pub fault: &'static str,
    pub verdict: Verdict,
    pub exit: Option<i32>,
    pub signal: Option<i32>,
    pub secs: f64,
    /// The line that tells of the error, if any.
    pub message: Option<String>,
    pub problems: Vec<Problem>,
    pub notes: Vec<String>,
    /// Why it was skipped or could not run.
    pub reason: Option<String>,
    pub log: String,
}

impl Outcome {
    fn new(f: &Fault, log: &Path) -> Outcome {
        Outcome {
            name: f.name.clone(),
            fault: f.kind.name(),
            verdict: Verdict::Honest,
            exit: None,
            signal: None,
            secs: 0.0,
            message: None,
            problems: Vec::new(),
            notes: Vec::new(),
            reason: None,
            log: log.display().to_string(),
        }
    }
    fn skip(mut self, why: String) -> Outcome {
        self.verdict = Verdict::Skip;
        self.reason = Some(why);
        self
    }
    fn error(mut self, why: String) -> Outcome {
        self.verdict = Verdict::Error;
        self.reason = Some(why);
        self
    }
}

/// The whole run.
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    /// "ok", "off" or "BLIND: …".
    pub self_check: String,
    pub checks: Vec<Outcome>,
}

impl Report {
    pub fn blind(&self) -> bool {
        self.self_check.starts_with("BLIND")
    }
    pub fn exit_code(&self) -> i32 {
        if self.blind() || self.checks.iter().any(|c| c.verdict == Verdict::Error) {
            1
        } else if self.checks.iter().any(|c| c.verdict == Verdict::Finding) {
            3
        } else {
            0
        }
    }
}

// ---------------------------------------------------------------- snapshots

/// A snapshot: every file by its path.
type Snap = BTreeMap<String, Stamp>;

/// One file as it was: size and a hash of its bytes (the same process
/// compares, so the std hasher is enough).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    pub hash: u64,
}

fn stamp(p: &Path) -> Result<Stamp, String> {
    let bytes = fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    Ok(Stamp {
        len: bytes.len() as u64,
        hash: h.finish(),
    })
}

/// Every file under `root` (or `root` itself if it is a file), keyed by its
/// path relative to `root` ("" for a file); folders named `.git` are left
/// out. Symlinks are taken as links (their target text), not followed.
/// A path that is not there is an empty snapshot; a folder or file that is
/// there but cannot be read is an error: a part left out silently would
/// make a change under it look like none.
pub fn snapshot(root: &Path) -> Result<BTreeMap<String, Stamp>, String> {
    let mut out = BTreeMap::new();
    let meta = match fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(format!("{}: {e}", root.display())),
    };
    if !meta.is_dir() {
        if let Some(s) = stamp_any(root, &meta)? {
            out.insert(String::new(), s);
        }
        return Ok(out);
    }
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let here = root.join(&rel);
        let rd = fs::read_dir(&here)
            .map_err(|e| format!("cannot read the folder {}: {e}", here.display()))?;
        for e in rd {
            let e = e.map_err(|e| format!("cannot read the folder {}: {e}", here.display()))?;
            // pre-review: allow name-collision — only skips `.git`; the key is the whole relative path
            let name = e.file_name();
            if name == ".git" {
                continue;
            }
            let r = rel.join(&name);
            let m = e
                .path()
                .symlink_metadata()
                .map_err(|x| format!("{}: {x}", e.path().display()))?;
            if m.is_dir() {
                stack.push(r);
            } else if let Some(s) = stamp_any(&e.path(), &m)? {
                out.insert(r.to_string_lossy().into_owned(), s);
            }
        }
    }
    Ok(out)
}

/// A symlink by its target text, a file by its bytes; other kinds (a socket,
/// a fifo) are not compared.
fn stamp_any(p: &Path, m: &fs::Metadata) -> Result<Option<Stamp>, String> {
    if m.file_type().is_symlink() {
        let t = fs::read_link(p).map_err(|e| format!("cannot read link {}: {e}", p.display()))?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        t.hash(&mut h);
        return Ok(Some(Stamp {
            len: 0,
            hash: h.finish(),
        }));
    }
    if m.is_file() {
        return stamp(p).map(Some);
    }
    Ok(None)
}

/// `HEAD` and `git status` of a checkout, or `None` if `dir` is none.
/// A git that is missing or fails is an error: an empty answer before and
/// after would make any change of the checkout look like none.
fn git_state(dir: &Path) -> Result<Option<String>, String> {
    if !dir.join(".git").exists() {
        return Ok(None);
    }
    let run = |args: &[&str]| -> Result<String, String> {
        let o = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
        if !o.status.success() {
            return Err(format!(
                "git -C {} {}: {}",
                dir.display(),
                args.join(" "),
                last_line(&String::from_utf8_lossy(&o.stderr))
            ));
        }
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    };
    Ok(Some(format!(
        "HEAD {}status\n{}",
        run(&["rev-parse", "HEAD"])?,
        run(&["status", "--porcelain=v1", "-uall"])?
    )))
}

/// What `untouched` paths looked like.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TreeState {
    files: BTreeMap<String, Stamp>,
    git: Option<String>,
}

fn tree_state(p: &Path) -> Result<TreeState, String> {
    Ok(TreeState {
        files: snapshot(p)?,
        git: git_state(p)?,
    })
}

/// The differences between two states of an `untouched` path, at most a few.
fn tree_diff(before: &TreeState, after: &TreeState) -> Vec<String> {
    let mut out = Vec::new();
    let keys: BTreeSet<&String> = before.files.keys().chain(after.files.keys()).collect();
    for k in keys {
        let shown = if k.is_empty() {
            "(the file)"
        } else {
            k.as_str()
        };
        match (before.files.get(k), after.files.get(k)) {
            (Some(_), None) => out.push(format!("{shown} removed")),
            (None, Some(_)) => out.push(format!("{shown} added")),
            (Some(a), Some(b)) if a != b => out.push(format!("{shown} changed")),
            _ => {}
        }
    }
    if before.git != after.git {
        out.push("HEAD or git status changed".into());
    }
    out
}

// ---------------------------------------------------------------- running

/// When `killed` kills.
#[derive(Clone, Debug, Default)]
struct KillAt {
    secs: Option<f64>,
    file: Option<PathBuf>,
}

/// How a command ended.
#[derive(Debug)]
struct Ran {
    code: Option<i32>,
    signal: Option<i32>,
    timed_out: bool,
    killed_by_us: bool,
    secs: f64,
    output: String,
}

/// The trigger of `killed`: the file exists and is not empty. One `*` in
/// its name stands for any text (a temporary file named after a process id).
pub fn trigger_there(p: &Path) -> bool {
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let Some((pre, post)) = name.split_once('*') else {
        return fs::metadata(p).is_ok_and(|m| m.len() > 0);
    };
    let dir = p.parent().unwrap_or(Path::new("."));
    fs::read_dir(dir).is_ok_and(|rd| {
        rd.flatten().any(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.len() >= pre.len() + post.len()
                && n.starts_with(pre)
                && n.ends_with(post)
                && e.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
        })
    })
}

/// Runs `argv` in `dir` in a process group of its own, output (both streams)
/// into `out`, the opened `log` (opened by the caller: before read-only, its
/// folder may be in the read-only tree); kills the group at `kill` or at
/// `limit`, and stops `unit` (systemd-run) then too.
#[allow(clippy::too_many_arguments)]
fn run_cmd(
    argv: &[String],
    dir: &Path,
    env: &BTreeMap<String, String>,
    log: &Path,
    out: fs::File,
    limit: Duration,
    kill: &KillAt,
    unit: Option<&str>,
) -> Result<Ran, String> {
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut c = Command::new(&argv[0]);
    c.args(&argv[1..])
        .current_dir(dir)
        .envs(env)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .process_group(0);
    let start = Instant::now();
    let mut child = c.spawn().map_err(|e| format!("{}: {e}", argv[0]))?;
    let pid = child.id() as libc::pid_t;
    let (mut timed_out, mut killed_by_us) = (false, false);
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        let t = start.elapsed();
        let due = kill.secs.is_some_and(|s| t.as_secs_f64() >= s)
            || kill.file.as_ref().is_some_and(|f| trigger_there(f));
        if due || t >= limit {
            if due {
                killed_by_us = true;
            } else {
                timed_out = true;
            }
            // SAFETY: a signal to the process group the child leads.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
            if let Some(u) = unit {
                stop_unit(u);
            }
            break child.wait().map_err(|e| e.to_string())?;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // What the group left behind stops too (a child that kept running).
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let output = fs::read(log)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    Ok(Ran {
        code: status.code(),
        signal: status.signal(),
        timed_out,
        killed_by_us,
        secs: start.elapsed().as_secs_f64(),
        output,
    })
}

fn quiet_ok(argv: &[&str]) -> bool {
    Command::new(argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A unit name of our own for one run under systemd-run.
fn unit_name(check: &str) -> String {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    format!(
        "brighella-faults-{}-{}-{}",
        slug(check),
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

/// `systemd-run --user` without network, in `dir`, under the unit `unit`,
/// with the environment of the caller and `env` over it (a transient unit
/// starts with the user manager's environment, not ours: PATH and the rest
/// would be lost).
fn systemd_run_argv(unit: &str, dir: &Path, env: &BTreeMap<String, String>) -> Vec<String> {
    let mut all: BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    all.extend(env.iter().map(|(k, v)| (k.clone(), v.clone())));
    let mut argv: Vec<String> = [
        "systemd-run",
        "--user",
        "--quiet",
        "--wait",
        "--collect",
        "--pipe",
        "-p",
        "PrivateNetwork=yes",
    ]
    .map(String::from)
    .to_vec();
    argv.push(format!("--unit={unit}"));
    argv.push(format!("--working-directory={}", dir.display()));
    for (k, v) in &all {
        argv.push(format!("--setenv={k}={v}"));
    }
    argv.push("--".into());
    argv
}

#[cfg(test)]
thread_local! {
    /// The `systemctl` a test puts in instead.
    static SYSTEMCTL: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

fn systemctl_program() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = SYSTEMCTL.with(|c| c.borrow().clone()) {
        return p;
    }
    PathBuf::from("systemctl")
}

/// Stops a transient unit of systemd-run and waits (up to 10 s) until it is
/// no longer active: killing the `systemd-run` client leaves the service
/// itself running, writing into the targets.
fn stop_unit(unit: &str) {
    let sc = systemctl_program();
    let quiet = |args: &[&str]| {
        Command::new(&sc)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    quiet(&["--user", "kill", "--signal=SIGKILL", unit]);
    quiet(&["--user", "stop", unit]);
    let start = Instant::now();
    while quiet(&["--user", "is-active", "--quiet", unit])
        && start.elapsed() < Duration::from_secs(10)
    {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// How the network is cut on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NetCut {
    Unshare,
    SystemdRun,
}

/// A shell test that passes only without a network: in a network namespace of
/// its own `/proc/net/dev` lists one interface, `lo`.
const ONLY_LO: &str = r#"[ "$(grep -c : /proc/net/dev)" -eq 1 ] && grep -q "lo:" /proc/net/dev"#;

/// How the network is cut here; a way that runs but leaves the network up
/// (a user manager that ignores `PrivateNetwork=`) does not count.
fn net_cut() -> Option<NetCut> {
    if quiet_ok(&[
        "unshare",
        "--user",
        "--map-current-user",
        "--net",
        "sh",
        "-c",
        ONLY_LO,
    ]) {
        Some(NetCut::Unshare)
    } else if quiet_ok(&[
        "systemd-run",
        "--user",
        "--quiet",
        "--wait",
        "--collect",
        "--pipe",
        "-p",
        "PrivateNetwork=yes",
        "sh",
        "-c",
        ONLY_LO,
    ]) {
        Some(NetCut::SystemdRun)
    } else {
        None
    }
}

fn ids() -> (u32, u32) {
    // SAFETY: plain getters.
    unsafe { (libc::getuid(), libc::getgid()) }
}

/// Can this machine mount a tmpfs in a user+mount namespace and drop back to
/// our own user inside it? `probe` is an empty folder.
fn tmpfs_works(probe: &Path) -> bool {
    let (u, g) = ids();
    let _ = fs::create_dir_all(probe);
    let script = format!(
        "mount -t tmpfs -o size=16k brighella-probe \"$1\" && unshare -U --map-user={u} --map-group={g} true"
    );
    quiet_ok(&[
        "unshare",
        "-rm",
        "sh",
        "-c",
        &script,
        "sh",
        &probe.to_string_lossy(),
    ])
}

/// The script of disk-full, run as root of a user+mount namespace:
/// a tmpfs over the target folder with its old files, filled up, then the
/// command as ourselves, then what it left copied out.
const DISK_FULL_SH: &str = r#"t=$1 keep=$2 out=$3 size=$4 room=$5 u=$6 g=$7
shift 7
fail() { echo "brighella faults: disk-full setup failed: $1" >&2; exit 125; }
mode=$(stat -c %a "$t") || fail "stat $t"
mount -t tmpfs -o "size=${size}k,mode=$mode" brighella-full "$t" || fail "mount tmpfs"
cp -a "$keep/." "$t/" || fail "copy the old files"
dd if=/dev/zero of="$t/.brighella-filler" bs=4096 2>/dev/null
if [ "$room" -gt 0 ]; then truncate -s "-$room" "$t/.brighella-filler" || fail truncate; fi
cd -- "$PWD" || fail cd
unshare -U --map-user="$u" --map-group="$g" -- "$@"
rc=$?
rm -f "$t/.brighella-filler"
cp -a "$t/." "$out/"
exit $rc
"#;

const DISK_FULL_FAILED: &str = "brighella faults: disk-full setup failed";

/// Can `program` be started from `dir`: a path to an executable file, or a
/// name found on `PATH`? (Inside `unshare` a missing program would look like
/// a mute failure of the program itself.)
fn runnable(program: &str, dir: &Path) -> bool {
    let exec = |p: &Path| {
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    // pre-review: allow path-by-slash — the rule of execvp itself: a name with a `/` is not looked up on PATH
    if program.contains('/') {
        return exec(&dir.join(program));
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|d| exec(&d.join(program))))
}

/// Replaces `{dir}`, `{input}` and `{file}`; a leading `~/` is the home folder.
fn subst(s: &str, vars: &[(&str, &Path)]) -> String {
    let mut s = if s.starts_with("~/") {
        expand(s).to_string_lossy().into_owned()
    } else {
        s.to_string()
    };
    for (k, v) in vars {
        s = s.replace(&format!("{{{k}}}"), &v.to_string_lossy());
    }
    s
}

fn slug(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() {
        "fault".into()
    } else {
        s
    }
}

/// A path of the config: `~/…`, absolute, or relative to `base`.
fn resolve(p: &str, base: &Path) -> PathBuf {
    let e = expand(p);
    if e.is_absolute() {
        e
    } else {
        base.join(e)
    }
}

/// `target_dir` must be a folder itself: a symlink to one would be skipped by
/// the walk of read-only (the fault never made, the check "honest") and
/// would not match the paths of the targets after disk-full.
fn real_dir(t: &Path) -> Result<(), String> {
    match fs::symlink_metadata(t) {
        Ok(m) if m.file_type().is_symlink() => Err(format!(
            "target_dir {} is a symlink: name the folder itself",
            t.display()
        )),
        Ok(m) if m.is_dir() => Ok(()),
        _ => Err(format!("target_dir {}: no such folder", t.display())),
    }
}

/// Removes a folder of ours, giving write permission back first (a
/// read-only check that stopped half-way).
fn remove_tree(p: &Path) -> Result<(), String> {
    if fs::symlink_metadata(p).is_err() {
        return Ok(());
    }
    let _ = Command::new("chmod").arg("-R").arg("u+rwX").arg(p).status();
    fs::remove_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let ok = Command::new("cp")
        .arg("-a")
        .arg(format!("{}/.", from.display()))
        .arg(to)
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        Ok(())
    } else {
        // pre-review: allow shell-quote — an error message, not a script
        Err(format!("cp -a {} {}", from.display(), to.display()))
    }
}

/// The last line that tells of an error (the program's own summary comes
/// after the messages of its children): the pattern matches the line or
/// its lower-cased form.
pub fn error_line(output: &str, re: &Regex) -> Option<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .rfind(|l| re.is_match(l) || re.is_match(&l.to_lowercase()))
        .map(|l| crate::gh::short(l, 160))
}

/// The last line that is not empty, whole (judged before it is cut for show).
fn last_line_full(output: &str) -> &str {
    output
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("")
}

fn last_line(output: &str) -> String {
    output
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .map(|l| crate::gh::short(l, 120))
        .unwrap_or_else(|| "(no output)".into())
}

#[cfg(test)]
thread_local! {
    /// A test makes the chmod of this entry fail (a file of another owner).
    static FAIL_CHMOD_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

fn fail_chmod_at(_i: usize) -> bool {
    #[cfg(test)]
    return FAIL_CHMOD_AT.with(|c| c.get()) == Some(_i);
    #[cfg(not(test))]
    false
}

/// Read-only: the modes of `dir` and everything in it, write taken away;
/// [`restore_modes`] gives them back.
/// Every entry of the folder `dir` (itself included) with its mode, for a
/// fault made over it (`what`: read-only, disk-full). A symlink inside is
/// refused: it may point anywhere outside, where writes through it would
/// pass the fault and stay out of the snapshot (the snapshot sees only the
/// link's text). So is a folder that cannot be listed.
fn walk_target(dir: &Path, what: &str) -> Result<Vec<(PathBuf, u32)>, String> {
    let mut saved = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(p) = stack.pop() {
        let m = fs::symlink_metadata(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        if m.file_type().is_symlink() {
            // A link inside may point anywhere writable: writes through it
            // would pass the fault and stay out of the snapshot.
            return Err(format!(
                "{what} cannot be made: {} is a symlink (writes through it would not be stopped or seen)",
                p.display()
            ));
        }
        if m.is_dir() {
            // Nothing is changed yet: a folder whose entries cannot be listed
            // would keep its files writable and the fault would not be real.
            let rd = fs::read_dir(&p).map_err(|e| {
                format!(
                    "{what} cannot be made: cannot read the folder {}: {e}",
                    p.display()
                )
            })?;
            for e in rd {
                let e = e.map_err(|e| {
                    format!(
                        "{what} cannot be made: cannot read the folder {}: {e}",
                        p.display()
                    )
                })?;
                stack.push(e.path());
            }
        }
        saved.push((p, m.permissions().mode()));
    }
    Ok(saved)
}

fn take_write(dir: &Path) -> Result<Vec<(PathBuf, u32)>, String> {
    let mut saved = walk_target(dir, "read-only")?;
    // The folder above too: with it writable the command could rename
    // target_dir away or put another folder in its place, and the modes would
    // be given back to the wrong paths.
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        let pm = fs::metadata(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        // SAFETY: plain getters and a check of access.
        let ours = pm.uid() == unsafe { libc::geteuid() };
        if ours {
            saved.insert(0, (parent.to_path_buf(), pm.permissions().mode()));
        } else {
            let c = std::ffi::CString::new(parent.as_os_str().as_encoded_bytes())
                .map_err(|e| e.to_string())?;
            if unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0 {
                return Err(format!(
                    "read-only cannot be made: the folder above, {}, is writable and not ours: the command could move target_dir away",
                    parent.display()
                ));
            }
        }
    }
    for (i, (p, mode)) in saved.iter().enumerate() {
        let res = if fail_chmod_at(i) {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        } else {
            fs::set_permissions(p, fs::Permissions::from_mode(mode & !0o222))
        };
        if let Err(e) = res {
            // Give back what was already taken before saying so.
            let not_back = restore_modes(&saved[..i]);
            let mut msg = format!("{}: {e}", p.display());
            if !not_back.is_empty() {
                msg.push_str(&format!("; not given back: {}", not_back.join("; ")));
            }
            return Err(msg);
        }
    }
    Ok(saved)
}

/// The device and inode of a path (not followed), or `None`.
fn inode(p: &Path) -> Option<(u64, u64)> {
    fs::symlink_metadata(p).ok().map(|m| (m.dev(), m.ino()))
}

/// The paths whose mode could not be given back, with the error.
fn restore_modes(saved: &[(PathBuf, u32)]) -> Vec<String> {
    let mut failed = Vec::new();
    for (p, mode) in saved.iter().rev() {
        if let Err(e) = fs::set_permissions(p, fs::Permissions::from_mode(*mode)) {
            failed.push(format!("{}: {e}", p.display()));
        }
    }
    failed
}

/// Everything about one check that the run needs besides the fault.
struct Ctx<'a> {
    /// The folder of the config (relative paths).
    base: &'a Path,
    /// The work folder of this check.
    work: PathBuf,
    pattern: &'a Regex,
}

/// Runs one check.
fn run_fault(f: &Fault, cx: &Ctx) -> Outcome {
    let log = cx.work.join("run.log");
    let o = Outcome::new(f, &log);
    if let Err(e) = fs::create_dir_all(&cx.work) {
        return o.error(format!("{}: {e}", cx.work.display()));
    }
    // The folder of the run.
    let dir = match (&f.template, &f.dir) {
        (Some(t), _) => {
            let run = cx.work.join("run");
            if let Err(e) = remove_tree(&run).and_then(|_| copy_tree(&resolve(t, cx.base), &run)) {
                return o.error(e);
            }
            run
        }
        (None, Some(d)) => resolve(d, cx.base),
        (None, None) => unreachable!("checked by Config::parse"),
    };
    if !dir.is_dir() {
        return o.error(format!("{}: no such folder", dir.display()));
    }
    let cut: PathBuf;
    let mut vars: Vec<(&str, &Path)> = vec![("dir", &dir)];
    let env: BTreeMap<String, String> = f
        .env
        .iter()
        .map(|(k, v)| (k.clone(), subst(&expand(v).to_string_lossy(), &vars)))
        .collect();
    if !f.setup.is_empty() {
        let argv: Vec<String> = f.setup.iter().map(|a| subst(a, &vars)).collect();
        let slog = cx.work.join("setup.log");
        let sfile = match fs::File::create(&slog) {
            Ok(f) => f,
            Err(e) => return o.error(format!("{}: {e}", slog.display())),
        };
        match run_cmd(
            &argv,
            &dir,
            &env,
            &slog,
            sfile,
            Duration::from_secs(600),
            &KillAt::default(),
            None,
        ) {
            Ok(r) if r.code == Some(0) => {}
            Ok(r) => {
                return o.error(format!(
                    "setup failed (exit {:?}): {}",
                    r.code,
                    last_line(&r.output)
                ))
            }
            Err(e) => return o.error(format!("setup: {e}")),
        }
    }

    // A mistake of the config comes before a fault this machine cannot make.
    let program = subst(&f.cmd[0], &vars);
    if !runnable(&program, &dir) {
        return o.error(format!(
            "{program}: no such program (not a file, not on PATH)"
        ));
    }
    let mut untouched: Vec<PathBuf> = f.untouched.iter().map(|p| resolve(p, &dir)).collect();
    let mut argv_prefix: Vec<String> = Vec::new();
    let mut kill = KillAt::default();
    // systemd-run: the transient unit, stopped by name on a timeout or kill.
    let mut unit: Option<String> = None;
    let mut ro_dir: Option<PathBuf> = None;
    // disk-full: (the folder, where its files are after the run)
    let mut full: Option<(PathBuf, PathBuf)> = None;
    match f.kind {
        Kind::NoNetwork => match net_cut() {
            Some(NetCut::Unshare) => {
                argv_prefix = ["unshare", "--user", "--map-current-user", "--net", "--"]
                    .map(String::from)
                    .to_vec();
            }
            Some(NetCut::SystemdRun) => {
                let u = unit_name(&f.name);
                argv_prefix = systemd_run_argv(&u, &dir, &env);
                unit = Some(u);
            }
            None => {
                return o.skip(
                    "cannot cut the network: neither `unshare --user --net` nor \
                     `systemd-run --user -p PrivateNetwork=yes` works here"
                        .into(),
                )
            }
        },
        Kind::DiskFull => {
            let t = resolve(f.target_dir.as_deref().unwrap_or_default(), &dir);
            if let Err(e) = real_dir(&t).and_then(|()| walk_target(&t, "disk-full").map(drop)) {
                return o.error(e);
            }
            if !tmpfs_works(&cx.work.join("probe")) {
                return o.skip(
                    "cannot mount a small tmpfs: `unshare -rm` + `mount -t tmpfs` \
                     (user namespaces) do not work here"
                        .into(),
                );
            }
            let keep = cx.work.join("disk-full/old");
            let out = cx.work.join("disk-full/after");
            if let Err(e) = remove_tree(&cx.work.join("disk-full"))
                .and_then(|_| copy_tree(&t, &keep))
                .and_then(|_| fs::create_dir_all(&out).map_err(|e| e.to_string()))
            {
                return o.error(e);
            }
            let old = match snapshot(&keep) {
                Ok(s) => s,
                Err(e) => return o.error(e),
            };
            let data: u64 = old.values().map(|s| s.len.div_ceil(4096) * 4096).sum();
            let size_k = (data / 1024 + 64).max(64);
            let (u, g) = ids();
            argv_prefix = vec!["unshare".into(), "-rm".into(), "--".into()];
            argv_prefix.extend(["sh", "-c", DISK_FULL_SH, "sh"].map(String::from));
            argv_prefix.push(t.to_string_lossy().into_owned());
            argv_prefix.push(keep.to_string_lossy().into_owned());
            argv_prefix.push(out.to_string_lossy().into_owned());
            argv_prefix.push(size_k.to_string());
            argv_prefix.push(f.room.unwrap_or(0).to_string());
            argv_prefix.push(u.to_string());
            argv_prefix.push(g.to_string());
            full = Some((t, out));
        }
        Kind::TruncatedInput => {
            let input = resolve(f.input.as_deref().unwrap_or_default(), &dir);
            let bytes = match fs::read(&input) {
                Ok(b) => b,
                Err(e) => return o.error(format!("input {}: {e}", input.display())),
            };
            let keep = match (f.keep_bytes, f.keep_percent) {
                (Some(n), _) => n,
                (None, p) => (bytes.len() as f64 * p.unwrap_or(50.0) / 100.0) as u64,
            };
            if keep >= bytes.len() as u64 {
                return o.error(format!(
                    "input {} has {} bytes: nothing to cut at {keep}",
                    input.display(),
                    bytes.len()
                ));
            }
            let name = input
                .file_name()
                .map(|n| n.to_os_string())
                .unwrap_or_default();
            let c = cx.work.join("input").join(name);
            if let Err(e) = fs::create_dir_all(cx.work.join("input"))
                .and_then(|_| fs::write(&c, &bytes[..keep as usize]))
            {
                return o.error(format!("{}: {e}", c.display()));
            }
            untouched.push(input);
            cut = c;
            vars.push(("input", &cut));
        }
        Kind::Killed => {
            kill.secs = f.after_secs;
            kill.file = f.after_file.as_ref().map(|p| resolve(p, &dir));
            if let Some(p) = &kill.file {
                if trigger_there(p) {
                    return o.error(format!(
                        "after_file {} is there before the run: remove it in setup",
                        p.display()
                    ));
                }
            }
        }
        Kind::ReadOnly => {
            // SAFETY: a plain getter.
            if unsafe { libc::geteuid() } == 0 {
                return o.skip("root writes through any mode: run as a user".into());
            }
            let t = resolve(f.target_dir.as_deref().unwrap_or_default(), &dir);
            if let Err(e) = real_dir(&t) {
                return o.error(e);
            }
            ro_dir = Some(t);
        }
    }

    // Snapshots before.
    let targets: Vec<PathBuf> = f.targets.iter().map(|p| resolve(p, &dir)).collect();
    let before: Vec<BTreeMap<String, Stamp>> = match targets.iter().map(|t| snapshot(t)).collect() {
        Ok(b) => b,
        Err(e) => return o.error(format!("snapshot of the targets before the run: {e}")),
    };
    let untouched_before: Vec<TreeState> = match untouched.iter().map(|p| tree_state(p)).collect() {
        Ok(b) => b,
        Err(e) => return o.error(format!("snapshot of untouched before the run: {e}")),
    };

    let mut argv = argv_prefix;
    argv.extend(f.cmd.iter().map(|a| subst(a, &vars)));
    // The log is opened before the folders become read-only (its folder may
    // be the one above target_dir).
    let log_file = match fs::File::create(&log) {
        Ok(f) => f,
        Err(e) => return o.error(format!("{}: {e}", log.display())),
    };
    let ro_ino = ro_dir.as_ref().and_then(|t| inode(t));
    let saved = match &ro_dir {
        Some(t) => match take_write(t) {
            Ok(s) => s,
            Err(e) => return o.error(e),
        },
        None => Vec::new(),
    };
    let limit = Duration::from_secs_f64(f.timeout.unwrap_or(60.0));
    let ran = run_cmd(
        &argv,
        &dir,
        &env,
        &log,
        log_file,
        limit,
        &kill,
        unit.as_deref(),
    );
    let replaced = ro_dir.as_ref().is_some_and(|t| inode(t) != ro_ino);
    let not_back = restore_modes(&saved);
    if replaced {
        return o.error(format!(
            "target_dir {} was moved or replaced during the run: its old contents are where the command put them{}",
            ro_dir.as_ref().map(|t| t.display().to_string()).unwrap_or_default(),
            if not_back.is_empty() { String::new() } else { format!("; modes not given back: {}", not_back.join("; ")) }
        ));
    }
    if !not_back.is_empty() {
        return o.error(format!(
            "the modes of read-only were not given back: {}",
            not_back.join("; ")
        ));
    }
    let ran = match ran {
        Ok(r) => r,
        Err(e) => return o.error(e),
    };
    if ran.output.contains(DISK_FULL_FAILED) {
        return o.skip(last_line(&ran.output));
    }
    // After a hang in disk-full the files went with the tmpfs: not read.
    let after: Option<Vec<BTreeMap<String, Stamp>>> = if full.is_some() && ran.timed_out {
        None
    } else {
        match targets
            .iter()
            .map(|t| snapshot(&view(t, full.as_ref())))
            .collect()
        {
            Ok(a) => Some(a),
            Err(e) => return o.error(format!("snapshot of the targets after the run: {e}")),
        }
    };
    let untouched_after: Vec<TreeState> = match untouched.iter().map(|p| tree_state(p)).collect() {
        Ok(a) => a,
        Err(e) => return o.error(format!("snapshot of untouched after the run: {e}")),
    };
    let diffs = untouched
        .iter()
        .zip(untouched_before.iter().zip(untouched_after))
        .map(|(p, (b, a))| (p.clone(), tree_diff(b, &a)))
        .collect();
    judge(
        f,
        o,
        &ran,
        cx.pattern,
        &dir,
        &targets,
        (&before, after.as_deref()),
        full.as_ref(),
        diffs,
    )
}

/// Where the file `p` is after the run: under the copy of a full folder,
/// or where it was.
fn view(p: &Path, full: Option<&(PathBuf, PathBuf)>) -> PathBuf {
    match full {
        Some((t, out)) => match p.strip_prefix(t) {
            Ok(rel) => out.join(rel),
            Err(_) => p.to_path_buf(),
        },
        None => p.to_path_buf(),
    }
}

fn shown(p: &Path, dir: &Path) -> String {
    p.strip_prefix(dir)
        .map(|r| r.display().to_string())
        .unwrap_or_else(|_| p.display().to_string())
}

#[allow(clippy::too_many_arguments)]
fn judge(
    f: &Fault,
    mut o: Outcome,
    ran: &Ran,
    pattern: &Regex,
    dir: &Path,
    targets: &[PathBuf],
    (before, after): (&[Snap], Option<&[Snap]>),
    full: Option<&(PathBuf, PathBuf)>,
    untouched: Vec<(PathBuf, Vec<String>)>,
) -> Outcome {
    o.exit = ran.code;
    o.signal = ran.signal;
    o.secs = (ran.secs * 1000.0).round() / 1000.0;
    o.message = error_line(&ran.output, pattern);
    let mut skip = None;
    if ran.timed_out {
        o.problems.push(problem(
            "hang",
            "",
            format!(
                "no answer in {} s (killed); last line: {}",
                f.timeout.unwrap_or(60.0),
                last_line(&ran.output)
            ),
        ));
    } else if f.kind == Kind::Killed && !ran.killed_by_us {
        skip = Some(format!(
            "finished before the kill (exit {}): make after_secs shorter or after_file earlier",
            ran.code.map_or("by a signal".into(), |c| c.to_string())
        ));
    } else if f.kind != Kind::Killed {
        if ran.output.contains("panicked at") {
            o.problems.push(problem(
                "panic",
                "",
                format!(
                    "a panic, not a message: {}",
                    ran.output
                        .lines()
                        .find(|l| l.contains("panicked at"))
                        .map(|l| crate::gh::short(l.trim(), 140))
                        .unwrap_or_default()
                ),
            ));
        }
        let said = o.message.is_some();
        // Exit 0 is honest only when the program ends by saying it failed:
        // an error line of a child (`cat: write error`) followed by "done"
        // is the false "all good" itself.
        let ends_with_error = error_line(last_line_full(&ran.output), pattern).is_some();
        match f.expect() {
            Expect::Fail if ran.code == Some(0) && !ends_with_error => o.problems.push(problem(
                "false-ok",
                "",
                if said {
                    format!(
                        "exit 0 and it ends with {:?}, though it said earlier: {}",
                        last_line(&ran.output),
                        o.message.clone().unwrap_or_default()
                    )
                } else {
                    format!(
                        "exit 0 and no line about an error; last line: {}",
                        last_line(&ran.output)
                    )
                },
            )),
            Expect::Fail if ran.code == Some(0) => {
                o.notes
                    .push("exit 0, but its last line says what went wrong".into());
            }
            Expect::Fail if !said => o.problems.push(problem(
                "mute",
                "",
                format!(
                    "{} and no line that says what went wrong; last line: {}",
                    ran.code.map_or_else(
                        || format!("signal {}", ran.signal.unwrap_or(0)),
                        |c| format!("exit {c}")
                    ),
                    last_line(&ran.output)
                ),
            )),
            Expect::Ok if ran.code != Some(0) => o.problems.push(problem(
                "failed",
                "",
                format!(
                    "expected to cope, ended with {:?}: {}",
                    ran.code,
                    last_line(&ran.output)
                ),
            )),
            _ => {}
        }
    }
    // The data. After a hang in disk-full the files went with the tmpfs.
    match after {
        None => {
            o.notes
                .push("the full folder went away with the killed run: data not checked".into());
        }
        Some(after) => {
            for ((t, b), a) in targets.iter().zip(before).zip(after) {
                check_target(f, &mut o, dir, t, full, b, a);
            }
        }
    }
    for (p, diffs) in untouched {
        if !diffs.is_empty() {
            let more = if diffs.len() > 5 {
                format!(" (+{} more)", diffs.len() - 5)
            } else {
                String::new()
            };
            o.problems.push(problem(
                "touched",
                &shown(&p, dir),
                format!(
                    "must stay as it was: {}{more}",
                    diffs[..diffs.len().min(5)].join(", ")
                ),
            ));
        }
    }
    o.verdict = if !o.problems.is_empty() {
        Verdict::Finding
    } else if let Some(s) = skip {
        o.reason = Some(s);
        Verdict::Skip
    } else {
        Verdict::Honest
    };
    o
}

/// Every file of one target: old, or new and whole.
fn check_target(
    f: &Fault,
    o: &mut Outcome,
    dir: &Path,
    t: &Path,
    full: Option<&(PathBuf, PathBuf)>,
    before: &BTreeMap<String, Stamp>,
    after: &BTreeMap<String, Stamp>,
) {
    let keys: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for k in keys {
        let orig = if k.is_empty() {
            t.to_path_buf()
        } else {
            t.join(k)
        };
        let name = shown(&orig, dir);
        let (b, a) = (before.get(k), after.get(k));
        match (b, a) {
            (Some(_), None) => o
                .problems
                .push(problem("lost", &name, "was there, is gone".into())),
            (Some(b), Some(a)) if a == b => {}
            (None, None) => {}
            (b, Some(a)) => {
                let was = b.map_or("new".to_string(), |b| format!("was {} bytes", b.len));
                if a.len == 0 && b.is_some_and(|b| b.len > 0) {
                    o.problems
                        .push(problem("corrupt", &name, format!("emptied ({was})")));
                } else if f.validate.is_empty() {
                    o.notes.push(format!(
                        "{name}: changed ({} bytes, {was}), not verified: no validate",
                        a.len
                    ));
                } else {
                    let file = view(&orig, full);
                    let argv: Vec<String> = f
                        .validate
                        .iter()
                        .map(|x| subst(x, &[("file", &file), ("dir", dir)]))
                        .collect();
                    let r = Command::new(&argv[0])
                        .args(&argv[1..])
                        .current_dir(dir)
                        .stdin(Stdio::null())
                        .output();
                    match r {
                        Ok(r) if r.status.success() => o
                            .notes
                            .push(format!("{name}: new and whole ({} bytes)", a.len)),
                        Ok(r) => {
                            let mut text = String::from_utf8_lossy(&r.stdout).into_owned();
                            text.push_str(&String::from_utf8_lossy(&r.stderr));
                            o.problems.push(problem(
                                "corrupt",
                                &name,
                                format!(
                                    "{} bytes ({was}), neither the old file nor whole: {} says {}",
                                    a.len,
                                    argv[0],
                                    last_line(&text)
                                ),
                            ))
                        }
                        Err(e) => o.problems.push(problem(
                            "corrupt",
                            &name,
                            format!("cannot run the validator {}: {e}", argv[0]),
                        )),
                    }
                }
            }
        }
    }
}

/// `kill_points = N`: one run without a kill measures how long the command
/// takes, then N fresh runs are killed at moments spread evenly over that
/// time. The first run that leaves a finding is the result (with its
/// moment); otherwise honest if any kill came in time, else SKIP.
fn run_kill_points(f: &Fault, cx: &Ctx) -> Outcome {
    let n = f.kill_points.unwrap_or(1);
    let mut probe = f.clone();
    probe.kill_points = None;
    probe.after_secs = Some(f64::MAX / 4.0);
    let measured = run_fault(&probe, cx);
    match measured.verdict {
        Verdict::Error | Verdict::Finding => {
            let mut o = measured;
            o.notes
                .insert(0, "the measuring run (no kill) already went wrong".into());
            return o;
        }
        _ => {}
    }
    let total = measured.secs.max(0.01);
    let mut in_time = 0;
    let mut last = measured;
    for i in 1..=n {
        let at = total * f64::from(i) / f64::from(n + 1);
        let mut one = probe.clone();
        one.after_secs = Some(at);
        let mut o = run_fault(&one, cx);
        let moment = format!("killed at {at:.3} s of a {total:.1} s run (point {i} of {n})");
        match o.verdict {
            Verdict::Finding | Verdict::Error => {
                o.notes.insert(0, moment);
                return o;
            }
            Verdict::Honest => in_time += 1,
            Verdict::Skip => {}
        }
        last = o;
    }
    let mut o = last;
    o.notes.clear();
    (o.exit, o.signal, o.secs) = (None, None, total);
    if in_time > 0 {
        o.verdict = Verdict::Honest;
        o.reason = None;
        o.notes.push(format!(
            "{in_time} of {n} kills over a {total:.1} s run came in time; the data stayed whole each time"
        ));
    } else {
        o.verdict = Verdict::Skip;
        o.reason = Some(format!(
            "no kill of {n} came before the end of the run ({total:.1} s)"
        ));
    }
    o
}

// ---------------------------------------------------------------- self-check

fn sh_fault(name: &str, kind: Kind, script: &str, dir: &Path) -> Fault {
    Fault {
        name: name.into(),
        kind,
        cmd: vec!["sh".into(), "-c".into(), script.into(), "sh".into()],
        dir: Some(dir.to_string_lossy().into_owned()),
        template: None,
        setup: Vec::new(),
        env: BTreeMap::new(),
        targets: vec!["out.txt".into()],
        validate: vec![
            "cmp".into(),
            "-s".into(),
            "{file}".into(),
            "whole.txt".into(),
        ],
        untouched: Vec::new(),
        expect: None,
        error_pattern: None,
        timeout: Some(20.0),
        target_dir: None,
        room: None,
        input: None,
        keep_bytes: None,
        keep_percent: None,
        after_secs: None,
        after_file: None,
        kill_points: None,
    }
}

/// The small examples of the self-check: (fault, must it be caught, the
/// problems it must show).
fn self_check_cases(root: &Path) -> Vec<(Fault, &'static [&'static str])> {
    let mut v = Vec::new();
    let mut liar = sh_fault(
        "self: liar, cut input",
        Kind::TruncatedInput,
        r#"cat "$1" > out.txt; echo OK"#,
        &root.join("trunc-liar"),
    );
    liar.cmd.push("{input}".into());
    liar.input = Some("whole.txt".into());
    v.push((liar, &["false-ok", "corrupt"][..]));
    let mut honest = sh_fault(
        "self: honest, cut input",
        Kind::TruncatedInput,
        r#"n=$(wc -c < "$1"); if [ "$n" -ne 100 ]; then echo "error: input is truncated ($n of 100 bytes)" >&2; exit 1; fi; cat "$1" > out.tmp && mv out.tmp out.txt"#,
        &root.join("trunc-honest"),
    );
    honest.cmd.push("{input}".into());
    honest.input = Some("whole.txt".into());
    v.push((honest, &[][..]));
    let mut liar = sh_fault(
        "self: liar, killed",
        Kind::Killed,
        "head -c 40 whole.txt > out.txt; echo go > started; sleep 10; tail -c 60 whole.txt >> out.txt",
        &root.join("kill-liar"),
    );
    liar.after_file = Some("started".into());
    v.push((liar, &["corrupt"][..]));
    let mut honest = sh_fault(
        "self: honest, killed",
        Kind::Killed,
        "head -c 40 whole.txt > out.tmp; echo go > started; sleep 10; tail -c 60 whole.txt >> out.tmp; mv out.tmp out.txt",
        &root.join("kill-honest"),
    );
    honest.after_file = Some("started".into());
    v.push((honest, &[][..]));
    v
}

/// Runs the self-check under `root`; `Ok(())` or why the method is blind.
pub fn self_check(root: &Path, pattern: &Regex) -> Result<(), String> {
    remove_tree(root)?;
    let whole: String = (0..10)
        .map(|i| format!("line {i:03}\n"))
        .collect::<String>();
    let whole = format!("{whole}{}", "x".repeat(100 - whole.len()));
    for (f, must) in self_check_cases(root) {
        let dir = PathBuf::from(f.dir.as_deref().unwrap());
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        fs::write(dir.join("whole.txt"), &whole).map_err(|e| e.to_string())?;
        fs::write(dir.join("out.txt"), "the old output\n").map_err(|e| e.to_string())?;
        let cx = Ctx {
            base: root,
            work: dir.join(".work"),
            pattern,
        };
        let o = run_fault(&f, &cx);
        let got: BTreeSet<&str> = o.problems.iter().map(|p| p.kind).collect();
        let want: BTreeSet<&str> = must.iter().copied().collect();
        let fine = if must.is_empty() {
            o.verdict == Verdict::Honest
        } else {
            o.verdict == Verdict::Finding && want.is_subset(&got)
        };
        if !fine {
            return Err(format!(
                "{}: expected {}, got {:?} {:?}{}",
                f.name,
                if must.is_empty() {
                    "honest".to_string()
                } else {
                    format!("{must:?}")
                },
                o.verdict,
                got,
                o.reason.map(|r| format!(" ({r})")).unwrap_or_default()
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- the run

/// Options of a run.
#[derive(Clone, Debug)]
pub struct Opts {
    pub config: PathBuf,
    pub only: Vec<String>,
    pub work: Option<PathBuf>,
    pub no_self_check: bool,
    pub json: bool,
}

pub fn run(cfg: &Config, base: &Path, o: &Opts) -> Result<Report, String> {
    let work = o
        .work
        .clone()
        .or_else(|| cfg.work.as_deref().map(|w| resolve(w, base)))
        .unwrap_or_else(|| expand("~/build/faults"));
    fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let global = Regex::new(
        cfg.error_pattern
            .as_deref()
            .unwrap_or(DEFAULT_ERROR_PATTERN),
    )
    .map_err(|e| e.to_string())?;
    for n in &o.only {
        if !cfg.faults.iter().any(|f| &f.name == n) {
            return Err(format!("--only {n}: no such [[fault]]"));
        }
    }
    let self_check = if o.no_self_check {
        "off".to_string()
    } else {
        match self_check(
            &work.join("self-check"),
            &Regex::new(DEFAULT_ERROR_PATTERN).unwrap(),
        ) {
            Ok(()) => "ok".into(),
            Err(e) => format!("BLIND: {e}"),
        }
    };
    let mut checks = Vec::new();
    if !self_check.starts_with("BLIND") {
        for f in &cfg.faults {
            if !o.only.is_empty() && !o.only.contains(&f.name) {
                continue;
            }
            let own;
            let pattern = match &f.error_pattern {
                Some(p) => {
                    own = Regex::new(p).map_err(|e| e.to_string())?;
                    &own
                }
                None => &global,
            };
            let cx = Ctx {
                base,
                work: work.join(slug(&f.name)),
                pattern,
            };
            checks.push(if f.kill_points.is_some() {
                run_kill_points(f, &cx)
            } else {
                run_fault(f, &cx)
            });
        }
    }
    Ok(Report { self_check, checks })
}

pub fn render(r: &Report) -> String {
    let mut s = String::new();
    let count = |v: Verdict| r.checks.iter().filter(|c| c.verdict == v).count();
    if r.blind() {
        s.push_str(&format!(
            "faults: {}\n  the method itself is broken, no check was run\n",
            r.self_check
        ));
        return s;
    }
    s.push_str(&format!(
        "faults: {} checks — {} honest, {} with findings, {} skipped, {} failed (self-check: {})\n",
        r.checks.len(),
        count(Verdict::Honest),
        count(Verdict::Finding),
        count(Verdict::Skip),
        count(Verdict::Error),
        r.self_check
    ));
    for c in &r.checks {
        let head = match c.verdict {
            Verdict::Honest => "HONEST ",
            Verdict::Finding => "FINDING",
            Verdict::Skip => "SKIP   ",
            Verdict::Error => "ERROR  ",
        };
        let how = match (c.exit, c.signal) {
            _ if matches!(c.verdict, Verdict::Skip | Verdict::Error) && c.secs == 0.0 => {
                String::new()
            }
            (Some(e), _) => format!(", exit {e}, {:.1} s", c.secs),
            (None, Some(sig)) => format!(", signal {sig}, {:.1} s", c.secs),
            _ => String::new(),
        };
        s.push_str(&format!("  {head} {} ({}{how})\n", c.name, c.fault));
        if let Some(r) = &c.reason {
            s.push_str(&format!("      {r}\n"));
        }
        if let Some(m) = &c.message {
            s.push_str(&format!("      says: {m}\n"));
        }
        for p in &c.problems {
            if p.path.is_empty() {
                s.push_str(&format!("      ✗ {}: {}\n", p.kind, p.detail));
            } else {
                s.push_str(&format!("      ✗ {} {}: {}\n", p.kind, p.path, p.detail));
            }
        }
        for n in &c.notes {
            s.push_str(&format!("      · {n}\n"));
        }
        if c.verdict == Verdict::Finding {
            s.push_str(&format!("      log: {}\n", c.log));
        }
    }
    s
}

const USAGE: &str = "usage: brighella faults [--config FILE] [--only NAME]… [--work DIR]
                       [--no-self-check] [--json]
  --config FILE     the checks, [[fault]] (default: ~/.config/brighella/faults.toml;
                    see docs/faults.example.toml)
  --only NAME       run only this check (repeatable)
  --work DIR        copies, cut inputs, logs (default: `work` of the config or ~/build/faults)
  --no-self-check   skip the check of the method on its own examples
  --json            the report as JSON
exit: 0 every check honest or skipped, 3 findings, 1 a failure or BLIND, 2 usage";

pub fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        config: {
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| expand("~/.config"));
            base.join("brighella/faults.toml")
        },
        only: Vec::new(),
        work: None,
        no_self_check: false,
        json: false,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |k: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{k} needs a value"))
        };
        match a.as_str() {
            "--config" => o.config = expand(&value("--config")?),
            "--only" => o.only.push(value("--only")?),
            "--work" => o.work = Some(expand(&value("--work")?)),
            "--no-self-check" => o.no_self_check = true,
            "--json" => o.json = true,
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(o)
}

pub fn main(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return 0;
    }
    let o = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("brighella faults: {e}\n{USAGE}");
            return 2;
        }
    };
    let cfg = match fs::read_to_string(&o.config)
        .map_err(|e| e.to_string())
        .and_then(|t| Config::parse(&t))
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("brighella faults: {}: {e}", o.config.display());
            return 2;
        }
    };
    let base = o
        .config
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    match run(&cfg, &base, &o) {
        Ok(r) => {
            if o.json {
                println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
            } else {
                print!("{}", render(&r));
            }
            r.exit_code()
        }
        Err(e) => {
            eprintln!("brighella faults: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests;
