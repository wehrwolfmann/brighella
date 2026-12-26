//! `brighella path-robust --repo DIR [-- CMD…]`: tests that pass or fail by
//! the name of the folder they run in.
//!
//! The case that taught it (25.12.2026): `update_recordings` of
//! `src/j2me_suite.rs` failed only in a working copy called
//! `wt-brighella-flaky`, because a fake script matched `*flaky*` against the
//! whole path. Such a test is red for whoever happens to pick a name, and
//! green for everybody else.
//!
//! The project's committed HEAD is cloned (`git clone --local`) twice: into a
//! plain folder (`WORK/plain/repo`, a neutral name whatever the source folder is
//! called) and into an awkward one (by default
//! `WORK/odd dir 'q' ü flaky test tmp/` twice over: a space, a quote,
//! non-ASCII, and the words flaky, test, tmp). The tests (`cargo test
//! --no-fail-fast`, or the command after `--`) run in both, one after the
//! other, through `heavy-run` (`--no-heavy`: directly). Every libtest line
//! (`test NAME ... ok|FAILED|ignored`) is keyed by its test binary
//! (`Running unittests src/lib.rs` with the crate of its executable,
//! `Doc-tests x`, without the path in brackets), and the two runs compared:
//!
//! * **path-dependent** — green in the plain folder, red in the awkward one:
//!   the finding;
//! * **missing** — green in the plain folder, not run in the awkward one (its
//!   binary did not build or crashed); a run that gave no test line at all is
//!   one finding with the end of its log;
//! * **now ignored** — green in the plain folder, ignored in the awkward one:
//!   it stopped running there, a finding too;
//! * notes only: red in both, red in the plain folder only, ignored in the
//!   plain folder, only in the awkward run. Every combination has its verdict
//!   ([`judge`]).
//!
//! **A check that cannot fail proves nothing**: before the project, the same
//! comparison runs on a fixture crate of its own (`WORK/control`) with one
//! test that depends on the path and one that does not; the first must come
//! out path-dependent and the second must not, or the run stops as BLIND.
//! `--no-control` skips it.
//!
//! The copies (with their `target/`) are removed at the end unless `--keep`.
//!
//! Exit codes: 0 — no finding; 1 — no verdict (the plain run gave no test
//! line, a clone failed, the control is blind); 2 — bad arguments; 3 — a
//! finding.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The awkward folder name when none is given.
pub const DEFAULT_ODD: &str = "odd dir 'q' ü flaky test tmp";

/// How one test ended in one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Failed,
    Ignored,
}

/// The tests of one run, keyed `binary :: test`.
pub type Results = BTreeMap<String, Outcome>;

/// The crate of a test executable `…/deps/<crate>-<hash>`: its file name
/// without the hash (two members of a workspace both run `unittests
/// src/lib.rs`, and the folder must stay out of the key).
fn crate_of(exe: &str) -> Option<String> {
    let file = exe.rsplit('/').next()?;
    let (name, hash) = file.rsplit_once('-')?;
    (!name.is_empty() && !hash.is_empty() && hash.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| name.to_string())
}

/// The libtest lines of a cargo test log, each keyed by the test binary it
/// ran in. The path in brackets after `Running …` names the folder the run
/// was in, so it is left out of the key; the crate it names stays in (see
/// [`crate_of`]).
pub fn parse_tests(log: &str) -> Results {
    let mut out = Results::new();
    let mut section = String::new();
    for line in log.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Running ") {
            // pre-review: allow guessed-parse — cargo writes `Running TARGET (PATH)`;
            // the target (`unittests src/lib.rs`) has no " (", the path may (`a (b)`)
            section = match rest.find(" (") {
                Some(i) if rest.ends_with(')') => match crate_of(&rest[i + 2..rest.len() - 1]) {
                    Some(c) => format!("{} [{c}]", &rest[..i]),
                    None => rest[..i].to_string(),
                },
                _ => rest.to_string(),
            };
            continue;
        }
        if t.starts_with("Doc-tests ") {
            section = t.to_string();
            continue;
        }
        let Some(rest) = t.strip_prefix("test ") else {
            continue;
        };
        let Some((name, end)) = rest.rsplit_once(" ... ") else {
            continue;
        };
        let outcome = match end.split([' ', ',']).next() {
            Some("ok") => Outcome::Ok,
            Some("FAILED") => Outcome::Failed,
            Some("ignored") => Outcome::Ignored,
            _ => continue,
        };
        let key = if section.is_empty() {
            name.to_string()
        } else {
            format!("{section} :: {name}")
        };
        // pre-review: allow overwrite-key — one test runs once per binary; the key holds binary and name
        out.insert(key, outcome);
    }
    out
}

