//! `brighella mutate`: do the tests of a branch's new lines catch anything?
//!
//! The added and changed lines of Rust code under `src/` in the diff of the
//! branch against its base get small deliberate mistakes ("mutants"), one at
//! a time: `==` ↔ `!=`, `<` ↔ `>=`, `&&` ↔ `||`, a dropped `!`, `true` ↔
//! `false`, an early error return that never fires, `Some(x)` → `None`,
//! `+ 1` ↔ `- 1`, `x.is_empty()` → `!x.is_empty()` (see [`rules::RULES`]).
//! Each mutant is built and tested in a copy of the project under the work
//! folder (`~/build/mutate/NAME`, made by `git archive` of the head: the
//! checkout itself is never written); its build folder is kept between
//! mutants and runs. A mutant is killed when a test fails, survives when
//! the tests stay green — then the tests are blind at that place.
//! Mutants that do not build are skipped, not counted.
//!
//! Before the project the method is checked on a small crate of its own: a
//! mutant in tested code must be killed, one in untested code must survive.
//! Otherwise the result would mean nothing (BLIND, exit 1).
//!
//! Exit codes: 0 no survivors, 3 survivors, 1 failure or BLIND, 2 usage.
//! Heavy work goes through `heavy-run` when it is on `PATH`.

pub mod rules;

use rules::Mutant;
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

/// Quotes a word for `sh -c`. (The same as `vm_stand`'s; moves to one shared
/// place together with it.)
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

// ---------------------------------------------------------------- options

/// What to run.
#[derive(Clone, Debug)]
pub struct Opts {
    /// The checkout (only read).
    pub repo: PathBuf,
    /// The base the branch is compared against (default `origin/main`).
    pub base: String,
    /// The commit whose code is mutated (default `HEAD`; uncommitted changes
    /// are not part of it).
    pub head: String,
    /// At most this many mutants.
    pub max: usize,
    /// Test time limit per mutant, seconds; `None`: three times the tests'
    /// own time on the unchanged copy plus a minute.
    pub timeout: Option<u64>,
    /// The test command (`sh -c`, in the copy).
    pub test_cmd: String,
    /// The build-only command that tells a mutant that does not build from
    /// one that fails its tests; `None` when the test command is not
    /// `cargo test …` and no `--build` is given (then every failure counts
    /// as killed).
    pub build_cmd: Option<String>,
    /// Where the copies and their build folders live.
    pub work: PathBuf,
    /// Run heavy commands through `heavy-run` (when it is on `PATH`).
    pub heavy_run: bool,
    /// Skip the check of the method on its own crate.
    pub no_self_check: bool,
    pub json: bool,
}

pub const DEFAULT_TEST: &str = "cargo test -q";

