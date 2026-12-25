//! `brighella package-watch` — re-checks the cases that wait for a package.
//!
//! Some of our checks wait for something outside: an example that crashes a
//! compiler until its fix ships, a program that fails under Wine until a
//! release carries the fix, a daemon whose new version must pass our
//! scenarios. Running them by hand after every system update costs time; this
//! subcommand runs each one exactly when its package changed.
//!
//! A TOML file lists `[[watch]]`es: the package(s) (pacman names), a command
//! (`run`, through `heavy-run`, with a time limit) and what its outcome must be
//! (`expect_exit`, `expect_output`, `expect_no_output`) and what that means
//! (`on_pass`). The installed versions (`pacman -Q`) are compared with the
//! state file of the last run (`~/.local/state/brighella/package-watch.json`);
//! a watch whose versions changed (or that is named with `--force`) runs and
//! gets one of:
//!
//! * `PASS` — every expectation holds: the thing we waited for arrived;
//! * `still failing` — the command ran, an expectation does not hold;
//! * `error` — the command could not be judged: it did not start, the shell
//!   did not find it (126/127), or it ran past its time limit.
//!
//! A watch whose versions did not change says `unchanged` with its last
//! result. `min_version` keeps a watch `waiting` while the package is older.
//!
//! The judge proves it can fail: every run that runs a check first runs two
//! controls through the same runner — a command whose output can never match
//! its expectation must come out `still failing`, one that matches must come
//! out `PASS`. A judge that passes the impossible one is blind (exit 4).
//!
//! `--updates FILE|-` reads a list of pending updates (`name old -> new`, as
//! `checkupdates`, `pacman -Qu` and `yay -Qu` print it) and lists only the
//! packages that concern us: the watches' packages and the `[[relevant]]`
//! entries, each with its note.
//!
//! Reference: docs/package-watch.md.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::j2me::expand;

// ─────────────────────────────────────────────────────────────────────────────
// Configuration
// ─────────────────────────────────────────────────────────────────────────────

/// One string or a list of them.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    pub fn items(&self) -> Vec<String> {
        match self {
            OneOrMany::One(s) => vec![s.clone()],
            OneOrMany::Many(v) => v.clone(),
        }
    }
}

/// How `expect_output`/`expect_no_output` are read.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum MatchKind {
    #[default]
    Substring,
    Regex,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// The state file (default `~/.local/state/brighella/package-watch.json`).
    pub state: Option<String>,
    /// Where each watch runs and keeps its log, `<work>/<name>/`
    /// (default `~/build/package-watch`).
    pub work: Option<String>,
    /// The wrapper of heavy commands, split at blanks (default `heavy-run`;
    /// empty: none).
    pub heavy_run: Option<String>,
    /// The program that answers `-Q NAME…`, split at blanks (default `pacman`).
    pub pacman: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    pub name: String,
    /// The pacman package(s); a change of any of them re-runs the check.
    pub package: OneOrMany,
    /// A shell command (`sh -c`), run in `<work>/<name>/`.
    pub run: String,
    /// Time limit: `90s`, `10m`, `1h` or plain seconds (default `10m`).
    /// With `heavy-run` it counts the wait in its queue too.
    pub timeout: Option<toml::Value>,
    /// Through the heavy wrapper (default true).
    #[serde(default = "yes")]
    pub heavy: bool,
    /// The exit code a passing run has (none: any).
    pub expect_exit: Option<i32>,
    /// What the output (stdout and stderr together) must hold.
    pub expect_output: Option<OneOrMany>,
    /// What it must not hold.
    pub expect_no_output: Option<OneOrMany>,
    /// `substring` (default) or `regex`, for both of them.
    #[serde(default, rename = "match")]
    pub match_kind: MatchKind,
    /// Not run while the (first installed) package is older than this.
    pub min_version: Option<String>,
    /// What a PASS means: the next step for a person.
    pub on_pass: Option<String>,
    /// What still failing means (default: nothing to do yet).
    pub on_fail: Option<String>,
    /// Off: listed, never run (a check whose script is not written yet).
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

/// A package that concerns us without a check: what its update means.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relevant {
    pub package: OneOrMany,
    pub note: String,
    /// An update to an older version than this is marked `(below …)`.
    pub min_version: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub watch: Vec<Watch>,
    #[serde(default)]
    pub relevant: Vec<Relevant>,
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut seen = std::collections::BTreeSet::new();
        for w in &c.watch {
            if w.name.is_empty() || w.name.contains('/') {
                return Err(format!("watch name {:?}: empty or has a '/'", w.name));
            }
            if !seen.insert(w.name.clone()) {
                return Err(format!("watch {:?} is listed twice", w.name));
            }
            if w.package.items().is_empty() {
                return Err(format!("watch {:?}: no package", w.name));
            }
            if w.expect_exit.is_none() && w.expect_output.is_none() && w.expect_no_output.is_none()
            {
                return Err(format!(
                    "watch {:?}: no expectation (expect_exit, expect_output, expect_no_output)",
                    w.name
                ));
            }
            w.timeout()?;
            w.matchers()?;
        }
        Ok(c)
    }

    pub fn load(path: &Path) -> Result<Config, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Config::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// `90s`, `10m`, `1h`, `600`.
pub fn parse_duration(v: &toml::Value) -> Result<Duration, String> {
    match v {
        toml::Value::Integer(n) if *n > 0 => Ok(Duration::from_secs(*n as u64)),
        toml::Value::String(s) => {
            let s = s.trim();
            let (num, mul) = match s.chars().last() {
                Some('s') => (&s[..s.len() - 1], 1),
                Some('m') => (&s[..s.len() - 1], 60),
                Some('h') => (&s[..s.len() - 1], 3600),
                _ => (s, 1),
            };
            match num.trim().parse::<u64>() {
                Ok(n) if n > 0 => Ok(Duration::from_secs(n * mul)),
                _ => Err(format!("bad timeout {s:?} (90s, 10m, 1h or seconds)")),
            }
        }
        other => Err(format!("bad timeout {other:?} (90s, 10m, 1h or seconds)")),
    }
}

/// One expectation on the output, ready to test.
#[derive(Debug)]
pub enum Matcher {
    Sub(String),
    Re(Regex),
}

impl Matcher {
    fn new(kind: MatchKind, s: &str) -> Result<Matcher, String> {
        match kind {
            MatchKind::Substring => Ok(Matcher::Sub(s.to_string())),
            MatchKind::Regex => Regex::new(s)
                .map(Matcher::Re)
                .map_err(|e| format!("bad regex {s:?}: {e}")),
        }
    }

