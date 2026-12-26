//! `brighella thermal-guard`: cooling for heavy jobs.
//!
//! One guard per machine. Every [`EVERY_S`] seconds it reads the CPU
//! temperature (hwmon, as [`cpu_temp`] reads it for `load-watch` and
//! `machine-health`) and limits the CPU of the systemd user slice the heavy
//! jobs run in (`rexon-build.slice`: heavy-run and the build queue put every
//! job there) with `systemctl --user set-property --runtime SLICE CPUQuota=…`:
//!
//! * at or above [`HOT_FROM_C`] (95 °C) — [`HOT_QUOTA`] (400 %, 4 threads);
//! * at or above [`WARM_FROM_C`] (90 °C) — [`WARM_QUOTA`] (800 %, 8 threads);
//! * at or below [`COOL_AT_OR_BELOW_C`] (82 °C) — no limit; between the
//!   limits the guard keeps what it has (hysteresis, no flapping).
//!
//! Jobs are never stopped or killed, only slowed, so the time limits of
//! scenarios do not fire falsely. The guard exits by itself when the slice
//! has had no task and no Brighella run has held the machine for
//! [`IDLE_EXIT_S`] seconds, and lifts the limit then (and on SIGINT/SIGTERM).
//!
//! Heavy commands of Brighella (runs of scenarios, on this machine's stand or
//! in a VM, and the commands of [`AUTOSTART_COMMANDS`]) start the guard in
//! the background through [`autostart`] when none runs, and hold
//! [`busy_path`] while they work: a VM run does not go through heavy-run, so
//! its qemu leaves the slice empty, yet the guard stays while it runs.
//! `NO_THERMAL_GUARD=1` turns that off, as it does for heavy-run.
//!
//! The lock is `$XDG_RUNTIME_DIR/thermal-guard.lock`, the same file the shell
//! guard it replaces locks, so the two never run at once.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::agents::{cpu_temp, machine, Roots};
use crate::load_watch::{append, local_tm};

const USAGE: &str = "usage: brighella thermal-guard [--once] [--slice NAME] [--log FILE] \
[--every SECONDS] [--idle-exit SECONDS]";

/// The slice heavy-run and the build queue put their jobs in.
pub const DEFAULT_SLICE: &str = "rexon-build.slice";
/// The log, when `--log` does not name another.
pub const DEFAULT_LOG: &str = "~/build/thermal-guard.log";
/// At or above this many whole degrees: the hard limit.
pub const HOT_FROM_C: i64 = 95;
/// At or above this many whole degrees (and below [`HOT_FROM_C`]): the soft limit.
pub const WARM_FROM_C: i64 = 90;
/// At or below this many whole degrees: no limit.
pub const COOL_AT_OR_BELOW_C: i64 = 82;
/// The slice's CPUQuota when hot: 4 threads.
pub const HOT_QUOTA: &str = "400%";
/// The slice's CPUQuota when warm: 8 threads.
pub const WARM_QUOTA: &str = "800%";
/// Seconds between two readings.
pub const EVERY_S: u64 = 15;
/// Seconds without work after which the guard exits.
pub const IDLE_EXIT_S: u64 = 600;
/// A `load=… temp=…` line goes to the log every this many readings (2 min).
pub const LOAD_LINE_EVERY: u64 = 8;
/// `NO_THERMAL_GUARD=1` — no guard is started (heavy-run reads it too).
pub const OFF_ENV: &str = "NO_THERMAL_GUARD";
/// Subcommands that start the guard (besides runs of scenarios).
pub const AUTOSTART_COMMANDS: &[&str] = &[
    "j2me-check",
    "mutate",
    "path-robust",
    "tools-refresh",
    "upstream-main",
];

// ─────────────────────────────────────────────────────────────────────────────
// The decision
// ─────────────────────────────────────────────────────────────────────────────

/// How hard the slice is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// No limit.
    Cool,
    /// [`WARM_QUOTA`].
    Warm,
    /// [`HOT_QUOTA`].
    Hot,
}

