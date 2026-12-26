//! `brighella agents` — what the background agents on this machine are busy
//! with, in one short table: their working copies, what runs in them, and
//! how loaded the machine is.
//!
//! Several agents work at once, each in a git working copy of its own (a
//! worktree of a repository, or a separate clone). The question "which of
//! them finishes first?" used to mean a round of `git status`, `git log` and
//! `ps` by hand. The command answers it from honest signs only — it never
//! guesses how long anything will take:
//!
//!   * **Working copies**: every worktree of the repositories listed in the
//!     config — branch, commits on top of the repository's base, changed
//!     tracked files, untracked files (counted apart), when a file of the copy
//!     last changed (mtime; `.git`, `target*` and nested checkouts are not
//!     walked, the walk is bounded) and whether the branch is pushed.
//!   * **What runs**: heavy jobs (`heavy-run`: a scope of the build slice,
//!     and the ones still waiting in its queue) and cargo, rustc, linkers,
//!     make/ninja, podman, qemu and test binaries, each tied to the copy its
//!     working directory (`/proc/PID/cwd`) lies in, with its age in minutes.
//!   * **The machine**: load per core, the CPU temperature (`Tctl` of
//!     k10temp, read from `/sys/class/hwmon` as `sensors` shows it) and the
//!     available memory.
//!   * **Run logs** (`logs` in the config, [`run_logs`]): runs that finished
//!     (a last line `EXIT N`) with their code and last line, and logs held
//!     open by a live process but quiet for long: possibly hung.
//!
//! The state of a copy, first rule that holds:
//!
//! | state       | sign                                                        |
//! |-------------|-------------------------------------------------------------|
//! | `testing`   | a process tied to it runs tests (`cargo test`, a test binary)|
//! | `building`  | cargo, rustc, a linker, make or ninja runs in it            |
//! | `running`   | another heavy job, podman or qemu runs in it                 |
//! | `queued`    | a heavy job of it waits for its turn                         |
//! | `missing`   | git knows the worktree, its folder is gone                   |
//! | `committed` | commits on top of the base, no changes, nothing runs         |
//! | `editing`   | a file changed less than `idle_minutes` ago (a checkout too)|
//! | `idle`      | changes nobody touched for `idle_minutes`: waiting or stuck  |
//! | `unknown-base` | no changes, but the base is unknown here: AHEAD is `?`     |
//! | `clean`     | nothing on top of the base                                   |
//!
//! The config (`--config FILE`, default
//! `$XDG_CONFIG_HOME/brighella/agents.toml`):
//!
//! ```toml
//! idle_minutes = 15            # no change for so long → idle
//! recent_hours = 12            # the table lists copies active this recently
//! heavy_slice = "rexon-build.slice"
//!
//! [[repo]]
//! path = "~/Projects/brighella"   # every worktree of it
//! base = "origin/main"
//!
//! [[repo]]
//! path = "~/build/mate-panel-src" # a separate clone: only this folder
//! base = "origin/master"
//! worktrees = false
//! ```

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::j2me::expand;

pub mod run_logs;
use run_logs::RunLog;

// ─────────────────────────────────────────────────────────────────────────────
// Config
// ─────────────────────────────────────────────────────────────────────────────

/// `agents.toml`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// A copy whose files did not change for so many minutes is `idle`.
    #[serde(default = "default_idle")]
    pub idle_minutes: u64,
    /// The table lists copies with a process or a change this recent; the
    /// others are only counted (`--all` lists them, `--json` always does).
    #[serde(default = "default_recent")]
    pub recent_hours: u64,
    /// The systemd slice heavy-run puts its jobs in.
    #[serde(default = "default_slice")]
    pub heavy_slice: String,
    /// How deep the walk for the newest file goes.
    #[serde(default = "default_depth")]
    pub scan_depth: usize,
    /// At most so many entries of one copy are looked at.
    #[serde(default = "default_budget")]
    pub scan_budget: usize,
    /// Folder names the walk skips besides `.git`, `target*`, `node_modules`.
    #[serde(default)]
    pub scan_skip: Vec<String>,
    /// Run logs to watch (`~/` and `*` allowed): a last line `EXIT N` means
    /// the run finished with N (see docs/agents.md).
    #[serde(default)]
    pub logs: Vec<String>,
    /// A log nobody wrote to for so many minutes while a process still holds
    /// it open for writing: possibly hung.
    #[serde(default = "default_hung")]
    pub hung_minutes: u64,
    /// Runs that ended this many hours ago or later are listed.
    #[serde(default = "default_recent")]
    pub finished_hours: u64,
    #[serde(default)]
    pub repo: Vec<RepoConfig>,
}

fn default_idle() -> u64 {
    15
}
fn default_hung() -> u64 {
    30
}
fn default_recent() -> u64 {
    12
}
fn default_slice() -> String {
    "rexon-build.slice".into()
}
fn default_depth() -> usize {
    6
}
fn default_budget() -> usize {
    20_000
}
fn yes() -> bool {
    true
}

/// One `[[repo]]`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoConfig {
    /// Any checkout of the repository (`~/` allowed).
    pub path: String,
    /// What "commits on top" counts from: `origin/main`, `integrate/0.1.5`…
    /// (tried as given, then as `origin/<base>`).
    pub base: String,
    /// Every worktree of the repository (default), or only `path` itself.
    #[serde(default = "yes")]
    pub worktrees: bool,
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }
}

fn default_config() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| expand("~/.config"))
        .join("brighella/agents.toml")
}

// ─────────────────────────────────────────────────────────────────────────────
// /proc and /sys, through a root a test can lay out
// ─────────────────────────────────────────────────────────────────────────────

/// Where `/proc` and `/sys` are: the real ones, or a test's copy.
#[derive(Clone, Debug)]
pub struct Roots {
    pub proc: PathBuf,
    pub sys: PathBuf,
}

impl Default for Roots {
    fn default() -> Self {
        Roots {
            proc: "/proc".into(),
            sys: "/sys".into(),
        }
    }
}

/// One process, as `/proc/PID` tells it.
#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub comm: String,
    pub cmdline: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub exe: Option<PathBuf>,
    /// The unified cgroup path (`0::…`).
    pub cgroup: String,
    /// Seconds since boot the process started at.
    pub started_s: f64,
}

/// Clock ticks per second of `/proc/PID/stat`.
pub fn clock_ticks() -> f64 {
    // SAFETY: sysconf reads a constant.
    let t = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if t > 0 {
        t as f64
    } else {
        100.0
    }
}

/// Seconds since boot (`<proc>/uptime`).
pub fn uptime(roots: &Roots) -> f64 {
    std::fs::read_to_string(roots.proc.join("uptime"))
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse().ok())
        .unwrap_or(0.0)
}