/// `cargo test ARGS…` → `cargo test --no-run ARGS…`; anything else has no
/// build-only form we can tell.
pub fn build_of(test: &[String]) -> Option<String> {
    if test.len() >= 2 && test[0] == "cargo" && test[1] == "test" {
        let mut v: Vec<String> = vec!["cargo".into(), "test".into(), "--no-run".into()];
        let rest: Vec<&String> = test[2..]
            .iter()
            .take_while(|a| a.as_str() != "--")
            .collect();
        v.extend(rest.into_iter().cloned());
        Some(
            v.iter()
                .map(|a| shell_quote(a))
                .collect::<Vec<_>>()
                .join(" "),
        )
    } else {
        None
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

// ---------------------------------------------------------------- running

/// How one command ended.
#[derive(Debug)]
struct Ran {
    ok: bool,
    timed_out: bool,
    secs: f64,
    /// The last lines of its output.
    tail: String,
}

/// Exit status of `timeout` when the limit was hit (124), or of the command
/// killed by its `-k` signal (128 + 9).
const TIMED_OUT: [i32; 2] = [124, 137];

impl Opts {
    fn heavy(&self) -> bool {
        self.heavy_run
            && Command::new("sh")
                .args(["-c", "command -v heavy-run"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
    }
}

/// Runs `cmd` with `sh -c` in `dir` (through heavy-run when `heavy`), with
/// `CARGO_TARGET_DIR=target`, killed after `limit` seconds of its own run
/// (the wait in the queue does not count). Output goes to `log`.
fn run_sh(
    cmd: &str,
    dir: &Path,
    target: &Path,
    limit: u64,
    heavy: bool,
    log: &Path,
) -> Result<Ran, String> {
    let mut argv: Vec<String> = Vec::new();
    if heavy {
        argv.push("heavy-run".into());
    }
    argv.extend(["timeout", "-k", "10", &limit.to_string(), "sh", "-c", cmd].map(String::from));
    if let Some(p) = log.parent() {
        fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    let out = fs::File::create(log).map_err(|e| format!("{}: {e}", log.display()))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let st = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(dir)
        .env("CARGO_TARGET_DIR", target)
        .env_remove("CARGO_MANIFEST_DIR")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .status()
        .map_err(|e| format!("{}: {e}", argv[0]))?;
    let secs = t0.elapsed().as_secs_f64();
    let text = fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(15)..].join("\n");
    let code = st.code().unwrap_or(128 + 9);
    Ok(Ran {
        ok: st.success(),
        timed_out: TIMED_OUT.contains(&code),
        secs,
        tail,
    })
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// A fresh copy of `sha` of `repo` in `dir` (`git archive | tar -x`): the
/// checkout and its `.git` are only read.
fn fresh_copy(repo: &Path, sha: &str, dir: &Path) -> Result<(), String> {
    if dir.exists() {
        fs::remove_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut archive = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["archive", "--format=tar", sha])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git archive: {e}"))?;
    let stdout = archive.stdout.take().unwrap();
    let tar = Command::new("tar")
        .arg("-x")
        .arg("-C")
        .arg(dir)
        .stdin(stdout)
        .output()
        .map_err(|e| format!("tar: {e}"))?;
    let mut err = String::new();
    if let Some(mut e) = archive.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    let st = archive.wait().map_err(|e| e.to_string())?;
    if !st.success() || !tar.status.success() {
        return Err(format!(
            "copy of {sha}: {} {}",
            err.trim(),
            String::from_utf8_lossy(&tar.stderr).trim()
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------- verdicts

/// What happened to one mutant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Killed,
    Survived,
    NoCompile,
    Timeout,
}

impl Verdict {
    fn word(self) -> &'static str {
        match self {
            Verdict::Killed => "killed",
            Verdict::Survived => "SURVIVED",
            Verdict::NoCompile => "no-compile",
            Verdict::Timeout => "timeout",
        }
    }
}

/// Builds and tests mutants in one copy, one after another.
struct Bench<'a> {
    tree: PathBuf,
    target: PathBuf,
    logs: PathBuf,
    test_cmd: &'a str,
    build_cmd: Option<&'a str>,
    heavy: bool,
}

/// Build time limit (a build that hangs is a broken machine, not a mutant).
const BUILD_LIMIT: u64 = 30 * 60;

impl Bench<'_> {
    /// The tests of the copy as it is: (green, test seconds, tail).
    fn baseline(&self) -> Result<(bool, f64, String), String> {
        if let Some(b) = self.build_cmd {
            let r = run_sh(
                b,
                &self.tree,
                &self.target,
                BUILD_LIMIT,
                self.heavy,
                &self.logs.join("baseline-build.txt"),
            )?;
            if !r.ok {
                return Ok((false, 0.0, r.tail));
            }
        }
        let r = run_sh(
            self.test_cmd,
            &self.tree,
            &self.target,
            BUILD_LIMIT,
            self.heavy,
            &self.logs.join("baseline-test.txt"),
        )?;
        Ok((r.ok, r.secs, r.tail))
    }

    /// Applies `m`, builds and tests, puts the file back (always).
    fn try_mutant(
        &self,
        n: usize,
        m: &Mutant,
        original: &str,
        limit: u64,
    ) -> Result<Verdict, String> {
        let path = self.tree.join(&m.file);
        fs::write(&path, m.apply(original)).map_err(|e| format!("{}: {e}", path.display()))?;
        let r = self.judge(n, limit);
        let back = fs::write(&path, original).map_err(|e| format!("{}: {e}", path.display()));
        let v = r?;
        back?;
        Ok(v)
    }

    fn judge(&self, n: usize, limit: u64) -> Result<Verdict, String> {
        if let Some(b) = self.build_cmd {
            let r = run_sh(
                b,
                &self.tree,
                &self.target,
                BUILD_LIMIT,
                self.heavy,
                &self.logs.join(format!("{n:03}-build.txt")),
            )?;
            if r.timed_out {
                return Ok(Verdict::Timeout);
            }
            if !r.ok {
                return Ok(Verdict::NoCompile);
            }
        }
        let r = run_sh(
            self.test_cmd,
            &self.tree,
            &self.target,
            limit,
            self.heavy,
            &self.logs.join(format!("{n:03}-test.txt")),
        )?;
        Ok(if r.ok {
            Verdict::Survived
        } else if r.timed_out {
            Verdict::Timeout
        } else {
            Verdict::Killed
        })
    }
}

// ---------------------------------------------------------------- self-check

/// The crate the method is checked on: `is_adult` has a test that pins its
/// border, `lucky` has none.
pub const FIXTURE_LIB: &str = "pub fn is_adult(age: u32) -> bool {
    age >= 18
}

pub fn lucky(x: u32) -> bool {
    x == 7
}

#[cfg(test)]
mod tests {
    #[test]
    fn border() {
        assert!(super::is_adult(18));
        assert!(!super::is_adult(17));
    }
}
";

const FIXTURE_TOML: &str = "[package]
name = \"mutate-self-check\"
version = \"0.0.0\"
edition = \"2021\"

[workspace]
";

/// The two mutants of the check: (must be killed, must survive).
pub fn fixture_mutants() -> (Mutant, Mutant) {
    let all: BTreeSet<usize> = (1..=FIXTURE_LIB.lines().count()).collect();
    let ms = rules::mutants("src/lib.rs", FIXTURE_LIB, &all);
    let find = |from: &str, line: usize| {
        ms.iter()
            .find(|m| m.from == from && m.line == line)
            .cloned()
            .expect("fixture mutant")
    };
    (find(">=", 2), find("==", 6))
}

/// Checks that a mutant in tested code is killed and one in untested code
/// survives. `Err` names what went wrong.
fn self_check(work: &Path, heavy: bool) -> Result<(), String> {
    let root = work.join("self-check");
    let tree = root.join("tree");
    let _ = fs::remove_dir_all(&tree);
    fs::create_dir_all(tree.join("src")).map_err(|e| e.to_string())?;
    fs::write(tree.join("Cargo.toml"), FIXTURE_TOML).map_err(|e| e.to_string())?;
    fs::write(tree.join("src/lib.rs"), FIXTURE_LIB).map_err(|e| e.to_string())?;
    let bench = Bench {
        tree,
        target: root.join("target"),
        logs: root.join("logs"),
        test_cmd: DEFAULT_TEST,
        build_cmd: Some("cargo test --no-run -q"),
        heavy,
    };
    let (green, _, tail) = bench.baseline()?;
    if !green {
        return Err(format!("its tests are red unchanged:\n{tail}"));
    }
    let (must_die, must_live) = fixture_mutants();
    let a = bench.try_mutant(1, &must_die, FIXTURE_LIB, 300)?;
    let b = bench.try_mutant(2, &must_live, FIXTURE_LIB, 300)?;
    let mut bad = Vec::new();
    if a != Verdict::Killed {
        bad.push(format!(
            "`>=` → `<` under a test was {} (must be killed)",
            a.word()
        ));
    }
    if b != Verdict::Survived {
        bad.push(format!(
            "`==` → `!=` without a test was {} (must survive)",
            b.word()
        ));
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(bad.join("; "))
    }
}

// ---------------------------------------------------------------- the run

/// One tried mutant.
#[derive(Debug, Clone)]
pub struct Tried {
    pub mutant: Mutant,
    pub verdict: Verdict,
}

/// What a run found.
#[derive(Debug)]
pub struct Report {
    pub base: String,
    pub head: String,
    /// Mutants found in the diff before `--max`.
    pub found: usize,
    pub tried: Vec<Tried>,
    pub timeout: u64,
}

impl Report {
    fn count(&self, v: Verdict) -> usize {
        self.tried.iter().filter(|t| t.verdict == v).count()
    }
    pub fn exit_code(&self) -> i32 {
        if self.count(Verdict::Survived) > 0 {
            3
        } else {
            0
        }
    }
}

/// A file of the head: its path and text.
pub type FileText = (String, String);

/// The mutants of the diff `base...head` of `repo`, and the head's text of
/// every file they are in.
pub fn plan(repo: &Path, base: &str, head: &str) -> Result<(Vec<Mutant>, Vec<FileText>), String> {
    let diff = git(
        repo,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            &format!("{base}...{head}"),
            "--",
            "*.rs",
        ],
    )?;
    let mut all = Vec::new();
    let mut texts = Vec::new();
    for (file, lines) in rules::added_lines(&diff) {
        if !rules::is_source_path(&file) {
            continue;
        }
        let text = git(repo, &["show", &format!("{head}:{file}")])?;
        if let Some((name, parents)) = rules::parents_of(&file) {
            let test_only = parents.iter().any(|p| {
                git(repo, &["show", &format!("{head}:{p}")])
                    .is_ok_and(|t| rules::declared_test_only(&t, &name))
            });
            if test_only {
                continue;
            }
        }
        let ms = rules::mutants(&file, &text, &lines);
        if !ms.is_empty() {
            all.extend(ms);
            texts.push((file, text));
        }
    }
    Ok((all, texts))
}

fn say(o: &Opts, s: &str) {
    if !o.json {
        eprintln!("{s}");
    } else {
        eprintln!("mutate: {s}");
    }
}

/// The whole run. `Err` is a failure (exit 1).
pub fn run(o: &Opts) -> Result<Report, String> {
    let heavy = o.heavy();
    let head = git(
        &o.repo,
        &["rev-parse", "--verify", &format!("{}^{{commit}}", o.head)],
    )?
    .trim()
    .to_string();
    let base = git(
        &o.repo,
        &["rev-parse", "--verify", &format!("{}^{{commit}}", o.base)],
    )?
    .trim()
    .to_string();
    if !o.no_self_check {
        say(
            o,
            "self-check: a crate where one mutant must die and one must live…",
        );
        self_check(&o.work, heavy)
            .map_err(|e| format!("BLIND: the method itself does not work here: {e}"))?;
        say(o, "self-check: OK");
    }
    let (all, texts) = plan(&o.repo, &base, &head)?;
    let found = all.len();
    let chosen = rules::pick(all, o.max);
    let mut report = Report {
        base: o.base.clone(),
        head: o.head.clone(),
        found,
        tried: Vec::new(),
        timeout: o.timeout.unwrap_or(0),
    };
    if chosen.is_empty() {
        return Ok(report);
    }
    let tree = o.work.join("tree");
    say(
        o,
        &format!(
            "copy of {} into {}",
            &head[..12.min(head.len())],
            tree.display()
        ),
    );
    fresh_copy(&o.repo, &head, &tree)?;
    let logs = o.work.join("logs");
    let _ = fs::remove_dir_all(&logs);
    let bench = Bench {
        tree,
        target: o.work.join("target"),
        logs,
        test_cmd: &o.test_cmd,
        build_cmd: o.build_cmd.as_deref(),
        heavy,
    };
    say(o, "the tests of the unchanged copy…");
    let (green, secs, tail) = bench.baseline()?;
    if !green {
        return Err(format!("the tests are red without any mutant:\n{tail}"));
    }
    let limit = o.timeout.unwrap_or_else(|| (secs * 3.0) as u64 + 60);
    report.timeout = limit;
    say(
        o,
        &format!(
            "green in {secs:.0} s; limit per mutant {limit} s; {} of {found} mutants",
            chosen.len()
        ),
    );
    for (i, m) in chosen.iter().enumerate() {
        let original = &texts.iter().find(|(f, _)| *f == m.file).unwrap().1;
        let v = bench.try_mutant(i + 1, m, original, limit)?;
        say(
            o,
            &format!(
                "[{}/{}] {:<10} {}:{} {} `{}` → `{}`",
                i + 1,
                chosen.len(),
                v.word(),
                m.file,
                m.line,
                m.rule,
                m.from,
                m.to
            ),
        );
        report.tried.push(Tried {
            mutant: m.clone(),
            verdict: v,
        });
    }
    Ok(report)
}

/// The report for a human.
pub fn render(r: &Report) -> String {
    let mut s = format!(
        "mutate {}...{}: {} mutants found, {} tried\n",
        r.base,
        r.head,
        r.found,
        r.tried.len()
    );
    if r.tried.is_empty() {
        s.push_str("nothing to mutate in the new lines under src/\n");
        return s;
    }
    s.push_str(&format!(
        "killed {}, SURVIVED {}, no-compile {}, timeout {} (limit {} s)\n",
        r.count(Verdict::Killed),
        r.count(Verdict::Survived),
        r.count(Verdict::NoCompile),
        r.count(Verdict::Timeout),
        r.timeout
    ));
    let survivors: Vec<&Tried> = r
        .tried
        .iter()
        .filter(|t| t.verdict == Verdict::Survived)
        .collect();
    if !survivors.is_empty() {
        s.push_str("\nthe tests are blind here (a mutant survived):\n");
        for t in survivors {
            let m = &t.mutant;
            s.push_str(&format!(
                "  {}:{}:{}  {}  `{}` → `{}`\n",
                m.file, m.line, m.col, m.rule, m.from, m.to
            ));
        }
    }
    s
}

pub fn render_json(r: &Report) -> String {
    let tried: Vec<_> = r
        .tried
        .iter()
        .map(|t| {
            json!({
                "file": t.mutant.file,
                "line": t.mutant.line,
                "col": t.mutant.col,
                "rule": t.mutant.rule,
                "from": t.mutant.from,
                "to": t.mutant.to,
                "verdict": t.verdict.word().to_lowercase(),
            })
        })
        .collect();
    let v = json!({
        "base": r.base,
        "head": r.head,
        "found": r.found,
        "timeout_secs": r.timeout,
        "killed": r.count(Verdict::Killed),
        "survived": r.count(Verdict::Survived),
        "no_compile": r.count(Verdict::NoCompile),
        "timeout": r.count(Verdict::Timeout),
        "mutants": tried,
    });
    serde_json::to_string_pretty(&v).unwrap() + "\n"
}

// ---------------------------------------------------------------- the command

const USAGE: &str = "usage: brighella mutate [--repo DIR] [--base REV] [--head REV] [--max N]
                        [--timeout SECS] [--json] [-- TEST_CMD…]
  --repo DIR       the checkout (default: the current folder); only read
  --base REV       compare against (default: origin/main; the diff is BASE...HEAD)
  --head REV       the commit mutated (default: HEAD; uncommitted changes are not)
  --max N          at most N mutants, spread evenly over the files (default: 40)
  --timeout SECS   test time limit per mutant (default: 3 × the tests' time + 60)
  --build CMD      build-only command (sh -c) that tells \"does not build\" from
                   \"killed\" (default: the test command with --no-run when it is
                   cargo test …)
  --work DIR       copies and build folders (default: ~/build/mutate/NAME)
  --no-heavy-run   run cargo directly, not through heavy-run
  --no-self-check  skip the check of the method on its own small crate
  --json           the report as JSON
  -- TEST_CMD…     the tests (default: cargo test -q)
exit: 0 no survivors, 3 survivors, 1 failure or BLIND, 2 usage";

pub fn parse(args: &[String]) -> Result<Opts, String> {
    let mut repo = PathBuf::from(".");
    let (mut base, mut head) = ("origin/main".to_string(), "HEAD".to_string());
    let (mut max, mut timeout, mut build, mut work) =
        (40usize, None, None::<String>, None::<PathBuf>);
    let (mut heavy_run, mut no_self_check, mut as_json) = (true, false, false);
    let mut test: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            test = args[i + 1..].to_vec();
            break;
        }
        let (key, inline) = match a.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v.to_string())),
            _ => (a, None),
        };
        let mut value = || -> Result<String, String> {
            if let Some(v) = inline.clone() {
                return Ok(v);
            }
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("{key} needs a value"))
        };
        match key {
            "--repo" => repo = PathBuf::from(value()?),
            "--base" => base = value()?,
            "--head" => head = value()?,
            "--max" => {
                max = value()?.parse().map_err(|_| "--max: a number")?;
                if max == 0 {
                    return Err("--max: at least 1".into());
                }
            }
            "--timeout" => timeout = Some(value()?.parse().map_err(|_| "--timeout: seconds")?),
            "--build" => build = Some(value()?),
            "--work" => work = Some(PathBuf::from(value()?)),
            "--no-heavy-run" => heavy_run = false,
            "--no-self-check" => no_self_check = true,
            "--json" => as_json = true,
            "-h" | "--help" => return Err(String::new()),
            x => return Err(format!("unknown argument {x}")),
        }
        i += 1;
    }
    let (test_cmd, derived) = if test.is_empty() {
        (
            DEFAULT_TEST.to_string(),
            Some("cargo test --no-run -q".to_string()),
        )
    } else {
        (
            test.iter()
                .map(|a| shell_quote(a))
                .collect::<Vec<_>>()
                .join(" "),
            build_of(&test),
        )
    };
    let repo = fs::canonicalize(&repo).map_err(|e| format!("{}: {e}", repo.display()))?;
    let work = work.unwrap_or_else(|| {
        let name = repo
            .file_name()
            .map_or("repo".into(), |n| n.to_string_lossy().into_owned());
        home().join("build/mutate").join(name)
    });
    Ok(Opts {
        repo,
        base,
        head,
        max,
        timeout,
        test_cmd,
        build_cmd: build.or(derived),
        work,
        heavy_run,
        no_self_check,
        json: as_json,
    })
}

pub fn main(args: &[String]) -> i32 {
    let o = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("brighella mutate: {e}");
            }
            eprintln!("{USAGE}");
            return 2;
        }
    };
    if let Err(e) = fs::create_dir_all(&o.work) {
        eprintln!("brighella mutate: {}: {e}", o.work.display());
        return 1;
    }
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
            eprintln!("brighella mutate: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests;