impl Level {
    /// The value of `CPUQuota=` (empty — no limit).
    pub fn quota(self) -> &'static str {
        match self {
            Level::Cool => "",
            Level::Warm => WARM_QUOTA,
            Level::Hot => HOT_QUOTA,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Level::Cool => "cool",
            Level::Warm => "warm",
            Level::Hot => "hot",
        }
    }

    /// The level a slice's `CPUQuotaPerSecUSec` shows: `infinity` (or
    /// empty) — cool, `4s` — hot, `8s` — warm; any other quota was not set
    /// by the guard (`None`).
    pub fn from_quota(per_sec: &str) -> Option<Level> {
        match per_sec.trim() {
            "" | "infinity" => Some(Level::Cool),
            "4s" => Some(Level::Hot),
            "8s" => Some(Level::Warm),
            _ => None,
        }
    }
}

/// The new level for a temperature, from the current one. Whole degrees
/// (the fraction is dropped), as the shell guard compared them; between
/// [`COOL_AT_OR_BELOW_C`] and [`WARM_FROM_C`] the current level stays, and
/// a hot slice stays hot until it cools down to [`COOL_AT_OR_BELOW_C`].
pub fn decide(temp_c: f64, current: Level) -> Level {
    let t = temp_c.floor() as i64;
    if t >= HOT_FROM_C {
        Level::Hot
    } else if t >= WARM_FROM_C {
        if current == Level::Hot {
            Level::Hot
        } else {
            Level::Warm
        }
    } else if t <= COOL_AT_OR_BELOW_C {
        Level::Cool
    } else {
        current
    }
}

/// Seconds without work after a reading: back to 0 while there is work.
pub fn idle_after(idle_s: u64, busy: bool, every_s: u64) -> u64 {
    if busy {
        0
    } else {
        idle_s.saturating_add(every_s)
    }
}

/// `TasksCurrent` of `systemctl show`: a number; `[not set]` (no such slice
/// loaded), empty or the "unset" maximum are 0.
pub fn parse_tasks(v: &str) -> u64 {
    match v.trim().parse::<u64>() {
        Ok(u64::MAX) | Err(_) => 0,
        Ok(n) => n,
    }
}

/// How many of a slice's tasks are the guard's own: its threads when its
/// cgroup (`/proc/self/cgroup`, `0::…`) lies inside the slice, else 0. A
/// guard started from a job of the slice must not count itself as work.
pub fn own_tasks_in(slice: &str, cgroup: &str, threads: u64) -> u64 {
    let inside = cgroup
        .lines()
        .filter_map(|l| l.strip_prefix("0::"))
        .any(|p| p.split('/').any(|part| part == slice));
    if inside {
        threads
    } else {
        0
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Locks
// ─────────────────────────────────────────────────────────────────────────────

/// `$XDG_RUNTIME_DIR`, else `/tmp` (as the shell guard did).
pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| "/tmp".into())
}

/// The lock of the guard of `slice`: `thermal-guard.lock` for the default
/// slice (the shell guard's file), `thermal-guard-SLICE.lock` for another.
pub fn lock_path(dir: &Path, slice: &str) -> PathBuf {
    if slice == DEFAULT_SLICE {
        dir.join("thermal-guard.lock")
    } else {
        dir.join(format!("thermal-guard-{slice}.lock"))
    }
}

/// The file every heavy command of Brighella holds (shared) while it runs.
pub fn busy_path(dir: &Path) -> PathBuf {
    dir.join("thermal-guard.busy")
}

fn open_lock(path: &Path) -> Result<File, String> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))
}

/// `flock(op | LOCK_NB)`: whether it was taken.
fn flock_nb(f: &File, op: libc::c_int) -> bool {
    // SAFETY: flock on a descriptor this File owns.
    unsafe { libc::flock(f.as_raw_fd(), op | libc::LOCK_NB) == 0 }
}

/// Takes `path` for this process alone: `Some` (keep it) or `None` when
/// someone holds it.
pub fn try_lock(path: &Path) -> Result<Option<File>, String> {
    let f = open_lock(path)?;
    Ok(flock_nb(&f, libc::LOCK_EX).then_some(f))
}

/// Whether someone holds `path` (shared or alone); a missing file is free.
pub fn held(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    match open_lock(path) {
        Ok(f) => !flock_nb(&f, libc::LOCK_EX),
        Err(_) => false,
    }
}

/// Holds [`busy_path`] shared until the process ends.
fn hold_busy(dir: &Path) {
    if let Ok(f) = open_lock(&busy_path(dir)) {
        // A guard probing the file holds it alone for an instant: wait for it.
        // SAFETY: flock on a descriptor this File owns.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_SH) } == 0 {
            std::mem::forget(f);
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// systemd --user
// ─────────────────────────────────────────────────────────────────────────────

fn systemctl(args: &[&str]) -> Result<String, String> {
    let o = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("systemctl: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    } else {
        let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("systemctl --user {} failed ({})", args.join(" "), o.status)
        } else {
            err
        })
    }
}