/// What one test came to, by its outcome in the plain folder and in the
/// awkward one (`None` — it did not run there). Every combination has its
/// verdict; [`Verdict::is_finding`] tells the findings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The same in both folders (both green, both ignored).
    Same,
    /// Green in the plain folder, red in the awkward one. A finding.
    PathDependent,
    /// Green in the plain folder, not run in the awkward one. A finding.
    Missing,
    /// Green in the plain folder, ignored in the awkward one: it stopped
    /// running there. A finding.
    NowIgnored,
    /// Red in both: not about the path. A note.
    RedInBoth,
    /// Red in the plain folder only (green, ignored or not run in the
    /// awkward one): not what this check looks for. A note.
    RedOnlyPlain,
    /// Ignored in the plain folder and something else in the awkward one
    /// (run, red, absent): no green to compare with. A note.
    IgnoredInPlain,
    /// Only in the awkward run (a test named after its folder?). A note.
    OnlyAwkward,
}

impl Verdict {
    pub fn is_finding(self) -> bool {
        matches!(
            self,
            Verdict::PathDependent | Verdict::Missing | Verdict::NowIgnored
        )
    }
}

/// The verdict of every combination of outcomes, written out.
pub fn judge(plain: Option<Outcome>, odd: Option<Outcome>) -> Verdict {
    use Outcome::{Failed, Ignored, Ok};
    match (plain, odd) {
        (Some(Ok), Some(Ok)) => Verdict::Same,
        (Some(Ok), Some(Failed)) => Verdict::PathDependent,
        (Some(Ok), Some(Ignored)) => Verdict::NowIgnored,
        (Some(Ok), None) => Verdict::Missing,
        (Some(Failed), Some(Failed)) => Verdict::RedInBoth,
        (Some(Failed), Some(Ok) | Some(Ignored) | None) => Verdict::RedOnlyPlain,
        (Some(Ignored), Some(Ignored)) => Verdict::Same,
        (Some(Ignored), Some(Ok) | Some(Failed) | None) => Verdict::IgnoredInPlain,
        (None, Some(_)) => Verdict::OnlyAwkward,
        (None, None) => Verdict::Same,
    }
}

/// The two runs compared: every test of either run with its verdict.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Comparison {
    /// Green in the plain folder, red in the awkward one.
    pub path_dependent: Vec<String>,
    /// Green in the plain folder, not run in the awkward one.
    pub missing: Vec<String>,
    /// Green in the plain folder, ignored in the awkward one.
    pub now_ignored: Vec<String>,
    /// Red in both.
    pub red_in_both: Vec<String>,
    /// Red in the plain folder only.
    pub red_only_plain: Vec<String>,
    /// Ignored in the plain folder, run or absent in the awkward one.
    pub ignored_in_plain: Vec<String>,
    /// Only in the awkward run.
    pub only_awkward: Vec<String>,
    /// Green in the plain folder.
    pub green: usize,
}

impl Comparison {
    pub fn findings(&self) -> usize {
        self.path_dependent.len() + self.missing.len() + self.now_ignored.len()
    }
}

pub fn compare(plain: &Results, odd: &Results) -> Comparison {
    let mut c = Comparison::default();
    let keys: std::collections::BTreeSet<&String> = plain.keys().chain(odd.keys()).collect();
    for k in keys {
        let p = plain.get(k).copied();
        let list = match judge(p, odd.get(k).copied()) {
            Verdict::Same => None,
            Verdict::PathDependent => Some(&mut c.path_dependent),
            Verdict::Missing => Some(&mut c.missing),
            Verdict::NowIgnored => Some(&mut c.now_ignored),
            Verdict::RedInBoth => Some(&mut c.red_in_both),
            Verdict::RedOnlyPlain => Some(&mut c.red_only_plain),
            Verdict::IgnoredInPlain => Some(&mut c.ignored_in_plain),
            Verdict::OnlyAwkward => Some(&mut c.only_awkward),
        };
        if let Some(l) = list {
            l.push(k.clone());
        }
        if p == Some(Outcome::Ok) {
            c.green += 1;
        }
    }
    c
}
/// What runs and where.
#[derive(Clone, Debug)]
pub struct Plan {
    pub repo: PathBuf,
    pub work: PathBuf,
    pub odd_names: Vec<String>,
    /// The command (`cargo test --no-fail-fast` by default).
    pub cmd: Vec<String>,
    /// What every run goes through (`heavy-run`; empty — run directly).
    pub heavy: Vec<String>,
}

