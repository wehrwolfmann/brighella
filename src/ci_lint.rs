//! `brighella ci-lint [--repo DIR] [--no-actionlint] [--json]`: the GitHub
//! Actions workflows of a repository (`.github/workflows/*.yml`, `*.yaml`)
//! checked before they are pushed, not after a red run on GitHub.
//!
//! With `actionlint` on `PATH` (and no `--no-actionlint`) it is run on every
//! workflow and its verdict is the verdict. Without it Brighella checks the
//! minimum itself: the file has no tab characters (YAML forbids them in
//! indentation), it reads as YAML, it is a mapping with `on` and a `jobs`
//! mapping; every job either calls a reusable workflow (`uses`) or has
//! `runs-on` and a list of `steps`; every step has `run` or `uses` (not
//! both); every `needs` names a job of the file; every `${{` is closed by a
//! `}}`. The report always says which of the two checked, so a green line of
//! the own check is not taken for actionlint's.
//!
//! Exit codes: 0 — every workflow passed; 1 — no workflows to check or the
//! checker could not run; 2 — bad arguments; 3 — a workflow has a finding.

use std::path::{Path, PathBuf};
use std::process::Command;

use yaml_rust2::{Yaml, YamlLoader};

/// What one workflow file came to.
#[derive(Clone, Debug, PartialEq)]
pub struct FileReport {
    /// The path relative to the repository.
    pub file: String,
    /// The findings, each `line N: what` or just `what`; empty — it passed.
    pub findings: Vec<String>,
}

/// Who checked the workflows.
#[derive(Clone, Debug, PartialEq)]
pub enum Checker {
    /// actionlint, with its version line.
    Actionlint(PathBuf, String),
    /// Brighella's own minimal check.
    Own,
}

impl Checker {
    pub fn describe(&self) -> String {
        match self {
            Checker::Actionlint(p, v) => format!("actionlint {v} ({})", p.display()),
            Checker::Own => "Brighella's own minimal check (actionlint not used): tabs, YAML, \
                 on/jobs, runs-on+steps or uses per job, run or uses per step, needs, ${{ }}"
                .into(),
        }
    }
}

/// The workflow files of `repo`, sorted.
pub fn workflows(repo: &Path) -> Vec<PathBuf> {
    let dir = repo.join(".github").join("workflows");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && matches!(
                    p.extension().and_then(|e| e.to_str()),
                    Some("yml") | Some("yaml")
                )
        })
        .collect();
    files.sort();
    files
}

/// `actionlint` on `PATH`, if any.
pub fn find_actionlint() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join("actionlint"))
        .find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The 1-based line of byte offset `at` in `text`.
fn line_of(text: &str, at: usize) -> usize {
    text[..at].bytes().filter(|&b| b == b'\n').count() + 1
}

/// Every `${{` must be closed by `}}` before the next `${{`.
pub fn unclosed_expressions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = text[i..].find("${{") {
        let start = i + off;
        let body = start + 3;
        let next_open = text[body..].find("${{").map(|o| body + o);
        match text[body..].find("}}").map(|o| body + o) {
            Some(close) if next_open.is_none_or(|n| close < n) => i = close + 2,
            _ => {
                out.push(format!(
                    "line {}: `${{{{` is not closed by `}}}}`",
                    line_of(text, start)
                ));
                i = body;
            }
        }
    }
    out
}

fn key<'a>(h: &'a yaml_rust2::yaml::Hash, k: &str) -> Option<&'a Yaml> {
    h.get(&Yaml::String(k.to_string()))
}

/// A `run` or `uses` value that says something: a non-blank string. `- uses:`
/// with nothing after it reads as null, which GitHub refuses.
fn filled(y: &Yaml) -> bool {
    match y {
        Yaml::String(s) => !s.trim().is_empty(),
        Yaml::Integer(_) | Yaml::Real(_) | Yaml::Boolean(_) => true,
        _ => false,
    }
}

fn name_of(y: &Yaml) -> String {
    match y {
        Yaml::String(s) => s.clone(),
        Yaml::Integer(n) => n.to_string(),
        Yaml::Boolean(b) => b.to_string(),
        other => format!("{other:?}"),
    }
}