/// Whether the user's service manager answers.
fn check_systemd() -> Result<(), String> {
    let v = systemctl(&["show", "--property=Version", "--value"])?;
    if v.is_empty() {
        Err("systemctl --user show tells no version".into())
    } else {
        Ok(())
    }
}

fn slice_prop(slice: &str, prop: &str) -> Option<String> {
    systemctl(&["show", slice, &format!("--property={prop}"), "--value"]).ok()
}

/// The tasks of the slice that are not the guard's own.
fn slice_tasks(slice: &str) -> u64 {
    let all = parse_tasks(&slice_prop(slice, "TasksCurrent").unwrap_or_default());
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let threads = std::fs::read_dir("/proc/self/task")
        .map(|d| d.count() as u64)
        .unwrap_or(1);
    all.saturating_sub(own_tasks_in(slice, &cgroup, threads))
}

fn set_quota(slice: &str, level: Level) -> Result<(), String> {
    systemctl(&[
        "set-property",
        "--runtime",
        slice,
        &format!("CPUQuota={}", level.quota()),
    ])
    .map(|_| ())
}

// ─────────────────────────────────────────────────────────────────────────────
// Starting it from a heavy command
// ─────────────────────────────────────────────────────────────────────────────

/// Whether `NO_THERMAL_GUARD=1` is set.
pub fn off_by_env() -> bool {
    std::env::var(OFF_ENV).is_ok_and(|v| v == "1")
}

/// Called by a heavy command at its start: holds [`busy_path`] for the
/// rest of the process and, when no guard runs (the shell one included),
/// starts `brighella thermal-guard` in the background — in a scope of its
/// own (`systemd-run --user --scope`), so it outlives the command and does
/// not sit in the slice it limits. Never in tests, nor with
/// `NO_THERMAL_GUARD=1`, nor on a machine without a temperature sensor or a user's systemd.
pub fn autostart() {
    if cfg!(test) || off_by_env() {
        return;
    }
    let dir = runtime_dir();
    hold_busy(&dir);
    if held(&lock_path(&dir, DEFAULT_SLICE))
        || cpu_temp(&Roots::default()).is_none()
        || check_systemd().is_err()
    {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = match crate::util::which("systemd-run") {
        Some(run) => {
            let mut c = Command::new(run);
            c.args(["--user", "--scope", "--quiet", "--collect", "--"])
                .arg(&exe);
            c
        }
        None => Command::new(&exe),
    };
    cmd.arg("thermal-guard")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: only setsid between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    match cmd.spawn() {
        Ok(mut child) => {
            eprintln!(
                "brighella: thermal guard starting in the background (log {DEFAULT_LOG}; {OFF_ENV}=1 runs without it)"
            );
            // Reaped if it ends first (another guard took the lock).
            std::thread::spawn(move || child.wait());
        }
        Err(e) => eprintln!("brighella: the thermal guard did not start: {e}"),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The command
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq)]
struct Opts {
    once: bool,
    slice: String,
    log: PathBuf,
    every: u64,
    idle_exit: u64,
}

fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        once: false,
        slice: DEFAULT_SLICE.into(),
        log: crate::j2me::expand(DEFAULT_LOG),
        every: EVERY_S,
        idle_exit: IDLE_EXIT_S,
    };
    let mut it = args.iter();
    while let Some(k) = it.next() {
        let (key, inline) = match k.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (k.as_str(), None),
        };
        let mut val = || {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or(format!("{key} needs a value"))
        };
        let seconds = |v: String, key: &str| {
            v.parse::<u64>()
                .ok()
                .filter(|&n| n > 0)
                .ok_or(format!("{key} needs a number of seconds above 0"))
        };
        match key {
            "--once" => o.once = true,
            "--slice" => {
                let s = val()?;
                if !s.ends_with(".slice") || s.contains('/') || s.contains(char::is_whitespace) {
                    return Err(format!(
                        "--slice needs a slice unit name (NAME.slice), not {s:?}"
                    ));
                }
                o.slice = s;
            }
            "--log" => o.log = crate::j2me::expand(&val()?),
            "--every" => o.every = seconds(val()?, key)?,
            "--idle-exit" => o.idle_exit = seconds(val()?, key)?,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(o)
}

