//! `brighella push-gate` — the checks CI would run, on this machine, before
//! a push: so a red CI is not how we learn that a branch was not ready.
//!
//! It takes the commits a push would send — from the merge base of `--base`
//! (the branch's upstream, else `<remote>/main`) to `HEAD` — and the Cargo
//! packages their files belong to, and runs in turn:
//!
//! 1. `cargo fmt --all -- --check` (once per workspace);
//! 2. `cargo clippy --all-targets [--locked] -- -D warnings` (per package);
//! 3. the tests the change can break (per package): only `--test NAME` when
//!    nothing but integration test files `tests/NAME.rs` changed, every test
//!    otherwise — a source file, a fixture, `Cargo.toml`, anything not known
//!    to be harmless counts as "can break any test";
//! 4. `pre-review` on the same diff.
//!
//! A test that did not run is not a test that passed: an ignored test, or a
//! touched test target that ran no test at all, fails the gate unless
//! `--allow-skipped`. A working tree that differs from `HEAD` in tracked
//! files fails it too (the checks would see files the push does not send),
//! unless `--allow-dirty`. Heavy steps go through `heavy-run` when it is on
//! `PATH` (`--no-heavy-run`: directly). The verdict is "READY TO PUSH" (exit
//! 0) or "NOT READY TO PUSH" with the first failing line of every failed step
//! (exit 1); `--json` gives the same as JSON.
//!
//! `--install-hook` writes a git `pre-push` hook that runs the gate (`--hook`
//! mode: it reads the refs git is about to push and refuses a push of a
//! commit other than `HEAD`, whose tree is what was checked). It never
//! replaces a hook it did not write unless `--force`. Skipping the hook for
//! one push: `git push --no-verify`.

use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

const USAGE: &str = "usage: brighella push-gate [--repo DIR] [--base REV] [--allow-dirty] [--allow-skipped]\n                \
[--no-heavy-run] [--no-pre-review] [--json] [--hook]\n       \
brighella push-gate --install-hook [--repo DIR] [--force]";

/// The first line of every hook this command writes: a hook that starts
/// with it is ours to replace.
pub const HOOK_MARK: &str = "# brighella push-gate hook";

#[derive(Clone, Debug, Default)]
pub struct Opts {
    pub repo: PathBuf,
    pub base: Option<String>,
    pub allow_dirty: bool,
    pub allow_skipped: bool,
    pub heavy_run: bool,
    pub pre_review: bool,
    /// `CARGO_TARGET_DIR` for every cargo run (tests of the gate itself);
    /// `None` keeps the environment's.
    pub target_dir: Option<PathBuf>,
    pub json: bool,
}

/// What the change asks of the tests of one package.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "scope", rename_all = "kebab-case")]
pub enum TestScope {
    /// Every test: `why` names the first file that asks for it.
    All { why: String },
    /// Only these integration test targets (`--test NAME`).
    Targets { names: Vec<String> },
    /// No test can see the change (documentation nobody includes).
    None { why: String },
}

/// One Cargo package the change touches.
#[derive(Serialize, Clone, Debug)]
pub struct Package {
    /// Its folder relative to the repository ("." for the top).
    pub dir: String,
    /// The folder `cargo fmt --all` runs in: the workspace's top, or the
    /// package itself.
    pub workspace: String,
    pub files: Vec<String>,
    pub tests: TestScope,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Passed,
    Failed,
}

/// One check that ran.
#[derive(Serialize, Clone, Debug)]
pub struct Step {
    /// fmt, clippy, test, pre-review, tree, hook.
    pub name: String,
    /// The package folder it ran in ("" for checks of the whole change).
    pub dir: String,
    pub command: String,
    pub outcome: Outcome,
    /// The first line that tells why it failed; for a pass, a short tally.
    pub line: String,
    pub secs: f64,
    /// Where its whole output is.
    pub log: Option<String>,
}

#[derive(Serialize, Debug, Default)]
pub struct Report {
    pub base: String,
    pub merge_base: String,
    pub head: String,
    pub files: Vec<String>,
    /// Changed files in no Cargo package: nothing to build or test for them.
    pub outside: Vec<String>,
    pub packages: Vec<Package>,
    pub steps: Vec<Step>,
    pub ready: bool,
    pub verdict: String,
}

// ------------------------------------------------------------------ git

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