/// `(comm, ppid, starttime ticks)` from a `stat` line; comm may hold spaces
/// and parentheses, so the fields are counted after the last `)`.
fn parse_stat(s: &str) -> Option<(String, u32, u64)> {
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    let comm = s.get(open + 1..close)?.to_string();
    let rest: Vec<&str> = s[close + 1..].split_whitespace().collect();
    // rest[0] is field 3 (state); ppid is field 4, starttime field 22.
    Some((
        comm,
        rest.get(1)?.parse().ok()?,
        rest.get(19)?.parse().ok()?,
    ))
}

fn strip_deleted(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(s) => PathBuf::from(s),
        None => p,
    }
}

/// Every process the user can see.
pub fn read_procs(roots: &Roots) -> Vec<Proc> {
    let ticks = clock_ticks();
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir(&roots.proc) else {
        return out;
    };
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let p = e.path();
        let Some((comm, ppid, start)) = std::fs::read_to_string(p.join("stat"))
            .ok()
            .and_then(|s| parse_stat(&s))
        else {
            continue;
        };
        let cmdline = std::fs::read(p.join("cmdline"))
            .map(|b| {
                b.split(|&c| c == 0)
                    .filter(|a| !a.is_empty())
                    .map(|a| String::from_utf8_lossy(a).into_owned())
                    .collect()
            })
            .unwrap_or_default();
        let cgroup = std::fs::read_to_string(p.join("cgroup"))
            .unwrap_or_default()
            .lines()
            .find_map(|l| l.strip_prefix("0::").map(str::to_string))
            .unwrap_or_default();
        out.push(Proc {
            pid,
            ppid,
            comm,
            cmdline,
            cwd: std::fs::read_link(p.join("cwd")).ok().map(strip_deleted),
            exe: std::fs::read_link(p.join("exe")).ok().map(strip_deleted),
            cgroup,
            started_s: start as f64 / ticks,
        });
    }
    out.sort_by_key(|p| p.pid);
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// Which processes matter
// ─────────────────────────────────────────────────────────────────────────────

/// What a listed process is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// A heavy-run job that got its turn (the root of a build-slice scope).
    Heavy,
    /// A heavy-run job still waiting in the queue.
    Queued,
    Cargo,
    Rustc,
    Linker,
    /// make, ninja, cmake.
    Build,
    Podman,
    Qemu,
    /// A test binary (`…/deps/<name>-<hash>`).
    Test,
}

/// What a process (with everything below it) is doing, for the state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Activity {
    Testing,
    Building,
    Running,
    Queued,
}

fn base_name(s: &str) -> &str {
    s.rsplit('/').next().unwrap_or(s)
}

/// heavy-run and build-queue are shell scripts: `bash …/heavy-run cmd…`.
fn script_of(p: &Proc) -> Option<&str> {
    p.cmdline
        .iter()
        .take(2)
        .map(|a| base_name(a))
        .find(|a| *a == "heavy-run" || *a == "build-queue")
}