    pub fn found_in(&self, text: &str) -> bool {
        match self {
            Matcher::Sub(s) => text.contains(s.as_str()),
            Matcher::Re(r) => r.is_match(text),
        }
    }

    fn shown(&self) -> String {
        match self {
            Matcher::Sub(s) => format!("{s:?}"),
            Matcher::Re(r) => format!("/{}/", r.as_str()),
        }
    }
}

impl Watch {
    pub fn timeout(&self) -> Result<Duration, String> {
        match &self.timeout {
            None => Ok(Duration::from_secs(600)),
            Some(v) => parse_duration(v).map_err(|e| format!("watch {:?}: {e}", self.name)),
        }
    }

    /// (must hold, must not hold).
    pub fn matchers(&self) -> Result<(Vec<Matcher>, Vec<Matcher>), String> {
        let mk = |o: &Option<OneOrMany>| -> Result<Vec<Matcher>, String> {
            o.as_ref()
                .map(|o| o.items())
                .unwrap_or_default()
                .iter()
                .map(|s| Matcher::new(self.match_kind, s))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("watch {:?}: {e}", self.name))
        };
        Ok((mk(&self.expect_output)?, mk(&self.expect_no_output)?))
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Versions (pacman's vercmp)
// ─────────────────────────────────────────────────────────────────────────────

/// `[epoch:]version[-release]` → (epoch, version, release).
fn parse_evr(s: &str) -> (&str, &str, Option<&str>) {
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    let (epoch, rest) = if s.as_bytes().get(digits) == Some(&b':') {
        let e = &s[..digits];
        (if e.is_empty() { "0" } else { e }, &s[digits + 1..])
    } else {
        ("0", s)
    };
    match rest.rfind('-') {
        Some(i) => (epoch, &rest[..i], Some(&rest[i + 1..])),
        None => (epoch, rest, None),
    }
}

/// libalpm's `rpmvercmp`: compares alternating digit and letter segments.
fn rpmvercmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    if a == b {
        return Equal;
    }
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (si, sj) = (i, j);
        while i < a.len() && !a[i].is_ascii_alphanumeric() {
            i += 1;
        }
        while j < b.len() && !b[j].is_ascii_alphanumeric() {
            j += 1;
        }
        if i >= a.len() || j >= b.len() {
            break;
        }
        // different separator lengths: the longer one is newer
        if i - si != j - sj {
            return (i - si).cmp(&(j - sj));
        }
        let (ai, bj) = (i, j);
        let num = a[i].is_ascii_digit();
        let class = |c: u8| {
            if num {
                c.is_ascii_digit()
            } else {
                c.is_ascii_alphabetic()
            }
        };
        while i < a.len() && class(a[i]) {
            i += 1;
        }
        while j < b.len() && class(b[j]) {
            j += 1;
        }
        // segments of different kinds: a number is newer than letters
        if j == bj {
            return if num { Greater } else { Less };
        }
        let (mut x, mut y) = (&a[ai..i], &b[bj..j]);
        if num {
            while x.first() == Some(&b'0') {
                x = &x[1..];
            }
            while y.first() == Some(&b'0') {
                y = &y[1..];
            }
            if x.len() != y.len() {
                return x.len().cmp(&y.len());
            }
        }
        match x.cmp(y) {
            Equal => {}
            o => return o,
        }
    }
    if i >= a.len() && j >= b.len() {
        return Equal;
    }
    // a remaining letter part never beats an empty string
    let a_alpha = i < a.len() && a[i].is_ascii_alphabetic();
    let b_alpha = j < b.len() && b[j].is_ascii_alphabetic();
    if (i >= a.len() && !b_alpha) || a_alpha {
        Less
    } else {
        Greater
    }
}

/// pacman's `vercmp`: epoch, then version, then release when both have one.
pub fn vercmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::Equal;
    if a == b {
        return Equal;
    }
    let (e1, v1, r1) = parse_evr(a);
    let (e2, v2, r2) = parse_evr(b);
    match rpmvercmp(e1, e2) {
        Equal => {}
        o => return o,
    }
    match rpmvercmp(v1, v2) {
        Equal => {}
        o => return o,
    }
    match (r1, r2) {
        (Some(x), Some(y)) => rpmvercmp(x, y),
        _ => Equal,
    }
}