/// The base a push is measured against: `--base`, else the branch's
/// upstream, else `main` of a remote (the one named `origin` first, then the
/// others in `git remote` order) that has it.
pub fn resolve_base(repo: &Path, given: Option<&str>) -> Result<String, String> {
    if let Some(b) = given {
        return Ok(b.to_string());
    }
    // `HEAD` when detached (no branch, no upstream), `refs/heads/NAME` else
    let branch = git(repo, &["rev-parse", "--symbolic-full-name", "HEAD"])?;
    let branch = branch.trim();
    if branch.starts_with("refs/heads/") {
        // empty when the branch has no upstream; a failure is an error
        let up = git(
            repo,
            &["for-each-ref", "--format=%(upstream:short)", branch],
        )?;
        let up = up.trim();
        if !up.is_empty() {
            return Ok(up.to_string());
        }
    }
    let remotes = git(repo, &["remote"])?;
    let mut names: Vec<&str> = remotes
        .lines()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .collect();
    names.sort_by_key(|r| *r != "origin");
    for r in &names {
        let cand = format!("refs/remotes/{r}/main");
        if git(repo, &["rev-parse", "--verify", "--quiet", &cand]).is_ok() {
            return Ok(format!("{r}/main"));
        }
    }
    Err("no --base, no upstream of the branch and no remote with a main branch".into())
}

/// Files changed from `mb` to `HEAD` (committed: what a push sends).
fn changed_files(repo: &Path, mb: &str) -> Result<Vec<String>, String> {
    let out = git(
        repo,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            mb,
            "HEAD",
        ],
    )?;
    Ok(out
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect())
}

/// Tracked files whose working copy or index differs from `HEAD`.
fn dirty_files(repo: &Path) -> Result<Vec<String>, String> {
    let out = git(
        repo,
        &[
            "-c",
            "core.quotePath=false",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=no",
        ],
    )?;
    let mut v = Vec::new();
    let mut it = out.split('\0');
    while let Some(entry) = it.next() {
        if entry.len() < 4 {
            continue;
        }
        let (code, path) = entry.split_at(3);
        v.push(path.to_string());
        // a rename or copy carries its old path as the next field
        if code.starts_with('R') || code.starts_with('C') {
            it.next();
        }
    }
    Ok(v)
}

// ------------------------------------------------------------ packages

/// The nearest folder above `file` (relative to `repo`) with a Cargo.toml,
/// "." for the top; `None` when there is none up to the top.
pub fn package_of(repo: &Path, file: &str) -> Option<String> {
    let mut dir = Path::new(file).parent();
    while let Some(d) = dir {
        if repo.join(d).join("Cargo.toml").is_file() {
            let s = d.to_string_lossy().into_owned();
            return Some(if s.is_empty() { ".".into() } else { s });
        }
        dir = d.parent();
    }
    None
}

/// The workspace `pkg` belongs to: the highest folder above it (or itself)
/// whose Cargo.toml has a `[workspace]` table; the package itself otherwise.
pub fn workspace_of(repo: &Path, pkg: &str) -> String {
    let mut best = pkg.to_string();
    let mut dir = Some(Path::new(if pkg == "." { "" } else { pkg }));
    while let Some(d) = dir {
        let toml = repo.join(d).join("Cargo.toml");
        let has_ws = std::fs::read_to_string(&toml)
            .map(|t| t.lines().any(|l| l.trim() == "[workspace]"))
            .unwrap_or(false);
        if has_ws {
            let s = d.to_string_lossy().into_owned();
            best = if s.is_empty() { ".".into() } else { s };
        }
        dir = d.parent();
    }
    best
}

/// Every `.rs` file of a package (not of its `target/`), as text: to tell
/// whether a Markdown file is pulled in by `include_str!` or `#[doc]`.
fn rust_texts(pkg_dir: &Path) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut stack = vec![pkg_dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let rd = std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        for e in rd {
            let e = e.map_err(|e| format!("{}: {e}", d.display()))?;
            let name = e.file_name().to_string_lossy().into_owned();
            // symlinks are not followed: a package's own sources are real files
            let t = e
                .file_type()
                .map_err(|err| format!("{}: {err}", e.path().display()))?;
            if t.is_dir() {
                if name != "target" && !name.starts_with('.') {
                    stack.push(e.path());
                }
            } else if t.is_file() && name.ends_with(".rs") {
                out.push(
                    std::fs::read_to_string(e.path())
                        .map_err(|err| format!("{}: {err}", e.path().display()))?,
                );
            }
        }
    }
    Ok(out)
}

