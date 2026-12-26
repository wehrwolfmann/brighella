//! `brighella locale-matrix`: which failing tests depend on the locale,
//! which on running in parallel, and which fail anyway.
//!
//! A test that fails in one run and passes in the next is easy to blame on
//! the wrong thing (a test of Rexon raced another test over the interface
//! language, and the locale was suspected first). This command runs the
//! test command (default `cargo test`) under each locale (`LANG=C.UTF-8`
//! and `LANG=ru_RU.UTF-8` unless `--locale` says otherwise; `LC_ALL` and
//! `LC_MESSAGES` are set to the same, `LANGUAGE` emptied), once as it
//! runs normally and once with `--test-threads=1`, and compares the lists of
//! failed tests:
//!
//! - **locale**: fails one-at-a-time under some locales and passes under
//!   others;
//! - **parallel**: fails when tests run together and passes one-at-a-time
//!   under the same locale (a shared process: global state, the current
//!   folder, environment variables, one file for all);
//! - **serial only**: fails one-at-a-time only (an order the test relies on);
//! - **stable**: fails in every run.
//!
//! A run that failed with no failed test named (it did not build, the
//! harness died) makes the comparison meaningless: exit 1. Exit codes: 0 no
//! failed test, 3 failed tests (in any group), 1 a broken run, 2 usage.
//! Runs go through `heavy-run` when it is on `PATH` (`--no-heavy`: not).

use crate::util::shell_quote;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

pub const DEFAULT_LOCALES: [&str; 2] = ["C.UTF-8", "ru_RU.UTF-8"];
pub const DEFAULT_TEST: &str = "cargo test";

const USAGE: &str = "usage: brighella locale-matrix [--repo DIR] [--locale L]… [--no-serial] [--no-heavy] [--logs DIR] [--json] [-- TEST_CMD…]
  --repo DIR     where the test command runs (default: the current folder)
  --locale L     a LANG to run under; repeat for more (default: C.UTF-8 ru_RU.UTF-8)
  --no-serial    skip the runs with --test-threads=1 (then parallel and
                 locale cannot be told apart)
  --no-heavy     do not run through heavy-run
  --logs DIR     where the output of each run goes
                 (default: $XDG_CACHE_HOME/brighella/locale-matrix/NAME)
  --json         the result as JSON
  TEST_CMD       default: cargo test (sh -c, in --repo)";

#[derive(Clone, Debug)]
pub struct Opts {
    pub repo: PathBuf,
    pub locales: Vec<String>,
    pub serial: bool,
    pub heavy: bool,
    pub logs: Option<PathBuf>,
    pub json: bool,
    pub test_cmd: String,
}

/// One run of the matrix.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RunKey {
    pub locale: String,
    pub serial: bool,
}

impl RunKey {
    pub fn word(&self) -> String {
        if self.serial {
            format!("{} --test-threads=1", self.locale)
        } else {
            format!("{} parallel", self.locale)
        }
    }
}

/// How one run ended.
#[derive(Clone, Debug)]
pub struct Ran {
    pub key: RunKey,
    pub ok: bool,
    pub failed: BTreeSet<String>,
    pub secs: f64,
    pub log: PathBuf,
}

/// The test names libtest reports as failed in `out`: `test NAME ... FAILED`
/// lines and the `---- NAME stdout ----` headings of `-q` runs.
pub fn failed_tests(out: &str) -> BTreeSet<String> {
    let mut v = BTreeSet::new();
    for l in out.lines() {
        let l = l.trim_end();
        if let Some(rest) = l.strip_prefix("test ") {
            if let Some(name) = rest.strip_suffix(" ... FAILED") {
                v.insert(name.trim().to_string());
            }
        } else if let Some(rest) = l.strip_prefix("---- ") {
            if let Some(name) = rest.strip_suffix(" stdout ----") {
                v.insert(name.trim().to_string());
            }
        }
    }
    v
}

/// `CMD` with `--test-threads=1` for the test binaries: after its `--` when
/// it has one, else after a new `--`.
pub fn serial_cmd(cmd: &str) -> String {
    if cmd.split_whitespace().any(|w| w == "--" || w == "'--'") {
        format!("{cmd} --test-threads=1")
    } else {
        format!("{cmd} -- --test-threads=1")
    }
}

