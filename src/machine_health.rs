//! `brighella machine-health`: is this machine fit for a run right now?
//!
//! A run on a sick machine fails with errors that say nothing about the
//! cause. Two real nights: after a kernel update the running kernel was left
//! without `/usr/lib/modules/<its release>` (the package replaced it), so a
//! file system whose module was not loaded yet could not be mounted
//! ("Filesystem type ntfs3 not configured in kernel") and every stand that
//! needed a module failed; and the CPU reached 91.6 °C with four agents
//! building at once.
//!
//! Each check says `ok`, `warn` or `fail`, a sentence a person understands
//! and, when it is not ok, what to do:
//!
//! | check              | fail / warn                                              |
//! |--------------------|----------------------------------------------------------|
//! | `kernel-modules`   | fail: the running kernel has no `/usr/lib/modules/<r>`   |
//! | `reboot-pending`   | warn: a newer kernel of the same flavour is installed; the running systemd is older than the installed one |
//! | `modules-hook`     | warn: kernel-modules-hook missing or its cleanup service not enabled |
//! | `cpu-temp`         | warn ≥ 85 °C, fail ≥ 95 °C (k10temp Tctl, coretemp Package) |
//! | `load`             | warn ≥ 1.5, fail ≥ 3 per core (1-minute load average)    |
//! | `memory`           | warn < 4 GiB, fail < 1 GiB MemAvailable                  |
//! | `disk <path>`      | warn < 20 GB, fail < 5 GB free (`~/build`, `/tmp`); on a tmpfs warn < 10 %, fail < 2 % of its size or < 1 GB |
//!
//! Exit code: 0 all ok (or only warnings without `--strict`), 1 a warning
//! with `--strict`, 2 a failure. The robot runs the same checks before
//! `--all` and before a scenario on a stand ([`precheck`]).
//!
//! Everything it reads goes through roots a test lays out: `/proc` and
//! `/sys` ([`crate::agents::Roots`], shared with `brighella agents`),
//! `/usr/lib/modules`, the commands it asks (`pacman`, `systemctl`) and the
//! free space of a path.

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::agents::{machine, Roots};

const USAGE: &str = "usage: brighella machine-health [--json] [--strict] \
[--temp-warn C] [--temp-fail C] [--load-warn N] [--load-fail N] \
[--mem-warn GIB] [--mem-fail GIB] [--disk-warn GB] [--disk-fail GB] [--disk PATH]…";

// ─────────────────────────────────────────────────────────────────────────────
// Results
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Fail => "fail",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Check {
    pub name: String,
    pub status: Status,
    /// What was found, in a sentence.
    pub message: String,
    /// What to do about it (empty when ok).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub advice: String,
}

fn check(name: &str, status: Status, message: String, advice: &str) -> Check {
    Check {
        name: name.into(),
        status,
        message,
        advice: advice.into(),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub status: Status,
    pub checks: Vec<Check>,
}

impl Report {
    fn new(checks: Vec<Check>) -> Report {
        let status = checks.iter().map(|c| c.status).max().unwrap_or(Status::Ok);
        Report { status, checks }
    }

    /// 0, 1 (a warning, only when `strict`) or 2 (a failure).
    pub fn exit_code(&self, strict: bool) -> i32 {
        match self.status {
            Status::Fail => 2,
            Status::Warn if strict => 1,
            _ => 0,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Where it looks, and the limits
// ─────────────────────────────────────────────────────────────────────────────

/// Runs a command (`["pacman", "-Q", "x"]`): whether it succeeded and its
/// standard output; `None` when it could not be started.
pub type Runner<'a> = &'a dyn Fn(&[&str]) -> Option<(bool, String)>;

/// The space of a path's file system.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Space {
    /// Bytes an unprivileged user can still write.
    pub free: u64,
    /// Bytes of the whole file system.
    pub total: u64,
    /// A tmpfs (in memory, usually sized as a part of RAM).
    pub tmpfs: bool,
}

/// The space of the file system of a path.
pub type FreeSpace<'a> = &'a dyn Fn(&Path) -> Option<Space>;

pub struct Env<'a> {
    /// `/proc` (the running kernel's release is `<proc>/sys/kernel/osrelease`)
    /// and `/sys` (hwmon).
    pub roots: Roots,
    /// `/usr/lib/modules`.
    pub modules: PathBuf,
    pub run: Runner<'a>,
    pub free: FreeSpace<'a>,
    /// The paths whose free space counts (`~/build`, `/tmp`).
    pub disks: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    pub temp_warn_c: f64,
    pub temp_fail_c: f64,
    pub load_warn: f64,
    pub load_fail: f64,
    pub mem_warn_gib: f64,
    pub mem_fail_gib: f64,
    pub disk_warn_gb: f64,
    pub disk_fail_gb: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            temp_warn_c: 85.0,
            temp_fail_c: 95.0,
            load_warn: 1.5,
            load_fail: 3.0,
            mem_warn_gib: 4.0,
            mem_fail_gib: 1.0,
            disk_warn_gb: 20.0,
            disk_fail_gb: 5.0,
        }
    }
}