/// What the files of one package (relative to the repository) ask of its
/// tests. `exists` tells whether a file is still there at `HEAD`.
pub fn test_scope(
    pkg: &str,
    files: &[String],
    exists: &dyn Fn(&str) -> bool,
    rust: &dyn Fn() -> Result<Vec<String>, String>,
) -> Result<TestScope, String> {
    let mut targets = BTreeSet::new();
    let mut docs: Vec<&str> = Vec::new();
    let mut texts: Option<Vec<String>> = None;
    for f in files {
        let rel = if pkg == "." {
            f.as_str()
        } else {
            f.strip_prefix(pkg)
                .and_then(|r| r.strip_prefix('/'))
                .unwrap_or(f.as_str())
        };
        let parts: Vec<&str> = rel.split('/').collect();
        let target = match parts.as_slice() {
            ["tests", file] => file.strip_suffix(".rs"),
            ["tests", dir, "main.rs"] => Some(*dir),
            _ => None,
        };
        if let Some(t) = target {
            if exists(f) {
                targets.insert(t.to_string());
            }
            // a test file removed takes its target with it: nothing to run
            continue;
        }
        if rel.ends_with(".md") {
            let name = rel.rsplit('/').next().unwrap_or(rel);
            if texts.is_none() {
                texts = Some(rust()?);
            }
            let included = texts
                .as_ref()
                .is_some_and(|v| v.iter().any(|t| t.contains(name)));
            if included {
                return Ok(TestScope::All {
                    why: format!("{f} changed and a Rust file names it"),
                });
            }
            docs.push(f);
            continue;
        }
        return Ok(TestScope::All {
            why: format!("{f} changed"),
        });
    }
    if !targets.is_empty() {
        return Ok(TestScope::Targets {
            names: targets.into_iter().collect(),
        });
    }
    Ok(TestScope::None {
        why: if docs.is_empty() {
            "only removed test files".into()
        } else {
            format!("only Markdown no Rust file names: {}", docs.join(", "))
        },
    })
}

// ------------------------------------------------------------- running

fn on_path(prog: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p).any(|d| {
            let f = d.join(prog);
            f.is_file()
                && std::fs::metadata(&f)
                    .map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0)
                    .unwrap_or(false)
        })
    })
}

struct Ran {
    ok: bool,
    text: String,
    secs: f64,
}

fn run(o: &Opts, dir: &Path, argv: &[String]) -> Result<Ran, String> {
    let mut full: Vec<String> = Vec::new();
    if o.heavy_run && on_path("heavy-run") {
        full.push("heavy-run".into());
    }
    full.extend(argv.iter().cloned());
    let mut c = Command::new(&full[0]);
    c.args(&full[1..])
        .current_dir(dir)
        .env("CARGO_TERM_COLOR", "never")
        // pre-review: allow env-vs-config — Cargo sets it for its own children; no config file can
        .env_remove("CARGO_MANIFEST_DIR")
        .stdin(Stdio::null());
    if let Some(t) = &o.target_dir {
        c.env("CARGO_TARGET_DIR", t);
    }
    let t0 = Instant::now();
    let out = c.output().map_err(|e| format!("{}: {e}", full[0]))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok(Ran {
        ok: out.status.success(),
        text,
        secs: t0.elapsed().as_secs_f64(),
    })
}

/// The first line of `cargo fmt --check` output that tells what is wrong.
pub fn fmt_line(text: &str) -> String {
    text.lines()
        .find(|l| l.starts_with("Diff in "))
        .or_else(|| text.lines().find(|l| !l.trim().is_empty()))
        .unwrap_or("cargo fmt failed with no output")
        .trim()
        .to_string()
}

/// The first error of a compiler's output, with the place it points at:
/// `error: unused variable: `x` (src/lib.rs:3:9)`.
pub fn error_line(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let i = lines
        .iter()
        .position(|l| l.starts_with("error:") || l.starts_with("error["))?;
    let first = lines[i].trim();
    let at = lines[i + 1..]
        .iter()
        .take(4)
        .find_map(|l| l.trim_start().strip_prefix("--> "));
    Some(match at {
        Some(p) => format!("{first} ({})", p.trim()),
        None => first.to_string(),
    })
}