fn is_test_binary(p: &Proc) -> bool {
    // cargo names a test binary `<name>-<16 hex digits>`, in `…/deps/` or,
    // with a separate build dir, in `…/build/<name>/<hash>/out/`.
    let hashed = |n: &str| {
        n.rsplit_once('-')
            .is_some_and(|(_, h)| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    p.exe.as_ref().is_some_and(|e| {
        e.parent()
            .and_then(Path::file_name)
            .is_some_and(|d| d == "deps" || d == "out")
            && e.file_name().and_then(|n| n.to_str()).is_some_and(hashed)
    }) && !matches!(p.comm.as_str(), "rustc" | "cargo")
}

/// The kind of a process worth listing, if it is one.
pub fn kind_of(p: &Proc, heavy_slice: &str) -> Option<Kind> {
    if let Some(s) = script_of(p) {
        // build-queue --bank is the queue's own keeper, not a job.
        if s == "heavy-run" || !p.cmdline.iter().any(|a| a == "--bank") {
            return Some(Kind::Queued);
        }
        return None;
    }
    // systemd-run --scope names the scope after its own PID, and heavy-run
    // execs down to the command: the root of `run-p<PID>-….scope` is the job.
    let slice = format!("/{heavy_slice}/");
    if !heavy_slice.is_empty() && p.cgroup.contains(&slice) {
        let scope = p.cgroup.rsplit('/').next().unwrap_or("");
        let pid = scope
            .strip_prefix("run-p")
            .and_then(|r| r.split(['-', '.']).next());
        if pid == Some(p.pid.to_string().as_str()) {
            return Some(Kind::Heavy);
        }
    }
    let c = p.comm.as_str();
    Some(match c {
        "cargo" => Kind::Cargo,
        "rustc" => Kind::Rustc,
        "ld" | "ld.lld" | "ld.bfd" | "ld.gold" | "mold" | "collect2" => Kind::Linker,
        "make" | "gmake" | "ninja" | "cmake" => Kind::Build,
        "podman" => Kind::Podman,
        _ if c.starts_with("qemu-") => Kind::Qemu,
        _ if is_test_binary(p) => Kind::Test,
        _ => return None,
    })
}

/// A process the table lists: the topmost one of its kind in its tree.
#[derive(Clone, Debug, Serialize)]
pub struct Job {
    pub pid: u32,
    pub kind: Kind,
    pub activity: Activity,
    pub minutes: u64,
    /// The working copy it runs in (by its working directory), if any.
    pub copy: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    pub command: String,
}

fn runs_tests(p: &Proc) -> bool {
    let cargo = p
        .cmdline
        .iter()
        .take(3)
        .any(|a| base_name(a) == "cargo" || base_name(a) == "cargo-nextest");
    (cargo
        && p.cmdline
            .iter()
            .skip(1)
            .take(4)
            .any(|a| a == "test" || a == "nextest"))
        || p.cmdline.first().is_some_and(|a| base_name(a) == "ctest")
}

/// The command as a person would type it: no interpreter of a script.
fn command_text(p: &Proc) -> String {
    let mut args: &[String] = &p.cmdline;
    if args.len() > 1 && script_of(p).is_some() && base_name(&args[0]) != "heavy-run" {
        args = &args[1..];
    }
    let mut out: Vec<String> = Vec::new();
    for (i, a) in args.iter().enumerate() {
        out.push(if i == 0 {
            base_name(a).to_string()
        } else {
            a.clone()
        });
    }
    if out.is_empty() {
        format!("[{}]", p.comm)
    } else {
        out.join(" ")
    }
}

/// The processes worth listing: heavy jobs, queued jobs, and processes of
/// interest that no listed process is an ancestor of; each with what its
/// whole tree does, and its age.
pub fn jobs(procs: &[Proc], heavy_slice: &str, uptime_s: f64) -> Vec<Job> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let kinds: HashMap<u32, Kind> = procs
        .iter()
        .filter_map(|p| kind_of(p, heavy_slice).map(|k| (p.pid, k)))
        .collect();
    let ancestors = |pid: u32| {
        let mut out = Vec::new();
        let mut cur = by_pid.get(&pid).map(|p| p.ppid);
        while let Some(pp) = cur {
            if pp <= 1 || out.len() > 128 || out.contains(&pp) {
                break;
            }
            out.push(pp);
            cur = by_pid.get(&pp).map(|p| p.ppid);
        }
        out
    };
    let mut listed: Vec<u32> = kinds
        .keys()
        .copied()
        .filter(|&pid| !ancestors(pid).iter().any(|a| kinds.contains_key(a)))
        .collect();
    listed.sort_unstable();
    // Everything below each listed process.
    let mut below: HashMap<u32, Vec<&Proc>> = HashMap::new();
    for p in procs {
        for a in ancestors(p.pid) {
            if kinds.contains_key(&a) {
                below.entry(a).or_default().push(p);
            }
        }
    }
    listed
        .into_iter()
        .map(|pid| {
            let p = by_pid[&pid];
            let kind = kinds[&pid];
            let tree: Vec<&Proc> = std::iter::once(p)
                .chain(below.get(&pid).into_iter().flatten().copied())
                .collect();
            let activity = if kind == Kind::Queued {
                Activity::Queued
            } else if tree.iter().any(|q| runs_tests(q) || is_test_binary(q)) {
                Activity::Testing
            } else if tree.iter().any(|q| {
                matches!(
                    kind_of(q, ""),
                    Some(Kind::Cargo | Kind::Rustc | Kind::Linker | Kind::Build)
                )
            }) {
                Activity::Building
            } else {
                Activity::Running
            };
            Job {
                pid,
                kind,
                activity,
                minutes: ((uptime_s - p.started_s).max(0.0) / 60.0) as u64,
                copy: None,
                cwd: p.cwd.clone(),
                command: command_text(p),
            }
        })
        .collect()
}

/// Ties every job to the copy its working directory lies in: the deepest
/// copy containing it (a worktree may sit inside another checkout).
pub fn attach(jobs: &mut [Job], copies: &[PathBuf]) {
    for j in jobs {
        j.copy = j.cwd.as_ref().and_then(|cwd| {
            copies
                .iter()
                .filter(|c| cwd.starts_with(c))
                .max_by_key(|c| c.components().count())
                .cloned()
        });
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The machine
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Machine {
    pub load1: f64,
    pub load5: f64,
    pub cores: u32,
    pub load_per_core: f64,
    /// The CPU temperature, °C.
    pub cpu_temp_c: Option<f64>,
    /// Where it came from (`k10temp Tctl`).
    pub cpu_temp_sensor: Option<String>,
    /// `None` when `/proc/meminfo` has no readable `MemAvailable`.
    pub mem_available_mib: Option<u64>,
    pub mem_total_mib: u64,
}

fn read(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
}

/// The CPU temperature from hwmon: k10temp's `Tctl` (as `sensors` shows
/// it), else its first sensor, else coretemp's `Package id 0`.
pub fn cpu_temp(roots: &Roots) -> Option<(f64, String)> {
    let mut mons: Vec<PathBuf> = std::fs::read_dir(roots.sys.join("class/hwmon"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    mons.sort();
    let sensor = |dir: &Path, label: Option<&str>| -> Option<f64> {
        for i in 1..=16 {
            let inp = dir.join(format!("temp{i}_input"));
            if !inp.exists() {
                continue;
            }
            let lab = read(&dir.join(format!("temp{i}_label")));
            if label.is_none() || lab.as_deref() == label {
                return read(&inp)?.parse::<f64>().ok().map(|m| m / 1000.0);
            }
        }
        None
    };
    for (chip, label) in [
        ("k10temp", Some("Tctl")),
        ("k10temp", None),
        ("zenpower", Some("Tdie")),
        ("coretemp", Some("Package id 0")),
    ] {
        for m in &mons {
            if read(&m.join("name")).as_deref() != Some(chip) {
                continue;
            }
            if let Some(t) = sensor(m, label) {
                return Some((t, format!("{chip} {}", label.unwrap_or("temp1"))));
            }
        }
    }
    None
}

pub fn machine(roots: &Roots) -> Machine {
    let load: Vec<f64> = read(&roots.proc.join("loadavg"))
        .unwrap_or_default()
        .split_whitespace()
        .take(2)
        .filter_map(|s| s.parse().ok())
        .collect();
    let cores = read(&roots.proc.join("stat"))
        .unwrap_or_default()
        .lines()
        .filter(|l| {
            l.strip_prefix("cpu")
                .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
        })
        .count() as u32;
    let cores = if cores > 0 {
        cores
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
    };
    let meminfo = read(&roots.proc.join("meminfo")).unwrap_or_default();
    let mem = |key: &str| {
        meminfo
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
            .and_then(|r| r.split_whitespace().next()?.parse::<u64>().ok())
            .map(|kib| kib / 1024)
    };
    let load1 = load.first().copied().unwrap_or(0.0);
    let temp = cpu_temp(roots);
    Machine {
        load1,
        load5: load.get(1).copied().unwrap_or(0.0),
        cores,
        load_per_core: load1 / cores as f64,
        cpu_temp_c: temp.as_ref().map(|t| t.0),
        cpu_temp_sensor: temp.map(|t| t.1),
        mem_available_mib: mem("MemAvailable"),
        mem_total_mib: mem("MemTotal").unwrap_or(0),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Working copies
// ─────────────────────────────────────────────────────────────────────────────

/// Whether the copy's branch is on its remote.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Pushed {
    /// The remote branch of the same name is at HEAD.
    Yes,
    /// There is a remote branch of that name, at another commit.
    Differs,
    /// No remote branch of that name.
    No,
    /// HEAD is detached.
    Detached,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Testing,
    Building,
    Running,
    Queued,
    Editing,
    Committed,
    Idle,
    UnknownBase,
    Clean,
    Missing,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Testing => "testing",
            State::Building => "building",
            State::Running => "running",
            State::Queued => "queued",
            State::Editing => "editing",
            State::Committed => "committed",
            State::Idle => "idle",
            State::UnknownBase => "unknown-base",
            State::Clean => "clean",
            State::Missing => "missing",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Copy {
    pub path: PathBuf,
    /// The repository's config entry it was found through.
    pub repo: String,
    /// None: detached HEAD.
    pub branch: Option<String>,
    pub head: String,
    pub base: String,
    /// Commits on top of the base; None when the base is unknown here.
    pub ahead: Option<u64>,
    /// Changed tracked files (staged or not).
    pub dirty: u64,
    pub untracked: u64,
    pub pushed: Pushed,
    /// Unix seconds: the newest file of the copy (bounded walk).
    pub last_file_change: Option<u64>,
    /// Unix seconds: HEAD's commit.
    pub last_commit: Option<u64>,
    /// Minutes since the later of both.
    pub quiet_minutes: Option<u64>,
    /// Minutes since the newest file alone.
    pub file_quiet_minutes: Option<u64>,
    pub missing: bool,
    pub jobs: Vec<u32>,
    pub state: State,
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    // --no-optional-locks: never take the index lock from under an agent.
    let o = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).trim_end().to_string())
}

/// `(path, branch, head)` of every worktree of the repository at `repo`.
pub fn worktrees(repo: &Path) -> Vec<(PathBuf, Option<String>, String)> {
    let mut out = Vec::new();
    let Some(text) = git(repo, &["worktree", "list", "--porcelain"]) else {
        return out;
    };
    for block in text.split("\n\n") {
        let mut path = None;
        let mut head = String::new();
        let mut branch = None;
        let mut bare = false;
        for l in block.lines() {
            if let Some(p) = l.strip_prefix("worktree ") {
                path = Some(PathBuf::from(p));
            } else if let Some(h) = l.strip_prefix("HEAD ") {
                head = h.chars().take(9).collect();
            } else if let Some(b) = l.strip_prefix("branch ") {
                branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            } else if l == "bare" {
                bare = true;
            }
        }
        if let (Some(p), false) = (path, bare) {
            out.push((p, branch, head));
        }
    }
    out
}

/// `(dirty, untracked)` from `git status --porcelain`.
pub fn count_status(porcelain: &str) -> (u64, u64) {
    let mut d = 0;
    let mut u = 0;
    for l in porcelain.lines() {
        if l.starts_with("??") {
            u += 1;
        } else if !l.starts_with("!!") && l.len() > 2 {
            d += 1;
        }
    }
    (d, u)
}

fn mtime_s(m: &std::fs::Metadata) -> Option<u64> {
    m.modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// Unix seconds of the newest entry under `root`: no symlinks followed,
/// `.git`, `target*`, `node_modules`, the `skip` names and nested checkouts
/// (a folder with a `.git` of its own) left out, at most `depth` levels and
/// `budget` entries.
pub fn newest_change(root: &Path, depth: usize, budget: usize, skip: &[String]) -> Option<u64> {
    let mut newest = std::fs::symlink_metadata(root)
        .ok()
        .and_then(|m| mtime_s(&m));
    let mut left = budget;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, d)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            if left == 0 {
                return newest;
            }
            left -= 1;
            let name = e.file_name();
            let name = name.to_string_lossy();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir()
                && (name == ".git"
                    || name.starts_with("target")
                    || name == "node_modules"
                    || skip.iter().any(|s| *s == name))
            {
                continue;
            }
            if name == ".git" {
                continue; // a worktree's .git file
            }
            let Ok(m) = e.metadata() else { continue };
            if let Some(t) = mtime_s(&m) {
                newest = newest.max(Some(t));
            }
            if ft.is_dir() && d + 1 < depth && !e.path().join(".git").exists() {
                stack.push((e.path(), d + 1));
            }
        }
    }
    newest
}

fn resolve_base(dir: &Path, base: &str) -> Option<String> {
    for cand in [base.to_string(), format!("origin/{base}")] {
        let spec = format!("{cand}^{{commit}}");
        if git(dir, &["rev-parse", "--verify", "-q", &spec]).is_some() {
            return Some(cand);
        }
    }
    None
}

/// The facts of one copy from git and its files (no state, no jobs yet).
pub fn inspect(
    cfg: &Config,
    repo: &str,
    base: &str,
    path: &Path,
    branch: Option<String>,
    head: String,
    now: u64,
) -> Copy {
    let mut c = Copy {
        path: path.to_path_buf(),
        repo: repo.to_string(),
        branch,
        head,
        base: base.to_string(),
        ahead: None,
        dirty: 0,
        untracked: 0,
        pushed: Pushed::No,
        last_file_change: None,
        last_commit: None,
        quiet_minutes: None,
        file_quiet_minutes: None,
        missing: !path.is_dir(),
        jobs: Vec::new(),
        state: State::Missing,
    };
    if c.missing {
        return c;
    }
    if c.head.is_empty() {
        c.head = git(path, &["rev-parse", "--short=9", "HEAD"]).unwrap_or_default();
    }
    if let Some(b) = resolve_base(path, base) {
        let range = format!("{b}..HEAD");
        c.ahead = git(path, &["rev-list", "--count", &range]).and_then(|s| s.parse().ok());
    }
    if let Some(s) = git(
        path,
        &["status", "--porcelain=v1", "--untracked-files=normal"],
    ) {
        (c.dirty, c.untracked) = count_status(&s);
    }
    c.pushed = match &c.branch {
        None => Pushed::Detached,
        Some(b) => {
            let remote = git(path, &["config", &format!("branch.{b}.remote")])
                .filter(|r| r != ".")
                .unwrap_or_else(|| "origin".into());
            let rref = format!("refs/remotes/{remote}/{b}");
            match git(path, &["rev-parse", "--verify", "-q", &rref]) {
                None => Pushed::No,
                Some(r) => {
                    let h = git(path, &["rev-parse", "HEAD"]).unwrap_or_default();
                    if r == h {
                        Pushed::Yes
                    } else {
                        Pushed::Differs
                    }
                }
            }
        }
    };
    c.last_commit = git(path, &["log", "-1", "--format=%ct"]).and_then(|s| s.parse().ok());
    c.last_file_change = newest_change(path, cfg.scan_depth, cfg.scan_budget, &cfg.scan_skip);
    c.quiet_minutes = c
        .last_file_change
        .max(c.last_commit)
        .map(|t| now.saturating_sub(t) / 60);
    c.file_quiet_minutes = c.last_file_change.map(|t| now.saturating_sub(t) / 60);
    c
}

/// The state by the rules in the module's documentation.
pub fn state_of(c: &Copy, jobs: &[&Job], idle_minutes: u64) -> State {
    if let Some(a) = jobs.iter().map(|j| j.activity).min() {
        return match a {
            Activity::Testing => State::Testing,
            Activity::Building => State::Building,
            Activity::Running => State::Running,
            Activity::Queued => State::Queued,
        };
    }
    if c.missing {
        return State::Missing;
    }
    let changes = c.dirty + c.untracked;
    // Only file changes count as editing: a commit alone is not.
    let file_quiet = c.file_quiet_minutes.unwrap_or(u64::MAX);
    if changes == 0 && c.ahead.is_some_and(|a| a > 0) {
        State::Committed
    } else if file_quiet < idle_minutes {
        State::Editing
    } else if changes > 0 {
        State::Idle
    } else if c.ahead.is_none() {
        // The base is unknown here (not fetched, misspelt): whether anything
        // is on top of it cannot be told, so neither clean nor committed.
        State::UnknownBase
    } else {
        State::Clean
    }
}

fn now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// ─────────────────────────────────────────────────────────────────────────────
// The report
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub machine: Machine,
    pub copies: Vec<Copy>,
    pub jobs: Vec<Job>,
    pub idle_minutes: u64,
    pub recent_hours: u64,
    pub logs: Vec<RunLog>,
    /// Run logs (or folders of their patterns) that could not be read.
    pub log_errors: Vec<String>,
    /// Whether the config names any run log (else the table has no such section).
    pub logs_watched: bool,
    pub hung_minutes: u64,
    pub finished_hours: u64,
}

/// Everything, from the config, the given roots and git.
pub fn collect(cfg: &Config, roots: &Roots) -> Report {
    let now = now_s();
    let mut seen = HashSet::new();
    let mut copies = Vec::new();
    for r in &cfg.repo {
        let p = expand(&r.path);
        let list = if r.worktrees {
            worktrees(&p)
        } else {
            vec![(p.clone(), None, String::new())]
        };
        for (path, mut branch, head) in list {
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            if !seen.insert(path.clone()) {
                continue;
            }
            if !r.worktrees {
                branch = git(&path, &["symbolic-ref", "-q", "--short", "HEAD"]);
            }
            copies.push(inspect(cfg, &r.path, &r.base, &path, branch, head, now));
        }
    }
    let procs = read_procs(roots);
    let mut jobs = jobs(&procs, &cfg.heavy_slice, uptime(roots));
    let paths: Vec<PathBuf> = copies.iter().map(|c| c.path.clone()).collect();
    attach(&mut jobs, &paths);
    for c in &mut copies {
        let mine: Vec<&Job> = jobs
            .iter()
            .filter(|j| j.copy.as_ref() == Some(&c.path))
            .collect();
        c.jobs = mine.iter().map(|j| j.pid).collect();
        c.state = state_of(c, &mine, cfg.idle_minutes);
    }
    copies.sort_by_key(|c| (c.state, c.quiet_minutes.unwrap_or(u64::MAX)));
    let (logs, log_errors) = run_logs::scan(&cfg.logs, cfg.hung_minutes, roots, &procs, now);
    Report {
        machine: machine(roots),
        copies,
        jobs,
        idle_minutes: cfg.idle_minutes,
        recent_hours: cfg.recent_hours,
        logs,
        log_errors,
        logs_watched: !cfg.logs.is_empty(),
        hung_minutes: cfg.hung_minutes,
        finished_hours: cfg.finished_hours,
    }
}

/// `~/…` for the home folder.
fn short_path(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && s.starts_with(&format!("{h}/")) => format!("~{}", &s[h.len()..]),
        _ => s,
    }
}

/// At most `w` characters: the tail with `…` in front, or the head with `…`
/// after it.
fn fit(s: &str, w: usize, keep_tail: bool) -> String {
    let n = s.chars().count();
    if n <= w {
        return s.to_string();
    }
    if keep_tail {
        let tail: String = s.chars().skip(n - (w - 1)).collect();
        format!("…{tail}")
    } else {
        let head: String = s.chars().take(w - 1).collect();
        format!("{head}…")
    }
}

fn pad(s: &str, w: usize) -> String {
    let n = s.chars().count();
    format!("{s}{}", " ".repeat(w.saturating_sub(n)))
}

fn ago(min: Option<u64>) -> String {
    match min {
        None => "-".into(),
        Some(m) if m < 120 => format!("{m}m"),
        Some(m) if m < 48 * 60 => format!("{}h", m / 60),
        Some(m) => format!("{}d", m / 1440),
    }
}

/// The terminal table, every line at most 120 characters.
pub fn render(r: &Report, all: bool) -> String {
    let m = &r.machine;
    let mut out = String::new();
    let temp = m.cpu_temp_c.map_or("temperature unknown".to_string(), |t| {
        format!(
            "{} {t:.1} °C",
            m.cpu_temp_sensor.as_deref().unwrap_or("CPU")
        )
    });
    out.push_str(&format!(
        "machine: load {:.2} on {} cores ({:.2} per core), {}, memory available {} of {:.1} GiB\n\n",
        m.load1,
        m.cores,
        m.load_per_core,
        temp,
        m.mem_available_mib
            .map_or("unknown".into(), |a| format!("{:.1}", a as f64 / 1024.0)),
        m.mem_total_mib as f64 / 1024.0
    ));
    let recent = r.recent_hours * 60;
    let shown: Vec<&Copy> = r
        .copies
        .iter()
        .filter(|c| {
            all || !c.jobs.is_empty()
                || (c.state != State::Missing && c.quiet_minutes.is_some_and(|q| q < recent))
        })
        .collect();
    out.push_str(&format!(
        "{} {} {:>5} {:>5} {:>4} {:>7} {:<7} {}\n",
        pad("COPY", 34),
        pad("BRANCH", 30),
        "AHEAD",
        "DIRTY",
        "NEW",
        "QUIET",
        "PUSHED",
        "STATE"
    ));
    for c in &shown {
        let branch = c.branch.clone().unwrap_or_else(|| format!("({})", c.head));
        let pushed = match c.pushed {
            Pushed::Yes => "yes",
            Pushed::Differs => "differs",
            Pushed::No => "no",
            Pushed::Detached => "-",
        };
        out.push_str(&format!(
            "{} {} {:>5} {:>5} {:>4} {:>7} {:<7} {}\n",
            pad(&fit(&short_path(&c.path), 34, true), 34),
            pad(&fit(&branch, 30, false), 30),
            c.ahead.map_or("?".into(), |a| a.to_string()),
            c.dirty,
            c.untracked,
            ago(c.quiet_minutes),
            pushed,
            c.state.as_str()
        ));
    }
    let hidden = r.copies.len() - shown.len();
    if hidden > 0 {
        out.push_str(&format!(
            "… and {hidden} copies quiet for over {}h or missing (--all lists them)\n",
            r.recent_hours
        ));
    }
    out.push('\n');
    if r.jobs.is_empty() {
        out.push_str("running: nothing (no heavy job, cargo, rustc, linker, podman, qemu)\n");
    } else {
        out.push_str(&format!(
            "{:<8} {:>4} {:<10} {} {}\n",
            "PID",
            "MIN",
            "WHAT",
            pad("COPY", 34),
            "COMMAND"
        ));
        for j in &r.jobs {
            let what = match (j.kind, j.activity) {
                (Kind::Queued, _) => "queued".to_string(),
                (Kind::Heavy, a) => format!("heavy:{}", short_activity(a)),
                (k, _) => format!("{k:?}").to_lowercase(),
            };
            let place = match (&j.copy, &j.cwd) {
                (Some(c), _) => short_path(c),
                (None, Some(cwd)) => format!("[{}]", short_path(cwd)),
                (None, None) => "-".into(),
            };
            out.push_str(&format!(
                "{:<8} {:>4} {:<10} {} {}\n",
                j.pid,
                j.minutes,
                what,
                pad(&fit(&place, 34, true), 34),
                fit(&j.command, 120 - 8 - 4 - 10 - 34 - 4, false)
            ));
        }
    }
    let done: Vec<String> = shown
        .iter()
        .filter(|c| c.state == State::Committed)
        .map(|c| fit(&short_path(&c.path), 40, true))
        .collect();
    if !done.is_empty() {
        let line = format!("committed, nothing running: {}", done.join(", "));
        out.push_str(&format!("\n{}\n", fit(&line, 120, false)));
    }
    if r.logs_watched {
        out.push_str(&run_logs::render(
            &r.logs,
            &r.log_errors,
            r.finished_hours,
            r.hung_minutes,
        ));
    }
    out
}

fn short_activity(a: Activity) -> &'static str {
    match a {
        Activity::Testing => "test",
        Activity::Building => "build",
        Activity::Running => "run",
        Activity::Queued => "wait",
    }
}

