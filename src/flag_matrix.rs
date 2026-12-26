//! `brighella flag-matrix`: does every flag of a script of ours change what
//! it would do, in every combination with the others?
//!
//! A script that quietly drops a flag in some combination looks fine in
//! every single run (Rexon's `scripts/check` turned the virtual machines off
//! for scenarios named one by one, and said nothing). This command runs the
//! script in its "plan only" mode — with the script's own dry-run flag, or
//! with an environment variable the config names when it has none — for
//! every combination of the flags of the config (up to `max_flags` at once)
//! with every set of positional arguments, and compares the plans:
//!
//! - **silent**: adding a flag to a combination did not change the plan
//!   (stdout and the exit code, lines matching `ignore` left out) — the flag
//!   was ignored there; `[[noop]]` lists the combinations where that is
//!   meant (a combination the script already refuses, exit ≠ 0, is not
//!   compared);
//! - **case**: a combination of `[[case]]` did not end with its `exit`, or
//!   its output lacks a `contains` line or has a `not_contains` one.
//!
//! Exit codes: 0 nothing found, 3 findings, 1 the script could not be run
//! (or timed out), 2 usage or a bad config.

use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const USAGE: &str =
    "usage: brighella flag-matrix --config FILE [--repo DIR] [--json] [--show-plans]
  --config FILE  the script, its flags and expectations (see docs/flag-matrix.md)
  --repo DIR     where the script runs (default: the folder of the config)
  --show-plans   print the plan of every combination
  --json         the result as JSON";

/// The config file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The script, relative to the repository folder.
    pub script: String,
    /// The script's own "only print the plan" flag, passed in every run.
    #[serde(default)]
    pub dry_run_flag: Option<String>,
    /// Environment variables that put the script in plan-only mode when it
    /// has no such flag.
    #[serde(default)]
    pub dry_run_env: BTreeMap<String, String>,
    /// Arguments given in every run, before the rest.
    #[serde(default)]
    pub base: Vec<String>,
    /// The flags whose combinations are tried; a flag with a value is one
    /// string (`--out=x`) or two items of a list (`["--out", "x"]`).
    pub flags: Vec<Flag>,
    /// Sets of positional arguments; each combination of flags is run with
    /// each (default: one empty set).
    #[serde(default)]
    pub positionals: Vec<Vec<String>>,
    /// At most this many flags at once (default: all of them).
    #[serde(default)]
    pub max_flags: Option<usize>,
    /// Seconds one run may take (default 60).
    #[serde(default)]
    pub timeout: Option<u64>,
    /// Regular expressions of output lines that differ from run to run
    /// (times, folders with dates): left out of the plan.
    #[serde(default)]
    pub ignore: Vec<String>,
    /// Where a flag may change nothing on purpose.
    #[serde(default)]
    pub noop: Vec<Noop>,
    /// Expectations of single combinations.
    #[serde(default)]
    pub case: Vec<Case>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Flag {
    One(String),
    WithValue(Vec<String>),
}