/// What libtest said over all test binaries of one `cargo test`.
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// How many `test result:` lines there were (one per test binary).
    pub binaries: usize,
    pub passed: usize,
    pub failed: usize,
    pub ignored: usize,
    pub ignored_names: Vec<String>,
    pub failed_names: Vec<String>,
    /// The first `panicked at` line with the message under it.
    pub panic: Option<String>,
}

fn count_before(s: &str, word: &str) -> Option<usize> {
    let i = s.find(word)?;
    s[..i].split_whitespace().last()?.parse().ok()
}

/// Reads the output of `cargo test` (not `-q`: the per-test lines are
/// needed to name the ignored tests).
pub fn tally(text: &str) -> Tally {
    let mut t = Tally::default();
    let lines: Vec<&str> = text.lines().collect();
    for (i, l) in lines.iter().enumerate() {
        if let Some(rest) = l.strip_prefix("test result: ") {
            t.binaries += 1;
            t.passed += count_before(rest, " passed").unwrap_or(0);
            t.failed += count_before(rest, " failed").unwrap_or(0);
            t.ignored += count_before(rest, " ignored").unwrap_or(0);
        } else if let Some(rest) = l.strip_prefix("test ") {
            if let Some((name, verdict)) = rest.rsplit_once(" ... ") {
                if verdict.starts_with("ignored") {
                    t.ignored_names.push(name.to_string());
                } else if verdict == "FAILED" {
                    t.failed_names.push(name.to_string());
                }
            }
        } else if t.panic.is_none() && l.contains(" panicked at ") {
            let msg = lines.get(i + 1).map(|m| m.trim()).unwrap_or("");
            t.panic = Some(format!("{} {msg}", l.trim()).trim().to_string());
        }
    }
    t
}

/// Pass or fail of one `cargo test`, and the line that says why.
pub fn judge_tests(ok: bool, text: &str, allow_skipped: bool) -> (Outcome, String) {
    let t = tally(text);
    if !ok || t.failed > 0 {
        let line = if let Some(n) = t.failed_names.first() {
            match &t.panic {
                Some(p) => format!("test {n} FAILED: {p}"),
                None => format!("test {n} FAILED"),
            }
        } else if let Some(e) = error_line(text) {
            e
        } else {
            text.lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("cargo test failed with no output")
                .trim()
                .to_string()
        };
        return (Outcome::Failed, line);
    }
    if t.binaries == 0 {
        return (
            Outcome::Failed,
            "no test binary reported a result: nothing was tested".into(),
        );
    }
    if !allow_skipped {
        if t.passed == 0 {
            return (
                Outcome::Failed,
                "0 tests ran: a touched package whose change no test checked (--allow-skipped to accept)"
                    .into(),
            );
        }
        if t.ignored > 0 {
            let names = if t.ignored_names.is_empty() {
                String::new()
            } else {
                format!(": {}", t.ignored_names.join(", "))
            };
            return (
                Outcome::Failed,
                format!(
                    "{} tests ignored, not run{names} (--allow-skipped to accept)",
                    t.ignored
                ),
            );
        }
    }
    (
        Outcome::Passed,
        format!(
            "{} passed, {} failed, {} ignored",
            t.passed, t.failed, t.ignored
        ),
    )
}

fn slug(dir: &str) -> String {
    if dir == "." || dir.is_empty() {
        "top".into()
    } else {
        dir.replace('/', "_")
    }
}

/// Writes one step's whole output to the log folder; the failure to write
/// is said in the step's line, never dropped.
fn keep_log(logs: Option<&Path>, name: &str, text: &str) -> Result<Option<String>, String> {
    let Some(d) = logs else { return Ok(None) };
    std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    let p = d.join(format!("{name}.log"));
    std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(Some(p.display().to_string()))
}

fn cargo_step(
    o: &Opts,
    logs: Option<&Path>,
    name: &str,
    dir: &str,
    argv: Vec<String>,
    judge: &dyn Fn(bool, &str) -> (Outcome, String),
) -> Step {
    let cmd = argv.join(" ");
    let path = o.repo.join(if dir == "." { "" } else { dir });
    match run(o, &path, &argv) {
        Ok(r) => {
            let (outcome, mut line) = judge(r.ok, &r.text);
            let log = match keep_log(logs, &format!("{name}-{}", slug(dir)), &r.text) {
                Ok(l) => l,
                Err(e) => {
                    line.push_str(&format!(" (log not written: {e})"));
                    None
                }
            };
            Step {
                name: name.into(),
                dir: dir.into(),
                command: cmd,
                outcome,
                line,
                secs: r.secs,
                log,
            }
        }
        Err(e) => Step {
            name: name.into(),
            dir: dir.into(),
            command: cmd,
            outcome: Outcome::Failed,
            line: format!("could not start: {e}"),
            secs: 0.0,
            log: None,
        },
    }
}