/// Normal form of a locale name for comparing with `locale -a`:
/// `ru_RU.UTF-8` and `ru_RU.utf8` are the same.
pub fn norm_locale(l: &str) -> String {
    l.to_lowercase().replace(['-', '_'], "")
}

/// The locales of `wanted` that `locale -a` does not list; `None` when
/// `locale -a` could not be asked.
fn missing_locales(wanted: &[String]) -> Option<Vec<String>> {
    let o = Command::new("locale")
        .arg("-a")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !o.status.success() {
        return None;
    }
    let have: BTreeSet<String> = String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(norm_locale)
        .collect();
    Some(
        wanted
            .iter()
            .filter(|l| !have.contains(&norm_locale(l)))
            .cloned()
            .collect(),
    )
}

fn on_path(prog: &str) -> bool {
    Command::new("sh")
        .args([
            "-c",
            &format!("command -v {} >/dev/null", shell_quote(prog)),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Runs one cell of the matrix; its output goes to `log`.
fn run_one(o: &Opts, key: &RunKey, heavy: bool, log: &Path) -> Result<Ran, String> {
    let cmd = if key.serial {
        serial_cmd(&o.test_cmd)
    } else {
        o.test_cmd.clone()
    };
    let mut argv: Vec<String> = Vec::new();
    if heavy {
        argv.push("heavy-run".into());
    }
    argv.extend(["sh".into(), "-c".into(), cmd]);
    let out = fs::File::create(log).map_err(|e| format!("{}: {e}", log.display()))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut c = Command::new(&argv[0]);
    c.args(&argv[1..])
        .current_dir(&o.repo)
        .env("LANG", &key.locale)
        // The locale wins over whatever the caller had: LC_ALL and
        // LC_MESSAGES set to it too, LANGUAGE empty (gettext ignores it then).
        .env("LC_ALL", &key.locale)
        .env("LC_MESSAGES", &key.locale)
        .env("LANGUAGE", "")
        // pre-review: allow env-vs-config — Cargo sets this one itself; no config file can
        .env_remove("CARGO_MANIFEST_DIR")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    if key.serial {
        c.env("RUST_TEST_THREADS", "1");
    } else {
        // An inherited 1 would make the parallel run serial too.
        c.env_remove("RUST_TEST_THREADS");
    }
    let t0 = Instant::now();
    let st = c.status().map_err(|e| format!("{}: {e}", argv[0]))?;
    let text = fs::read_to_string(log).map_err(|e| format!("{}: {e}", log.display()))?;
    Ok(Ran {
        key: key.clone(),
        ok: st.success(),
        failed: failed_tests(&text),
        secs: t0.elapsed().as_secs_f64(),
        log: log.to_path_buf(),
    })
}

/// What the runs say about each failed test.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Verdict {
    /// Test → the locales it fails under one-at-a-time.
    pub locale: BTreeMap<String, Vec<String>>,
    /// Test → the locales where it fails in parallel but not one-at-a-time.
    pub parallel: BTreeMap<String, Vec<String>>,
    /// Test → the locales where it fails one-at-a-time but not in parallel.
    pub serial_only: BTreeMap<String, Vec<String>>,
    /// Failing in every run.
    pub stable: Vec<String>,
    /// Without the serial runs: test → the runs it failed in.
    pub unsorted: BTreeMap<String, Vec<String>>,
}

impl Verdict {
    pub fn is_empty(&self) -> bool {
        self.locale.is_empty()
            && self.parallel.is_empty()
            && self.serial_only.is_empty()
            && self.stable.is_empty()
            && self.unsorted.is_empty()
    }
}

/// Sorts the failed tests of `runs` into the groups.
pub fn judge(runs: &[Ran], locales: &[String], serial: bool) -> Verdict {
    let fails = |t: &str, l: &str, s: bool| {
        runs.iter()
            .any(|r| r.key.locale == l && r.key.serial == s && r.failed.contains(t))
    };
    let all: BTreeSet<&String> = runs.iter().flat_map(|r| r.failed.iter()).collect();
    let mut v = Verdict::default();
    for t in all {
        let in_all = runs.iter().all(|r| r.failed.contains(t));
        if in_all {
            v.stable.push(t.clone());
            continue;
        }
        if !serial {
            let ls: Vec<String> = runs
                .iter()
                .filter(|r| r.failed.contains(t))
                .map(|r| r.key.word())
                .collect();
            // Under some locales and not others: the locale (or chance).
            v.unsorted.insert(t.clone(), ls);
            continue;
        }
        let serial_in: Vec<String> = locales
            .iter()
            .filter(|l| fails(t, l, true))
            .cloned()
            .collect();
        if !serial_in.is_empty() && serial_in.len() < locales.len() {
            v.locale.insert(t.clone(), serial_in);
        }
        let par: Vec<String> = locales
            .iter()
            .filter(|l| fails(t, l, false) && !fails(t, l, true))
            .cloned()
            .collect();
        if !par.is_empty() {
            v.parallel.insert(t.clone(), par);
        }
        let ser: Vec<String> = locales
            .iter()
            .filter(|l| fails(t, l, true) && !fails(t, l, false))
            .cloned()
            .collect();
        if !ser.is_empty() {
            v.serial_only.insert(t.clone(), ser);
        }
    }
    v
}

#[derive(Debug)]
pub struct Report {
    pub runs: Vec<Ran>,
    pub verdict: Verdict,
    /// Locales `locale -a` does not list.
    pub missing: Vec<String>,
    /// `locale -a` could not be asked: whether the locales exist is unknown.
    pub locales_unknown: bool,
    /// Runs that failed with no failed test named.
    pub broken: Vec<RunKey>,
    pub serial: bool,
}

impl Report {
    pub fn exit_code(&self) -> i32 {
        if !self.broken.is_empty() {
            1
        } else if self.verdict.is_empty() {
            0
        } else {
            3
        }
    }
}

fn default_logs(repo: &Path) -> PathBuf {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let cache = match std::env::var("XDG_CACHE_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => home.join(".cache"),
    };
    let name = fs::canonicalize(repo)
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "repo".into());
    cache.join("brighella/locale-matrix").join(name)
}

pub fn run(o: &Opts) -> Result<Report, String> {
    let logs = o.logs.clone().unwrap_or_else(|| default_logs(&o.repo));
    fs::create_dir_all(&logs).map_err(|e| format!("{}: {e}", logs.display()))?;
    let heavy = o.heavy && on_path("heavy-run");
    let known = missing_locales(&o.locales);
    let locales_unknown = known.is_none();
    let missing = known.unwrap_or_default();
    let mut runs = Vec::new();
    for l in &o.locales {
        for serial in [false, true] {
            if serial && !o.serial {
                continue;
            }
            let key = RunKey {
                locale: l.clone(),
                serial,
            };
            let file = format!(
                "{}-{}.log",
                l.replace(['/', ' '], "_"),
                if serial { "serial" } else { "parallel" }
            );
            eprintln!("locale-matrix: {} …", key.word());
            runs.push(run_one(o, &key, heavy, &logs.join(file))?);
        }
    }
    let broken = runs
        .iter()
        .filter(|r| !r.ok && r.failed.is_empty())
        .map(|r| r.key.clone())
        .collect();
    let verdict = judge(&runs, &o.locales, o.serial);
    Ok(Report {
        runs,
        verdict,
        missing,
        locales_unknown,
        broken,
        serial: o.serial,
    })
}

pub fn render(r: &Report) -> String {
    let mut s = String::from("locale-matrix\n");
    for run in &r.runs {
        s += &format!(
            "  {:<32} {:>3} failed  {:>6.1}s  {}\n",
            run.key.word(),
            run.failed.len(),
            run.secs,
            run.log.display()
        );
    }
    if r.locales_unknown {
        s += "note: `locale -a` could not be run: whether these locales exist here is unknown\n";
    }
    for l in &r.missing {
        s += &format!(
            "note: {l} is not generated here (locale -a): only code that reads LANG itself sees it\n"
        );
    }
    for k in &r.broken {
        s += &format!(
            "BROKEN: {} failed with no failed test named (did it build?): the comparison means nothing\n",
            k.word()
        );
    }
    let group = |s: &mut String, title: &str, m: &BTreeMap<String, Vec<String>>, how: &str| {
        if m.is_empty() {
            return;
        }
        *s += &format!("\n{title} ({}):\n", m.len());
        for (t, ls) in m {
            *s += &format!("  {t}  — {how} {}\n", ls.join(", "));
        }
    };
    group(
        &mut s,
        "Depend on the locale",
        &r.verdict.locale,
        "fail one-at-a-time under",
    );
    group(
        &mut s,
        "Depend on running in parallel (shared process or global state)",
        &r.verdict.parallel,
        "fail together, pass alone under",
    );
    group(
        &mut s,
        "Fail only one-at-a-time (rely on an order)",
        &r.verdict.serial_only,
        "under",
    );
    group(
        &mut s,
        "Fail in some runs (no serial runs to tell locale from parallel)",
        &r.verdict.unsorted,
        "in",
    );
    if !r.verdict.stable.is_empty() {
        s += &format!("\nFail in every run ({}):\n", r.verdict.stable.len());
        for t in &r.verdict.stable {
            s += &format!("  {t}\n");
        }
    }
    if r.verdict.is_empty() && r.broken.is_empty() {
        s += "\nNo test failed in any run.\n";
    }
    s
}

pub fn render_json(r: &Report) -> String {
    let runs: Vec<_> = r
        .runs
        .iter()
        .map(|x| {
            json!({"locale": x.key.locale, "serial": x.key.serial, "ok": x.ok,
                "failed": x.failed, "secs": x.secs, "log": x.log})
        })
        .collect();
    let v = json!({
        "runs": runs,
        "locale": r.verdict.locale,
        "parallel": r.verdict.parallel,
        "serial_only": r.verdict.serial_only,
        "unsorted": r.verdict.unsorted,
        "stable": r.verdict.stable,
        "missing_locales": r.missing,
        "locales_unknown": r.locales_unknown,
        "broken": r.broken.iter().map(RunKey::word).collect::<Vec<_>>(),
    });
    serde_json::to_string_pretty(&v).unwrap_or_default() + "\n"
}

pub fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        repo: PathBuf::from("."),
        locales: Vec::new(),
        serial: true,
        heavy: true,
        logs: None,
        json: false,
        test_cmd: DEFAULT_TEST.into(),
    };
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let mut value = || -> Result<String, String> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        match a {
            "--repo" => o.repo = PathBuf::from(value()?),
            "--locale" => o.locales.push(value()?),
            "--logs" => o.logs = Some(PathBuf::from(value()?)),
            "--no-serial" => o.serial = false,
            "--no-heavy" => o.heavy = false,
            "--json" => o.json = true,
            "-h" | "--help" => return Err(String::new()),
            "--" => {
                let rest = &args[i + 1..];
                if rest.is_empty() {
                    return Err("nothing after --".into());
                }
                o.test_cmd = rest
                    .iter()
                    .map(|a| shell_quote(a))
                    .collect::<Vec<_>>()
                    .join(" ");
                break;
            }
            x => return Err(format!("unknown argument {x}")),
        }
        i += 1;
    }
    if o.locales.is_empty() {
        o.locales = DEFAULT_LOCALES.iter().map(|s| s.to_string()).collect();
    }
    let mut seen = BTreeSet::new();
    if let Some(d) = o.locales.iter().find(|l| !seen.insert(norm_locale(l))) {
        return Err(format!("--locale {d} given twice"));
    }
    if o.locales.len() < 2 && !o.serial {
        return Err("one locale and --no-serial: nothing to compare".into());
    }
    Ok(o)
}

pub fn main(args: &[String]) -> i32 {
    let o = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("brighella locale-matrix: {e}");
            }
            eprintln!("{USAGE}");
            return 2;
        }
    };
    match run(&o) {
        Ok(r) => {
            if o.json {
                print!("{}", render_json(&r));
            } else {
                print!("{}", render(&r));
            }
            r.exit_code()
        }
        Err(e) => {
            eprintln!("brighella locale-matrix: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests;