/// The real command runner.
pub fn run_command(argv: &[&str]) -> Option<(bool, String)> {
    let (cmd, rest) = argv.split_first()?;
    let o = Command::new(cmd)
        .args(rest)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    Some((
        o.status.success(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
    ))
}

/// `f_type` of a tmpfs (`linux/magic.h`).
const TMPFS_MAGIC: i64 = 0x0102_1994;

/// The real space (`statfs`: the blocks available to a user, the size, the
/// file system's type).
pub fn free_space(p: &Path) -> Option<Space> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a valid NUL-terminated path and a struct to fill.
    if unsafe { libc::statfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let block = s.f_bsize as u64;
    Some(Space {
        free: s.f_bavail as u64 * block,
        total: s.f_blocks as u64 * block,
        tmpfs: s.f_type as i64 == TMPFS_MAGIC,
    })
}

/// `~/build` and `/tmp`.
pub fn default_disks() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    vec![Path::new(&home).join("build"), PathBuf::from("/tmp")]
}

// ─────────────────────────────────────────────────────────────────────────────
// Kernel releases
// ─────────────────────────────────────────────────────────────────────────────

/// Compares two versions the way pacman's `vercmp` does for the common
/// cases: runs of digits by number, runs of letters by text, a number is
/// newer than letters, more parts are newer than fewer.
pub fn vercmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn parts(s: &str) -> Vec<&str> {
        let mut v = Vec::new();
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if !b[i].is_ascii_alphanumeric() {
                i += 1;
                continue;
            }
            let digit = b[i].is_ascii_digit();
            let start = i;
            while i < b.len() && b[i].is_ascii_alphanumeric() && b[i].is_ascii_digit() == digit {
                i += 1;
            }
            v.push(&s[start..i]);
        }
        v
    }
    let (pa, pb) = (parts(a), parts(b));
    for (x, y) in pa.iter().zip(&pb) {
        let xd = x.as_bytes()[0].is_ascii_digit();
        let yd = y.as_bytes()[0].is_ascii_digit();
        let o = match (xd, yd) {
            (true, true) => {
                let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                x.len().cmp(&y.len()).then_with(|| x.cmp(y))
            }
            (false, false) => x.cmp(y),
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    pa.len().cmp(&pb.len())
}

/// The kernel's flavour, from its release with the numbers taken out:
/// `7.3.10-1-cachyos` → `cachyos`, `6.18.69-1-cachyos-lts` → `cachyos-lts`,
/// `6.12.6-arch1-1` → `arch`, `6.12.6-zen1-1-zen` → `zen-zen`. A newer
/// release of another flavour (an LTS kernel beside the main one) is no
/// reason to reboot.
pub fn flavour(release: &str) -> String {
    release
        .split('-')
        .skip(1)
        .map(|t| t.trim_matches(|c: char| c.is_ascii_digit() || c == '.'))
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// The releases with a folder in `/usr/lib/modules` that belong to an
/// installed kernel: those with a `vmlinuz` (how Arch packages install a
/// kernel), or, when none has one, every folder.
fn installed_releases(modules: &Path) -> Vec<String> {
    let mut all: Vec<(String, bool)> = std::fs::read_dir(modules)
        .map(|d| {
            d.flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| {
                    (
                        e.file_name().to_string_lossy().into_owned(),
                        e.path().join("vmlinuz").is_file(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    all.sort();
    if all.iter().any(|(_, k)| *k) {
        all.retain(|(_, k)| *k);
    }
    all.into_iter().map(|(r, _)| r).collect()
}

fn running_release(roots: &Roots) -> Option<String> {
    std::fs::read_to_string(roots.proc.join("sys/kernel/osrelease"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

// ─────────────────────────────────────────────────────────────────────────────
// The checks
// ─────────────────────────────────────────────────────────────────────────────

const HOOK_ADVICE: &str = "reboot, or install kernel-modules-hook to keep them across updates";

pub fn kernel_modules(env: &Env) -> Check {
    let Some(r) = running_release(&env.roots) else {
        return check(
            "kernel-modules",
            Status::Warn,
            "the running kernel's release could not be read".into(),
            "check /proc/sys/kernel/osrelease",
        );
    };
    if env.modules.join(&r).is_dir() {
        check(
            "kernel-modules",
            Status::Ok,
            format!("running kernel {r} has its modules"),
            "",
        )
    } else {
        check(
            "kernel-modules",
            Status::Fail,
            format!(
                "running kernel {r} has no modules in {} (the package was updated): \
                 a module not loaded yet (ntfs3, a USB driver, kvm) cannot be loaded",
                env.modules.display()
            ),
            HOOK_ADVICE,
        )
    }
}

pub fn reboot_pending(env: &Env) -> Check {
    let name = "reboot-pending";
    let mut found = Vec::new();
    let mut advice = "reboot when convenient";
    if let Some(r) = running_release(&env.roots) {
        let fl = flavour(&r);
        let running_has_modules = env.modules.join(&r).is_dir();
        let newer: Vec<String> = installed_releases(&env.modules)
            .into_iter()
            .filter(|i| *i != r && flavour(i) == fl)
            .filter(|i| !running_has_modules || vercmp(i, &r).is_gt())
            .collect();
        if let Some(n) = newer.iter().max_by(|a, b| vercmp(a, b)) {
            found.push(format!("kernel {n} is installed, {r} is running"));
        }
    }
    // The manager running as PID 1 tells its version over D-Bus; the
    // installed binary tells its own. Arch's systemd hook re-executes the
    // manager on an update, so a difference means that did not happen.
    let running = (env.run)(&["systemctl", "show", "--property=Version", "--value"])
        .filter(|(ok, _)| *ok)
        .map(|(_, o)| o.trim().to_string())
        .filter(|s| !s.is_empty());
    let installed = (env.run)(&["/usr/lib/systemd/systemd", "--version"])
        .filter(|(ok, _)| *ok)
        .and_then(|(_, o)| {
            // "systemd 263 (263-1-arch)"
            let line = o.lines().next()?.to_string();
            let inner = line.split_once('(')?.1.split_once(')')?.0.to_string();
            Some(inner)
        });
    if let (Some(run), Some(inst)) = (&running, &installed) {
        if run != inst {
            found.push(format!("systemd {inst} is installed, {run} is running"));
            if found.len() == 1 {
                advice = "reboot when convenient (or `sudo systemctl daemon-reexec` for systemd)";
            }
        }
    }
    if found.is_empty() {
        let what = match (&running, &installed) {
            (Some(_), Some(_)) => "the running kernel and systemd are the installed ones",
            _ => "the running kernel is the newest installed one (systemd's version not read)",
        };
        check(name, Status::Ok, what.into(), "")
    } else {
        check(name, Status::Warn, found.join("; "), advice)
    }
}

pub fn modules_hook(env: &Env) -> Check {
    let name = "modules-hook";
    let installed = (env.run)(&["pacman", "-Q", "kernel-modules-hook"]);
    match installed {
        None => check(
            name,
            Status::Ok,
            "no pacman here: kernel-modules-hook does not apply".into(),
            "",
        ),
        Some((false, _)) => check(
            name,
            Status::Warn,
            "kernel-modules-hook is not installed: the next kernel update takes the running kernel's modules away"
                .into(),
            "sudo pacman -S kernel-modules-hook && sudo systemctl enable linux-modules-cleanup.service",
        ),
        Some((true, _)) => {
            let enabled = (env.run)(&["systemctl", "is-enabled", "linux-modules-cleanup.service"])
                .map(|(_, o)| o.trim().to_string())
                .unwrap_or_default();
            if enabled == "enabled" {
                check(
                    name,
                    Status::Ok,
                    "kernel-modules-hook is installed and linux-modules-cleanup.service enabled"
                        .into(),
                    "",
                )
            } else {
                let state = if enabled.is_empty() { "unknown" } else { &enabled };
                check(
                    name,
                    Status::Warn,
                    format!(
                        "kernel-modules-hook is installed, but linux-modules-cleanup.service is {state}: the saved modules are never cleaned up"
                    ),
                    "sudo systemctl enable linux-modules-cleanup.service",
                )
            }
        }
    }
}

fn level(value: f64, warn: f64, fail: f64, higher_is_worse: bool) -> Status {
    let past = |l: f64| {
        if higher_is_worse {
            value >= l
        } else {
            value < l
        }
    };
    if past(fail) {
        Status::Fail
    } else if past(warn) {
        Status::Warn
    } else {
        Status::Ok
    }
}

/// The CPU temperature, the load per core and the available memory.
pub fn heat_load_memory(env: &Env, l: &Limits) -> Vec<Check> {
    let m = machine(&env.roots);
    let mut out = Vec::new();
    out.push(match (m.cpu_temp_c, &m.cpu_temp_sensor) {
        (Some(t), Some(s)) => {
            let st = level(t, l.temp_warn_c, l.temp_fail_c, true);
            check(
                "cpu-temp",
                st,
                format!(
                    "CPU at {t:.1} °C ({s}; warn at {}, fail at {})",
                    l.temp_warn_c, l.temp_fail_c
                ),
                if st == Status::Ok {
                    ""
                } else {
                    "let the running jobs finish, start fewer at once (heavy-run), check the cooling"
                },
            )
        }
        _ => check(
            "cpu-temp",
            Status::Ok,
            "no CPU temperature sensor found (k10temp, zenpower, coretemp): not checked".into(),
            "",
        ),
    });
    let st = level(m.load_per_core, l.load_warn, l.load_fail, true);
    out.push(check(
        "load",
        st,
        format!(
            "load {:.2} on {} cores = {:.2} per core (warn at {}, fail at {})",
            m.load1, m.cores, m.load_per_core, l.load_warn, l.load_fail
        ),
        if st == Status::Ok {
            ""
        } else {
            "wait for the running jobs (brighella agents shows them); timings on a stand go wrong under such load"
        },
    ));
    // Not read is not measured: never a failure that blocks every run.
    let available = m.mem_available_mib.filter(|_| m.mem_total_mib > 0);
    if let Some(available) = available {
        let gib = available as f64 / 1024.0;
        let st = level(gib, l.mem_warn_gib, l.mem_fail_gib, false);
        out.push(check(
            "memory",
            st,
            format!(
                "{gib:.1} GiB of {:.1} GiB available (warn below {}, fail below {})",
                m.mem_total_mib as f64 / 1024.0,
                l.mem_warn_gib,
                l.mem_fail_gib
            ),
            if st == Status::Ok {
                ""
            } else {
                "wait for the running jobs or close something big"
            },
        ));
    } else {
        out.push(check(
            "memory",
            Status::Ok,
            "MemTotal or MemAvailable could not be read: not checked".into(),
            "",
        ));
    }
    out
}

/// On a tmpfs: warn below this part of its size, fail below that one, and
/// fail below `TMPFS_FAIL_FLOOR_GB` whatever its size. A tmpfs is sized as a
/// part of RAM (16 GB on a 32 GB machine), so 20 GB free is never there.
const TMPFS_WARN_SHARE: f64 = 0.10;
const TMPFS_FAIL_SHARE: f64 = 0.02;
const TMPFS_FAIL_FLOOR_GB: f64 = 1.0;

/// The free space of each path (the nearest existing folder above it when
/// it does not exist yet): in GB on a disk, in parts of its size on a tmpfs.
pub fn disks(env: &Env, l: &Limits) -> Vec<Check> {
    env.disks
        .iter()
        .map(|p| {
            let name = format!("disk {}", p.display());
            let at = p.ancestors().find(|a| a.exists()).unwrap_or(p);
            let Some(space) = (env.free)(at) else {
                return check(
                    &name,
                    Status::Warn,
                    format!("the free space of {} could not be read", at.display()),
                    "check that the path is mounted",
                );
            };
            let gb = space.free as f64 / 1e9;
            let (st, message) = if space.tmpfs && space.total > 0 {
                let total_gb = space.total as f64 / 1e9;
                let warn = total_gb * TMPFS_WARN_SHARE;
                let fail = (total_gb * TMPFS_FAIL_SHARE).max(TMPFS_FAIL_FLOOR_GB);
                (
                    level(gb, warn, fail, false),
                    format!(
                        "{gb:.1} GB of {total_gb:.1} GB free on tmpfs (warn below {:.0} %, fail below {:.0} % or {TMPFS_FAIL_FLOOR_GB} GB)",
                        TMPFS_WARN_SHARE * 100.0,
                        TMPFS_FAIL_SHARE * 100.0
                    ),
                )
            } else {
                (
                    level(gb, l.disk_warn_gb, l.disk_fail_gb, false),
                    format!(
                        "{gb:.1} GB free (warn below {}, fail below {})",
                        l.disk_warn_gb, l.disk_fail_gb
                    ),
                )
            };
            let advice = match (st, space.tmpfs) {
                (Status::Ok, _) => "",
                (_, true) => "free some memory-backed space (old files in it, a test's leftovers); it is RAM",
                (_, false) => "free some space (old builds, target folders of finished worktrees)",
            };
            check(&name, st, message, advice)
        })
        .collect()
}

pub fn collect(env: &Env, l: &Limits) -> Report {
    let mut checks = vec![kernel_modules(env), reboot_pending(env), modules_hook(env)];
    checks.extend(heat_load_memory(env, l));
    checks.extend(disks(env, l));
    Report::new(checks)
}

fn real_report(l: &Limits, disks: Vec<PathBuf>) -> Report {
    let env = Env {
        roots: Roots::default(),
        modules: "/usr/lib/modules".into(),
        run: &run_command,
        free: &free_space,
        disks,
    };
    collect(&env, l)
}

// ─────────────────────────────────────────────────────────────────────────────
// Output
// ─────────────────────────────────────────────────────────────────────────────

fn line(c: &Check) -> String {
    let mut s = format!("  {:<4}  {:<16} {}\n", c.status.as_str(), c.name, c.message);
    if !c.advice.is_empty() {
        s += &format!("  {:<4}  {:<16} → {}\n", "", "", c.advice);
    }
    s
}

pub fn render(r: &Report) -> String {
    let mut s = format!("machine health: {}\n", r.status.as_str().to_uppercase());
    for c in &r.checks {
        s += &line(c);
    }
    s
}

/// Before a run: prints what is not ok to stderr; `Err` with the reasons when
/// a check failed (the run should not start), `Ok` otherwise.
pub fn precheck() -> Result<(), String> {
    let r = real_report(&Limits::default(), default_disks());
    let bad: Vec<&Check> = r.checks.iter().filter(|c| c.status != Status::Ok).collect();
    if bad.is_empty() {
        return Ok(());
    }
    let mut text = String::new();
    for c in &bad {
        text += &line(c);
    }
    if r.status == Status::Fail {
        Err(format!(
            "machine health check failed, the run would fail for reasons unrelated to the scenarios:\n{text}\
             (fix it, or pass --skip-health to run anyway; `brighella machine-health` repeats the check)"
        ))
    } else {
        eprint!("robot: machine health warnings (the run goes on):\n{text}");
        Ok(())
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The command
// ─────────────────────────────────────────────────────────────────────────────

pub fn main(args: &[String]) -> i32 {
    let mut json = false;
    let mut strict = false;
    let mut l = Limits::default();
    let mut disks = Vec::new();
    let mut it = args.iter();
    while let Some(k) = it.next() {
        let (key, inline) = match k.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (k.as_str(), None),
        };
        let mut val = || inline.clone().or_else(|| it.next().cloned());
        let mut num = |slot: &mut f64| -> bool {
            match val().and_then(|v| v.parse::<f64>().ok()) {
                Some(n) => {
                    *slot = n;
                    true
                }
                None => {
                    eprintln!("brighella machine-health: {key} needs a number\n{USAGE}");
                    false
                }
            }
        };
        let ok = match key {
            "--json" => {
                json = true;
                true
            }
            "--strict" => {
                strict = true;
                true
            }
            "--temp-warn" => num(&mut l.temp_warn_c),
            "--temp-fail" => num(&mut l.temp_fail_c),
            "--load-warn" => num(&mut l.load_warn),
            "--load-fail" => num(&mut l.load_fail),
            "--mem-warn" => num(&mut l.mem_warn_gib),
            "--mem-fail" => num(&mut l.mem_fail_gib),
            "--disk-warn" => num(&mut l.disk_warn_gb),
            "--disk-fail" => num(&mut l.disk_fail_gb),
            "--disk" => match val() {
                Some(v) => {
                    disks.push(crate::j2me::expand(&v));
                    true
                }
                None => {
                    eprintln!("brighella machine-health: --disk needs a path\n{USAGE}");
                    false
                }
            },
            "-h" | "--help" => {
                println!("{USAGE}\n(see docs/robot.md, \"Machine health\")");
                return 0;
            }
            other => {
                eprintln!("brighella machine-health: unknown argument {other}\n{USAGE}");
                false
            }
        };
        if !ok {
            return 2;
        }
    }
    if disks.is_empty() {
        disks = default_disks();
    }
    let r = real_report(&l, disks);
    if json {
        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
    } else {
        print!("{}", render(&r));
    }
    r.exit_code(strict)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::cmp::Ordering;
    use std::collections::HashMap;

    fn scratch(name: &str) -> PathBuf {
        // on disk under target/, not in /tmp (RAM on the dev machine)
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-health-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A laid-out machine: `/proc`, `/sys`, `/usr/lib/modules`.
    struct Fake {
        root: PathBuf,
    }

    impl Fake {
        fn new(name: &str) -> Fake {
            let root = scratch(name);
            let f = Fake { root };
            f.proc("sys/kernel/osrelease", "7.3.10-1-cachyos\n");
            f.proc("loadavg", "2.00 1.50 1.00 2/300 1234\n");
            f.proc(
                "stat",
                "cpu  1 2 3 4\ncpu0 1 2 3 4\ncpu1 1 2 3 4\ncpu2 1 2 3 4\ncpu3 1 2 3 4\n",
            );
            f.proc(
                "meminfo",
                "MemTotal:       16777216 kB\nMemAvailable:    8388608 kB\n",
            );
            f.temp(61.0);
            f.kernel("7.3.10-1-cachyos");
            f.kernel("6.18.69-1-cachyos-lts");
            f
        }
        fn proc(&self, rel: &str, text: &str) {
            let p = self.root.join("proc").join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        fn temp(&self, c: f64) {
            let d = self.root.join("sys/class/hwmon/hwmon3");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("name"), "k10temp\n").unwrap();
            std::fs::write(d.join("temp1_label"), "Tctl\n").unwrap();
            std::fs::write(d.join("temp1_input"), format!("{}\n", (c * 1000.0) as i64)).unwrap();
        }
        fn kernel(&self, release: &str) {
            let d = self.modules().join(release);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("vmlinuz"), "").unwrap();
        }
        fn drop_kernel(&self, release: &str) {
            std::fs::remove_dir_all(self.modules().join(release)).unwrap();
        }
        fn modules(&self) -> PathBuf {
            self.root.join("usr/lib/modules")
        }
        fn roots(&self) -> Roots {
            Roots {
                proc: self.root.join("proc"),
                sys: self.root.join("sys"),
            }
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// A fake pacman and systemctl: the answers by command line.
    struct Commands(RefCell<HashMap<String, Option<(bool, String)>>>);

    impl Commands {
        /// A healthy machine: the hook installed and enabled, systemd the same.
        fn healthy() -> Commands {
            let c = Commands(RefCell::new(HashMap::new()));
            c.set(
                "pacman -Q kernel-modules-hook",
                Some((true, "kernel-modules-hook 0.1.7-1\n")),
            );
            c.set(
                "systemctl is-enabled linux-modules-cleanup.service",
                Some((true, "enabled\n")),
            );
            c.set(
                "systemctl show --property=Version --value",
                Some((true, "263-1-arch\n")),
            );
            c.set(
                "/usr/lib/systemd/systemd --version",
                Some((true, "systemd 263 (263-1-arch)\n+PAM +AUDIT\n")),
            );
            c
        }
        fn set(&self, cmd: &str, answer: Option<(bool, &str)>) {
            self.0
                .borrow_mut()
                .insert(cmd.into(), answer.map(|(ok, o)| (ok, o.to_string())));
        }
        fn run(&self, argv: &[&str]) -> Option<(bool, String)> {
            self.0.borrow().get(&argv.join(" ")).cloned().flatten()
        }
    }

    /// A disk with this much free of this size, in GB.
    fn disk(free_gb: f64, total_gb: f64) -> Space {
        Space {
            free: (free_gb * 1e9) as u64,
            total: (total_gb * 1e9) as u64,
            tmpfs: false,
        }
    }

    fn report(f: &Fake, c: &Commands, free_gb: f64) -> Report {
        let run = |a: &[&str]| c.run(a);
        let free = |_: &Path| Some(disk(free_gb, 2000.0));
        let env = Env {
            roots: f.roots(),
            modules: f.modules(),
            run: &run,
            free: &free,
            disks: vec![f.root.join("build/not-yet"), f.root.clone()],
        };
        collect(&env, &Limits::default())
    }

    fn get<'a>(r: &'a Report, name: &str) -> &'a Check {
        r.checks
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no check {name} in {r:?}"))
    }

    #[test]
    fn a_healthy_machine_is_all_ok() {
        let f = Fake::new("healthy");
        let r = report(&f, &Commands::healthy(), 100.0);
        assert_eq!(r.status, Status::Ok, "{}", render(&r));
        assert_eq!(r.exit_code(true), 0);
        assert_eq!(r.checks.len(), 3 + 3 + 2);
        assert!(r.checks.iter().all(|c| c.advice.is_empty()));
        assert!(get(&r, "load").message.contains("0.50 per core"));
        assert!(get(&r, "cpu-temp")
            .message
            .contains("61.0 °C (k10temp Tctl"));
    }

    #[test]
    fn running_kernel_without_modules_fails() {
        // The case of 25.12.2026: the package moved on to 7.4.0, the running
        // 7.3.10 lost its folder.
        let f = Fake::new("nomodules");
        f.drop_kernel("7.3.10-1-cachyos");
        f.kernel("7.4.0-4-cachyos");
        let r = report(&f, &Commands::healthy(), 100.0);
        let k = get(&r, "kernel-modules");
        assert_eq!(k.status, Status::Fail);
        assert!(k
            .message
            .starts_with("running kernel 7.3.10-1-cachyos has no modules"));
        assert!(k.message.contains("(the package was updated)"));
        assert_eq!(k.advice, HOOK_ADVICE);
        let p = get(&r, "reboot-pending");
        assert_eq!(p.status, Status::Warn);
        assert!(p
            .message
            .contains("kernel 7.4.0-4-cachyos is installed, 7.3.10-1-cachyos is running"));
        assert_eq!(r.status, Status::Fail);
        assert_eq!(r.exit_code(false), 2);
        // An unreadable release is a warning, not a guess.
        std::fs::remove_file(f.root.join("proc/sys/kernel/osrelease")).unwrap();
        let r = report(&f, &Commands::healthy(), 100.0);
        assert_eq!(get(&r, "kernel-modules").status, Status::Warn);
    }

    #[test]
    fn a_newer_kernel_of_the_same_flavour_wants_a_reboot() {
        let f = Fake::new("reboot");
        // Only another flavour newer, and an older one of ours: nothing pending.
        f.kernel("7.9.0-1-cachyos-lts");
        f.kernel("7.2.0-1-cachyos");
        let r = report(&f, &Commands::healthy(), 100.0);
        assert_eq!(get(&r, "reboot-pending").status, Status::Ok);
        // A leftover folder without vmlinuz (dkms leftovers) is no kernel.
        std::fs::create_dir_all(f.modules().join("7.5.0-1-cachyos")).unwrap();
        let r = report(&f, &Commands::healthy(), 100.0);
        assert_eq!(get(&r, "reboot-pending").status, Status::Ok);
        // Ours, newer (7.3.10 < 7.3.11, not by text: 7.3.9 < 7.3.10).
        f.kernel("7.3.11-1-cachyos");
        let r = report(&f, &Commands::healthy(), 100.0);
        let p = get(&r, "reboot-pending");
        assert_eq!(p.status, Status::Warn);
        assert_eq!(
            p.message,
            "kernel 7.3.11-1-cachyos is installed, 7.3.10-1-cachyos is running"
        );
        assert_eq!(p.advice, "reboot when convenient");
        assert_eq!(r.exit_code(false), 0);
        assert_eq!(r.exit_code(true), 1);
    }

    #[test]
    fn systemd_updated_but_not_reexecuted_wants_a_reboot() {
        let f = Fake::new("systemd");
        let c = Commands::healthy();
        c.set(
            "/usr/lib/systemd/systemd --version",
            Some((true, "systemd 264 (264-1-arch)\n")),
        );
        let r = report(&f, &c, 100.0);
        let p = get(&r, "reboot-pending");
        assert_eq!(p.status, Status::Warn);
        assert_eq!(
            p.message,
            "systemd 264-1-arch is installed, 263-1-arch is running"
        );
        assert!(p.advice.contains("daemon-reexec"));
        // Not read: not a warning.
        c.set("systemctl show --property=Version --value", None);
        let r = report(&f, &c, 100.0);
        let p = get(&r, "reboot-pending");
        assert_eq!(p.status, Status::Ok);
        assert!(p.message.contains("systemd's version not read"));
    }

    #[test]
    fn the_modules_hook_is_wanted_and_enabled() {
        let f = Fake::new("hook");
        let c = Commands::healthy();
        assert_eq!(
            get(&report(&f, &c, 100.0), "modules-hook").status,
            Status::Ok
        );
        c.set(
            "systemctl is-enabled linux-modules-cleanup.service",
            Some((false, "disabled\n")),
        );
        let h = get(&report(&f, &c, 100.0), "modules-hook").clone();
        assert_eq!(h.status, Status::Warn);
        assert!(h
            .message
            .contains("linux-modules-cleanup.service is disabled"));
        assert_eq!(
            h.advice,
            "sudo systemctl enable linux-modules-cleanup.service"
        );
        c.set("pacman -Q kernel-modules-hook", Some((false, "")));
        let h = get(&report(&f, &c, 100.0), "modules-hook").clone();
        assert_eq!(h.status, Status::Warn);
        assert!(h
            .message
            .starts_with("kernel-modules-hook is not installed"));
        assert!(h.advice.starts_with("sudo pacman -S kernel-modules-hook"));
        // No pacman at all (another distribution): does not apply.
        c.set("pacman -Q kernel-modules-hook", None);
        assert_eq!(
            get(&report(&f, &c, 100.0), "modules-hook").status,
            Status::Ok
        );
    }

    #[test]
    fn heat_load_and_memory_by_their_limits() {
        let f = Fake::new("heat");
        let c = Commands::healthy();
        for (t, want) in [
            (84.9, Status::Ok),
            (91.6, Status::Warn),
            (95.0, Status::Fail),
        ] {
            f.temp(t);
            let r = report(&f, &c, 100.0);
            assert_eq!(get(&r, "cpu-temp").status, want, "{t} °C");
        }
        f.temp(50.0);
        // 4 cores.
        for (load, want) in [
            ("5.9", Status::Ok),
            ("6.0", Status::Warn),
            ("12.5", Status::Fail),
        ] {
            f.proc("loadavg", &format!("{load} 1.0 1.0 1/1 1\n"));
            assert_eq!(
                get(&report(&f, &c, 100.0), "load").status,
                want,
                "load {load}"
            );
        }
        f.proc("loadavg", "1.0 1.0 1.0 1/1 1\n");
        for (kib, want) in [
            (4194304, Status::Ok),
            (4194303, Status::Warn),
            (1048575, Status::Fail),
        ] {
            f.proc(
                "meminfo",
                &format!("MemTotal:       16777216 kB\nMemAvailable:   {kib} kB\n"),
            );
            assert_eq!(
                get(&report(&f, &c, 100.0), "memory").status,
                want,
                "{kib} kB"
            );
        }
        // MemTotal read but no MemAvailable (or a broken one): unmeasured,
        // not "no memory left" (that would block every run).
        for meminfo in [
            "MemTotal:       16777216 kB\n",
            "MemTotal:       16777216 kB\nMemAvailable:   lots kB\n",
        ] {
            f.proc("meminfo", meminfo);
            let r = report(&f, &c, 100.0);
            let m = get(&r, "memory");
            assert_eq!(m.status, Status::Ok, "{meminfo:?}");
            assert!(m.message.contains("not checked"), "{}", m.message);
        }
        // The limits are the caller's.
        f.temp(80.0);
        let run = |a: &[&str]| c.run(a);
        let free = |_: &Path| Some(disk(100.0, 2000.0));
        let env = Env {
            roots: f.roots(),
            modules: f.modules(),
            run: &run,
            free: &free,
            disks: vec![],
        };
        let l = Limits {
            temp_warn_c: 75.0,
            ..Limits::default()
        };
        assert_eq!(get(&collect(&env, &l), "cpu-temp").status, Status::Warn);
        // No sensor: not checked, not failed.
        std::fs::remove_dir_all(f.root.join("sys/class/hwmon")).unwrap();
        let r = report(&f, &c, 100.0);
        assert_eq!(get(&r, "cpu-temp").status, Status::Ok);
        assert!(get(&r, "cpu-temp").message.contains("not checked"));
    }

    #[test]
    fn free_space_by_its_limits() {
        let f = Fake::new("disk");
        let c = Commands::healthy();
        let name = format!("disk {}", f.root.join("build/not-yet").display());
        for (gb, want) in [
            (20.0, Status::Ok),
            (19.9, Status::Warn),
            (4.9, Status::Fail),
        ] {
            let r = report(&f, &c, gb);
            assert_eq!(get(&r, &name).status, want, "{gb} GB");
        }
        // The space of a folder not made yet is that of its nearest parent.
        let seen = RefCell::new(Vec::new());
        let run = |a: &[&str]| c.run(a);
        let free = |p: &Path| {
            seen.borrow_mut().push(p.to_path_buf());
            None
        };
        let env = Env {
            roots: f.roots(),
            modules: f.modules(),
            run: &run,
            free: &free,
            disks: vec![f.root.join("build/not-yet")],
        };
        let r = collect(&env, &Limits::default());
        assert_eq!(seen.borrow().as_slice(), std::slice::from_ref(&f.root));
        assert_eq!(get(&r, &name).status, Status::Warn);
    }

    /// A tmpfs is judged by its size: 16 GB of RAM with 15.9 GB free is fine,
    /// though under the 20 GB a disk needs.
    #[test]
    fn free_space_on_a_tmpfs_by_its_size() {
        let f = Fake::new("tmpfs");
        let c = Commands::healthy();
        let run = |a: &[&str]| c.run(a);
        let judge = |free_gb: f64, total_gb: f64, tmpfs: bool| {
            let free = move |_: &Path| {
                Some(Space {
                    tmpfs,
                    ..disk(free_gb, total_gb)
                })
            };
            let env = Env {
                roots: f.roots(),
                modules: f.modules(),
                run: &run,
                free: &free,
                disks: vec![PathBuf::from("/tmp")],
            };
            get(&collect(&env, &Limits::default()), "disk /tmp").clone()
        };
        // 10 % of 16 GB is 1.6 GB, 2 % is 0.32 GB, under the floor of 1 GB.
        for (free, want) in [
            (15.9, Status::Ok),
            (1.6, Status::Ok),
            (1.59, Status::Warn),
            (1.0, Status::Warn),
            (0.99, Status::Fail),
        ] {
            let ch = judge(free, 16.0, true);
            assert_eq!(ch.status, want, "{free} GB of a 16 GB tmpfs");
        }
        // A big tmpfs: 2 % of 200 GB is 4 GB, above the floor.
        assert_eq!(judge(4.1, 200.0, true).status, Status::Warn);
        assert_eq!(judge(3.9, 200.0, true).status, Status::Fail);
        let ch = judge(15.9, 16.0, true);
        assert!(
            ch.message.contains("of 16.0 GB free on tmpfs"),
            "{}",
            ch.message
        );
        // The same numbers on a disk keep the absolute limits.
        let ch = judge(15.9, 16.0, false);
        assert_eq!(ch.status, Status::Warn);
        assert!(ch.message.contains("warn below 20, fail below 5"));
        assert_eq!(judge(4.9, 16.0, false).status, Status::Fail);
    }

    #[test]
    fn versions_compare_like_vercmp() {
        assert_eq!(
            vercmp("7.3.10-1-cachyos", "7.3.9-1-cachyos"),
            Ordering::Greater
        );
        assert_eq!(
            vercmp("7.4.0-4-cachyos", "7.3.10-1-cachyos"),
            Ordering::Greater
        );
        assert_eq!(
            vercmp("7.3.10-2-cachyos", "7.3.10-1-cachyos"),
            Ordering::Greater
        );
        assert_eq!(
            vercmp("7.3.10-1-cachyos", "7.3.10-1-cachyos"),
            Ordering::Equal
        );
        assert_eq!(vercmp("6.12.6-arch1-1", "6.12.6-arch2-1"), Ordering::Less);
        assert_eq!(vercmp("1.0", "1.0.1"), Ordering::Less);
        assert_eq!(vercmp("1.010", "1.9"), Ordering::Greater);
        assert_eq!(flavour("7.3.10-1-cachyos"), "cachyos");
        assert_eq!(flavour("6.18.69-1-cachyos-lts"), "cachyos-lts");
        assert_eq!(flavour("6.12.6-arch1-1"), "arch");
        assert_eq!(flavour("6.12.6-zen1-1-zen"), "zen-zen");
        assert_eq!(flavour("6.6.60-1-lts"), "lts");
    }

    #[test]
    fn report_text_and_json() {
        let f = Fake::new("render");
        f.drop_kernel("7.3.10-1-cachyos");
        let r = report(&f, &Commands::healthy(), 100.0);
        let t = render(&r);
        assert!(t.starts_with("machine health: FAIL\n"), "{t}");
        assert!(
            t.contains("  fail  kernel-modules   running kernel 7.3.10-1-cachyos has no modules")
        );
        assert!(t.contains(&format!("→ {HOOK_ADVICE}")));
        let j: serde_json::Value = serde_json::to_value(&r).unwrap();
        assert_eq!(j["status"], "fail");
        assert_eq!(j["checks"][0]["name"], "kernel-modules");
        assert_eq!(j["checks"][0]["status"], "fail");
        // An ok check carries no advice.
        assert!(j["checks"][2].get("advice").is_none());
    }
}