fn failed(name: &str, line: String) -> Step {
    Step {
        name: name.into(),
        dir: String::new(),
        command: String::new(),
        outcome: Outcome::Failed,
        line,
        secs: 0.0,
        log: None,
    }
}

fn finish(mut r: Report) -> Report {
    let bad: Vec<&Step> = r
        .steps
        .iter()
        .filter(|s| s.outcome == Outcome::Failed)
        .collect();
    r.ready = bad.is_empty();
    r.verdict = if r.ready {
        "READY TO PUSH".into()
    } else {
        let first = bad[0];
        format!(
            "NOT READY TO PUSH: {}{}: {}",
            first.name,
            if first.dir.is_empty() {
                String::new()
            } else {
                format!(" ({})", first.dir)
            },
            first.line
        )
    };
    r
}

/// Every check of the gate on the repository of `o`.
pub fn gate(o: &Opts) -> Report {
    let mut r = Report::default();
    let repo = &o.repo;
    if !o.allow_dirty {
        match dirty_files(repo) {
            Ok(d) if !d.is_empty() => {
                r.steps.push(failed(
                    "tree",
                    format!(
                        "the working tree differs from HEAD in {} (the checks would see files the push does not send): commit or stash them, or --allow-dirty",
                        d.join(", ")
                    ),
                ));
                return finish(r);
            }
            Ok(_) => {}
            Err(e) => {
                r.steps.push(failed("tree", e));
                return finish(r);
            }
        }
    }
    let base = match resolve_base(repo, o.base.as_deref()) {
        Ok(b) => b,
        Err(e) => {
            r.steps.push(failed("base", e));
            return finish(r);
        }
    };
    r.base = base.clone();
    let head = match git(repo, &["rev-parse", "HEAD"]) {
        Ok(h) => h.trim().to_string(),
        Err(e) => {
            r.steps.push(failed("base", e));
            return finish(r);
        }
    };
    r.head = head;
    r.merge_base = match git(repo, &["merge-base", &base, "HEAD"]) {
        Ok(m) => m.trim().to_string(),
        Err(e) => {
            r.steps.push(failed("base", e));
            return finish(r);
        }
    };
    r.files = match changed_files(repo, &r.merge_base) {
        Ok(f) => f,
        Err(e) => {
            r.steps.push(failed("base", e));
            return finish(r);
        }
    };
    // the packages, in path order
    let mut by_pkg: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in &r.files {
        match package_of(repo, f) {
            Some(p) => by_pkg.entry(p).or_default().push(f.clone()),
            None => r.outside.push(f.clone()),
        }
    }
    for (dir, files) in &by_pkg {
        let pdir = repo.join(if dir == "." { "" } else { dir.as_str() });
        let exists = |f: &str| repo.join(f).exists();
        let rust = || rust_texts(&pdir);
        match test_scope(dir, files, &exists, &rust) {
            Ok(tests) => r.packages.push(Package {
                dir: dir.clone(),
                workspace: workspace_of(repo, dir),
                files: files.clone(),
                tests,
            }),
            Err(e) => {
                r.steps.push(failed("scope", e));
                return finish(r);
            }
        }
    }
    let logs = git(repo, &["rev-parse", "--absolute-git-dir"])
        .ok()
        .map(|g| PathBuf::from(g.trim()).join("push-gate"));
    let logs = logs.as_deref();
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<String>>();
    // fmt: once per workspace
    let workspaces: BTreeSet<String> = r.packages.iter().map(|p| p.workspace.clone()).collect();
    for ws in &workspaces {
        r.steps.push(cargo_step(
            o,
            logs,
            "fmt",
            ws,
            s(&["cargo", "fmt", "--all", "--", "--check"]),
            &|ok, text| {
                if ok {
                    (Outcome::Passed, "formatted".into())
                } else {
                    (Outcome::Failed, fmt_line(text))
                }
            },
        ));
    }
    for p in r.packages.clone() {
        let pdir = repo.join(if p.dir == "." { "" } else { p.dir.as_str() });
        let lock = pdir.join("Cargo.lock").is_file()
            || repo
                .join(if p.workspace == "." {
                    ""
                } else {
                    p.workspace.as_str()
                })
                .join("Cargo.lock")
                .is_file();
        let mut clippy = s(&["cargo", "clippy", "--all-targets"]);
        if lock {
            clippy.push("--locked".into());
        }
        clippy.extend(s(&["--", "-D", "warnings"]));
        r.steps.push(cargo_step(
            o,
            logs,
            "clippy",
            &p.dir,
            clippy,
            &|ok, text| {
                if ok {
                    (Outcome::Passed, "no warnings".into())
                } else {
                    (
                        Outcome::Failed,
                        error_line(text).unwrap_or_else(|| fmt_line(text)),
                    )
                }
            },
        ));
        let mut test = s(&["cargo", "test"]);
        if lock {
            test.push("--locked".into());
        }
        match &p.tests {
            TestScope::All { .. } => {}
            TestScope::Targets { names } => {
                for n in names {
                    test.push("--test".into());
                    test.push(n.clone());
                }
            }
            TestScope::None { .. } => continue,
        }
        let allow = o.allow_skipped;
        r.steps
            .push(cargo_step(o, logs, "test", &p.dir, test, &|ok, text| {
                judge_tests(ok, text, allow)
            }));
    }
    if o.pre_review {
        let t0 = Instant::now();
        let pr = crate::pre_review::review(repo, &base, Some("HEAD"));
        let (outcome, line) = if let Some(e) = pr.errors.first() {
            (
                Outcome::Failed,
                format!("pre-review could not read the diff: {e}"),
            )
        } else if let Some(f) = pr.findings.first() {
            (
                Outcome::Failed,
                format!(
                    "{} findings, the first: {}:{} [{}] {}",
                    pr.findings.len(),
                    f.file,
                    f.line,
                    f.kind,
                    f.why
                ),
            )
        } else {
            (
                Outcome::Passed,
                format!("0 findings in {} Rust files", pr.files),
            )
        };
        r.steps.push(Step {
            name: "pre-review".into(),
            dir: String::new(),
            command: format!("brighella pre-review --base {base} --head HEAD"),
            outcome,
            line,
            secs: t0.elapsed().as_secs_f64(),
            log: None,
        });
    }
    finish(r)
}