/// `DD.MM HH:MM:SS`, as the shell guard stamped its log.
fn stamp() -> String {
    match local_tm() {
        Some(tm) => format!(
            "{:02}.{:02} {:02}:{:02}:{:02}",
            tm.tm_mday,
            tm.tm_mon + 1,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        ),
        None => "??.?? ??:??:??".into(),
    }
}

struct Log {
    path: Option<PathBuf>,
    failing: bool,
}

impl Log {
    /// A line to stdout and the log; a log that cannot be written is said
    /// once on stderr (and again when it works).
    fn line(&mut self, msg: &str) {
        let line = format!("{} {msg}", stamp());
        println!("{line}");
        match append(&self.path, &line) {
            Ok(()) if std::mem::take(&mut self.failing) => {
                eprintln!("brighella thermal-guard: the log is written again")
            }
            Ok(()) => {}
            Err(e) => {
                if !self.failing {
                    eprintln!("brighella thermal-guard: {e}; the log misses lines from here on");
                }
                self.failing = true;
            }
        }
    }
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// Sleeps `secs`, waking early on SIGINT/SIGTERM; whether to stop.
fn sleep_or_stop(secs: u64) -> bool {
    let step = Duration::from_millis(250);
    let mut left = Duration::from_secs(secs);
    while !left.is_zero() && !STOP.load(Ordering::SeqCst) {
        let d = left.min(step);
        std::thread::sleep(d);
        left -= d;
    }
    STOP.load(Ordering::SeqCst)
}

fn quota_words(per_sec: &str) -> String {
    match Level::from_quota(per_sec) {
        Some(Level::Cool) => "no CPUQuota".into(),
        Some(l) => format!("CPUQuota {} ({})", l.quota(), l.name()),
        None => format!("CPUQuota {per_sec}/s, not the guard's"),
    }
}

pub fn main(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}\n(see docs/robot.md, \"Thermal guard\")");
        return 0;
    }
    let o = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("brighella thermal-guard: {e}\n{USAGE}");
            return 2;
        }
    };
    let roots = Roots::default();
    let Some((t0, sensor)) = cpu_temp(&roots) else {
        eprintln!(
            "brighella thermal-guard: no CPU temperature sensor in /sys/class/hwmon \
             (k10temp, zenpower, coretemp): nothing to guard by"
        );
        return 1;
    };
    if let Err(e) = check_systemd() {
        eprintln!(
            "brighella thermal-guard: the user's systemd does not answer ({e}): \
             the slice {} cannot be limited",
            o.slice
        );
        return 1;
    }
    let dir = runtime_dir();
    let quota_now = slice_prop(&o.slice, "CPUQuotaPerSecUSec").unwrap_or_default();
    let current = Level::from_quota(&quota_now).unwrap_or(Level::Cool);
    if o.once {
        let new = decide(t0, current);
        let lock = lock_path(&dir, &o.slice);
        println!(
            "{sensor} {t0:.1} °C → {} (now {}; tasks in {}: {}; Brighella runs holding the machine: {}; guard {})",
            new.name(),
            quota_words(&quota_now),
            o.slice,
            slice_tasks(&o.slice),
            if held(&busy_path(&dir)) { "yes" } else { "no" },
            if held(&lock) { "running" } else { "not running" },
        );
        return 0;
    }
    let lock = lock_path(&dir, &o.slice);
    let _lock = match try_lock(&lock) {
        Ok(Some(f)) => f,
        Ok(None) => {
            println!(
                "brighella thermal-guard: a guard already runs ({} is held)",
                lock.display()
            );
            return 0;
        }
        Err(e) => {
            eprintln!("brighella thermal-guard: {e}");
            return 1;
        }
    };
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only stores into an atomic.
    unsafe {
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }
    let mut log = Log {
        path: Some(o.log.clone()),
        failing: false,
    };
    log.line(&format!(
        "started (slice {}, limits {WARM_FROM_C}/{HOT_FROM_C} °C, lifted at {COOL_AT_OR_BELOW_C} °C, {sensor}; now {})",
        o.slice,
        quota_words(&quota_now)
    ));
    // A guard killed while it held the slice left its quota behind: start
    // from what the slice has, and set what the temperature asks for now.
    let mut level = current;
    let mut want = decide(t0, current);
    let mut last_error: Option<String> = None;
    let mut temp = t0;
    let mut idle = 0;
    let mut tick: u64 = 0;
    let mut first = true;
    loop {
        if !first {
            match cpu_temp(&roots) {
                Some((t, _)) => {
                    temp = t;
                    want = decide(t, level);
                }
                None => {
                    if last_error.as_deref() != Some("sensor") {
                        log.line("the temperature sensor is unreadable: the level stays");
                        last_error = Some("sensor".into());
                    }
                    want = level;
                }
            }
        }
        if want != level || (first && Level::from_quota(&quota_now).is_some_and(|l| l != want)) {
            match set_quota(&o.slice, want) {
                Ok(()) => {
                    log.line(&format!(
                        "temp {temp:.1} °C: {} → {}",
                        level.name(),
                        want.name()
                    ));
                    level = want;
                    last_error = None;
                }
                Err(e) => {
                    if last_error.as_deref() != Some(e.as_str()) {
                        log.line(&format!(
                            "cannot set CPUQuota={} on {}: {e}",
                            want.quota(),
                            o.slice
                        ));
                        last_error = Some(e);
                    }
                }
            }
        }
        first = false;
        let tasks = slice_tasks(&o.slice);
        let holders = held(&busy_path(&dir));
        if tick % LOAD_LINE_EVERY == 0 {
            let load = machine(&roots).load1;
            log.line(&format!(
                "load={load:.2} temp={temp:.0}°C level={} tasks={tasks}{}",
                level.name(),
                if holders { " runs=yes" } else { "" }
            ));
        }
        tick += 1;
        idle = idle_after(idle, tasks > 0 || holders, o.every);
        if idle >= o.idle_exit {
            let lifted = set_quota(&o.slice, Level::Cool);
            log.line(&format!(
                "no jobs for {} s — exiting, {}",
                o.idle_exit,
                match lifted {
                    Ok(()) => "limit lifted".to_string(),
                    Err(e) => format!("the limit could NOT be lifted: {e}"),
                }
            ));
            return 0;
        }
        if sleep_or_stop(o.every) {
            let lifted = set_quota(&o.slice, Level::Cool);
            log.line(&match lifted {
                Ok(()) => "stopped, limit lifted".to_string(),
                Err(e) => format!("stopped; the limit could NOT be lifted: {e}"),
            });
            return 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn thresholds_from_cool() {
        use Level::*;
        assert_eq!(decide(70.0, Cool), Cool);
        assert_eq!(decide(89.9, Cool), Cool, "89.9 is 89 whole degrees");
        assert_eq!(decide(90.0, Cool), Warm);
        assert_eq!(decide(94.9, Cool), Warm);
        assert_eq!(decide(95.0, Cool), Hot);
        assert_eq!(decide(99.6, Cool), Hot);
    }

    #[test]
    fn hysteresis_keeps_the_level_between_the_limits() {
        use Level::*;
        // Warm stays warm down to 83 °C, lifts at 82.
        assert_eq!(decide(85.0, Warm), Warm);
        assert_eq!(decide(83.0, Warm), Warm);
        assert_eq!(decide(82.9, Warm), Cool, "82.9 is 82 whole degrees");
        assert_eq!(decide(82.0, Warm), Cool);
        // Hot stays hot while warm, and between the limits.
        assert_eq!(decide(93.0, Hot), Hot);
        assert_eq!(decide(90.0, Hot), Hot);
        assert_eq!(decide(85.0, Hot), Hot);
        assert_eq!(decide(82.0, Hot), Cool);
        // Cool does not limit between the limits.
        assert_eq!(decide(86.0, Cool), Cool);
        // Warm climbs to hot.
        assert_eq!(decide(95.0, Warm), Hot);
    }

    #[test]
    fn quotas_and_what_a_slice_shows() {
        assert_eq!(Level::Cool.quota(), "");
        assert_eq!(Level::Warm.quota(), "800%");
        assert_eq!(Level::Hot.quota(), "400%");
        assert_eq!(Level::from_quota("infinity"), Some(Level::Cool));
        assert_eq!(Level::from_quota(""), Some(Level::Cool));
        assert_eq!(Level::from_quota("4s\n"), Some(Level::Hot));
        assert_eq!(Level::from_quota("8s"), Some(Level::Warm));
        assert_eq!(Level::from_quota("2s"), None);
        assert!(quota_words("2s").contains("not the guard's"));
        assert_eq!(quota_words("infinity"), "no CPUQuota");
    }

    #[test]
    fn idle_time_counts_only_without_work() {
        let mut idle = 0;
        for _ in 0..39 {
            idle = idle_after(idle, false, EVERY_S);
        }
        assert_eq!(idle, 585);
        assert!(idle < IDLE_EXIT_S);
        assert_eq!(idle_after(idle, false, EVERY_S), IDLE_EXIT_S);
        assert_eq!(idle_after(idle, true, EVERY_S), 0);
    }

    #[test]
    fn tasks_of_a_slice() {
        assert_eq!(parse_tasks("38"), 38);
        assert_eq!(parse_tasks("[not set]"), 0);
        assert_eq!(parse_tasks(""), 0);
        assert_eq!(parse_tasks("18446744073709551615"), 0);
    }

    #[test]
    fn the_guard_does_not_count_itself() {
        let inside =
            "0::/user.slice/user@1000.service/rexon.slice/rexon-build.slice/run-p1-i2.scope\n";
        assert_eq!(own_tasks_in("rexon-build.slice", inside, 1), 1);
        let outside = "0::/user.slice/user@1000.service/app.slice/run-u7.scope\n";
        assert_eq!(own_tasks_in("rexon-build.slice", outside, 1), 0);
        // A name that only starts like the slice is not it.
        let near = "0::/user.slice/user@1000.service/rexon-build.slice.d/x.scope\n";
        assert_eq!(own_tasks_in("rexon-build.slice", near, 1), 0);
    }

    #[test]
    fn locks() {
        let dir = std::env::temp_dir().join(format!("bri-thermal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            lock_path(&dir, DEFAULT_SLICE),
            dir.join("thermal-guard.lock")
        );
        assert_eq!(
            lock_path(&dir, "test-heat.slice"),
            dir.join("thermal-guard-test-heat.slice.lock")
        );
        let lock = lock_path(&dir, DEFAULT_SLICE);
        assert!(!held(&lock), "a missing lock is free");
        let first = try_lock(&lock).unwrap();
        assert!(first.is_some());
        assert!(held(&lock));
        assert!(try_lock(&lock).unwrap().is_none(), "one guard at a time");
        drop(first);
        assert!(!held(&lock));
        // A shared holder of the busy file is seen.
        let busy = busy_path(&dir);
        let f = open_lock(&busy).unwrap();
        assert!(!held(&busy));
        assert!(flock_nb(&f, libc::LOCK_SH));
        assert!(held(&busy));
        drop(f);
        assert!(!held(&busy));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn arguments() {
        let o = parse_args(&[]).unwrap();
        assert!(!o.once);
        assert_eq!(o.slice, DEFAULT_SLICE);
        assert_eq!((o.every, o.idle_exit), (15, 600));
        assert!(o.log.ends_with("build/thermal-guard.log"));
        let o = parse_args(&args(&[
            "--once",
            "--slice",
            "test-heat.slice",
            "--log=/tmp/x.log",
            "--every",
            "2",
            "--idle-exit=10",
        ]))
        .unwrap();
        assert!(o.once);
        assert_eq!(o.slice, "test-heat.slice");
        assert_eq!(o.log, PathBuf::from("/tmp/x.log"));
        assert_eq!((o.every, o.idle_exit), (2, 10));
        assert!(parse_args(&args(&["--slice", "rexon-build"])).is_err());
        assert!(parse_args(&args(&["--slice", "a/b.slice"])).is_err());
        assert!(parse_args(&args(&["--every", "0"])).is_err());
        assert!(parse_args(&args(&["--log"])).is_err());
        assert!(parse_args(&args(&["--bogus"])).is_err());
    }

    #[test]
    fn autostart_commands_are_commands_of_brighella() {
        for name in AUTOSTART_COMMANDS {
            assert!(
                crate::commands::COMMANDS.iter().any(|c| c.name == *name),
                "{name} is not a subcommand"
            );
        }
        assert!(!AUTOSTART_COMMANDS.contains(&"thermal-guard"));
    }

    #[test]
    fn autostart_does_nothing_in_tests() {
        // It would hold the busy file and spawn the test binary otherwise.
        let dir = runtime_dir();
        let before = held(&busy_path(&dir));
        autostart();
        assert_eq!(held(&busy_path(&dir)), before);
    }
}