/// Brighella's own minimal check of one workflow's text.
pub fn check_text(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (n, l) in text.lines().enumerate() {
        if l.contains('\t') {
            out.push(format!(
                "line {}: a tab character (YAML allows spaces only)",
                n + 1
            ));
        }
    }
    out.extend(unclosed_expressions(text));
    // A tab makes the YAML unreadable as well: one finding per cause is enough.
    if out.iter().any(|f| f.contains("a tab character")) {
        return out;
    }
    let docs = match YamlLoader::load_from_str(text) {
        Ok(d) => d,
        Err(e) => {
            out.push(format!("line {}: not valid YAML: {e}", e.marker().line()));
            return out;
        }
    };
    let Some(Yaml::Hash(top)) = docs.first() else {
        out.push("the workflow is not a mapping".into());
        return out;
    };
    // YAML 1.1 readers take a bare `on` for `true`; yaml-rust2 (1.2) keeps it.
    if key(top, "on").is_none() && top.get(&Yaml::Boolean(true)).is_none() {
        out.push("no `on` (what starts the workflow)".into());
    }
    let jobs = match key(top, "jobs") {
        Some(Yaml::Hash(j)) if !j.is_empty() => j,
        Some(_) => {
            out.push("`jobs` is not a mapping of jobs".into());
            return out;
        }
        None => {
            out.push("no `jobs`".into());
            return out;
        }
    };
    let names: Vec<String> = jobs.keys().map(name_of).collect();
    for (jk, jv) in jobs {
        let job = name_of(jk);
        let Yaml::Hash(j) = jv else {
            out.push(format!("job {job}: not a mapping"));
            continue;
        };
        match key(j, "needs") {
            Some(Yaml::String(s)) if !names.contains(s) => out.push(format!(
                "job {job}: needs {s}, which is not a job of this file"
            )),
            Some(Yaml::Array(a)) => {
                for n in a.iter().map(name_of) {
                    if !names.contains(&n) {
                        out.push(format!(
                            "job {job}: needs {n}, which is not a job of this file"
                        ));
                    }
                }
            }
            _ => {}
        }
        if let Some(u) = key(j, "uses") {
            // a call of a reusable workflow: no runs-on, no steps
            if !filled(u) {
                out.push(format!("job {job}: has an empty `uses`"));
            }
            if key(j, "steps").is_some() {
                out.push(format!("job {job}: has both `uses` and `steps`"));
            }
            continue;
        }
        if key(j, "runs-on").is_none() {
            out.push(format!("job {job}: no `runs-on`"));
        }
        match key(j, "steps") {
            Some(Yaml::Array(steps)) if !steps.is_empty() => {
                for (i, s) in steps.iter().enumerate() {
                    let label = match s {
                        Yaml::Hash(h) => key(h, "name")
                            .map(|n| format!("step {} ({})", i + 1, name_of(n)))
                            .unwrap_or_else(|| format!("step {}", i + 1)),
                        _ => format!("step {}", i + 1),
                    };
                    let Yaml::Hash(h) = s else {
                        out.push(format!("job {job}: {label} is not a mapping"));
                        continue;
                    };
                    for k in ["run", "uses"] {
                        if key(h, k).is_some_and(|v| !filled(v)) {
                            out.push(format!("job {job}: {label} has an empty `{k}`"));
                        }
                    }
                    match (key(h, "run").is_some(), key(h, "uses").is_some()) {
                        (false, false) => {
                            out.push(format!("job {job}: {label} has neither `run` nor `uses`"))
                        }
                        (true, true) => {
                            out.push(format!("job {job}: {label} has both `run` and `uses`"))
                        }
                        _ => {}
                    }
                }
            }
            Some(_) => out.push(format!("job {job}: `steps` is not a non-empty list")),
            None => out.push(format!("job {job}: no `steps`")),
        }
    }
    out
}