pub fn render(r: &Report) -> String {
    let short = |h: &str| h.chars().take(10).collect::<String>();
    let mut o = format!(
        "push-gate ({} … HEAD {}): {} files changed, {} Cargo packages\n",
        r.base,
        short(&r.head),
        r.files.len(),
        r.packages.len()
    );
    if !r.outside.is_empty() {
        o.push_str(&format!(
            "  in no Cargo package (nothing to build): {}\n",
            r.outside.join(", ")
        ));
    }
    for p in &r.packages {
        let t = match &p.tests {
            TestScope::All { why } => format!("all ({why})"),
            TestScope::Targets { names } => format!("only {}", names.join(", ")),
            TestScope::None { why } => format!("none ({why})"),
        };
        o.push_str(&format!("  package {} — tests: {t}\n", p.dir));
    }
    for s in &r.steps {
        let word = match s.outcome {
            Outcome::Passed => "ok    ",
            Outcome::Failed => "FAILED",
        };
        let place = if s.dir.is_empty() {
            String::new()
        } else {
            format!(" [{}]", s.dir)
        };
        let cmd = if s.command.is_empty() {
            s.name.clone()
        } else {
            s.command.clone()
        };
        o.push_str(&format!(
            "  {word} {cmd}{place} ({:.1} s): {}\n",
            s.secs, s.line
        ));
        if s.outcome == Outcome::Failed {
            if let Some(l) = &s.log {
                o.push_str(&format!("         log: {l}\n"));
            }
        }
    }
    o.push_str(&r.verdict);
    o.push('\n');
    if !r.ready {
        o.push_str("To push anyway, once: git push --no-verify\n");
    }
    o
}

// ---------------------------------------------------------------- hook

/// The text of the pre-push hook that runs `bin`.
pub fn hook_text(bin: &Path) -> String {
    let b = crate::util::shell_quote(&bin.display().to_string());
    format!(
        "#!/bin/sh\n{HOOK_MARK} (written by `brighella push-gate --install-hook`)\n\
# Skip it for one push: git push --no-verify\n\
if [ ! -x {b} ]; then\n  \
echo \"push-gate: \"{b}\" is gone: reinstall the hook, or git push --no-verify\" >&2\n  \
exit 1\nfi\n\
exec {b} push-gate --hook --repo \"$(git rev-parse --show-toplevel)\"\n"
    )
}