const USAGE: &str = "usage: brighella agents [--config FILE] [--json] [--all]";

/// `brighella agents …`: the exit code.
pub fn main(args: &[String]) -> i32 {
    let mut config = None;
    let mut json = false;
    let mut all = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "--all" => all = true,
            "--config" => match it.next() {
                Some(v) => config = Some(expand(v)),
                None => {
                    eprintln!("{USAGE}");
                    return 2;
                }
            },
            s if s.starts_with("--config=") => config = Some(expand(&s[9..])),
            "-h" | "--help" => {
                println!("{USAGE}\n(see docs/agents.md)");
                return 0;
            }
            other => {
                eprintln!("brighella agents: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    let path = config.unwrap_or_else(default_config);
    let cfg = match std::fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|t| Config::parse(&t))
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "brighella agents: {}: {e}\n(the repositories to watch: see docs/agents.md)",
                path.display()
            );
            return 2;
        }
    };
    let report = collect(&cfg, &Roots::default());
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        print!("{}", render(&report, all));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn scratch(name: &str) -> PathBuf {
        // on disk under target/, not in /tmp (RAM on the dev machine)
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-agents-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A process in a laid-out `/proc`.
    struct FakeProc<'a> {
        pid: u32,
        ppid: u32,
        comm: &'a str,
        args: &'a [&'a str],
        cwd: &'a Path,
        exe: &'a str,
        cgroup: &'a str,
        /// Seconds before "now" (uptime 10000 s) it started.
        age_s: u64,
    }

    fn lay_proc(root: &Path, procs: &[FakeProc]) {
        std::fs::write(root.join("uptime"), "10000.00 50000.00\n").unwrap();
        std::fs::write(root.join("loadavg"), "6.40 5.00 4.00 3/1500 999\n").unwrap();
        std::fs::write(
            root.join("stat"),
            "cpu  1 2 3\ncpu0 1 2 3\ncpu1 1 2 3\ncpu2 1 2 3\ncpu3 1 2 3\nintr 5\n",
        )
        .unwrap();
        std::fs::write(
            root.join("meminfo"),
            "MemTotal:       8388608 kB\nMemFree:  1 kB\nMemAvailable:   2097152 kB\n",
        )
        .unwrap();
        let ticks = clock_ticks() as u64;
        for p in procs {
            let d = root.join(p.pid.to_string());
            std::fs::create_dir_all(&d).unwrap();
            let start = (10000 - p.age_s) * ticks;
            let mut stat = format!("{} ({}) S {}", p.pid, p.comm, p.ppid);
            // fields 5..21, then starttime (22) and a few more
            for _ in 5..22 {
                stat.push_str(" 0");
            }
            stat.push_str(&format!(" {start} 0 0\n"));
            std::fs::write(d.join("stat"), stat).unwrap();
            let mut cl = Vec::new();
            for a in p.args {
                cl.extend_from_slice(a.as_bytes());
                cl.push(0);
            }
            std::fs::write(d.join("cmdline"), cl).unwrap();
            std::fs::write(d.join("cgroup"), format!("0::{}\n", p.cgroup)).unwrap();
            symlink(p.cwd, d.join("cwd")).unwrap();
            symlink(p.exe, d.join("exe")).unwrap();
        }
    }

    const SLICE: &str = "rexon-build.slice";

    #[test]
    fn stat_with_spaces_and_parentheses_in_comm() {
        let s = "42 (tokio (rt) w) S 7 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 12345 0 0";
        assert_eq!(parse_stat(s), Some(("tokio (rt) w".into(), 7, 12345)));
    }

    /// cargo's test binaries in both layouts, and what only looks like one.
    #[test]
    fn test_binaries_are_recognised() {
        let p = |comm: &str, exe: &str| Proc {
            pid: 5,
            ppid: 1,
            comm: comm.into(),
            cmdline: vec![exe.into()],
            cwd: None,
            exe: Some(exe.into()),
            cgroup: String::new(),
            started_s: 0.0,
        };
        let deps = p("x-0123456789abc", "/w/target/debug/deps/x-0123456789abcdef");
        let out = p(
            "brighella-30cf6",
            "/w/target/debug/build/brighella/30cf683fcfccea32/out/brighella-30cf683fcfccea32",
        );
        assert!(is_test_binary(&deps) && is_test_binary(&out));
        assert_eq!(kind_of(&out, SLICE), Some(Kind::Test));
        for (comm, exe) in [
            ("foo-bar", "/usr/bin/foo-bar"),
            ("x", "/w/target/debug/deps/x-0123456789abcdef.so"),
            ("x", "/w/target/debug/deps/x-0123"),
            ("rustc", "/w/target/debug/deps/rustc-0123456789abcdef"),
        ] {
            assert!(!is_test_binary(&p(comm, exe)), "{exe}");
        }
    }

    /// The whole process side on a laid-out /proc: heavy roots by their
    /// scope, queued jobs, children folded into their parent, the activity of
    /// a tree, minutes, and every job tied to the deepest copy it runs in.
    #[test]
    fn processes_are_tied_to_their_copies() {
        let root = scratch("proc");
        let proc_root = root.join("proc");
        std::fs::create_dir_all(&proc_root).unwrap();
        // A main checkout with a worktree inside it, and a second copy.
        let main = root.join("repo");
        let inner = main.join(".claude/worktrees/x");
        let other = root.join("wt-other");
        let away = root.join("elsewhere");
        for d in [&main, &inner, &other, &away] {
            std::fs::create_dir_all(d.join("src")).unwrap();
        }
        let heavy_cg = |pid: u32| {
            format!("/user.slice/user@1000.service/rexon.slice/{SLICE}/run-p{pid}-i77.scope")
        };
        let (cg100, cg300) = (heavy_cg(100), heavy_cg(300));
        let plain = "/user.slice/user@1000.service/app.slice/x.scope";
        let none = "/nonexistent";
        lay_proc(
            &proc_root,
            &[
                // agent shell → heavy cargo test in the inner worktree
                FakeProc {
                    pid: 90,
                    ppid: 1,
                    comm: "zsh",
                    args: &["zsh"],
                    cwd: &inner,
                    exe: "/usr/bin/zsh",
                    cgroup: plain,
                    age_s: 4000,
                },
                FakeProc {
                    pid: 100,
                    ppid: 90,
                    comm: "cargo",
                    args: &["cargo", "test", "--workspace"],
                    cwd: &inner,
                    exe: "/usr/bin/cargo",
                    cgroup: &cg100,
                    age_s: 600,
                },
                FakeProc {
                    pid: 101,
                    ppid: 100,
                    comm: "rustc",
                    args: &["rustc", "--crate-name", "x"],
                    cwd: &inner.join("src"),
                    exe: "/usr/bin/rustc",
                    cgroup: &cg100,
                    age_s: 500,
                },
                FakeProc {
                    pid: 102,
                    ppid: 100,
                    comm: "lib-1a2b3c4d5e6",
                    args: &["/t/debug/deps/lib-1a2b3c4d5e6f7a8b"],
                    cwd: &inner,
                    exe: "/t/debug/deps/lib-1a2b3c4d5e6f7a8b",
                    cgroup: &cg100,
                    age_s: 30,
                },
                // a plain cargo build in the main checkout (no heavy-run)
                FakeProc {
                    pid: 200,
                    ppid: 90,
                    comm: "cargo",
                    args: &["cargo", "build"],
                    cwd: &main.join("src"),
                    exe: "/usr/bin/cargo",
                    cgroup: plain,
                    age_s: 120,
                },
                FakeProc {
                    pid: 201,
                    ppid: 200,
                    comm: "rustc",
                    args: &["rustc"],
                    cwd: &main,
                    exe: "/usr/bin/rustc",
                    cgroup: plain,
                    age_s: 60,
                },
                // a heavy podman job outside every copy
                FakeProc {
                    pid: 300,
                    ppid: 90,
                    comm: "podman",
                    args: &["podman", "run", "img"],
                    cwd: &away,
                    exe: "/usr/bin/podman",
                    cgroup: &cg300,
                    age_s: 1800,
                },
                // a job waiting for its turn, in the other copy
                FakeProc {
                    pid: 400,
                    ppid: 90,
                    comm: "heavy-run",
                    args: &[
                        "/bin/bash",
                        "/home/u/.local/bin/heavy-run",
                        "cargo",
                        "clippy",
                    ],
                    cwd: &other,
                    exe: "/usr/bin/bash",
                    cgroup: plain,
                    age_s: 90,
                },
                // the queue's keeper is no job; a stray process is none either
                FakeProc {
                    pid: 500,
                    ppid: 1,
                    comm: "build-queue",
                    args: &["bash", "/r/scripts/build-queue", "--bank"],
                    cwd: &away,
                    exe: "/usr/bin/bash",
                    cgroup: plain,
                    age_s: 9000,
                },
                FakeProc {
                    pid: 600,
                    ppid: 1,
                    comm: "firefox",
                    args: &["firefox"],
                    cwd: &main,
                    exe: "/usr/bin/firefox",
                    cgroup: none,
                    age_s: 9000,
                },
            ],
        );
        let roots = Roots {
            proc: proc_root.clone(),
            sys: root.join("sys"),
        };
        let procs = read_procs(&roots);
        assert_eq!(procs.len(), 10);
        let mut js = jobs(&procs, SLICE, uptime(&roots));
        let pids: Vec<u32> = js.iter().map(|j| j.pid).collect();
        assert_eq!(
            pids,
            vec![100, 200, 300, 400],
            "children fold into their parent"
        );
        attach(&mut js, &[main.clone(), inner.clone(), other.clone()]);
        let j = |pid: u32| js.iter().find(|j| j.pid == pid).unwrap();

        assert_eq!(j(100).kind, Kind::Heavy);
        assert_eq!(j(100).activity, Activity::Testing);
        assert_eq!(j(100).minutes, 10);
        assert_eq!(
            j(100).copy.as_deref(),
            Some(inner.as_path()),
            "the deepest copy wins"
        );
        assert_eq!(j(200).kind, Kind::Cargo);
        assert_eq!(j(200).activity, Activity::Building);
        assert_eq!(j(200).copy.as_deref(), Some(main.as_path()));
        assert_eq!(j(300).kind, Kind::Heavy);
        assert_eq!(j(300).activity, Activity::Running);
        assert_eq!(j(300).copy, None);
        assert_eq!(j(300).minutes, 30);
        assert_eq!(j(400).kind, Kind::Queued);
        assert_eq!(j(400).copy.as_deref(), Some(other.as_path()));
        assert_eq!(j(400).command, "heavy-run cargo clippy");

        // The copies' states follow their jobs.
        let copy = |p: &Path| Copy {
            path: p.to_path_buf(),
            repo: String::new(),
            branch: Some("b".into()),
            head: String::new(),
            base: "origin/main".into(),
            ahead: Some(0),
            dirty: 0,
            untracked: 0,
            pushed: Pushed::No,
            last_file_change: Some(0),
            last_commit: Some(0),
            quiet_minutes: Some(999_999),
            file_quiet_minutes: Some(999_999),
            missing: false,
            jobs: vec![],
            state: State::Clean,
        };
        let state = |p: &Path| {
            let mine: Vec<&Job> = js.iter().filter(|j| j.copy.as_deref() == Some(p)).collect();
            state_of(&copy(p), &mine, 15)
        };
        assert_eq!(state(&inner), State::Testing);
        assert_eq!(state(&main), State::Building);
        assert_eq!(state(&other), State::Queued);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn machine_from_proc_and_hwmon() {
        let root = scratch("machine");
        let proc_root = root.join("proc");
        std::fs::create_dir_all(&proc_root).unwrap();
        lay_proc(&proc_root, &[]);
        let hw = root.join("sys/class/hwmon");
        for (n, name, temps) in [
            ("hwmon1", "acpitz", vec![("temp1", None, "40000")]),
            (
                "hwmon5",
                "k10temp",
                vec![
                    ("temp1", Some("Tctl"), "61375"),
                    ("temp3", Some("Tccd1"), "55000"),
                ],
            ),
        ] {
            let d = hw.join(n);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("name"), format!("{name}\n")).unwrap();
            for (t, label, v) in temps {
                std::fs::write(d.join(format!("{t}_input")), v).unwrap();
                if let Some(l) = label {
                    std::fs::write(d.join(format!("{t}_label")), l).unwrap();
                }
            }
        }
        let m = machine(&Roots {
            proc: proc_root,
            sys: root.join("sys"),
        });
        assert_eq!(m.cores, 4);
        assert!((m.load_per_core - 1.6).abs() < 1e-9);
        assert_eq!(m.cpu_temp_c, Some(61.375));
        assert_eq!(m.cpu_temp_sensor.as_deref(), Some("k10temp Tctl"));
        assert_eq!((m.mem_available_mib, m.mem_total_mib), (Some(2048), 8192));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn sh(dir: &Path, cmd: &str) {
        let o = Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{cmd}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }

    /// Real git: a repository with a remote, a worktree with a commit of its
    /// own, changed and untracked files counted apart, pushed or not, and
    /// the walk for the newest file skipping target/.
    #[test]
    fn worktrees_from_real_git() {
        let root = scratch("git");
        let origin = root.join("origin.git");
        let main = root.join("main");
        std::fs::create_dir_all(&main).unwrap();
        sh(&root, "git init -q --bare -b main origin.git");
        sh(&main, "git init -q -b main && git remote add origin ../origin.git && echo a > a && git add a && git commit -qm a && git push -q origin main");
        sh(&main, "git worktree add -q ../wt -b steps/x origin/main");
        let wt = root.join("wt");
        sh(&wt, "echo b > b && git add b && git commit -qm b && echo a2 >> a && echo new > n1 && echo new > n2");
        let cfg = Config::parse("[[repo]]\npath = \"x\"\nbase = \"main\"\n").unwrap();
        assert!(origin.exists());

        let list = worktrees(&main);
        assert_eq!(list.len(), 2);
        let (p, b, _) = list.iter().find(|w| w.0.ends_with("wt")).unwrap().clone();
        assert_eq!(b.as_deref(), Some("steps/x"));
        let now = now_s();
        let c = inspect(&cfg, "x", "main", &p, b.clone(), String::new(), now);
        assert_eq!(c.ahead, Some(1), "one commit on top of origin/main");
        assert_eq!((c.dirty, c.untracked), (1, 2));
        assert_eq!(c.pushed, Pushed::No);
        assert!(c.quiet_minutes.unwrap() < 2);
        assert_eq!(state_of(&c, &[], 15), State::Editing);
        assert_eq!(state_of(&c, &[], 0), State::Idle);

        // committed, nothing else: pushed, then one more commit → differs
        sh(
            &wt,
            "git checkout -q a && rm n1 n2 && git push -q -u origin steps/x",
        );
        let c = inspect(&cfg, "x", "main", &p, b.clone(), String::new(), now);
        assert_eq!((c.dirty, c.untracked, c.pushed), (0, 0, Pushed::Yes));
        assert_eq!(state_of(&c, &[], 15), State::Committed);
        sh(&wt, "echo c > c && git add c && git commit -qm c");
        let c = inspect(&cfg, "x", "main", &p, b, String::new(), now);
        assert_eq!((c.ahead, c.pushed), (Some(2), Pushed::Differs));

        // the main checkout: nothing on top, quiet → clean
        let m = inspect(
            &cfg,
            "x",
            "main",
            &main,
            Some("main".into()),
            String::new(),
            now + 3600,
        );
        assert_eq!((m.ahead, m.pushed), (Some(0), Pushed::Yes));
        assert_eq!(state_of(&m, &[], 15), State::Clean);

        // a base git does not know here: nothing can be said about what is on
        // top of it, so the quiet, unchanged copy is neither clean nor committed
        let u = inspect(
            &cfg,
            "x",
            "no-such-base",
            &main,
            Some("main".into()),
            String::new(),
            now + 3600,
        );
        assert_eq!(u.ahead, None);
        assert_eq!(state_of(&u, &[], 15), State::UnknownBase);
        let wu = inspect(
            &cfg,
            "x",
            "no-such-base",
            &p,
            Some("steps/x".into()),
            String::new(),
            now + 3600,
        );
        assert_eq!((wu.ahead, wu.dirty, wu.untracked), (None, 0, 0));
        assert_eq!(state_of(&wu, &[], 15), State::UnknownBase);

        // target/ and nested checkouts are not walked
        let old = SystemTime::now() - std::time::Duration::from_secs(7200);
        let set = |p: &Path| {
            std::fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(old)
                .unwrap()
        };
        let walk = root.join("walk");
        std::fs::create_dir_all(walk.join("src")).unwrap();
        std::fs::create_dir_all(walk.join("target/debug")).unwrap();
        std::fs::create_dir_all(walk.join("nested/.git")).unwrap();
        std::fs::write(walk.join("src/lib.rs"), "x").unwrap();
        std::fs::write(walk.join("target/debug/fresh"), "x").unwrap();
        std::fs::write(walk.join("nested/fresh"), "x").unwrap();
        set(&walk.join("src/lib.rs"));
        for d in ["src", "", "target", "nested"] {
            let dir = std::fs::File::open(walk.join(d)).unwrap();
            dir.set_modified(old).unwrap();
        }
        let t = newest_change(&walk, 6, 1000, &[]).unwrap();
        assert!(
            now_s() - t >= 7100,
            "the fresh files in target/ and nested/ were walked"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn table_fits_120_columns() {
        let long = PathBuf::from(format!("/home/someone/{}", "очень-длинный-путь/".repeat(6)));
        let c = Copy {
            path: long.clone(),
            repo: String::new(),
            branch: Some("feature/".repeat(10)),
            head: "abc".into(),
            base: "origin/main".into(),
            ahead: Some(12345),
            dirty: 99999,
            untracked: 9999,
            pushed: Pushed::Differs,
            last_file_change: Some(0),
            last_commit: None,
            quiet_minutes: Some(5),
            file_quiet_minutes: Some(5),
            missing: false,
            jobs: vec![1],
            state: State::Committed,
        };
        let j = Job {
            pid: 4_194_303,
            kind: Kind::Heavy,
            activity: Activity::Testing,
            minutes: 9999,
            copy: Some(long),
            cwd: None,
            command: "cargo ".repeat(40),
        };
        let r = Report {
            machine: Machine {
                cpu_temp_c: Some(99.9),
                cpu_temp_sensor: Some("k10temp Tctl".into()),
                load1: 123.45,
                cores: 128,
                mem_available_mib: Some(999_999),
                mem_total_mib: 999_999,
                ..Default::default()
            },
            copies: vec![c],
            jobs: vec![j],
            idle_minutes: 15,
            recent_hours: 12,
            logs: vec![],
            log_errors: vec![],
            logs_watched: false,
            hung_minutes: 30,
            finished_hours: 12,
        };
        let t = render(&r, false);
        for l in t.lines() {
            assert!(l.chars().count() <= 120, "{} chars: {l}", l.chars().count());
        }
        assert!(t.contains("heavy:test"));
        assert!(t.contains("committed"));
    }

    #[test]
    fn config_defaults_and_refusals() {
        let c = Config::parse("[[repo]]\npath = \"~/p\"\nbase = \"origin/main\"\n").unwrap();
        assert_eq!(
            (c.idle_minutes, c.recent_hours, c.heavy_slice.as_str()),
            (15, 12, SLICE)
        );
        assert!(c.repo[0].worktrees);
        assert_eq!(
            (c.logs.len(), c.hung_minutes, c.finished_hours),
            (0, 30, 12)
        );
        let l = Config::parse("logs = [\"~/build/*/run.log\"]\nhung_minutes = 45\n").unwrap();
        assert_eq!(
            (l.logs, l.hung_minutes),
            (vec!["~/build/*/run.log".to_string()], 45)
        );
        assert!(
            Config::parse("[[repo]]\npath = \"p\"\n").is_err(),
            "base is required"
        );
        assert!(
            Config::parse("idle = 3\n").is_err(),
            "unknown keys are refused"
        );
        assert_eq!(count_status(" M a\nM  b\n?? c\n!! d\nR  e -> f\n"), (3, 1));
    }
}