impl Flag {
    pub fn args(&self) -> Vec<String> {
        match self {
            Flag::One(s) => vec![s.clone()],
            Flag::WithValue(v) => v.clone(),
        }
    }
    pub fn word(&self) -> String {
        self.args().join(" ")
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Noop {
    /// The flag (as written in `flags`, the words joined by a space).
    pub flag: String,
    /// It may change nothing when all of these are in the combination
    /// (flags or positional arguments); empty: never expected to matter.
    #[serde(default)]
    pub when: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    /// The arguments after `base` (and the dry-run flag).
    pub args: Vec<String>,
    #[serde(default)]
    pub exit: Option<i32>,
    #[serde(default)]
    pub contains: Vec<String>,
    #[serde(default)]
    pub not_contains: Vec<String>,
}

/// The plan of one run.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub code: i32,
    /// stdout and stderr together, as the script wrote them.
    pub output: String,
    /// What is compared: the exit code and the output without the ignored
    /// lines.
    pub key: String,
}

/// Something found.
#[derive(Debug, Clone, PartialEq)]
pub enum Finding {
    /// `flag` changed nothing when added to `without`.
    Silent { flag: String, without: Vec<String> },
    /// A case did not hold.
    Case { args: Vec<String>, why: String },
}

impl Finding {
    pub fn word(&self) -> String {
        match self {
            Finding::Silent { flag, without } => format!(
                "SILENT: {flag} changed nothing with [{}] (the same plan as without it)",
                without.join(" ")
            ),
            Finding::Case { args, why } => format!("CASE [{}]: {why}", args.join(" ")),
        }
    }
}

pub struct Report {
    pub script: String,
    pub mode: String,
    pub plans: Vec<(Vec<String>, Plan)>,
    pub findings: Vec<Finding>,
}

pub fn load(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let c: Config = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    if c.flags.is_empty() {
        return Err(format!("{}: no flags", path.display()));
    }
    if c.dry_run_flag.is_none() && c.dry_run_env.is_empty() {
        return Err(format!(
            "{}: neither dry_run_flag nor dry_run_env: the script would really run",
            path.display()
        ));
    }
    let words: BTreeSet<String> = c.flags.iter().map(Flag::word).collect();
    if words.len() != c.flags.len() {
        return Err(format!("{}: a flag is listed twice", path.display()));
    }
    for n in &c.noop {
        if !words.contains(&n.flag) {
            return Err(format!(
                "{}: noop names {}, which is not in flags",
                path.display(),
                n.flag
            ));
        }
    }
    for r in &c.ignore {
        regex::Regex::new(r).map_err(|e| format!("{}: ignore {r:?}: {e}", path.display()))?;
    }
    Ok(c)
}

/// Every subset of `0..n` with at most `max` members, smaller ones first,
/// each in index order.
pub fn subsets(n: usize, max: usize) -> Vec<Vec<usize>> {
    let mut all: Vec<Vec<usize>> = (0u64..(1u64 << n))
        .map(|m| (0..n).filter(|i| m & (1 << i) != 0).collect::<Vec<_>>())
        .filter(|s: &Vec<usize>| s.len() <= max)
        .collect();
    all.sort_by(|a, b| a.len().cmp(&b.len()).then(a.cmp(b)));
    all
}

fn plan_key(code: i32, out: &str, ignore: &[regex::Regex]) -> String {
    let kept: Vec<&str> = out
        .lines()
        .filter(|l| !ignore.iter().any(|r| r.is_match(l)))
        .collect();
    format!("exit {code}\n{}", kept.join("\n"))
}

/// Runs the script once in plan-only mode.
fn run_once(
    c: &Config,
    repo: &Path,
    args: &[String],
    ignore: &[regex::Regex],
) -> Result<Plan, String> {
    let script = repo.join(&c.script);
    let mut argv: Vec<String> = vec![
        "timeout".into(),
        "-k".into(),
        "5".into(),
        c.timeout.unwrap_or(60).to_string(),
        script.to_string_lossy().into_owned(),
    ];
    argv.extend(c.base.iter().cloned());
    argv.extend(c.dry_run_flag.iter().cloned());
    argv.extend(args.iter().cloned());
    let o = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(repo)
        .envs(&c.dry_run_env)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", argv[0]))?;
    let code = o.status.code().unwrap_or(-1);
    if code == 124 || code == 137 {
        return Err(format!(
            "{} {}: still running after {} s — is the plan-only mode really on?",
            c.script,
            args.join(" "),
            c.timeout.unwrap_or(60)
        ));
    }
    if code == 126 || code == 127 {
        return Err(format!(
            "{}: cannot be run (exit {code}): {}",
            script.display(),
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    let mut output = String::from_utf8_lossy(&o.stdout).into_owned();
    output += &String::from_utf8_lossy(&o.stderr);
    Ok(Plan {
        code,
        key: plan_key(code, &output, ignore),
        output,
    })
}

/// Whether `noop` excuses `flag` in a combination of `args`.
fn excused(c: &Config, flag: &str, args: &[String]) -> bool {
    c.noop
        .iter()
        .any(|n| n.flag == flag && n.when.iter().all(|w| args.contains(w)))
}

pub fn run(c: &Config, repo: &Path) -> Result<Report, String> {
    // The script runs in `repo`: a relative `repo` would be counted twice.
    let repo = &std::fs::canonicalize(repo).map_err(|e| format!("{}: {e}", repo.display()))?;
    let ignore: Vec<regex::Regex> = c
        .ignore
        .iter()
        .map(|r| regex::Regex::new(r).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    let positionals = if c.positionals.is_empty() {
        vec![Vec::new()]
    } else {
        c.positionals.clone()
    };
    let n = c.flags.len();
    if n > 16 {
        return Err(format!(
            "{n} flags: too many combinations; split the config"
        ));
    }
    let combos = subsets(n, c.max_flags.unwrap_or(n));
    let args_of = |set: &[usize], pos: &[String]| -> Vec<String> {
        let mut a: Vec<String> = set.iter().flat_map(|i| c.flags[*i].args()).collect();
        a.extend(pos.iter().cloned());
        a
    };
    let mut plans: BTreeMap<(Vec<usize>, usize), Plan> = BTreeMap::new();
    let mut shown = Vec::new();
    for (pi, pos) in positionals.iter().enumerate() {
        for set in &combos {
            let args = args_of(set, pos);
            let p = run_once(c, repo, &args, &ignore)?;
            shown.push((args, p.clone()));
            plans.insert((set.clone(), pi), p);
        }
    }
    let mut findings = Vec::new();
    for ((set, pi), p) in &plans {
        let pos = &positionals[*pi];
        let args = args_of(set, pos);
        for (k, i) in set.iter().enumerate() {
            let mut without = set.clone();
            without.remove(k);
            // A combination the script refuses already (exit ≠ 0) says
            // nothing about whether one more flag is heard.
            let Some(q) = plans.get(&(without.clone(), *pi)).filter(|q| q.code == 0) else {
                continue;
            };
            let flag = c.flags[*i].word();
            if q.key == p.key && !excused(c, &flag, &args) {
                findings.push(Finding::Silent {
                    flag,
                    without: args_of(&without, pos),
                });
            }
        }
    }
    for case in &c.case {
        let p = run_once(c, repo, &case.args, &ignore)?;
        let mut why = Vec::new();
        if let Some(e) = case.exit {
            if p.code != e {
                why.push(format!("exit {} (expected {e})", p.code));
            }
        }
        for s in &case.contains {
            if !p.output.contains(s.as_str()) {
                why.push(format!("no {s:?} in the output"));
            }
        }
        for s in &case.not_contains {
            if p.output.contains(s.as_str()) {
                why.push(format!("{s:?} in the output"));
            }
        }
        if !why.is_empty() {
            findings.push(Finding::Case {
                args: case.args.clone(),
                why: why.join("; "),
            });
        }
    }
    let mode = match &c.dry_run_flag {
        Some(f) => format!("plan only: {f}"),
        None => format!(
            "plan only: {}",
            c.dry_run_env
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        ),
    };
    Ok(Report {
        script: c.script.clone(),
        mode,
        plans: shown,
        findings,
    })
}

pub fn render(r: &Report, show_plans: bool) -> String {
    let mut s = format!(
        "flag-matrix: {} — {} runs ({})\n",
        r.script,
        r.plans.len(),
        r.mode
    );
    if show_plans {
        for (args, p) in &r.plans {
            s += &format!("\n$ {} {}\n{}\n", r.script, args.join(" "), p.key);
        }
        s += "\n";
    }
    for f in &r.findings {
        s += &format!("  {}\n", f.word());
    }
    if r.findings.is_empty() {
        s += "  every flag changed the plan in every combination; every case held\n";
    } else {
        s += &format!("{} finding(s)\n", r.findings.len());
    }
    s
}

pub fn render_json(r: &Report) -> String {
    let f: Vec<serde_json::Value> = r
        .findings
        .iter()
        .map(|f| match f {
            Finding::Silent { flag, without } => {
                serde_json::json!({"kind": "silent", "flag": flag, "without": without})
            }
            Finding::Case { args, why } => {
                serde_json::json!({"kind": "case", "args": args, "why": why})
            }
        })
        .collect();
    let v = serde_json::json!({"script": r.script, "mode": r.mode, "runs": r.plans.len(),
        "findings": f});
    serde_json::to_string_pretty(&v).unwrap_or_default() + "\n"
}

pub fn main(args: &[String]) -> i32 {
    let (mut config, mut repo, mut json, mut show) =
        (None::<PathBuf>, None::<PathBuf>, false, false);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "--repo" if i + 1 < args.len() => {
                let v = PathBuf::from(&args[i + 1]);
                if args[i] == "--config" {
                    config = Some(v);
                } else {
                    repo = Some(v);
                }
                i += 1;
            }
            "--json" => json = true,
            "--show-plans" => show = true,
            "-h" | "--help" => {
                eprintln!("{USAGE}");
                return 2;
            }
            x => {
                eprintln!("brighella flag-matrix: unknown or incomplete argument {x}\n{USAGE}");
                return 2;
            }
        }
        i += 1;
    }
    let Some(config) = config else {
        eprintln!("brighella flag-matrix: --config is needed\n{USAGE}");
        return 2;
    };
    let c = match load(&config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("brighella flag-matrix: {e}");
            return 2;
        }
    };
    let repo = repo.unwrap_or_else(|| {
        config
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    });
    match run(&c, &repo) {
        Ok(r) => {
            if json {
                print!("{}", render_json(&r));
            } else {
                print!("{}", render(&r, show));
            }
            if r.findings.is_empty() {
                0
            } else {
                3
            }
        }
        Err(e) => {
            eprintln!("brighella flag-matrix: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests;