/// One run of the command in one copy.
#[derive(Clone, Debug)]
pub struct Run {
    pub dir: PathBuf,
    pub log: PathBuf,
    pub code: Option<i32>,
    pub tests: Results,
}

/// The end of a log, for a run that gave no test line.
fn tail(log: &Path, n: usize) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// The committed HEAD of `repo` cloned into `dest` (its parent created).
pub fn clone_into(repo: &Path, dest: &Path) -> Result<(), String> {
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    let _ = std::fs::remove_dir_all(dest);
    let o = Command::new("git")
        .args(["clone", "--quiet", "--local"])
        .arg(repo)
        .arg(dest)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git clone: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "git clone {} {}: {}",
            repo.display(),
            dest.display(),
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(())
}

/// The command run in `dir`, its output into `log`.
pub fn run_in(plan: &Plan, dir: &Path, log: &Path) -> Run {
    let argv: Vec<&String> = plan.heavy.iter().chain(plan.cmd.iter()).collect();
    let code = std::fs::File::create(log).ok().and_then(|f| {
        let err = f.try_clone().ok()?;
        Command::new(argv[0])
            .args(&argv[1..])
            .current_dir(dir)
            // each copy builds into its own target/, so a path compiled in
            // (env!("CARGO_MANIFEST_DIR")) is that copy's: the variable wins
            // over a `[build] target-dir` of the Cargo config
            .env("CARGO_TARGET_DIR", dir.join("target"))
            .stdin(Stdio::null())
            .stdout(f)
            .stderr(err)
            .status()
            .map_err(|e| {
                if let Err(w) = std::fs::write(log, format!("{}: {e}\n", argv[0])) {
                    eprintln!("{}: {e} (and the log {}: {w})", argv[0], log.display());
                }
            })
            .ok()?
            .code()
    });
    let tests = parse_tests(&std::fs::read_to_string(log).unwrap_or_default());
    Run {
        dir: dir.to_path_buf(),
        log: log.to_path_buf(),
        code,
        tests,
    }
}

/// The result of one awkward folder.
#[derive(Clone, Debug)]
pub struct OddResult {
    pub name: String,
    pub run: Run,
    pub cmp: Comparison,
    /// The awkward run gave no test line while the plain one did.
    pub no_tests: bool,
}

impl OddResult {
    pub fn findings(&self) -> usize {
        self.cmp.findings() + usize::from(self.no_tests)
    }
}

/// Clones `plan.repo` into the plain folder and every awkward one, runs the
/// command in each and compares. Err — no verdict.
pub fn check(plan: &Plan) -> Result<(Run, Vec<OddResult>), String> {
    let base = plan
        .repo
        .canonicalize()
        .map_err(|e| format!("{}: {e}", plan.repo.display()))?;
    std::fs::create_dir_all(&plan.work).map_err(|e| format!("{}: {e}", plan.work.display()))?;
    // a neutral name, not the source folder's (which may be awkward itself:
    // `wt-brighella-flaky`), or a test that minds it is red in both copies
    let plain_dir = plan.work.join("plain").join("repo");
    clone_into(&base, &plain_dir)?;
    let plain = run_in(plan, &plain_dir, &plan.work.join("plain.log"));
    if plain.tests.is_empty() {
        return Err(format!(
            "the plain run gave no test line (exit {:?}); its log {}:\n{}",
            plain.code,
            plain.log.display(),
            tail(&plain.log, 15)
        ));
    }
    let mut odds = Vec::new();
    for (i, name) in plan.odd_names.iter().enumerate() {
        let dir = plan.work.join(name).join(name);
        clone_into(&base, &dir)?;
        let run = run_in(plan, &dir, &plan.work.join(format!("odd-{}.log", i + 1)));
        let cmp = compare(&plain.tests, &run.tests);
        let no_tests = run.tests.is_empty();
        let cmp = if no_tests {
            Comparison {
                missing: Vec::new(),
                ..cmp
            }
        } else {
            cmp
        };
        odds.push(OddResult {
            name: name.clone(),
            run,
            cmp,
            no_tests,
        });
    }
    Ok((plain, odds))
}