/// Writes the pre-push hook of `repo` (where `core.hooksPath` or the common
/// git folder says). A hook that is not ours stays unless `force`.
pub fn install_hook(repo: &Path, bin: &Path, force: bool) -> Result<PathBuf, String> {
    let dir = git(repo, &["rev-parse", "--git-path", "hooks"])?;
    let dir = PathBuf::from(dir.trim());
    let dir = if dir.is_absolute() {
        dir
    } else {
        repo.join(dir)
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join("pre-push");
    match std::fs::read_to_string(&path) {
        Ok(old) if !old.contains(HOOK_MARK) && !force => {
            return Err(format!(
                "{} is a hook of someone else: left as it is (--force replaces it)",
                path.display()
            ))
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    // through a side file and a rename: a half-written hook never runs
    let side = dir.join("pre-push.push-gate-new");
    std::fs::write(&side, hook_text(bin)).map_err(|e| format!("{}: {e}", side.display()))?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&side, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("{}: {e}", side.display()))?;
    std::fs::rename(&side, &path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// The refs git hands a pre-push hook on stdin: a ref that pushes a commit
/// other than `head` is a step that fails (the gate checked `head`'s tree).
/// Deletions are not pushes of a commit. `None` when nothing is pushed.
pub fn hook_refs(stdin: &str, head: &str) -> Option<Result<(), String>> {
    let mut any = false;
    for l in stdin.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        let [local_ref, local_sha, _, _] = f.as_slice() else {
            return Some(Err(format!("pre-push: a line git should not send: {l:?}")));
        };
        if local_sha.bytes().all(|b| b == b'0') {
            continue;
        }
        any = true;
        if *local_sha != head {
            return Some(Err(format!(
                "this push sends {local_ref} ({}), not HEAD: the gate checks HEAD's tree — check that branch out first, or git push --no-verify",
                &local_sha[..local_sha.len().min(10)]
            )));
        }
    }
    any.then_some(Ok(()))
}

pub fn main(args: &[String]) -> i32 {
    let mut o = Opts {
        repo: PathBuf::from("."),
        heavy_run: true,
        pre_review: true,
        ..Opts::default()
    };
    let (mut hook, mut install, mut force) = (false, false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repo" | "--base" => {
                let Some(v) = it.next() else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                if a == "--repo" {
                    o.repo = PathBuf::from(v);
                } else {
                    o.base = Some(v.clone());
                }
            }
            "--allow-dirty" => o.allow_dirty = true,
            "--allow-skipped" => o.allow_skipped = true,
            "--no-heavy-run" => o.heavy_run = false,
            "--no-pre-review" => o.pre_review = false,
            "--json" => o.json = true,
            "--hook" => hook = true,
            "--install-hook" => install = true,
            "--force" => force = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("brighella push-gate: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    o.repo = std::path::absolute(&o.repo).unwrap_or(o.repo);
    if install {
        let bin = match std::env::current_exe() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("brighella push-gate: where am I: {e}");
                return 1;
            }
        };
        return match install_hook(&o.repo, &bin, force) {
            Ok(p) => {
                println!(
                    "pre-push hook written: {}\nIt runs `{} push-gate` before every push; skip it once with git push --no-verify.",
                    p.display(),
                    bin.display()
                );
                0
            }
            Err(e) => {
                eprintln!("brighella push-gate: {e}");
                1
            }
        };
    }
    if hook {
        let mut stdin = String::new();
        if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut stdin) {
            eprintln!("brighella push-gate: the refs from git: {e}");
            return 1;
        }
        let head = match git(&o.repo, &["rev-parse", "HEAD"]) {
            Ok(h) => h.trim().to_string(),
            Err(e) => {
                eprintln!("brighella push-gate: {e}");
                return 1;
            }
        };
        match hook_refs(&stdin, &head) {
            None => return 0,
            Some(Err(e)) => {
                eprintln!("NOT READY TO PUSH: {e}");
                return 1;
            }
            Some(Ok(())) => {}
        }
    }
    let r = gate(&o);
    if o.json {
        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
    } else if hook {
        // git shows the hook's stderr; stdout may be lost
        eprint!("{}", render(&r));
    } else {
        print!("{}", render(&r));
    }
    if r.ready {
        0
    } else {
        1
    }
}