/// Checks every workflow of `repo` with `actionlint` (when given) or the own
/// check. Err — actionlint could not be run at all.
pub fn lint(repo: &Path, actionlint: Option<&Path>) -> Result<(Checker, Vec<FileReport>), String> {
    let files = workflows(repo);
    let rel = |p: &Path| {
        p.strip_prefix(repo)
            .unwrap_or(p)
            .to_string_lossy()
            .into_owned()
    };
    if let Some(al) = actionlint {
        let version = Command::new(al)
            .arg("-version")
            .output()
            .map_err(|e| format!("{}: {e}", al.display()))?;
        let version = String::from_utf8_lossy(&version.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        let mut reports = Vec::new();
        for f in &files {
            let o = Command::new(al)
                .args(["-no-color", "-oneline"])
                .arg(rel(f))
                .current_dir(repo)
                .output()
                .map_err(|e| format!("{}: {e}", al.display()))?;
            let text = String::from_utf8_lossy(&o.stdout).into_owned()
                + &String::from_utf8_lossy(&o.stderr);
            let mut findings: Vec<String> = text
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(str::to_string)
                .collect();
            if !o.status.success() && findings.is_empty() {
                findings.push(format!("actionlint exited with {}", o.status));
            }
            if o.status.success() {
                findings.clear();
            }
            reports.push(FileReport {
                file: rel(f),
                findings,
            });
        }
        return Ok((Checker::Actionlint(al.to_path_buf(), version), reports));
    }
    let reports = files
        .iter()
        .map(|f| FileReport {
            file: rel(f),
            findings: match std::fs::read_to_string(f) {
                Ok(t) => check_text(&t),
                Err(e) => vec![format!("cannot read: {e}")],
            },
        })
        .collect();
    Ok((Checker::Own, reports))
}

const USAGE: &str = "usage: brighella ci-lint [--repo DIR] [--no-actionlint] [--json]";

pub fn main(args: &[String]) -> i32 {
    let mut repo = PathBuf::from(".");
    let mut no_actionlint = false;
    let mut json = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repo" => match it.next() {
                Some(v) => repo = crate::j2me::expand(v),
                None => {
                    eprintln!("ci-lint: --repo needs a value\n{USAGE}");
                    return 2;
                }
            },
            "--no-actionlint" => no_actionlint = true,
            "--json" => json = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("ci-lint: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    let al = if no_actionlint {
        None
    } else {
        find_actionlint()
    };
    let (checker, reports) = match lint(&repo, al.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("ci-lint: {e}");
            return 1;
        }
    };
    let bad = reports.iter().filter(|r| !r.findings.is_empty()).count();
    let code = if reports.is_empty() {
        1
    } else if bad > 0 {
        3
    } else {
        0
    };
    if json {
        let v = serde_json::json!({
            "checker": checker.describe(),
            "actionlint": matches!(checker, Checker::Actionlint(..)),
            "files": reports.iter().map(|r| serde_json::json!({
                "file": r.file, "findings": r.findings,
            })).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return code;
    }
    println!("checked with: {}", checker.describe());
    if reports.is_empty() {
        println!(
            "no workflows in {}",
            repo.join(".github/workflows").display()
        );
    }
    for r in &reports {
        if r.findings.is_empty() {
            println!("OK      {}", r.file);
        } else {
            println!("FAILED  {}", r.file);
            for f in &r.findings {
                println!("        {f}");
            }
        }
    }
    if !reports.is_empty() {
        println!("{} workflow(s), {bad} with findings", reports.len());
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"name: CI
on:
  push:
  pull_request:
concurrency:
  group: ci-${{ github.ref }}
jobs:
  fmt:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: fmt
        run: cargo fmt --check
  test:
    needs: [fmt]
    runs-on: ubuntu-latest
    steps:
      - run: |
          cargo test
          echo ${{ matrix.x }}
  call:
    uses: ./.github/workflows/other.yml
"#;

    #[test]
    fn a_good_workflow_passes() {
        assert_eq!(check_text(GOOD), Vec::<String>::new());
    }

    #[test]
    fn a_broken_workflow_is_caught() {
        let no_runs_on = GOOD.replace(
            "    runs-on: ubuntu-latest\n    steps:\n      - uses",
            "    steps:\n      - uses",
        );
        let f = check_text(&no_runs_on);
        assert_eq!(f, ["job fmt: no `runs-on`"]);

        let no_run = GOOD.replace("        run: cargo fmt --check\n", "        shell: bash\n");
        assert_eq!(
            check_text(&no_run),
            ["job fmt: step 2 (fmt) has neither `run` nor `uses`"]
        );

        let tab = GOOD.replace("  test:\n", "\ttest:\n");
        let f = check_text(&tab);
        assert_eq!(f.len(), 1);
        assert!(f[0].starts_with("line 14: a tab"), "{f:?}");

        let open = GOOD.replace("${{ github.ref }}", "${{ github.ref ");
        let f = check_text(&open);
        assert!(
            f.iter()
                .any(|x| x.starts_with("line 6: `${{` is not closed")),
            "{f:?}"
        );

        let bad_yaml = GOOD.replace("    needs: [fmt]\n", "    needs: [fmt\n");
        let f = check_text(&bad_yaml);
        assert!(f[0].contains("not valid YAML"), "{f:?}");

        let needs = GOOD.replace("needs: [fmt]", "needs: [format]");
        assert_eq!(
            check_text(&needs),
            ["job test: needs format, which is not a job of this file"]
        );

        assert_eq!(check_text("name: x\non: push\n"), ["no `jobs`"]);
        let no_steps = "on: push\njobs:\n  a:\n    runs-on: x\n";
        assert_eq!(check_text(no_steps), ["job a: no `steps`"]);
    }

    #[test]
    fn an_empty_run_or_uses_is_caught() {
        let empty_uses = GOOD.replace("      - uses: actions/checkout@v4\n", "      - uses:\n");
        assert_eq!(
            check_text(&empty_uses),
            ["job fmt: step 1 has an empty `uses`"]
        );
        let blank_run = GOOD.replace("        run: cargo fmt --check\n", "        run: \"  \"\n");
        assert_eq!(
            check_text(&blank_run),
            ["job fmt: step 2 (fmt) has an empty `run`"]
        );
        let null_run = GOOD.replace("        run: cargo fmt --check\n", "        run:\n");
        assert_eq!(
            check_text(&null_run),
            ["job fmt: step 2 (fmt) has an empty `run`"]
        );
        let empty_call = GOOD.replace(
            "    uses: ./.github/workflows/other.yml\n",
            "    uses: \"\"\n",
        );
        assert_eq!(check_text(&empty_call), ["job call: has an empty `uses`"]);
        // a number or a word YAML reads as such is still something to run
        let number = GOOD.replace("run: cargo fmt --check", "run: 42");
        assert_eq!(check_text(&number), Vec::<String>::new());
        let word = GOOD.replace("run: cargo fmt --check", "run: true");
        assert_eq!(check_text(&word), Vec::<String>::new());
    }

    fn repo(name: &str) -> PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("ci-lint-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".github/workflows")).unwrap();
        d
    }

    #[test]
    fn lint_reads_every_workflow_and_says_who_checked() {
        let d = repo("own");
        std::fs::write(d.join(".github/workflows/ci.yml"), GOOD).unwrap();
        std::fs::write(
            d.join(".github/workflows/bad.yaml"),
            "on: push\njobs:\n  a:\n    steps:\n      - run: x\n",
        )
        .unwrap();
        std::fs::write(d.join(".github/workflows/notes.txt"), "not a workflow").unwrap();
        let (who, r) = lint(&d, None).unwrap();
        assert_eq!(who, Checker::Own);
        assert!(who.describe().contains("actionlint not used"));
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].file, ".github/workflows/bad.yaml");
        assert_eq!(r[0].findings, ["job a: no `runs-on`"]);
        assert!(r[1].findings.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn actionlint_decides_when_it_is_there() {
        let d = repo("al");
        std::fs::write(d.join(".github/workflows/ci.yml"), GOOD).unwrap();
        std::fs::write(d.join(".github/workflows/x.yml"), GOOD).unwrap();
        let fake = d.join("actionlint");
        crate::test_support::write_script(
            &fake,
            "#!/bin/sh\n[ \"$1\" = -version ] && { echo 1.7.7; exit 0; }\n\
             case \"$3\" in *x.yml) echo \"$3:1:1: something [syntax-check]\"; exit 1;; esac\nexit 0\n",
        );
        let (who, r) = lint(&d, Some(&fake)).unwrap();
        assert!(
            matches!(&who, Checker::Actionlint(_, v) if v == "1.7.7"),
            "{who:?}"
        );
        assert!(r[0].findings.is_empty());
        assert_eq!(
            r[1].findings,
            [".github/workflows/x.yml:1:1: something [syntax-check]"]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn brighellas_own_workflows_pass() {
        let (_, r) = lint(Path::new(env!("CARGO_MANIFEST_DIR")), None).unwrap();
        assert!(!r.is_empty());
        for f in r {
            assert!(f.findings.is_empty(), "{}: {:?}", f.file, f.findings);
        }
    }
}