/// Whether the versions of a watch moved since the last run. `None` (never
/// run) counts as moved.
pub fn changed(before: Option<&BTreeMap<String, String>>, now: &BTreeMap<String, String>) -> bool {
    match before {
        None => true,
        Some(b) => b != now,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Installed versions and state
// ─────────────────────────────────────────────────────────────────────────────

/// `pacman -Q NAME…`: name → version of the installed ones (a missing one is
/// left out; pacman says so on stderr and exits 1, which is not an error).
pub fn installed(pacman: &str, names: &[String]) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    if names.is_empty() {
        return Ok(out);
    }
    let argv: Vec<&str> = pacman.split_whitespace().collect();
    let Some((prog, pre)) = argv.split_first() else {
        return Err("settings.pacman is empty".into());
    };
    let o = Command::new(prog)
        .args(pre)
        .arg("-Q")
        .args(names)
        .stdin(Stdio::null())
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("cannot run {pacman}: {e}"))?;
    for line in String::from_utf8_lossy(&o.stdout).lines() {
        let mut it = line.split_whitespace();
        if let (Some(n), Some(v)) = (it.next(), it.next()) {
            if names.iter().any(|x| x == n) {
                out.insert(n.to_string(), v.to_string());
            }
        }
    }
    if out.is_empty() && !o.status.success() && o.status.code() != Some(1) {
        return Err(format!(
            "{pacman} -Q failed: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(out)
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct Last {
    pub versions: BTreeMap<String, String>,
    /// `pass`, `failing`, `waiting`.
    pub result: String,
    pub detail: String,
    /// Seconds since 1970 (UTC).
    pub at: u64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct State {
    #[serde(default)]
    pub watches: BTreeMap<String, Last>,
}

impl State {
    pub fn load(path: &Path) -> Result<State, String> {
        match std::fs::read_to_string(path) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let tmp = path.with_extension("json.new");
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())? + "\n";
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `YYYY-MM-DD HH:MM UTC`.
pub fn when(secs: u64) -> String {
    format!(
        "{} {:02}:{:02} UTC",
        crate::j2me_suite::civil_date(secs / 86_400),
        secs % 86_400 / 3600,
        secs % 3600 / 60
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// Running and judging a check
// ─────────────────────────────────────────────────────────────────────────────

/// What a check's command did.
#[derive(Clone, Debug, Default)]
pub struct Ran {
    pub started: bool,
    pub code: Option<i32>,
    pub timed_out: bool,
    pub output: String,
    pub secs: f64,
    pub spawn_error: String,
}

/// Runs `argv` in `cwd`, stdout and stderr together into `log`; kills its
/// whole process group at the time limit.
pub fn run_command(
    argv: &[String],
    cwd: &Path,
    env: &[(String, String)],
    timeout: Duration,
    log: &Path,
) -> Ran {
    use std::os::unix::process::CommandExt;
    let t = Instant::now();
    let mut r = Ran::default();
    if let Err(e) = std::fs::create_dir_all(cwd) {
        r.spawn_error = format!("{}: {e}", cwd.display());
        return r;
    }
    let logf = match std::fs::File::create(log) {
        Ok(f) => f,
        Err(e) => {
            r.spawn_error = format!("{}: {e}", log.display());
            return r;
        }
    };
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(logf.try_clone().map(Stdio::from).unwrap_or(Stdio::null()))
        .stderr(logf)
        .process_group(0);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            r.spawn_error = format!("{}: {e}", argv[0]);
            return r;
        }
    };
    r.started = true;
    loop {
        if let Ok(Some(s)) = child.try_wait() {
            r.code = s.code();
            break;
        }
        if t.elapsed() > timeout {
            // SAFETY: kill(2) on the group the child leads (process_group(0)).
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
            r.timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    r.secs = t.elapsed().as_secs_f64();
    r.output = String::from_utf8_lossy(&std::fs::read(log).unwrap_or_default()).into_owned();
    r
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Pass,
    Failing,
    Error,
}

impl Verdict {
    fn word(self) -> &'static str {
        match self {
            Verdict::Pass => "pass",
            Verdict::Failing => "failing",
            Verdict::Error => "error",
        }
    }
}

/// The verdict on what a command did, with the reason.
pub fn judge(
    r: &Ran,
    expect_exit: Option<i32>,
    must: &[Matcher],
    must_not: &[Matcher],
    timeout: Duration,
) -> (Verdict, String) {
    if !r.started {
        return (Verdict::Error, format!("did not start: {}", r.spawn_error));
    }
    if r.timed_out {
        return (
            Verdict::Error,
            format!("ran past its time limit ({} s), stopped", timeout.as_secs()),
        );
    }
    if matches!(r.code, Some(126 | 127)) && expect_exit != r.code {
        let first = r.output.lines().last().unwrap_or("").trim();
        return (
            Verdict::Error,
            format!(
                "the shell could not run it (exit {}): {first}",
                r.code.unwrap_or(0)
            ),
        );
    }
    let mut why = Vec::new();
    if let Some(e) = expect_exit {
        match r.code {
            Some(c) if c == e => {}
            Some(c) => why.push(format!("exit {c}, expected {e}")),
            None => why.push(format!("killed by a signal, expected exit {e}")),
        }
    }
    for m in must {
        if !m.found_in(&r.output) {
            why.push(format!("no {} in the output", m.shown()));
        }
    }
    for m in must_not {
        if m.found_in(&r.output) {
            why.push(format!("{} still in the output", m.shown()));
        }
    }
    if why.is_empty() {
        let code = r.code.map(|c| format!("exit {c}")).unwrap_or_default();
        (Verdict::Pass, format!("{code}, every expectation holds"))
    } else {
        (Verdict::Failing, why.join("; "))
    }
}

/// The two controls of the judge, through the same runner: an impossible
/// expectation must stay failing, a met one must pass. `Err` says which one
/// lied.
pub fn controls(work: &Path) -> Result<(), String> {
    let dir = work.join(".control");
    let argv: Vec<String> = ["sh", "-c", "echo brighella-control-line"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let t = Duration::from_secs(30);
    let r = run_command(&argv, &dir, &[], t, &dir.join("last.log"));
    let impossible = [Matcher::Sub("brighella-control-line-never-printed".into())];
    let (v, d) = judge(&r, Some(0), &impossible, &[], t);
    if v != Verdict::Failing {
        return Err(format!(
            "an impossible expectation came out {} ({d})",
            v.word()
        ));
    }
    let met = [Matcher::Sub("brighella-control-line".into())];
    let (v, d) = judge(&r, Some(0), &met, &[], t);
    if v != Verdict::Pass {
        return Err(format!("a met expectation came out {} ({d})", v.word()));
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// One run over the configuration
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Serialize)]
pub struct Line {
    pub name: String,
    /// `pass`, `failing`, `error`, `waiting`, `unchanged`, `not-installed`,
    /// `disabled`, `would-run`.
    pub status: String,
    pub versions: BTreeMap<String, String>,
    /// The versions of the last run, when they moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<BTreeMap<String, String>>,
    pub detail: String,
    /// The last result, for `unchanged`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<Last>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub means: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    pub secs: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub lines: Vec<Line>,
    /// `ok`, `not run` (nothing ran), or what made the judge blind.
    pub control: String,
    pub exit: i32,
}

pub struct Ctx {
    pub state_path: PathBuf,
    pub work: PathBuf,
    pub heavy: Vec<String>,
    pub pacman: String,
    pub force: Vec<String>,
    pub dry_run: bool,
    /// Records the installed versions as the baseline, runs nothing.
    pub init: bool,
}

impl Ctx {
    pub fn from(c: &Config, state: Option<&str>) -> Ctx {
        let s = &c.settings;
        Ctx {
            state_path: expand(
                state
                    .or(s.state.as_deref())
                    .unwrap_or("~/.local/state/brighella/package-watch.json"),
            ),
            work: expand(s.work.as_deref().unwrap_or("~/build/package-watch")),
            heavy: s
                .heavy_run
                .as_deref()
                .unwrap_or("heavy-run")
                .split_whitespace()
                .map(String::from)
                .collect(),
            pacman: s.pacman.clone().unwrap_or_else(|| "pacman".into()),
            force: Vec::new(),
            dry_run: false,
            init: false,
        }
    }
}

fn versions_text(v: &BTreeMap<String, String>) -> String {
    if v.is_empty() {
        return "not installed".into();
    }
    v.iter()
        .map(|(n, v)| format!("{n} {v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The version a `min_version` is held against: of the first listed package
/// that is installed.
fn first_version<'a>(w: &Watch, now: &'a BTreeMap<String, String>) -> Option<(String, &'a str)> {
    w.package
        .items()
        .into_iter()
        .find_map(|p| now.get(&p).map(|v| (p, v.as_str())))
}

/// An argument as a shell would need it; a script of several lines by its
/// first line.
fn shown_arg(a: &str) -> String {
    let mut lines = a.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or("");
    let more = if lines.next().is_some() { " …" } else { "" };
    if first.contains(' ') || !more.is_empty() {
        format!("'{first}{more}'")
    } else {
        first.to_string()
    }
}

/// Checks every watch, updates the state, returns the report.
pub fn check(cfg: &Config, ctx: &Ctx) -> Result<Report, String> {
    for f in &ctx.force {
        if f != "all" && !cfg.watch.iter().any(|w| &w.name == f) {
            return Err(format!("--force {f}: no such watch"));
        }
    }
    let mut state = State::load(&ctx.state_path)?;
    let mut names: Vec<String> = cfg.watch.iter().flat_map(|w| w.package.items()).collect();
    names.sort();
    names.dedup();
    let inst = installed(&ctx.pacman, &names)?;
    let mut report = Report {
        control: "not run".into(),
        ..Report::default()
    };
    let mut control_done = false;
    for w in &cfg.watch {
        let now: BTreeMap<String, String> = w
            .package
            .items()
            .iter()
            .filter_map(|p| inst.get(p).map(|v| (p.clone(), v.clone())))
            .collect();
        let last = state.watches.get(&w.name).cloned();
        let forced = ctx.force.iter().any(|f| f == &w.name || f == "all");
        let moved = changed(last.as_ref().map(|l| &l.versions), &now);
        let mut line = Line {
            name: w.name.clone(),
            status: String::new(),
            versions: now.clone(),
            before: last.as_ref().filter(|_| moved).map(|l| l.versions.clone()),
            detail: String::new(),
            last: None,
            means: None,
            log: None,
            secs: 0.0,
        };
        if !w.enabled {
            line.status = "disabled".into();
            line.detail = "enabled = false".into();
            report.lines.push(line);
            continue;
        }
        if now.is_empty() {
            line.status = "not-installed".into();
            line.detail = format!("none of {} is installed", w.package.items().join(", "));
            // Remember that they went away: the same versions installed
            // again are then a change, and the check runs.
            if moved && !ctx.dry_run {
                state.watches.insert(
                    w.name.clone(),
                    Last {
                        versions: now.clone(),
                        result: "not-installed".into(),
                        detail: line.detail.clone(),
                        at: now_secs(),
                    },
                );
            }
            report.lines.push(line);
            continue;
        }
        if ctx.init {
            line.status = "baseline".into();
            line.detail = "versions recorded, nothing run".into();
            if moved {
                state.watches.insert(
                    w.name.clone(),
                    Last {
                        versions: now.clone(),
                        result: "baseline".into(),
                        detail: "recorded by --init, not run".into(),
                        at: now_secs(),
                    },
                );
            } else {
                line.detail = "unchanged since the last run".into();
            }
            report.lines.push(line);
            continue;
        }
        if !moved && !forced {
            line.status = "unchanged".into();
            line.last = last;
            report.lines.push(line);
            continue;
        }
        if let (Some(min), Some((p, v))) = (&w.min_version, first_version(w, &now)) {
            if vercmp(v, min) == std::cmp::Ordering::Less {
                line.status = "waiting".into();
                line.detail = format!("{p} {v} is older than min_version {min}");
                if !ctx.dry_run {
                    state.watches.insert(
                        w.name.clone(),
                        Last {
                            versions: now.clone(),
                            result: "waiting".into(),
                            detail: line.detail.clone(),
                            at: now_secs(),
                        },
                    );
                }
                report.lines.push(line);
                continue;
            }
        }
        let dir = ctx.work.join(&w.name);
        let mut argv = if w.heavy {
            ctx.heavy.clone()
        } else {
            Vec::new()
        };
        argv.extend(["sh".to_string(), "-c".to_string(), w.run.clone()]);
        if ctx.dry_run {
            line.status = "would-run".into();
            line.detail = format!(
                "in {}: {}",
                dir.display(),
                argv.iter()
                    .map(|a| shown_arg(a.as_str()))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            report.lines.push(line);
            continue;
        }
        if !control_done {
            control_done = true;
            match controls(&ctx.work) {
                Ok(()) => report.control = "ok".into(),
                Err(e) => {
                    report.control = format!("BLIND: {e}");
                    report.exit = 4;
                    return Ok(report);
                }
            }
        }
        let (must, must_not) = w.matchers()?;
        let timeout = w.timeout()?;
        let log = dir.join("last.log");
        let env = vec![
            ("BRIGHELLA_PACKAGE_WATCH".to_string(), w.name.clone()),
            ("PW_WORK".to_string(), dir.to_string_lossy().into_owned()),
            ("PW_VERSIONS".to_string(), versions_text(&now)),
        ];
        let r = run_command(&argv, &dir, &env, timeout, &log);
        let (v, detail) = judge(&r, w.expect_exit, &must, &must_not, timeout);
        line.status = v.word().into();
        line.detail = detail;
        line.secs = (r.secs * 10.0).round() / 10.0;
        line.log = Some(log.to_string_lossy().into_owned());
        line.means = match v {
            Verdict::Pass => w.on_pass.clone(),
            Verdict::Failing => w.on_fail.clone(),
            Verdict::Error => None,
        };
        // an error is not a result: the next run tries again
        if v != Verdict::Error {
            state.watches.insert(
                w.name.clone(),
                Last {
                    versions: now.clone(),
                    result: v.word().into(),
                    detail: line.detail.clone(),
                    at: now_secs(),
                },
            );
        }
        report.lines.push(line);
    }
    if !ctx.dry_run {
        state.save(&ctx.state_path)?;
    }
    let has = |s: &str| report.lines.iter().any(|l| l.status == s);
    report.exit = if has("error") {
        1
    } else if has("pass") {
        3
    } else {
        0
    };
    Ok(report)
}

/// The short text summary.
pub fn render(r: &Report) -> String {
    let mut out = String::new();
    let ran = r
        .lines
        .iter()
        .filter(|l| matches!(l.status.as_str(), "pass" | "failing" | "error"))
        .count();
    out += &format!(
        "package-watch: {} watch(es), {ran} ran, control: {}\n",
        r.lines.len(),
        r.control
    );
    let w = r.lines.iter().map(|l| l.name.len()).max().unwrap_or(0);
    for l in &r.lines {
        let tag = match l.status.as_str() {
            "pass" => "PASS",
            "failing" => "still failing",
            "error" => "error",
            "waiting" => "waiting",
            "unchanged" => "unchanged",
            "not-installed" => "not installed",
            "disabled" => "disabled",
            "would-run" => "would run",
            "baseline" => "baseline",
            other => other,
        };
        let vers = match &l.before {
            Some(b) if !b.is_empty() => {
                format!("{} (was {})", versions_text(&l.versions), versions_text(b))
            }
            _ => versions_text(&l.versions),
        };
        let mut detail = l.detail.clone();
        if let Some(last) = &l.last {
            detail = format!(
                "last result: {} ({}, {})",
                match last.result.as_str() {
                    "pass" => "PASS",
                    "failing" => "still failing",
                    o => o,
                },
                last.detail,
                when(last.at)
            );
        }
        out += &format!("  {tag:<13}  {:<w$}  {vers} — {detail}\n", l.name);
        if let Some(m) = &l.means {
            out += &format!("  {:<13}  {:<w$}  → {m}\n", "", "");
        }
        if let Some(log) = &l.log {
            if l.status != "pass" {
                out += &format!("  {:<13}  {:<w$}  log: {log}\n", "", "");
            }
        }
    }
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// Pending updates that concern us
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Update {
    pub package: String,
    pub old: String,
    pub new: String,
}

/// Lines `name old -> new` (checkupdates, `pacman -Qu`, `yay -Qu`; a
/// `repo/` prefix and colours are dropped, `[ignored]` and other lines are
/// skipped).
pub fn parse_updates(text: &str) -> Vec<Update> {
    let ansi = Regex::new("\x1b\\[[0-9;]*m").expect("static regex");
    text.lines()
        .filter_map(|raw| {
            let line = ansi.replace_all(raw, "");
            let t: Vec<&str> = line.split_whitespace().collect();
            let arrow = t.iter().position(|w| *w == "->")?;
            if arrow < 2 || arrow + 1 >= t.len() {
                return None;
            }
            let name = t[arrow - 2];
            let name = name.rsplit('/').next().unwrap_or(name);
            Some(Update {
                package: name.to_string(),
                old: t[arrow - 1].to_string(),
                new: t[arrow + 1].to_string(),
            })
        })
        .collect()
}

#[derive(Clone, Debug, Serialize)]
pub struct Concern {
    pub package: String,
    pub old: String,
    pub new: String,
    /// One per watch or relevant entry naming the package.
    pub notes: Vec<String>,
}

/// The updates that concern us, each with what it means.
pub fn concerns(cfg: &Config, updates: &[Update]) -> Vec<Concern> {
    let mut out = Vec::new();
    for u in updates {
        let mut notes = Vec::new();
        for w in cfg
            .watch
            .iter()
            .filter(|w| w.package.items().contains(&u.package))
        {
            let mut n = format!("watch {}: ", w.name);
            match &w.min_version {
                Some(min) if vercmp(&u.new, min) == std::cmp::Ordering::Less => {
                    n += &format!("stays waiting, {} is older than min_version {min}", u.new)
                }
                _ if !w.enabled => n += "listed but disabled (enabled = false)",
                _ => n += "re-runs on the next `brighella package-watch`",
            }
            if let Some(p) = &w.on_pass {
                n += &format!(" (PASS → {p})");
            }
            notes.push(n);
        }
        for r in cfg
            .relevant
            .iter()
            .filter(|r| r.package.items().contains(&u.package))
        {
            let mut n = r.note.clone();
            if let Some(min) = &r.min_version {
                if vercmp(&u.new, min) == std::cmp::Ordering::Less {
                    n += &format!(" (below {min}: probably not yet)");
                }
            }
            notes.push(n);
        }
        if !notes.is_empty() {
            out.push(Concern {
                package: u.package.clone(),
                old: u.old.clone(),
                new: u.new.clone(),
                notes,
            });
        }
    }
    out
}

/// The matcher proves it can fail: a package named in the configuration must
/// be listed, an unknown one must not.
pub fn concerns_control(cfg: &Config) -> Result<(), String> {
    let known = cfg
        .watch
        .iter()
        .flat_map(|w| w.package.items())
        .chain(cfg.relevant.iter().flat_map(|r| r.package.items()))
        .next();
    let Some(known) = known else {
        return Ok(());
    };
    let probe = format!("{known} 1-1 -> 2-1\nbrighella-control-no-such-package 1-1 -> 2-1\n");
    let c = concerns(cfg, &parse_updates(&probe));
    if c.len() != 1 || c[0].package != known {
        return Err(format!(
            "the control listed {:?} instead of only {known}",
            c.iter().map(|c| &c.package).collect::<Vec<_>>()
        ));
    }
    Ok(())
}

pub fn render_concerns(all: usize, c: &[Concern]) -> String {
    let mut out = format!("updates that concern us: {} of {all}\n", c.len());
    let w = c.iter().map(|c| c.package.len()).max().unwrap_or(0);
    let v = c
        .iter()
        .map(|c| c.old.chars().count() + c.new.chars().count() + 3)
        .max()
        .unwrap_or(0);
    for x in c {
        let vers = format!("{} → {}", x.old, x.new);
        for (i, n) in x.notes.iter().enumerate() {
            if i == 0 {
                out += &format!("  {:<w$}  {vers:<v$}  {n}\n", x.package);
            } else {
                out += &format!("  {:<w$}  {:<v$}  {n}\n", "", "");
            }
        }
    }
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// Command line
// ─────────────────────────────────────────────────────────────────────────────

const USAGE: &str = "usage: brighella package-watch [--config FILE] [--force NAME|all]… [--init] [--dry-run] [--state FILE] [--json]
       brighella package-watch [--config FILE] --updates FILE|- [--json]
  default config: $XDG_CONFIG_HOME/brighella/package-watch.toml (docs/package-watch.md)
  exit: 0 nothing new · 3 a check passed · 1 a check could not run · 4 a control failed (blind) · 2 bad arguments";

fn default_config() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| expand("~/.config"));
    base.join("brighella/package-watch.toml")
}

pub fn main(args: &[String]) -> i32 {
    let mut config = None;
    let mut state = None;
    let mut updates = None;
    let mut force = Vec::new();
    let (mut json, mut dry, mut init) = (false, false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = |name: &str| -> Option<String> {
            let v = inline.clone().or_else(|| it.next().cloned());
            if v.is_none() {
                eprintln!("package-watch: {name} needs a value\n{USAGE}");
            }
            v
        };
        match flag {
            "--config" => match value("--config") {
                Some(v) => config = Some(v),
                None => return 2,
            },
            "--state" => match value("--state") {
                Some(v) => state = Some(v),
                None => return 2,
            },
            "--updates" => match value("--updates") {
                Some(v) => updates = Some(v),
                None => return 2,
            },
            "--force" => match value("--force") {
                Some(v) => force.push(v),
                None => return 2,
            },
            "--json" => json = true,
            "--dry-run" => dry = true,
            "--init" => init = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            _ => {
                eprintln!("package-watch: unknown argument {a}\n{USAGE}");
                return 2;
            }
        }
    }
    let path = config.map(|c| expand(&c)).unwrap_or_else(default_config);
    let cfg = match Config::load(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("package-watch: {e}");
            return 2;
        }
    };
    if let Some(src) = updates {
        let text = if src == "-" {
            let mut s = String::new();
            if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut s) {
                eprintln!("package-watch: stdin: {e}");
                return 2;
            }
            s
        } else {
            match std::fs::read_to_string(expand(&src)) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("package-watch: {src}: {e}");
                    return 2;
                }
            }
        };
        if let Err(e) = concerns_control(&cfg) {
            eprintln!("package-watch: BLIND: {e}");
            return 4;
        }
        let ups = parse_updates(&text);
        let c = concerns(&cfg, &ups);
        if json {
            let v = serde_json::json!({"updates": ups.len(), "concern": c});
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        } else {
            print!("{}", render_concerns(ups.len(), &c));
        }
        return 0;
    }
    let mut ctx = Ctx::from(&cfg, state.as_deref());
    ctx.force = force;
    ctx.dry_run = dry;
    ctx.init = init;
    match check(&cfg, &ctx) {
        Ok(r) => {
            if json {
                println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
            } else {
                print!("{}", render(&r));
            }
            r.exit
        }
        Err(e) => {
            eprintln!("package-watch: {e}");
            2
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering::*;

    fn scratch(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("brighella-pkgwatch-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A `pacman` that answers `-Q` from a file of `name version` lines. Run
    /// as `sh FILE`: a file just written and executed directly can meet
    /// ETXTBSY while another test thread forks.
    fn fake_pacman(dir: &Path) -> String {
        let p = dir.join("pacman.sh");
        let db = dir.join("installed.txt");
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\n[ \"$1\" = -Q ] || exit 2\nshift\nrc=0\nfor n in \"$@\"; do\n  \
                 l=$(grep \"^$n \" '{}') && echo \"$l\" || {{ echo \"error: package '$n' was not found\" >&2; rc=1; }}\n\
                 done\nexit $rc\n",
                db.display()
            ),
        )
        .unwrap();
        format!("sh {}", p.display())
    }

    fn set_installed(dir: &Path, lines: &str) {
        std::fs::write(dir.join("installed.txt"), lines).unwrap();
    }

    fn cfg(dir: &Path, watches: &str) -> (Config, Ctx) {
        let text = format!(
            "[settings]\nstate = '{d}/state.json'\nwork = '{d}/work'\nheavy_run = ''\npacman = '{p}'\n{watches}",
            d = dir.display(),
            p = fake_pacman(dir)
        );
        let c = Config::parse(&text).unwrap();
        let ctx = Ctx::from(&c, None);
        (c, ctx)
    }

    fn status<'a>(r: &'a Report, name: &str) -> &'a Line {
        r.lines.iter().find(|l| l.name == name).unwrap()
    }

    #[test]
    fn vercmp_follows_pacman() {
        let cases = [
            ("1.0", "1.0", Equal),
            ("1.0", "1.1", Less),
            ("1.10", "1.9", Greater),
            ("1.0a", "1.0", Less),
            ("1.0", "1.0.1", Less),
            ("1.0alpha", "1.0beta", Less),
            ("1.0-1", "1.0-2", Less),
            ("1.0-2", "1.0", Equal),
            ("1:1.0", "2.0", Greater),
            ("1:48.6-1.1", "48.7-1", Greater),
            ("0:1.0", "1.0", Equal),
            ("23.1.7-4", "23.1.8-1", Less),
            ("23.1.10-1", "23.1.9-3", Greater),
            ("0.12.5-1.1", "0.12.6-1.1", Less),
            ("2026.10.23-1", "2026.12.01-1", Less),
            ("1.0.0", "1.0_0", Equal),
            ("1.001", "1.1", Equal),
            ("1.0", "1..0", Less),
            ("r3461.abc-1", "r3462.abd-1", Less),
            // libalpm finishes on separator runs of different lengths (the
            // longer is newer); it does not skip them: pacman 7.1 vercmp.
            ("1.0rc1", "1.0+rc1", Less),
            ("1.0.1", "1.0..1", Less),
            ("1.0a", "1.0.a", Less),
            ("1.0", "1.0+", Less),
        ];
        for (a, b, want) in cases {
            assert_eq!(vercmp(a, b), want, "{a} vs {b}");
            assert_eq!(vercmp(b, a), want.reverse(), "{b} vs {a}");
        }
    }

    /// Against the real `vercmp` of pacman, when this machine has it.
    #[test]
    fn vercmp_agrees_with_the_system_one() {
        let pairs = [
            ("1.0", "1.0rc1"),
            ("1.0rc1", "1.0"),
            ("1:0.9", "2.0"),
            ("1.2.3-4", "1.2.3-10"),
            ("1.0+git1", "1.0"),
            ("7.3.10-1", "7.4.0-4"),
            ("2.6.6-1", "2.7.0-1"),
            ("1.0~rc1", "1.0"),
            ("1.0.a", "1.0"),
            ("1.0", "1.0.0"),
            ("1.0rc1", "1.0+rc1"),
            ("1.0+rc1", "1.0rc1"),
            ("1.0.1", "1.0..1"),
            ("1.0_1", "1.0.1"),
            ("1.0a", "1.0.a"),
        ];
        for (a, b) in pairs {
            let Ok(o) = Command::new("vercmp").args([a, b]).output() else {
                return;
            };
            let n: i32 = String::from_utf8_lossy(&o.stdout).trim().parse().unwrap();
            assert_eq!(vercmp(a, b), n.cmp(&0), "{a} vs {b}");
        }
    }

    #[test]
    fn durations() {
        let v = |s: &str| parse_duration(&toml::Value::String(s.into()));
        assert_eq!(v("90s").unwrap(), Duration::from_secs(90));
        assert_eq!(v("10m").unwrap(), Duration::from_secs(600));
        assert_eq!(v("1h").unwrap(), Duration::from_secs(3600));
        assert_eq!(v("45").unwrap(), Duration::from_secs(45));
        assert!(v("soon").is_err());
        assert!(v("0s").is_err());
        assert_eq!(
            parse_duration(&toml::Value::Integer(5)).unwrap(),
            Duration::from_secs(5)
        );
    }

    #[test]
    fn config_needs_an_expectation_and_unique_names() {
        assert!(Config::parse("[[watch]]\nname='a'\npackage='x'\nrun='true'\n").is_err());
        assert!(Config::parse(
            "[[watch]]\nname='a'\npackage='x'\nrun='true'\nexpect_exit=0\n\
             [[watch]]\nname='a'\npackage='y'\nrun='true'\nexpect_exit=0\n"
        )
        .is_err());
        assert!(Config::parse(
            "[[watch]]\nname='a'\npackage='x'\nrun='true'\nexpect_output='('\nmatch='regex'\n"
        )
        .is_err());
        let c =
            Config::parse("[[watch]]\nname='a'\npackage=['x','y']\nrun='true'\nexpect_exit=0\n")
                .unwrap();
        assert_eq!(c.watch[0].package.items(), vec!["x", "y"]);
    }

    #[test]
    fn the_example_config_parses() {
        let text = include_str!("../docs/package-watch.example.toml");
        let c = Config::parse(text).unwrap();
        assert!(c.watch.iter().any(|w| w.name == "clang-modules-segv"));
        assert!(c.relevant.len() >= 10);
        concerns_control(&c).unwrap();
    }

    #[test]
    fn a_changed_version_runs_an_unchanged_one_is_skipped() {
        let d = scratch("change");
        set_installed(&d, "foo 1.0-1\n");
        let (c, ctx) = cfg(
            &d,
            "[[watch]]\nname='w'\npackage='foo'\nrun='echo ran >> ../count; echo fixed'\n\
             expect_exit=0\nexpect_output='fixed'\nheavy=false\non_pass='go'\n",
        );
        let count = || {
            std::fs::read_to_string(d.join("work/count"))
                .unwrap_or_default()
                .lines()
                .count()
        };
        // never run: runs
        let r = check(&c, &ctx).unwrap();
        assert_eq!(status(&r, "w").status, "pass");
        assert_eq!(status(&r, "w").means.as_deref(), Some("go"));
        assert_eq!(r.control, "ok");
        assert_eq!(r.exit, 3);
        assert_eq!(count(), 1);
        // the same version: skipped, says its last result
        let r = check(&c, &ctx).unwrap();
        let l = status(&r, "w");
        assert_eq!(l.status, "unchanged");
        assert_eq!(l.last.as_ref().unwrap().result, "pass");
        assert_eq!(r.exit, 0);
        assert_eq!(r.control, "not run");
        assert_eq!(count(), 1);
        // a new version: runs again
        set_installed(&d, "foo 1.0-2\n");
        let r = check(&c, &ctx).unwrap();
        let l = status(&r, "w");
        assert_eq!(l.status, "pass");
        assert_eq!(l.before.as_ref().unwrap()["foo"], "1.0-1");
        assert_eq!(count(), 2);
        // --force runs an unchanged one
        let mut ctx = ctx;
        ctx.force = vec!["w".into()];
        let r = check(&c, &ctx).unwrap();
        assert_eq!(status(&r, "w").status, "pass");
        assert_eq!(count(), 3);
        // a downgrade is a change too
        set_installed(&d, "foo 0.9-1\n");
        ctx.force.clear();
        check(&c, &ctx).unwrap();
        assert_eq!(count(), 4);
        ctx.force = vec!["nope".into()];
        assert!(check(&c, &ctx).is_err());
    }

    #[test]
    fn still_failing_error_and_timeout_are_told_apart() {
        let d = scratch("verdicts");
        set_installed(&d, "foo 1\nbar 2\n");
        let (c, ctx) = cfg(
            &d,
            "[[watch]]\nname='crash'\npackage='foo'\nrun='echo Segmentation fault; exit 139'\n\
             expect_exit=0\nexpect_no_output='Segmentation fault'\nheavy=false\n\
             [[watch]]\nname='missing'\npackage='foo'\nrun='no-such-command-brighella'\nexpect_exit=0\nheavy=false\n\
             [[watch]]\nname='slow'\npackage='bar'\nrun='sleep 30'\nexpect_exit=0\ntimeout='1s'\nheavy=false\n\
             [[watch]]\nname='absent'\npackage='baz'\nrun='true'\nexpect_exit=0\nheavy=false\n\
             [[watch]]\nname='off'\npackage='foo'\nrun='true'\nexpect_exit=0\nenabled=false\n\
             [[watch]]\nname='re'\npackage='foo'\nrun='printf \"step 3: Load\\n  ok\\n\"'\n\
             expect_output='step 3: Load\\s+ok'\nmatch='regex'\nheavy=false\n",
        );
        let t = Instant::now();
        let r = check(&c, &ctx).unwrap();
        assert!(t.elapsed() < Duration::from_secs(20), "the time limit held");
        let crash = status(&r, "crash");
        assert_eq!(crash.status, "failing");
        assert!(crash.detail.contains("exit 139"), "{}", crash.detail);
        assert!(
            crash.detail.contains("still in the output"),
            "{}",
            crash.detail
        );
        assert_eq!(status(&r, "missing").status, "error");
        let slow = status(&r, "slow");
        assert_eq!(slow.status, "error");
        assert!(slow.detail.contains("time limit"), "{}", slow.detail);
        assert_eq!(status(&r, "absent").status, "not-installed");
        assert_eq!(status(&r, "off").status, "disabled");
        assert_eq!(status(&r, "re").status, "pass");
        assert_eq!(r.exit, 1);
        // errors are not remembered: they run again; a failing one does not
        let r = check(&c, &ctx).unwrap();
        assert_eq!(status(&r, "missing").status, "error");
        assert_eq!(status(&r, "crash").status, "unchanged");
        let s = render(&r);
        assert!(s.contains("still failing"), "{s}");
    }

    #[test]
    fn a_package_removed_and_installed_again_runs_again() {
        let d = scratch("reinstall");
        set_installed(&d, "foo 1.0-1\nbar 1\n");
        let (c, ctx) = cfg(
            &d,
            "[[watch]]\nname='w'\npackage='foo'\nrun='echo ran >> ../count'\n\
             expect_exit=0\nheavy=false\n",
        );
        let count = || {
            std::fs::read_to_string(d.join("work/count"))
                .unwrap_or_default()
                .lines()
                .count()
        };
        assert_eq!(status(&check(&c, &ctx).unwrap(), "w").status, "pass");
        assert_eq!(count(), 1);
        // removed for one run
        set_installed(&d, "bar 1\n");
        assert_eq!(
            status(&check(&c, &ctx).unwrap(), "w").status,
            "not-installed"
        );
        // the same version back: a change, it runs again
        set_installed(&d, "foo 1.0-1\nbar 1\n");
        let r = check(&c, &ctx).unwrap();
        let l = status(&r, "w");
        assert_eq!(l.status, "pass");
        assert!(l.before.as_ref().unwrap().is_empty(), "{:?}", l.before);
        assert_eq!(count(), 2);
        // a dry run while it is gone records nothing
        set_installed(&d, "bar 1\n");
        let mut dry = Ctx::from(&c, None);
        dry.dry_run = true;
        assert_eq!(
            status(&check(&c, &dry).unwrap(), "w").status,
            "not-installed"
        );
        set_installed(&d, "foo 1.0-1\nbar 1\n");
        assert_eq!(status(&check(&c, &ctx).unwrap(), "w").status, "unchanged");
        assert_eq!(count(), 2);
    }

    #[test]
    fn min_version_waits() {
        let d = scratch("min");
        set_installed(&d, "clang 23.1.7-4\n");
        let (c, ctx) = cfg(
            &d,
            "[[watch]]\nname='w'\npackage='clang'\nrun='echo ran > ../ran'\nexpect_exit=0\n\
             min_version='23.1.8'\nheavy=false\n",
        );
        let r = check(&c, &ctx).unwrap();
        assert_eq!(status(&r, "w").status, "waiting");
        assert!(!d.join("work/ran").exists());
        set_installed(&d, "clang 1:23.1.6-1\n");
        let r = check(&c, &ctx).unwrap();
        assert_eq!(status(&r, "w").status, "pass", "an epoch makes it newer");
        assert!(d.join("work/ran").exists());
    }

    #[test]
    fn dry_run_runs_nothing_and_keeps_the_state() {
        let d = scratch("dry");
        set_installed(&d, "foo 1\n");
        let (c, mut ctx) = cfg(
            &d,
            "[[watch]]\nname='w'\npackage='foo'\nrun='echo ran > ../ran'\nexpect_exit=0\n",
        );
        ctx.heavy = vec!["heavy-run".into()];
        ctx.dry_run = true;
        let r = check(&c, &ctx).unwrap();
        let l = status(&r, "w");
        assert_eq!(l.status, "would-run");
        assert!(l.detail.contains("heavy-run sh -c"), "{}", l.detail);
        assert!(!d.join("work/ran").exists());
        assert!(!d.join("state.json").exists());
    }

    #[test]
    fn init_records_a_baseline_and_runs_nothing() {
        let d = scratch("init");
        set_installed(&d, "foo 1\n");
        let (c, mut ctx) = cfg(
            &d,
            "[[watch]]\nname='w'\npackage='foo'\nrun='echo ran >> ../ran'\nexpect_exit=0\nheavy=false\n",
        );
        ctx.init = true;
        let r = check(&c, &ctx).unwrap();
        assert_eq!(status(&r, "w").status, "baseline");
        assert!(!d.join("work/ran").exists());
        ctx.init = false;
        let r = check(&c, &ctx).unwrap();
        assert_eq!(status(&r, "w").status, "unchanged");
        assert!(!d.join("work/ran").exists());
        set_installed(&d, "foo 2\n");
        let r = check(&c, &ctx).unwrap();
        assert_eq!(status(&r, "w").status, "pass");
        assert!(d.join("work/ran").exists());
        assert_eq!(shown_arg("a\nb c\n"), "'a …'");
        assert_eq!(shown_arg("-c"), "-c");
    }

    /// The control of the judge: an impossible expectation must stay failing.
    #[test]
    fn the_judge_can_fail() {
        let d = scratch("control");
        controls(&d).unwrap();
        let r = Ran {
            started: true,
            code: Some(0),
            output: "all good\n".into(),
            ..Ran::default()
        };
        let t = Duration::from_secs(1);
        let never = [Matcher::Sub("never".into())];
        assert_eq!(judge(&r, Some(0), &never, &[], t).0, Verdict::Failing);
        assert_eq!(judge(&r, Some(1), &[], &[], t).0, Verdict::Failing);
        let good = [Matcher::Sub("good".into())];
        assert_eq!(judge(&r, None, &[], &good, t).0, Verdict::Failing);
        assert_eq!(judge(&r, Some(0), &good, &never, t).0, Verdict::Pass);
    }

    #[test]
    fn updates_are_parsed() {
        let text = "treeland 0.12.5-1.1 -> 0.12.6-1.1\n\
                    faugus-launcher 2.6.6-1 -> 2.7.0-1\n\
                    \x1b[1mextra/linux-cachyos\x1b[0m 7.3.10-1 -> 7.4.0-4\n\
                    gnome-shell 1:48.6-1.1 -> 1:48.7-1.1\n\
                    :: Synchronizing package databases...\n\
                    clang 23.1.7-4 -> 23.1.8-1 [ignored]\n\
                    \n";
        let u = parse_updates(text);
        assert_eq!(u.len(), 5);
        assert_eq!(
            u[2],
            Update {
                package: "linux-cachyos".into(),
                old: "7.3.10-1".into(),
                new: "7.4.0-4".into()
            }
        );
        assert_eq!(u[3].old, "1:48.6-1.1");
        assert_eq!(u[3].new, "1:48.7-1.1");
        assert_eq!(u[4].package, "clang");
    }

    #[test]
    fn only_updates_that_concern_us_are_listed() {
        let c = Config::parse(
            "[[watch]]\nname='clang-segv'\npackage=['clang','llvm']\nrun='true'\nexpect_exit=0\n\
             min_version='23.1.8'\non_pass='unpin'\n\
             [[relevant]]\npackage='treeland'\nnote='our PR 1524'\n\
             [[relevant]]\npackage=['wine','wine-staging']\nnote='bug 60177'\nmin_version='11.0'\n",
        )
        .unwrap();
        let u = parse_updates(
            "treeland 0.12.5-1.1 -> 0.12.6-1.1\nlinux-cachyos 7.3.10-1 -> 7.4.0-4\n\
             clang 23.1.7-4 -> 23.1.7-5\nwine-staging 10.20-1 -> 10.21-1\n",
        );
        let k = concerns(&c, &u);
        let names: Vec<&str> = k.iter().map(|k| k.package.as_str()).collect();
        assert_eq!(names, ["treeland", "clang", "wine-staging"]);
        assert_eq!(k[0].notes, ["our PR 1524"]);
        assert!(k[1].notes[0].contains("stays waiting"), "{:?}", k[1].notes);
        assert!(k[2].notes[0].contains("below 11.0"), "{:?}", k[2].notes);
        let s = render_concerns(u.len(), &k);
        assert!(s.starts_with("updates that concern us: 3 of 4"), "{s}");
        assert!(!s.contains("linux-cachyos"), "{s}");
        concerns_control(&c).unwrap();
    }
}