/// The fixture of the control: a crate with a test that depends on the
/// folder (`depends_on_path`) and one that does not (`keeps_to_itself`),
/// committed in a repository of its own at `dir`.
pub fn write_control_crate(dir: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("src")).map_err(|e| format!("{}: {e}", dir.display()))?;
    let w = |p: &str, t: &str| std::fs::write(dir.join(p), t).map_err(|e| format!("{p}: {e}"));
    w(
        "Cargo.toml",
        "[package]\nname = \"path-robust-control\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )?;
    w(
        "src/lib.rs",
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn keeps_to_itself() {\n        assert_eq!(1 + 1, 2);\n    }\n\n\
         \x20   #[test]\n    fn depends_on_path() {\n        let here = env!(\"CARGO_MANIFEST_DIR\");\n\
         \x20       // cloned as `repo` into the plain folder, under the awkward name otherwise\n\
         \x20       assert!(here.ends_with(\"/repo\"), \"{here}\");\n    }\n}\n",
    )?;
    w(".gitignore", "/target\n")?;
    let git = |args: &[&str]| {
        Command::new("git")
            .args([
                "-c",
                "user.name=brighella",
                "-c",
                "user.email=brighella@localhost",
            ])
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("git: {e}"))
            .and_then(|o| {
                if o.status.success() {
                    Ok(())
                } else {
                    Err(format!(
                        "git {args:?}: {}",
                        String::from_utf8_lossy(&o.stderr).trim()
                    ))
                }
            })
    };
    git(&["init", "--quiet"])?;
    git(&["add", "."])?;
    git(&["commit", "--quiet", "-m", "control"])
}

/// The verdict of the control on what `check` gave for the fixture crate.
pub fn control_verdict(odds: &[OddResult]) -> Result<String, String> {
    for o in odds {
        let caught = o
            .cmp
            .path_dependent
            .iter()
            .any(|k| k.ends_with("depends_on_path"));
        let wrongly = o
            .cmp
            .path_dependent
            .iter()
            .any(|k| k.ends_with("keeps_to_itself"));
        if !caught || wrongly || o.no_tests {
            return Err(format!(
                "BLIND in {:?}: path-dependent {:?}, no test lines {} (log {})",
                o.name,
                o.cmp.path_dependent,
                o.no_tests,
                o.run.log.display()
            ));
        }
    }
    Ok("the fixture test that depends on the path was caught, the other was not".into())
}

fn is_awkward(p: &Path) -> bool {
    let s = p.to_string_lossy();
    !s.is_ascii() || s.contains([' ', '\'', '"']) || s.contains("flaky")
}

fn git_line(repo: &Path, args: &[&str]) -> String {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

const USAGE: &str = "usage: brighella path-robust --repo DIR [--work DIR] [--name NAME]… [--no-heavy] [--no-control] [--keep] [-- CMD…]";

pub fn main(args: &[String]) -> i32 {
    let mut repo = None;
    let mut work = crate::j2me::expand("~/build/path-robust");
    let mut names = Vec::new();
    let mut heavy = vec!["heavy-run".to_string()];
    let mut control = true;
    let mut keep = false;
    let mut cmd: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned();
        match a.as_str() {
            "--repo" => repo = value().map(|v| crate::j2me::expand(&v)),
            "--work" => match value() {
                Some(v) => work = crate::j2me::expand(&v),
                None => {
                    eprintln!("path-robust: --work needs a value\n{USAGE}");
                    return 2;
                }
            },
            "--name" => match value() {
                Some(v) => names.push(v),
                None => {
                    eprintln!("path-robust: --name needs a value\n{USAGE}");
                    return 2;
                }
            },
            "--no-heavy" => heavy.clear(),
            "--no-control" => control = false,
            "--keep" => keep = true,
            "--" => {
                cmd = it.by_ref().cloned().collect();
                break;
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("path-robust: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    let Some(repo) = repo else {
        eprintln!("path-robust: --repo DIR is needed\n{USAGE}");
        return 2;
    };
    if names.is_empty() {
        names.push(DEFAULT_ODD.to_string());
    }
    if let Some(bad) = names.iter().find(|n| {
        n.is_empty() || n.contains('/') || ["plain", "control", ".", ".."].contains(&n.as_str())
    }) {
        eprintln!("path-robust: --name {bad:?}: one folder name, not plain/control");
        return 2;
    }
    if cmd.is_empty() {
        cmd = ["cargo", "test", "--no-fail-fast"]
            .map(String::from)
            .to_vec();
    }
    if is_awkward(&work) {
        eprintln!(
            "path-robust: the work folder {} is awkward itself: the plain run would not be plain",
            work.display()
        );
        return 2;
    }
    let head = git_line(&repo, &["rev-parse", "--short", "HEAD"]);
    if head.is_empty() {
        eprintln!("path-robust: {} is not a git repository", repo.display());
        return 1;
    }
    println!(
        "path-robust: {} at {head} (committed HEAD{}), work {}",
        repo.display(),
        if git_line(&repo, &["status", "--porcelain", "--untracked-files=no"]).is_empty() {
            ""
        } else {
            "; uncommitted changes are NOT in the copies"
        },
        work.display()
    );
    println!(
        "command: {}{}",
        if heavy.is_empty() { "" } else { "heavy-run " },
        cmd.join(" ")
    );
    let cleanup = |code: i32| {
        if !keep {
            let _ = std::fs::remove_dir_all(work.join("plain"));
            let _ = std::fs::remove_dir_all(work.join("control"));
            for n in &names {
                let _ = std::fs::remove_dir_all(work.join(n));
            }
        }
        code
    };

    if control {
        let ctl = work.join("control");
        let fixture = ctl.join("fixture");
        let plan = Plan {
            repo: fixture.clone(),
            work: ctl.clone(),
            odd_names: names.clone(),
            cmd: ["cargo", "test", "--no-fail-fast"]
                .map(String::from)
                .to_vec(),
            heavy: heavy.clone(),
        };
        let verdict = write_control_crate(&fixture)
            .and_then(|()| check(&plan))
            .and_then(|(_, odds)| control_verdict(&odds));
        let _ = std::fs::remove_dir_all(&ctl);
        match verdict {
            Ok(d) => println!("can-fail  OK     {d}"),
            Err(e) => {
                println!("can-fail  BLIND  {e}");
                return cleanup(1);
            }
        }
    }

    let plan = Plan {
        repo,
        work: work.clone(),
        odd_names: names.clone(),
        cmd,
        heavy,
    };
    let (plain, odds) = match check(&plan) {
        Ok(r) => r,
        Err(e) => {
            println!("NO VERDICT  {e}");
            return cleanup(1);
        }
    };
    println!(
        "plain   {}  {} tests, exit {:?}, log {}",
        plain.dir.display(),
        plain.tests.len(),
        plain.code,
        plain.log.display()
    );
    let mut findings = 0;
    for o in &odds {
        findings += o.findings();
        println!(
            "awkward {}  {} tests, exit {:?}, log {}",
            o.run.dir.display(),
            o.run.tests.len(),
            o.run.code,
            o.run.log.display()
        );
        if o.no_tests {
            println!(
                "  FINDING  no test ran in the awkward folder (green in the plain one: {}); the end of its log:\n{}",
                o.cmp.green,
                tail(&o.run.log, 15)
            );
        }
        for t in &o.cmp.path_dependent {
            println!("  FINDING  path-dependent: {t}");
        }
        for t in &o.cmp.missing {
            println!("  FINDING  missing (did not run in the awkward folder): {t}");
        }
        for t in &o.cmp.now_ignored {
            println!("  FINDING  ignored in the awkward folder only (stopped running there): {t}");
        }
        for t in &o.cmp.red_in_both {
            println!("  note     red in both folders (not the path): {t}");
        }
        for t in &o.cmp.red_only_plain {
            println!("  note     red in the plain folder only: {t}");
        }
        for t in &o.cmp.ignored_in_plain {
            println!(
                "  note     ignored in the plain folder, run or absent in the awkward one: {t}"
            );
        }
        for t in &o.cmp.only_awkward {
            println!("  note     only in the awkward run: {t}");
        }
    }
    println!(
        "{} test(s) green in the plain folder, {findings} finding(s)",
        odds.first().map_or(0, |o| o.cmp.green)
    );
    if keep {
        println!("copies kept in {}", work.display());
    }
    cleanup(if findings > 0 { 3 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
   Compiling x v0.1.0 (/home/u/plain/x)
     Running unittests src/lib.rs (target/debug/deps/x-1234)

running 3 tests
test a::one ... ok
test a::two ... FAILED
test a::three ... ignored, needs a display
     Running tests/cli.rs (target/debug/deps/cli-99)
test one ... ok
   Doc-tests x
test src/lib.rs - f (line 3) ... ok
";

    #[test]
    fn libtest_lines_are_keyed_by_their_binary_without_the_path() {
        let r = parse_tests(LOG);
        assert_eq!(r.len(), 5);
        assert_eq!(r["unittests src/lib.rs [x] :: a::one"], Outcome::Ok);
        assert_eq!(r["unittests src/lib.rs [x] :: a::two"], Outcome::Failed);
        assert_eq!(r["unittests src/lib.rs [x] :: a::three"], Outcome::Ignored);
        assert_eq!(r["tests/cli.rs [cli] :: one"], Outcome::Ok);
        assert_eq!(r["Doc-tests x :: src/lib.rs - f (line 3)"], Outcome::Ok);
    }

    /// pre-review on main: a run folder with " (" in its name gave another key
    /// than the plain run, so every test of it looked missing.
    #[test]
    fn a_folder_with_a_bracket_keeps_the_key() {
        let log = "     Running unittests src/lib.rs (/w/a (b) c/target/debug/deps/x-0123abcd)\ntest a::one ... ok\n";
        let r = parse_tests(log);
        assert_eq!(
            r["unittests src/lib.rs [x] :: a::one"],
            Outcome::Ok,
            "{r:?}"
        );
    }

    #[test]
    fn only_green_turned_red_is_a_finding() {
        let plain = parse_tests(LOG);
        let mut odd = plain.clone();
        odd.insert("unittests src/lib.rs [x] :: a::one".into(), Outcome::Failed);
        odd.remove("tests/cli.rs [cli] :: one");
        let c = compare(&plain, &odd);
        assert_eq!(c.path_dependent, ["unittests src/lib.rs [x] :: a::one"]);
        assert_eq!(c.missing, ["tests/cli.rs [cli] :: one"]);
        assert_eq!(c.red_in_both, ["unittests src/lib.rs [x] :: a::two"]);
        assert_eq!(c.green, 3);
        assert_eq!(compare(&plain, &plain).path_dependent.len(), 0);
    }

    fn scratch(name: &str) -> PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("path-robust-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The case of 25.12: a fake tool that matches `*flaky*` against its
    /// folder. The comparison must name exactly that test. (The fake looks at
    /// the last folder only, so this test itself passes in any folder, an
    /// awkward one too: `path-robust` on Brighella must not find it.)
    #[test]
    fn a_test_that_depends_on_the_folder_is_caught() {
        let root = scratch("fixture");
        let repo = root.join("project");
        write_control_crate(&repo).unwrap();
        let fake = root.join("fake-cargo-test");
        crate::test_support::write_script(
            &fake,
            "#!/bin/sh\necho '     Running unittests src/lib.rs (target/debug/deps/p-1)'\n\
             echo 'test keeps_to_itself ... ok'\n\
             case \"$(basename \"$PWD\")\" in *flaky*) echo 'test update_recordings ... FAILED';; \
             *) echo 'test update_recordings ... ok';; esac\n\
             [ -f Cargo.toml ] || echo 'test in_the_clone ... FAILED'\n",
        );
        let plan = Plan {
            repo: repo.clone(),
            work: root.join("work"),
            odd_names: vec![DEFAULT_ODD.into(), "plain-looking".into()],
            cmd: vec![fake.to_string_lossy().into_owned()],
            heavy: vec![],
        };
        let (plain, odds) = check(&plan).unwrap();
        assert_eq!(plain.tests.len(), 2, "{:?}", plain.tests);
        assert!(plain.dir.ends_with("plain/repo"));
        assert_eq!(
            odds[0].cmp.path_dependent,
            ["unittests src/lib.rs [p] :: update_recordings"]
        );
        assert!(odds[0]
            .run
            .dir
            .ends_with(format!("{DEFAULT_ODD}/{DEFAULT_ODD}")));
        assert_eq!(odds[0].findings(), 1);
        assert_eq!(odds[1].findings(), 0, "{:?}", odds[1].cmp);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_run_without_tests_in_the_awkward_folder_is_one_finding() {
        let root = scratch("notests");
        let repo = root.join("project");
        write_control_crate(&repo).unwrap();
        let fake = root.join("fake");
        crate::test_support::write_script(
            &fake,
            "#!/bin/sh\ncase \"$(basename \"$PWD\")\" in *\\'*) echo 'error: could not compile'; exit 101;; esac\n\
             echo 'test t ... ok'\n",
        );
        let plan = Plan {
            repo,
            work: root.join("work"),
            odd_names: vec![DEFAULT_ODD.into()],
            cmd: vec![fake.to_string_lossy().into_owned()],
            heavy: vec![],
        };
        let (_, odds) = check(&plan).unwrap();
        assert!(odds[0].no_tests);
        assert_eq!(odds[0].findings(), 1);
        assert_eq!(odds[0].run.code, Some(101));
        // and the control would call such a run blind
        assert!(control_verdict(&odds).unwrap_err().starts_with("BLIND"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_control_judges_the_fixture() {
        let run = |dep: &[&str]| OddResult {
            name: "n".into(),
            run: Run {
                dir: PathBuf::new(),
                log: PathBuf::new(),
                code: Some(0),
                tests: Results::new(),
            },
            cmp: Comparison {
                path_dependent: dep.iter().map(|s| s.to_string()).collect(),
                ..Comparison::default()
            },
            no_tests: false,
        };
        assert!(
            control_verdict(&[run(&["unittests src/lib.rs :: tests::depends_on_path"])]).is_ok()
        );
        assert!(control_verdict(&[run(&[])]).is_err());
        assert!(control_verdict(&[run(&[
            "unittests src/lib.rs :: tests::depends_on_path",
            "unittests src/lib.rs :: tests::keeps_to_itself"
        ])])
        .is_err());
    }

    /// Codex on #60: two members of a workspace with the same test name
    /// both run as `unittests src/lib.rs`; their results must not share a key.
    #[test]
    fn the_crate_of_a_test_binary_is_in_its_key() {
        let log = "     Running unittests src/lib.rs (target/debug/deps/alpha-0123abcd)\n\
                   test tests::same ... FAILED\n\
                   \x20    Running unittests src/lib.rs (/home/u/odd dir/target/debug/deps/beta_two-4567ef)\n\
                   test tests::same ... ok\n";
        let r = parse_tests(log);
        assert_eq!(r.len(), 2, "{r:?}");
        assert_eq!(
            r["unittests src/lib.rs [alpha] :: tests::same"],
            Outcome::Failed
        );
        assert_eq!(
            r["unittests src/lib.rs [beta_two] :: tests::same"],
            Outcome::Ok
        );
    }

    /// Codex on #60: a `[build] target-dir` of the Cargo config would share
    /// one target between the copies; every copy gets its own target/.
    #[test]
    fn every_copy_builds_into_its_own_target_whatever_the_cargo_config() {
        let root = scratch("target-dir");
        let repo = root.join("project");
        write_control_crate(&repo).unwrap();
        let dir = root.join("copy");
        clone_into(&repo, &dir).unwrap();
        std::fs::create_dir_all(dir.join(".cargo")).unwrap();
        std::fs::write(
            dir.join(".cargo/config.toml"),
            format!(
                "[build]\ntarget-dir = {:?}\n",
                root.join("shared").display().to_string()
            ),
        )
        .unwrap();
        let plan = Plan {
            repo,
            work: root.clone(),
            odd_names: vec![],
            cmd: [
                "cargo",
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--offline",
            ]
            .map(String::from)
            .to_vec(),
            heavy: vec![],
        };
        let log = root.join("metadata.log");
        let run = run_in(&plan, &dir, &log);
        assert_eq!(
            run.code,
            Some(0),
            "{}",
            std::fs::read_to_string(&log).unwrap_or_default()
        );
        let text = std::fs::read_to_string(&log).unwrap();
        let v: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(
            v["target_directory"].as_str().unwrap(),
            dir.join("target").to_string_lossy()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Codex on #60: a test green in the plain folder and ignored in the
    /// awkward one stopped running there: a finding.
    #[test]
    fn a_test_ignored_only_in_the_awkward_folder_is_a_finding() {
        let plain: Results = [("t".to_string(), Outcome::Ok)].into();
        let odd: Results = [("t".to_string(), Outcome::Ignored)].into();
        let c = compare(&plain, &odd);
        assert_eq!(c.findings(), 1, "{c:?}");
    }

    /// Codex on #60: the plain copy must not take the name of the source
    /// folder (`wt-brighella-flaky`), or a `*flaky*` test is red in both.
    #[test]
    fn an_awkward_source_folder_still_gets_a_plain_copy() {
        let root = scratch("awkward-source");
        let repo = root.join("wt-brighella-flaky");
        write_control_crate(&repo).unwrap();
        let fake = root.join("fake");
        crate::test_support::write_script(
            &fake,
            "#!/bin/sh\ncase \"$(basename \"$PWD\")\" in *flaky*) echo 'test t ... FAILED';; *) echo 'test t ... ok';; esac\n",
        );
        let plan = Plan {
            repo,
            work: root.join("work"),
            odd_names: vec![DEFAULT_ODD.into()],
            cmd: vec![fake.to_string_lossy().into_owned()],
            heavy: vec![],
        };
        let (plain, odds) = check(&plan).unwrap();
        assert_eq!(plain.tests["t"], Outcome::Ok, "{}", plain.dir.display());
        assert_eq!(odds[0].cmp.path_dependent, ["t"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Every combination of outcomes, plain × awkward, has its verdict.
    #[test]
    fn every_combination_of_outcomes_has_its_verdict() {
        use Outcome::{Failed as F, Ignored as I, Ok as O};
        use Verdict::*;
        let table = [
            (Some(O), Some(O), Same),
            (Some(O), Some(F), PathDependent),
            (Some(O), Some(I), NowIgnored),
            (Some(O), None, Missing),
            (Some(F), Some(O), RedOnlyPlain),
            (Some(F), Some(F), RedInBoth),
            (Some(F), Some(I), RedOnlyPlain),
            (Some(F), None, RedOnlyPlain),
            (Some(I), Some(O), IgnoredInPlain),
            (Some(I), Some(F), IgnoredInPlain),
            (Some(I), Some(I), Same),
            (Some(I), None, IgnoredInPlain),
            (None, Some(O), OnlyAwkward),
            (None, Some(F), OnlyAwkward),
            (None, Some(I), OnlyAwkward),
            (None, None, Same),
        ];
        let findings = [PathDependent, NowIgnored, Missing];
        for (p, o, want) in table {
            assert_eq!(judge(p, o), want, "{p:?} × {o:?}");
            assert_eq!(want.is_finding(), findings.contains(&want), "{want:?}");
        }
        // and compare files every test of either run under its verdict
        let mut plain = Results::new();
        let mut odd = Results::new();
        for (i, (p, o, _)) in table.iter().enumerate() {
            if let Some(p) = p {
                plain.insert(format!("t{i:02}"), *p);
            }
            if let Some(o) = o {
                odd.insert(format!("t{i:02}"), *o);
            }
        }
        let c = compare(&plain, &odd);
        assert_eq!(c.path_dependent, ["t01"]);
        assert_eq!(c.now_ignored, ["t02"]);
        assert_eq!(c.missing, ["t03"]);
        assert_eq!(c.red_only_plain, ["t04", "t06", "t07"]);
        assert_eq!(c.red_in_both, ["t05"]);
        assert_eq!(c.ignored_in_plain, ["t08", "t09", "t11"]);
        assert_eq!(c.only_awkward, ["t12", "t13", "t14"]);
        assert_eq!(c.green, 4);
        assert_eq!(c.findings(), 3);
    }

    #[test]
    fn awkward_work_folders_are_told() {
        assert!(is_awkward(Path::new("/home/u/wt-brighella-flaky")));
        assert!(is_awkward(Path::new("/home/u/мои тесты")));
        assert!(!is_awkward(Path::new("/home/u/build/path-robust")));
    }
}
