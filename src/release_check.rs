//! `brighella release-check --config FILE` — everything to check before a
//! release (or right after tagging it), one command for every project.
//!
//! The config (TOML, see `docs/release-check.md` and
//! `docs/release-check.arlecchino.example.toml`) names the repository, the
//! version and the project's own commands; the steps are:
//!
//! * `tree` — the working tree is clean, the branch is the one named, it is
//!   neither ahead of nor behind its remote branch (as of the last fetch;
//!   `fetch = true` fetches first) and every local branch the config lists
//!   in `must_merge` (globs allowed) is merged into it;
//! * `versions` — the version is the same in every `Cargo.toml` of the
//!   workspace (or the published crates, or the files listed), in the
//!   PKGBUILD's `pkgver` and the newest `<release version=…>` of each
//!   metainfo, if the config names them; a conflict names each file;
//! * `changelog` — CHANGELOG has a section of this version with a date and
//!   without "Unreleased" in its heading, and no entries are left in an
//!   "Unreleased" section above it;
//! * `tag` — the tag (`v{version}`) does not exist yet, here nor on the
//!   remote; with `--after` it exists, is annotated and its signature checks
//!   (`git tag -v`), here and on the remote;
//! * `merge-sanity` — `brighella merge-sanity` over the repository, when
//!   this brighella has the subcommand (skipped with the reason otherwise);
//! * each `[[step]]` of the config — a command of the project (`cargo fmt
//!   --check`, clippy, the tests, `cargo brighella`, a package build…) run
//!   through `sh -c` in the build queue (`heavy-run`), with a time limit,
//!   its output in a log file; OK when it exits 0.
//!
//! In the end one table and the exit code: 0 when nothing FAILED, 1 when
//! something did, 2 for a bad config or arguments. `--dry-run` shows the
//! plan and runs nothing; `--only STEP` (repeatable, or comma-separated) runs
//! only those steps. The repository is only read: no step but the project's
//! own commands writes anything, and logs go outside it.

use crate::package_watch::{parse_duration, run_command};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub project: Project,
    #[serde(default)]
    pub versions: Versions,
    #[serde(default)]
    pub merge_sanity: MergeSanity,
    #[serde(default, rename = "step")]
    pub steps: Vec<StepCfg>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub name: String,
    /// The repository (`~/` allowed).
    pub repo: String,
    /// The version being released, `X.Y.Z` (`--version` overrides it).
    pub version: String,
    /// The branch the release is made from (default: not checked).
    pub branch: Option<String>,
    /// The remote the branch and the tag must be on (default `origin`;
    /// `""` checks neither).
    pub remote: Option<String>,
    /// `git fetch` the remote first (default false: as of the last fetch).
    #[serde(default)]
    pub fetch: bool,
    /// The tag's name, `{version}` replaced (default `v{version}`).
    pub tag: Option<String>,
    /// `before` (default) or `after` the tag (`--after`).
    pub stage: Option<String>,
    /// Local branches (globs: `feat/*`) that must be merged into `branch`.
    #[serde(default)]
    pub must_merge: Vec<String>,
    /// Untracked files do not make the tree dirty (default false).
    #[serde(default)]
    pub allow_untracked: bool,
    /// Where the logs of the steps go (default
    /// `~/build/release-check/<name>-<version>`).
    pub log_dir: Option<String>,
    /// The build queue, split at blanks (default `heavy-run`; `""` runs the
    /// commands directly).
    pub heavy_run: Option<String>,
    /// The time limit of a step without its own (default 30m).
    pub timeout: Option<toml::Value>,
}

/// Which `Cargo.toml` files carry the version.
#[derive(Debug, Deserialize, Clone)]
#[serde(untagged)]
pub enum CargoSel {
    /// `workspace` (the root and every member), `published` (the same
    /// without the crates with `publish = false`), `root`, or `none`.
    Mode(String),
    /// These manifests, relative to the repository.
    Files(Vec<String>),
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Versions {
    /// Default `workspace` when the repository has a `Cargo.toml`.
    pub cargo: Option<CargoSel>,
    /// Default `CHANGELOG.md` when there is one.
    pub changelog: Option<String>,
    pub pkgbuild: Option<String>,
    #[serde(default)]
    pub metainfo: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeSanity {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// `--since REV` of merge-sanity (only the files changed since REV).
    pub since: Option<String>,
}

impl Default for MergeSanity {
    fn default() -> Self {
        MergeSanity {
            enabled: true,
            since: None,
        }
    }
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct StepCfg {
    pub name: String,
    /// A shell command (`sh -c`).
    pub run: String,
    /// Its directory, relative to the repository (default the repository).
    pub dir: Option<String>,
    pub timeout: Option<toml::Value>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Through the build queue (default true).
    #[serde(default = "yes")]
    pub heavy: bool,
}

/// The names of the built-in steps, in their order.
pub const BUILTIN: &[&str] = &["tree", "versions", "changelog", "tag", "merge-sanity"];

/// Names no step may take: the row that ends a run with commands.
const RESERVED: &[&str] = &["tree-after"];

pub fn parse_config(text: &str) -> Result<Config, String> {
    let c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut seen: Vec<&str> = BUILTIN.to_vec();
    for s in &c.steps {
        if s.name.trim().is_empty() || s.name.contains(['/', ' ']) {
            return Err(format!(
                "step name {:?}: a word without '/' or blanks",
                s.name
            ));
        }
        if RESERVED.contains(&s.name.as_str()) {
            return Err(format!("step name {:?} is reserved", s.name));
        }
        if seen.contains(&s.name.as_str()) {
            return Err(format!(
                "step name {:?} used twice (or a built-in step)",
                s.name
            ));
        }
        seen.push(&s.name);
        if let Some(t) = &s.timeout {
            parse_duration(t).map_err(|e| format!("step {}: {e}", s.name))?;
        }
    }
    if let Some(t) = &c.project.timeout {
        parse_duration(t)?;
    }
    if let Some(s) = &c.project.stage {
        if s != "before" && s != "after" {
            return Err(format!("stage {s:?}: before or after"));
        }
    }
    if let Some(CargoSel::Mode(m)) = &c.versions.cargo {
        if !matches!(m.as_str(), "workspace" | "published" | "root" | "none") {
            return Err(format!(
                "versions.cargo {m:?}: workspace, published, root, none or a list of files"
            ));
        }
    }
    Ok(c)
}

pub fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(p),
    }
}

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Ok,
    Failed,
    Skipped,
    Plan,
}

impl Status {
    pub fn word(self) -> &'static str {
        match self {
            Status::Ok => "OK",
            Status::Failed => "FAILED",
            Status::Skipped => "SKIPPED",
            Status::Plan => "PLAN",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub step: String,
    pub status: Status,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    pub secs: f64,
}

fn row(step: &str, status: Status, detail: impl Into<String>) -> Row {
    Row {
        step: step.to_string(),
        status,
        detail: detail.into(),
        log: None,
        secs: 0.0,
    }
}

/// OK when `problems` is empty (with `fine` as the detail), else FAILED.
fn verdict(step: &str, problems: Vec<String>, fine: String) -> Row {
    if problems.is_empty() {
        row(step, Status::Ok, fine)
    } else {
        row(step, Status::Failed, problems.join("; "))
    }
}

// ---------------------------------------------------------------------------
// git
// ---------------------------------------------------------------------------

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(format!(
            "git {}: {}",
            args.join(" "),
            err.lines().last().unwrap_or("failed").trim()
        ))
    }
}

/// The branch checked out in `repo`: Ok(None) — a detached HEAD
/// (`symbolic-ref -q` exits 1 and says nothing); Err — git failed, which is
/// not a detached HEAD.
fn current_branch(repo: &Path) -> Result<Option<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["symbolic-ref", "--short", "-q", "HEAD"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("git: {e}"))?;
    let err = String::from_utf8_lossy(&out.stderr);
    match out.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        )),
        Some(1) if err.trim().is_empty() => Ok(None),
        _ => Err(format!(
            "git symbolic-ref HEAD: {}",
            err.lines().last().unwrap_or("failed").trim()
        )),
    }
}

/// Whether `pattern` (with `*` for any run of characters) matches `name`.
pub fn glob(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let mut rest = name;
    for (i, p) in parts.iter().enumerate() {
        if i == 0 {
            match rest.strip_prefix(p) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(p);
        } else {
            match rest.find(p) {
                Some(at) => rest = &rest[at + p.len()..],
                None => return false,
            }
        }
    }
    true
}

fn first_few(items: &[String]) -> String {
    let mut s = items.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
    if items.len() > 4 {
        s.push_str(&format!(" … (+{})", items.len() - 4));
    }
    s
}

pub struct Plan {
    pub name: String,
    pub repo: PathBuf,
    pub version: String,
    pub branch: Option<String>,
    pub remote: Option<String>,
    pub fetch: bool,
    pub tag: String,
    pub after: bool,
    pub must_merge: Vec<String>,
    pub allow_untracked: bool,
    pub log_dir: PathBuf,
    pub heavy: Vec<String>,
    pub timeout: Duration,
    pub versions: Versions,
    pub merge_sanity: MergeSanity,
    pub steps: Vec<StepCfg>,
}

impl Plan {
    pub fn new(c: Config, version: Option<String>, after: bool) -> Plan {
        let p = c.project;
        let version = version.unwrap_or(p.version);
        let remote = match p.remote.as_deref() {
            None => Some("origin".to_string()),
            Some("") => None,
            Some(r) => Some(r.to_string()),
        };
        let log_dir = expand(&p.log_dir.unwrap_or_else(|| {
            format!(
                "~/build/release-check/{}-{version}",
                p.name.to_lowercase().replace(' ', "-")
            )
        }));
        Plan {
            repo: expand(&p.repo),
            tag: p
                .tag
                .unwrap_or_else(|| "v{version}".into())
                .replace("{version}", &version),
            after: after || p.stage.as_deref() == Some("after"),
            heavy: p
                .heavy_run
                .unwrap_or_else(|| "heavy-run".into())
                .split_whitespace()
                .map(String::from)
                .collect(),
            timeout: p
                .timeout
                .as_ref()
                .and_then(|t| parse_duration(t).ok())
                .unwrap_or(Duration::from_secs(1800)),
            name: p.name,
            version,
            branch: p.branch,
            remote,
            fetch: p.fetch,
            must_merge: p.must_merge,
            allow_untracked: p.allow_untracked,
            log_dir,
            versions: c.versions,
            merge_sanity: c.merge_sanity,
            steps: c.steps,
        }
    }

    /// Every step name, in the order they run.
    pub fn names(&self) -> Vec<String> {
        BUILTIN
            .iter()
            .map(|s| s.to_string())
            .chain(self.steps.iter().map(|s| s.name.clone()))
            .collect()
    }

    fn remote_branch(&self) -> Option<String> {
        Some(format!(
            "{}/{}",
            self.remote.as_ref()?,
            self.branch.as_ref()?
        ))
    }
}

// ---------------------------------------------------------------------------
// tree
// ---------------------------------------------------------------------------

pub fn check_tree(p: &Plan) -> Row {
    let r = &p.repo;
    let mut problems = Vec::new();
    let mut fine = Vec::new();
    if p.fetch {
        if let Some(remote) = &p.remote {
            if let Err(e) = git(r, &["fetch", "-q", remote]) {
                problems.push(e);
            }
        }
    }
    match (&p.branch, current_branch(r)) {
        (None, _) => {}
        (Some(_), Err(e)) => problems.push(e),
        (Some(b), Ok(Some(current))) if current == *b => fine.push(format!("on {b}")),
        (Some(b), Ok(current)) => problems.push(format!(
            "on {}, not {b}",
            current.as_deref().unwrap_or("a detached HEAD")
        )),
    }
    match git(r, &["status", "--porcelain=v1", "--untracked-files=normal"]) {
        Err(e) => problems.push(e),
        Ok(out) => {
            let (untracked, changed): (Vec<&str>, Vec<&str>) = out
                .lines()
                .filter(|l| l.len() > 3)
                .partition(|l| l.starts_with("??"));
            let names = |v: &[&str]| v.iter().map(|l| l[3..].to_string()).collect::<Vec<_>>();
            if !changed.is_empty() {
                problems.push(format!(
                    "{} changed file(s): {}",
                    changed.len(),
                    first_few(&names(&changed))
                ));
            }
            if !untracked.is_empty() && !p.allow_untracked {
                problems.push(format!(
                    "{} untracked: {}",
                    untracked.len(),
                    first_few(&names(&untracked))
                ));
            }
            if changed.is_empty() && (untracked.is_empty() || p.allow_untracked) {
                fine.push("clean".into());
            }
        }
    }
    if let (Some(b), Some(rb)) = (&p.branch, p.remote_branch()) {
        let spec = format!("{b}...{rb}");
        match git(r, &["rev-list", "--left-right", "--count", &spec]) {
            Err(_) => problems.push(format!("no {rb} to compare {b} with")),
            Ok(out) => {
                let mut n = out
                    .split_whitespace()
                    .map(|x| x.parse::<u64>().unwrap_or(0));
                let (ahead, behind) = (n.next().unwrap_or(0), n.next().unwrap_or(0));
                let when = if p.fetch {
                    ""
                } else {
                    " (as of the last fetch)"
                };
                if ahead > 0 {
                    problems.push(format!("{ahead} commit(s) of {b} not on {rb}{when}"));
                }
                if behind > 0 {
                    problems.push(format!("{b} is {behind} commit(s) behind {rb}{when}"));
                }
                if ahead == 0 && behind == 0 {
                    fine.push(format!("= {rb}"));
                }
            }
        }
    }
    if !p.must_merge.is_empty() {
        let into = p.branch.clone().unwrap_or_else(|| "HEAD".into());
        let locals = match git(
            r,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads/"],
        ) {
            Ok(l) => l,
            Err(e) => {
                problems.push(e);
                String::new()
            }
        };
        let locals: Vec<&str> = locals.lines().collect();
        let mut unmerged = Vec::new();
        for pat in &p.must_merge {
            let hits: Vec<&&str> = locals.iter().filter(|l| glob(pat, l)).collect();
            if hits.is_empty() && !pat.contains('*') {
                problems.push(format!("no branch {pat}"));
            }
            for h in hits {
                if **h == into {
                    continue;
                }
                // 0: merged, 1: not merged, anything else: git could not tell.
                match Command::new("git")
                    .arg("-C")
                    .arg(r)
                    .args(["merge-base", "--is-ancestor", h, &into])
                    .status()
                    .map(|s| s.code())
                {
                    Ok(Some(0)) => {}
                    Ok(Some(1)) => unmerged.push(h.to_string()),
                    Ok(c) => problems.push(format!(
                        "git merge-base --is-ancestor {h} {into}: exit {}",
                        c.map(|c| c.to_string())
                            .unwrap_or_else(|| "by a signal".into())
                    )),
                    Err(e) => problems.push(format!("git: {e}")),
                }
            }
        }
        if !unmerged.is_empty() {
            problems.push(format!(
                "{} branch(es) not merged into {into}: {}",
                unmerged.len(),
                first_few(&unmerged)
            ));
        } else if !problems.iter().any(|p| p.contains("merge-base")) {
            fine.push("must_merge merged".into());
        }
    }
    verdict("tree", problems, fine.join(", "))
}

// ---------------------------------------------------------------------------
// versions
// ---------------------------------------------------------------------------

/// One place a version is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub file: String,
    /// What carries it (a crate's name, `pkgver`, `<release>`).
    pub what: String,
    pub version: Option<String>,
}

fn read(repo: &Path, rel: &str) -> Result<String, String> {
    std::fs::read_to_string(repo.join(rel)).map_err(|e| format!("{rel}: {e}"))
}

/// The members of a workspace (`members`, `dir/*` expanded), relative.
fn members(repo: &Path, ws: &toml::Table) -> Vec<String> {
    let mut out = Vec::new();
    let list = ws
        .get("members")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default();
    let exclude: Vec<String> = ws
        .get("exclude")
        .and_then(|m| m.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    for m in list.iter().filter_map(|v| v.as_str()) {
        if let Some(dir) = m.strip_suffix("/*") {
            let mut found: Vec<String> = std::fs::read_dir(repo.join(dir))
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.path().join("Cargo.toml").is_file())
                .map(|e| format!("{dir}/{}", e.file_name().to_string_lossy()))
                .collect();
            found.sort();
            out.extend(found);
        } else {
            out.push(m.trim_end_matches('/').to_string());
        }
    }
    out.retain(|m| !exclude.contains(m));
    out
}

/// The version of every chosen `Cargo.toml`.
pub fn cargo_versions(repo: &Path, sel: &CargoSel) -> Result<Vec<Found>, String> {
    let root_text = read(repo, "Cargo.toml")?;
    let root: toml::Table = root_text.parse().map_err(|e| format!("Cargo.toml: {e}"))?;
    let ws_version = root
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let (files, published_only): (Vec<String>, bool) = match sel {
        CargoSel::Files(f) => (f.clone(), false),
        CargoSel::Mode(m) if m == "none" => return Ok(Vec::new()),
        CargoSel::Mode(m) if m == "root" => (vec!["Cargo.toml".into()], false),
        CargoSel::Mode(m) => {
            let mut f = Vec::new();
            if root.contains_key("package") {
                f.push("Cargo.toml".to_string());
            }
            if let Some(ws) = root.get("workspace").and_then(|w| w.as_table()) {
                for m in members(repo, ws) {
                    let path = if m == "." {
                        "Cargo.toml".to_string()
                    } else {
                        format!("{m}/Cargo.toml")
                    };
                    if !f.contains(&path) {
                        f.push(path);
                    }
                }
            }
            (f, m == "published")
        }
    };
    let mut out = Vec::new();
    for file in files {
        let t: toml::Table = read(repo, &file)?
            .parse()
            .map_err(|e| format!("{file}: {e}"))?;
        let Some(pkg) = t.get("package") else {
            continue;
        };
        if published_only && pkg.get("publish").and_then(|v| v.as_bool()) == Some(false) {
            continue;
        }
        let name = pkg
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("?")
            .to_string();
        let version = match pkg.get("version") {
            Some(toml::Value::String(s)) => Some(s.clone()),
            Some(toml::Value::Table(w))
                if w.get("workspace").and_then(|v| v.as_bool()) == Some(true) =>
            {
                ws_version.clone()
            }
            // Cargo's default when none is written.
            None => Some("0.0.0".into()),
            _ => None,
        };
        out.push(Found {
            file,
            what: name,
            version,
        });
    }
    Ok(out)
}

/// `pkgver=` of a PKGBUILD, quotes removed.
pub fn pkgbuild_version(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let v = l.trim().strip_prefix("pkgver=")?;
        Some(v.trim().trim_matches(['"', '\'']).to_string())
    })
}

/// The version of the first (newest) `<release>` of a metainfo file.
pub fn metainfo_version(text: &str) -> Option<String> {
    // `<release` followed by blank space (a newline too), not `<releases>`
    let at = text
        .match_indices("<release")
        .map(|(i, _)| i)
        .find(|&i| text[i + 8..].starts_with(char::is_whitespace))?;
    let tag = &text[at + 8..at + text[at..].find('>')?];
    xml_attr(tag, "version")
}

/// The value of the attribute `name` among the attributes of a tag: blank
/// space allowed around `=`, single or double quotes.
fn xml_attr(attrs: &str, name: &str) -> Option<String> {
    let mut rest = attrs;
    loop {
        rest = rest.trim_start();
        let key_end = rest.find(|c: char| c == '=' || c.is_whitespace())?;
        let key = &rest[..key_end];
        let after = rest[key_end..].trim_start().strip_prefix('=')?.trim_start();
        let q = after.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let body = &after[1..];
        let end = body.find(q)?;
        if key == name {
            return Some(body[..end].to_string());
        }
        rest = &body[end + 1..];
    }
}

pub fn collect_versions(p: &Plan) -> (Vec<Found>, Vec<String>) {
    let mut found = Vec::new();
    let mut errors = Vec::new();
    let sel = match &p.versions.cargo {
        Some(s) => Some(s.clone()),
        None if p.repo.join("Cargo.toml").is_file() => Some(CargoSel::Mode("workspace".into())),
        None => None,
    };
    if let Some(sel) = sel {
        match cargo_versions(&p.repo, &sel) {
            Ok(f) => found.extend(f),
            Err(e) => errors.push(e),
        }
    }
    if let Some(pb) = &p.versions.pkgbuild {
        match read(&p.repo, pb) {
            Ok(t) => found.push(Found {
                file: pb.clone(),
                what: "pkgver".into(),
                version: pkgbuild_version(&t),
            }),
            Err(e) => errors.push(e),
        }
    }
    for m in &p.versions.metainfo {
        match read(&p.repo, m) {
            Ok(t) => found.push(Found {
                file: m.clone(),
                what: "<release>".into(),
                version: metainfo_version(&t),
            }),
            Err(e) => errors.push(e),
        }
    }
    (found, errors)
}

pub fn versions_row(version: &str, found: &[Found], errors: Vec<String>) -> Row {
    let mut problems = errors;
    let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in found {
        let v = f.version.clone().unwrap_or_else(|| "no version".into());
        let who = if f.what == "pkgver" || f.what == "<release>" {
            f.file.clone()
        } else {
            format!("{} ({})", f.file, f.what)
        };
        by.entry(v).or_default().push(who);
    }
    for (v, who) in &by {
        if v != version {
            problems.push(format!("{v} in {}", who.join(", ")));
        }
    }
    if found.is_empty() && problems.is_empty() {
        return row(
            "versions",
            Status::Skipped,
            "nothing to compare (no Cargo.toml, pkgbuild or metainfo)",
        );
    }
    if !problems.is_empty() {
        problems.insert(0, format!("expected {version}"));
        return row("versions", Status::Failed, problems.join("; "));
    }
    row(
        "versions",
        Status::Ok,
        format!(
            "{version} in {}",
            found
                .iter()
                .map(|f| f.file.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )
}

// ---------------------------------------------------------------------------
// changelog
// ---------------------------------------------------------------------------

/// Whether `line` names `version` as a whole (`2.1.0`, `[2.1.0]`, `v2.1.0`,
/// not `12.1.0` nor `2.1.01`).
fn names_version(line: &str, version: &str) -> bool {
    let mut from = 0;
    while let Some(at) = line[from..].find(version) {
        let s = from + at;
        let e = s + version.len();
        let before = line[..s].chars().next_back();
        let after = line[e..].chars().next();
        let ok_before = !matches!(before, Some(c) if c.is_ascii_digit() || c == '.');
        let ok_after = match after {
            Some(c) if c.is_ascii_digit() => false,
            Some('.') => !line[e + 1..].starts_with(|c: char| c.is_ascii_digit()),
            Some('-') => !line[e + 1..].starts_with(|c: char| c.is_ascii_alphanumeric()),
            _ => true,
        };
        if ok_before && ok_after {
            return true;
        }
        from = e;
    }
    false
}

fn has_date(line: &str) -> bool {
    let b = line.as_bytes();
    (0..b.len().saturating_sub(9)).any(|i| {
        let w = &b[i..i + 10];
        w[..4].iter().all(u8::is_ascii_digit)
            && w[4] == b'-'
            && w[5..7].iter().all(u8::is_ascii_digit)
            && w[7] == b'-'
            && w[8..10].iter().all(u8::is_ascii_digit)
    })
}

/// The CHANGELOG's verdict on `version`: `Ok` with the heading, `Err` with
/// every problem.
pub fn changelog_check(text: &str, version: &str) -> Result<String, Vec<String>> {
    // Headings of level 2 or deeper, outside code fences.
    let mut heads: Vec<(usize, &str)> = Vec::new();
    let mut fence = false;
    let lines: Vec<&str> = text.lines().collect();
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim_start();
        if t.starts_with("```") {
            fence = !fence;
            continue;
        }
        if !fence && t.starts_with("## ") {
            heads.push((i, t));
        }
    }
    let mine = heads.iter().position(|(_, h)| names_version(h, version));
    let all_mine = heads
        .iter()
        .filter(|(_, h)| names_version(h, version))
        .count();
    let unreleased = heads
        .iter()
        .position(|(_, h)| h.to_lowercase().contains("unreleased"));
    // The entries (non-blank lines) between a heading and the next one.
    let entries = |k: usize| {
        let start = heads[k].0 + 1;
        let end = heads.get(k + 1).map(|h| h.0).unwrap_or(lines.len());
        lines[start..end]
            .iter()
            .filter(|l| l.starts_with(['-', '*']))
            .count()
    };
    let mut problems = Vec::new();
    match mine {
        None => {
            problems.push(format!("no section {version}"));
            if let Some(u) = unreleased {
                let n = entries(u);
                if n > 0 {
                    problems.push(format!(
                        "{n} entries under {:?} (line {}) wait for a heading of {version} with a date",
                        heads[u].1,
                        heads[u].0 + 1
                    ));
                }
            }
        }
        Some(k) => {
            let h = heads[k].1;
            if all_mine > 1 {
                problems.push(format!("{all_mine} headings name {version}"));
            }
            if h.to_lowercase().contains("unreleased") {
                problems.push(format!("{h:?} still says Unreleased"));
            }
            if !has_date(h) {
                problems.push(format!("{h:?} has no date (YYYY-MM-DD)"));
            }
            for u in (0..k).filter(|&u| heads[u].1.to_lowercase().contains("unreleased")) {
                let n = entries(u);
                if n > 0 {
                    problems.push(format!(
                        "{n} entries left under {:?} above {version}",
                        heads[u].1
                    ));
                }
            }
            if problems.is_empty() {
                return Ok(format!("{h} (line {})", heads[k].0 + 1));
            }
        }
    }
    Err(problems)
}

pub fn check_changelog(p: &Plan) -> Row {
    let file = match &p.versions.changelog {
        Some(f) => f.clone(),
        None if p.repo.join("CHANGELOG.md").is_file() => "CHANGELOG.md".into(),
        None => {
            return row(
                "changelog",
                Status::Skipped,
                "no CHANGELOG.md and none configured",
            )
        }
    };
    match read(&p.repo, &file) {
        Err(e) => row("changelog", Status::Failed, e),
        Ok(t) => match changelog_check(&t, &p.version) {
            Ok(h) => row("changelog", Status::Ok, format!("{file}: {h}")),
            Err(pr) => row(
                "changelog",
                Status::Failed,
                format!("{file}: {}", pr.join("; ")),
            ),
        },
    }
}

// ---------------------------------------------------------------------------
// tag
// ---------------------------------------------------------------------------

/// A tag as `git ls-remote` shows it: the object the ref names and, for an
/// annotated tag, the commit it peels to (`^{}`).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RemoteTag {
    pub object: Option<String>,
    pub peeled: Option<String>,
}

/// The lines of `git ls-remote` for `refs/tags/<tag>` and its `^{}`.
pub fn parse_ls_remote(out: &str, tag: &str) -> RemoteTag {
    let name = format!("refs/tags/{tag}");
    let peeled = format!("{name}^{{}}");
    let mut r = RemoteTag::default();
    for l in out.lines() {
        let mut it = l.split_whitespace();
        let (Some(oid), Some(refname)) = (it.next(), it.next()) else {
            continue;
        };
        if refname == name {
            r.object = Some(oid.to_string());
        } else if refname == peeled {
            r.peeled = Some(oid.to_string());
        }
    }
    r
}

pub fn check_tag(p: &Plan) -> Row {
    let r = &p.repo;
    let t = &p.tag;
    let tag_ref = format!("refs/tags/{t}");
    // `rev-parse --verify -q` prints nothing and fails for a missing ref;
    // any other failure (no repository, no git) is an error, not "missing".
    let local: Result<Option<String>, String> = match Command::new("git")
        .arg("-C")
        .arg(r)
        .args(["rev-parse", "-q", "--verify", &tag_ref])
        .output()
    {
        Err(e) => Err(format!("git: {e}")),
        Ok(o) if o.status.success() => {
            Ok(Some(String::from_utf8_lossy(&o.stdout).trim().to_string()))
        }
        Ok(o) if o.status.code() == Some(1) && o.stderr.is_empty() => Ok(None),
        Ok(o) => Err(format!(
            "git rev-parse {tag_ref}: {}",
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .last()
                .unwrap_or("failed")
                .trim()
        )),
    };
    let rm_name = p.remote.clone().unwrap_or_default();
    let remote: Option<Result<RemoteTag, String>> = p.remote.as_ref().map(|rm| {
        git(
            r,
            &[
                "ls-remote",
                "--tags",
                rm,
                &tag_ref,
                &format!("{tag_ref}^{{}}"),
            ],
        )
        .map(|out| parse_ls_remote(&out, t))
    });
    let mut problems = Vec::new();
    let mut fine = Vec::new();
    let local = match local {
        Ok(l) => l,
        Err(e) => {
            problems.push(e);
            None
        }
    };
    if let Some(Err(e)) = &remote {
        problems.push(format!("cannot ask {rm_name}: {e}"));
    }
    let on_remote = matches!(&remote, Some(Ok(rt)) if rt.object.is_some());
    if !p.after {
        if local.is_some() {
            problems.push(format!("{t} already exists here"));
        }
        if on_remote {
            problems.push(format!("{t} already exists on {rm_name}"));
        }
        let where_ = match &p.remote {
            Some(rm) => format!("here nor on {rm}"),
            None => "here".into(),
        };
        return verdict(
            "tag",
            problems,
            format!("{t} does not exist yet ({where_})"),
        );
    }
    match &local {
        None => problems.push(format!("{t} does not exist here")),
        Some(_) => {
            match git(r, &["cat-file", "-t", &tag_ref]) {
                Err(e) => problems.push(e),
                Ok(kind) if kind != "tag" => problems.push(format!(
                    "{t} is a lightweight tag: no message, no signature"
                )),
                Ok(_) => {
                    let out = Command::new("git")
                        .arg("-C")
                        .arg(r)
                        .args(["tag", "-v", t])
                        .output();
                    match out {
                        Ok(o) if o.status.success() => {
                            fine.push(format!("{t} signed, signature good"))
                        }
                        Ok(o) => {
                            let err = String::from_utf8_lossy(&o.stderr);
                            problems.push(format!(
                                "{t}: signature does not check: {}",
                                err.lines().last().unwrap_or("").trim()
                            ));
                        }
                        Err(e) => problems.push(format!("git tag -v: {e}")),
                    }
                }
            }
            if let Some(b) = &p.branch {
                match (
                    git(r, &["rev-parse", &format!("{tag_ref}^{{commit}}")]),
                    git(r, &["rev-parse", b]),
                ) {
                    (Ok(tc), Ok(bc)) if tc != bc => {
                        fine.push(format!("note: {b} has moved past {t}"))
                    }
                    (Ok(_), Ok(_)) => {}
                    (Err(e), _) | (_, Err(e)) => problems.push(e),
                }
            }
        }
    }
    // The remote's tag must be the same object as ours: an annotated tag
    // (it peels to a commit), not another tag of the same name.
    if let Some(Ok(rt)) = &remote {
        match (&rt.object, &local) {
            (None, _) => problems.push(format!("{t} is not on {rm_name}")),
            (Some(_), _) if rt.peeled.is_none() => {
                problems.push(format!("{t} on {rm_name} is a lightweight tag"))
            }
            (Some(ro), Some(lo)) if ro != lo => problems.push(format!(
                "{t} on {rm_name} is another tag ({}) than here ({})",
                &ro[..ro.len().min(12)],
                &lo[..lo.len().min(12)]
            )),
            (Some(_), Some(_)) => fine.push(format!("the same tag on {rm_name}")),
            (Some(_), None) => {}
        }
    }
    verdict("tag", problems, fine.join(", "))
}

// ---------------------------------------------------------------------------
// commands
// ---------------------------------------------------------------------------

/// The argv of a command step: `sh -c RUN`, behind the build queue.
pub fn step_argv(p: &Plan, s: &StepCfg) -> Vec<String> {
    let mut argv = if s.heavy { p.heavy.clone() } else { Vec::new() };
    argv.extend(["sh".to_string(), "-c".to_string(), s.run.clone()]);
    argv
}

fn step_timeout(p: &Plan, s: &StepCfg) -> Duration {
    s.timeout
        .as_ref()
        .and_then(|t| parse_duration(t).ok())
        .unwrap_or(p.timeout)
}

fn log_path(p: &Plan, name: &str) -> PathBuf {
    p.log_dir.join(format!("{name}.log"))
}

fn ran_row(name: &str, ran: &crate::package_watch::Ran, timeout: Duration, log: &Path) -> Row {
    let last = ran
        .output
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(160)
        .collect::<String>();
    let (status, detail) = if !ran.started {
        (
            Status::Failed,
            format!("did not start: {}", ran.spawn_error),
        )
    } else if ran.timed_out {
        (
            Status::Failed,
            format!("ran past its time limit ({} s), stopped", timeout.as_secs()),
        )
    } else {
        match ran.code {
            Some(0) => (Status::Ok, "exit 0".to_string()),
            Some(c) => (Status::Failed, format!("exit {c}: {last}")),
            None => (Status::Failed, format!("killed by a signal: {last}")),
        }
    };
    Row {
        step: name.to_string(),
        status,
        detail,
        log: Some(log.display().to_string()),
        secs: ran.secs,
    }
}

pub fn run_step(p: &Plan, s: &StepCfg) -> Row {
    let argv = step_argv(p, s);
    let timeout = step_timeout(p, s);
    let log = log_path(p, &s.name);
    if let Err(e) = std::fs::create_dir_all(&p.log_dir) {
        return row(
            &s.name,
            Status::Failed,
            format!("{}: {e}", p.log_dir.display()),
        );
    }
    let cwd = match &s.dir {
        Some(d) => p.repo.join(d),
        None => p.repo.clone(),
    };
    let env: Vec<(String, String)> = s.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let ran = run_command(&argv, &cwd, &env, timeout, &log);
    ran_row(&s.name, &ran, timeout, &log)
}

fn has_merge_sanity() -> bool {
    crate::commands::find(
        &["merge-sanity".to_string()],
        crate::commands::Reach::Brighella,
    )
    .is_some()
}

fn merge_sanity_argv(p: &Plan) -> Vec<String> {
    let exe = std::env::current_exe()
        .map(|e| e.display().to_string())
        .unwrap_or_else(|_| "brighella".into());
    let mut a = vec![
        exe,
        "merge-sanity".into(),
        "--repo".into(),
        p.repo.display().to_string(),
    ];
    if let Some(s) = &p.merge_sanity.since {
        a.extend(["--since".into(), s.clone()]);
    }
    a
}

pub fn check_merge_sanity(p: &Plan) -> Row {
    if !p.merge_sanity.enabled {
        return row(
            "merge-sanity",
            Status::Skipped,
            "merge_sanity.enabled = false",
        );
    }
    if !has_merge_sanity() {
        return row(
            "merge-sanity",
            Status::Skipped,
            "this brighella has no merge-sanity subcommand (branch steps/inbox not merged into main yet)",
        );
    }
    let log = log_path(p, "merge-sanity");
    if let Err(e) = std::fs::create_dir_all(&p.log_dir) {
        return row(
            "merge-sanity",
            Status::Failed,
            format!("{}: {e}", p.log_dir.display()),
        );
    }
    let t = Duration::from_secs(600);
    let ran = run_command(&merge_sanity_argv(p), &p.repo, &[], t, &log);
    ran_row("merge-sanity", &ran, t, &log)
}

// ---------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------

fn shell_words(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            // a script of several lines on one line of the table
            let a = &a.split_whitespace().collect::<Vec<_>>().join(" ");
            if a.is_empty() || a.contains([' ', '"', '\'', '$', '|', '&', ';']) {
                format!("'{}'", a.replace('\'', "'\\''"))
            } else {
                a.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// What a step would do, for `--dry-run`.
pub fn plan_row(p: &Plan, name: &str) -> Row {
    let d = match name {
        "tree" => {
            let mut d = vec!["git status: no changes".to_string()];
            if !p.allow_untracked {
                d[0].push_str(", no untracked files");
            }
            if let Some(b) = &p.branch {
                d.push(format!("on {b}"));
            }
            if let Some(rb) = p.remote_branch() {
                d.push(format!(
                    "= {rb}{}",
                    if p.fetch {
                        " after a fetch"
                    } else {
                        " (last fetch)"
                    }
                ));
            }
            if !p.must_merge.is_empty() {
                d.push(format!("merged: {}", p.must_merge.join(", ")));
            }
            d.join("; ")
        }
        "versions" => {
            let mut d = vec![match &p.versions.cargo {
                Some(CargoSel::Files(f)) => f.join(", "),
                Some(CargoSel::Mode(m)) => format!("Cargo.toml ({m})"),
                None => "Cargo.toml (workspace)".into(),
            }];
            d.extend(p.versions.pkgbuild.iter().cloned());
            d.extend(p.versions.metainfo.iter().cloned());
            format!("{} in {}", p.version, d.join(", "))
        }
        "changelog" => format!(
            "{}: a section {} with a date, nothing left under Unreleased",
            p.versions.changelog.as_deref().unwrap_or("CHANGELOG.md"),
            p.version
        ),
        "tag" => {
            let rm = p
                .remote
                .as_deref()
                .map(|r| format!(" and on {r}"))
                .unwrap_or_default();
            if p.after {
                format!("{} exists here{rm}, annotated, git tag -v good", p.tag)
            } else {
                format!(
                    "{} exists neither here{}",
                    p.tag,
                    rm.replace(" and on", " nor on")
                )
            }
        }
        "merge-sanity" => {
            if !p.merge_sanity.enabled {
                "disabled".into()
            } else if has_merge_sanity() {
                shell_words(&merge_sanity_argv(p))
            } else {
                "will be skipped: this brighella has no merge-sanity".into()
            }
        }
        _ => match p.steps.iter().find(|s| s.name == name) {
            Some(s) => {
                let mut d = format!(
                    "{} (in {}, limit {}, log {})",
                    shell_words(&step_argv(p, s)),
                    s.dir.as_deref().unwrap_or("."),
                    human_secs(step_timeout(p, s).as_secs()),
                    log_path(p, name).display()
                );
                if !s.env.is_empty() {
                    let env: Vec<String> = s.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    d.push_str(&format!(" env {}", env.join(" ")));
                }
                d
            }
            None => String::new(),
        },
    };
    row(name, Status::Plan, d)
}

fn human_secs(s: u64) -> String {
    if s % 3600 == 0 {
        format!("{}h", s / 3600)
    } else if s % 60 == 0 {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

/// `path` made absolute and free of `..` and links, as far as it exists;
/// the part that does not exist yet is appended as written.
fn resolved(path: &Path) -> PathBuf {
    use std::path::Component;
    let path = if path.is_relative() {
        std::env::current_dir().unwrap_or_default().join(path)
    } else {
        path.to_path_buf()
    };
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => {
                out.push(other);
                // Links resolved while the path exists.
                if out.exists() {
                    if let Ok(real) = std::fs::canonicalize(&out) {
                        out = real;
                    }
                }
            }
        }
    }
    out
}

/// Why the plan cannot run: a log directory inside the repository would
/// make the tree dirty with the logs of the steps.
pub fn log_dir_problem(p: &Plan) -> Option<String> {
    let repo = resolved(&p.repo);
    let logs = resolved(&p.log_dir);
    logs.starts_with(&repo).then(|| {
        format!(
            "log_dir {} is inside the repository {}: the logs would make the tree dirty; put it outside (the default is ~/build/release-check/<name>-<version>)",
            p.log_dir.display(),
            p.repo.display()
        )
    })
}

/// One changed path of `git status`: its porcelain row (`XY path`) and a
/// fingerprint of the file's bytes (None — no file there: deleted, a folder).
/// The fingerprint tells a step that edits an already changed file again: its
/// row stays the same, its bytes do not.
#[derive(Clone, Debug, PartialEq)]
pub struct Dirty {
    pub row: String,
    pub bytes: Option<u64>,
}

fn fingerprint(file: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let b = std::fs::read(file).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut h);
    Some(h.finish())
}

/// `git status --porcelain -z` of the repository: every changed path with
/// the fingerprint of its bytes.
fn porcelain(repo: &Path) -> Result<Vec<Dirty>, String> {
    let out = git(
        repo,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let mut fields = out.split('\0').filter(|f| !f.is_empty());
    let mut v = Vec::new();
    while let Some(f) = fields.next() {
        let (xy, path) = (f.get(..2).unwrap_or(""), f.get(3..).unwrap_or(""));
        if xy.contains(['R', 'C']) {
            fields.next(); // the path it was renamed or copied from
        }
        v.push(Dirty {
            row: f.to_string(),
            bytes: fingerprint(&repo.join(path)),
        });
    }
    Ok(v)
}

/// The row `tree-after`: what the steps changed in the tree — a new row, or
/// a path dirty before whose bytes are no longer those of before.
pub fn tree_after(before: &[Dirty], after: &[Dirty]) -> Row {
    let new: Vec<String> = after
        .iter()
        .filter(|d| !before.contains(d))
        .map(|d| d.row.get(3..).unwrap_or(&d.row).to_string())
        .collect();
    if new.is_empty() {
        row(
            "tree-after",
            Status::Ok,
            "the steps left the tree as they found it",
        )
    } else {
        row(
            "tree-after",
            Status::Failed,
            format!(
                "the steps left the tree dirty: {} file(s): {}",
                new.len(),
                first_few(&new)
            ),
        )
    }
}

/// Runs the chosen steps; when a step that runs commands was among them,
/// ends with `tree-after`: the tree as the steps left it.
pub fn run_all(p: &Plan, chosen: &[&String], progress: bool) -> Vec<Row> {
    let commands = chosen
        .iter()
        .any(|n| *n == "merge-sanity" || p.steps.iter().any(|s| &s.name == *n));
    let before = if commands {
        Some(porcelain(&p.repo))
    } else {
        None
    };
    let mut rows = Vec::new();
    for n in chosen {
        if progress {
            eprintln!("release-check: {n} …");
        }
        rows.push(run_one(p, n));
    }
    match before {
        None => {}
        Some(Err(e)) => rows.push(row("tree-after", Status::Failed, e)),
        Some(Ok(b)) => match porcelain(&p.repo) {
            Ok(a) => rows.push(tree_after(&b, &a)),
            Err(e) => rows.push(row("tree-after", Status::Failed, e)),
        },
    }
    rows
}

pub fn run_one(p: &Plan, name: &str) -> Row {
    let t = Instant::now();
    let mut r = match name {
        "tree" => check_tree(p),
        "versions" => {
            let (found, errors) = collect_versions(p);
            versions_row(&p.version, &found, errors)
        }
        "changelog" => check_changelog(p),
        "tag" => check_tag(p),
        "merge-sanity" => check_merge_sanity(p),
        _ => match p.steps.iter().find(|s| s.name == name) {
            Some(s) => return run_step(p, s),
            None => row(name, Status::Failed, "no such step"),
        },
    };
    r.secs = t.elapsed().as_secs_f64();
    r
}

pub fn render(p: &Plan, rows: &[Row], dry: bool) -> String {
    let mut s = format!(
        "release-check {} {} ({}{}, {} the tag {}){}\n",
        p.name,
        p.version,
        p.repo.display(),
        p.branch
            .as_deref()
            .map(|b| format!(", {b}"))
            .unwrap_or_default(),
        if p.after { "after" } else { "before" },
        p.tag,
        if dry {
            " — dry run, nothing runs"
        } else {
            ""
        }
    );
    let w = rows
        .iter()
        .map(|r| r.step.chars().count())
        .max()
        .unwrap_or(4)
        .max(4);
    s.push_str(&format!(
        "{:<w$}  {:<7}  {:>7}  DETAIL\n",
        "STEP", "RESULT", "TIME"
    ));
    for r in rows {
        let time = if r.status == Status::Plan || r.status == Status::Skipped {
            "-".to_string()
        } else if r.secs >= 60.0 {
            format!("{:.0}m{:02.0}s", (r.secs / 60.0).floor(), r.secs % 60.0)
        } else {
            format!("{:.1}s", r.secs)
        };
        s.push_str(&format!(
            "{:<w$}  {:<7}  {:>7}  {}\n",
            r.step,
            r.status.word(),
            time,
            r.detail
        ));
        if let Some(l) = &r.log {
            if r.status == Status::Failed {
                s.push_str(&format!("{:<w$}  {:<7}  {:>7}  log: {l}\n", "", "", ""));
            }
        }
    }
    if !dry {
        let n = |st: Status| rows.iter().filter(|r| r.status == st).count();
        s.push_str(&format!(
            "{} OK, {} FAILED, {} SKIPPED — {}\n",
            n(Status::Ok),
            n(Status::Failed),
            n(Status::Skipped),
            if n(Status::Failed) == 0 {
                "ready"
            } else {
                "NOT READY"
            }
        ));
    }
    s
}

const USAGE: &str = "usage: brighella release-check --config FILE [--version X.Y.Z] [--after] [--only STEP]… [--dry-run] [--json]";

fn usage(why: &str) -> i32 {
    eprintln!("release-check: {why}\n{USAGE}\n(see docs/release-check.md)");
    2
}

/// `brighella release-check …`: the exit code.
pub fn main(args: &[String]) -> i32 {
    let mut config = None;
    let mut version = None;
    let mut only: Vec<String> = Vec::new();
    let (mut dry, mut json, mut after) = (false, false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (key, inline) = match a.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = || inline.clone().or_else(|| it.next().cloned());
        match key {
            "--config" => match value() {
                Some(v) => config = Some(v),
                None => return usage("--config needs a file"),
            },
            "--version" => match value() {
                Some(v) => version = Some(v.trim_start_matches('v').to_string()),
                None => return usage("--version needs X.Y.Z"),
            },
            "--only" => match value() {
                Some(v) => only.extend(v.split(',').map(|s| s.trim().to_string())),
                None => return usage("--only needs a step"),
            },
            "--dry-run" => dry = true,
            "--json" => json = true,
            "--after" => after = true,
            "-h" | "--help" => {
                println!("{USAGE}\n(see docs/release-check.md)");
                return 0;
            }
            other => return usage(&format!("unknown argument {other:?}")),
        }
    }
    let Some(config) = config else {
        return usage("--config FILE is required");
    };
    let cfg = match std::fs::read_to_string(expand(&config))
        .map_err(|e| e.to_string())
        .and_then(|t| parse_config(&t))
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("release-check: {config}: {e}");
            return 2;
        }
    };
    let plan = Plan::new(cfg, version, after);
    if !plan.repo.join(".git").exists() {
        eprintln!(
            "release-check: {}: not a git repository",
            plan.repo.display()
        );
        return 2;
    }
    let names = plan.names();
    for o in &only {
        if !names.contains(o) {
            eprintln!("release-check: no step {o:?} (steps: {})", names.join(", "));
            return 2;
        }
    }
    let chosen: Vec<&String> = names
        .iter()
        .filter(|n| only.is_empty() || only.contains(n))
        .collect();
    if let Some(e) = log_dir_problem(&plan) {
        eprintln!("release-check: {config}: {e}");
        return 2;
    }
    let rows: Vec<Row> = if dry {
        let mut r: Vec<Row> = chosen.iter().map(|n| plan_row(&plan, n)).collect();
        if chosen
            .iter()
            .any(|n| *n == "merge-sanity" || plan.steps.iter().any(|s| &s.name == *n))
        {
            r.push(row(
                "tree-after",
                Status::Plan,
                "git status again after the steps: nothing new may be left",
            ));
        }
        r
    } else {
        run_all(&plan, &chosen, !json)
    };
    let failed = rows.iter().any(|r| r.status == Status::Failed);
    if json {
        let n = |st: Status| rows.iter().filter(|r| r.status == st).count();
        let v = serde_json::json!({
            "project": plan.name,
            "version": plan.version,
            "repo": plan.repo.display().to_string(),
            "tag": plan.tag,
            "stage": if plan.after { "after" } else { "before" },
            "dry_run": dry,
            "steps": rows,
            "summary": {"ok": n(Status::Ok), "failed": n(Status::Failed), "skipped": n(Status::Skipped)},
            "ready": !dry && !failed,
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        print!("{}", render(&plan, &rows, dry));
    }
    i32::from(failed)
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        // on disk under target/, not in /tmp (RAM on the dev machine)
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-release-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sh(dir: &Path, cmd: &str) {
        let ok = Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap()
            .success();
        assert!(ok, "{cmd}");
    }

    const CHANGELOG_READY: &str = "# Changelog\n\n## [Unreleased]\n\n## [2.1.0] — 2026-12-30\n\n### Added\n- a thing\n\n## [2.0.0] — 2026-11-24\n- old\n";

    #[test]
    fn changelog_ready_and_not() {
        assert!(changelog_check(CHANGELOG_READY, "2.1.0").is_ok());
        // Before: the entries are still under Unreleased.
        let before =
            "# C\n\n## [Unreleased]\n\n### Added\n- one\n- two\n\n## [2.0.0] — 2026-11-24\n";
        let e = changelog_check(before, "2.1.0").unwrap_err();
        assert!(e[0].contains("no section 2.1.0"), "{e:?}");
        assert!(e[1].contains("2 entries"), "{e:?}");
        // A heading without a date, a heading that still says Unreleased.
        let e = changelog_check("## [2.1.0]\n- a\n", "2.1.0").unwrap_err();
        assert!(e[0].contains("no date"), "{e:?}");
        let e = changelog_check("## [2.1.0] (Unreleased) 2026-12-30\n- a\n", "2.1.0").unwrap_err();
        assert!(e[0].contains("Unreleased"), "{e:?}");
        // Entries forgotten above the release.
        let e = changelog_check(
            "## Unreleased\n- late\n## 2.1.0 - 2026-12-30\n- a\n",
            "2.1.0",
        )
        .unwrap_err();
        assert!(e[0].contains("1 entries left"), "{e:?}");
        // 12.1.0 and 2.1.01 are not 2.1.0; a fenced heading is no heading.
        assert!(changelog_check("## 12.1.0 2026-01-01\n## 2.1.01 2026-01-01\n", "2.1.0").is_err());
        assert!(changelog_check("```\n## 2.1.0 2026-01-01\n```\n", "2.1.0").is_err());
        assert!(changelog_check("## v2.1.0 — 2026-01-01\n", "2.1.0").is_ok());
        let e = changelog_check(
            "## 2.1.0 — 2026-01-02\n- a\n## 2.1.0 — 2026-01-01\n- b\n",
            "2.1.0",
        )
        .unwrap_err();
        assert!(e[0].contains("2 headings"), "{e:?}");
        // Entries under a second Unreleased section above count too.
        let e = changelog_check(
            "## Unreleased\n## Unreleased (next)\n- late\n## 2.1.0 2026-01-01\n",
            "2.1.0",
        )
        .unwrap_err();
        assert!(e[0].contains("1 entries left"), "{e:?}");
    }

    #[test]
    fn packaging_versions() {
        assert_eq!(
            pkgbuild_version("pkgname=x\npkgver='2.1.0'\npkgrel=1\n").as_deref(),
            Some("2.1.0")
        );
        let m = r#"<releases>
    <release version="0.1.5" date="2026-12-24"/>
    <release version='0.1.4' date="2026-12-17"/>
  </releases>"#;
        assert_eq!(metainfo_version(m).as_deref(), Some("0.1.5"));
        assert_eq!(metainfo_version("<releases/>"), None);
        assert_eq!(
            metainfo_version("<release version = \"2.1.0\" date='2026-12-30'/>").as_deref(),
            Some("2.1.0")
        );
        assert_eq!(
            metainfo_version("<release date=\"2026-12-30\" version='2.1.0'>").as_deref(),
            Some("2.1.0")
        );
        assert_eq!(
            metainfo_version("<release date=\"x\" xversion=\"9\"/>"),
            None
        );
        assert_eq!(
            metainfo_version("<releases>\n<release\n  version=\"2.0\"/>").as_deref(),
            Some("2.0")
        );
    }

    #[test]
    fn ls_remote_lines() {
        let out = "aaa\trefs/tags/v1.0\nbbb\trefs/tags/v1.0^{}\nccc\trefs/tags/v1.0.1\n";
        let r = parse_ls_remote(out, "v1.0");
        assert_eq!(r.object.as_deref(), Some("aaa"));
        assert_eq!(r.peeled.as_deref(), Some("bbb"));
        assert_eq!(
            parse_ls_remote("ccc\trefs/tags/v1.0.1\n", "v1.0"),
            RemoteTag::default()
        );
    }

    #[test]
    fn globs() {
        assert!(glob("feat/*", "feat/x"));
        assert!(!glob("feat/*", "fix/x"));
        assert!(glob("*-ready", "a-ready"));
        assert!(glob("a*b*c", "aXbYc"));
        assert!(!glob("a*b*c", "aXbY"));
        assert!(glob("main", "main") && !glob("main", "mainx"));
    }

    fn workspace(d: &Path, root: &str, jrt: &str) {
        std::fs::create_dir_all(d.join("jrt")).unwrap();
        std::fs::write(
            d.join("Cargo.toml"),
            format!("[package]\nname = \"app\"\nversion = \"{root}\"\n\n[workspace]\nmembers = [\".\", \"jrt\"]\n"),
        )
        .unwrap();
        std::fs::write(
            d.join("jrt/Cargo.toml"),
            format!("[package]\nname = \"app-jrt\"\nversion = \"{jrt}\"\npublish = false\n"),
        )
        .unwrap();
    }

    #[test]
    fn versions_name_the_conflict() {
        let d = scratch("versions");
        workspace(&d, "2.0.0", "0.1.0");
        let all = cargo_versions(&d, &CargoSel::Mode("workspace".into())).unwrap();
        assert_eq!(all.len(), 2);
        let r = versions_row("2.1.0", &all, Vec::new());
        assert_eq!(r.status, Status::Failed);
        assert!(
            r.detail.contains("2.0.0 in Cargo.toml (app)"),
            "{}",
            r.detail
        );
        assert!(
            r.detail.contains("0.1.0 in jrt/Cargo.toml (app-jrt)"),
            "{}",
            r.detail
        );
        // `published` leaves the crate with publish = false out.
        workspace(&d, "2.1.0", "0.1.0");
        let publ = cargo_versions(&d, &CargoSel::Mode("published".into())).unwrap();
        assert_eq!(publ.len(), 1);
        let mut found = publ.clone();
        found.push(Found {
            file: "packaging/arch/PKGBUILD".into(),
            what: "pkgver".into(),
            version: Some("2.1.0".into()),
        });
        assert_eq!(versions_row("2.1.0", &found, Vec::new()).status, Status::Ok);
        found[1].version = Some("2.0.0".into());
        let r = versions_row("2.1.0", &found, Vec::new());
        assert!(
            r.detail.contains("2.0.0 in packaging/arch/PKGBUILD"),
            "{}",
            r.detail
        );
        // version.workspace = true takes [workspace.package].
        std::fs::write(
            d.join("Cargo.toml"),
            "[workspace]\nmembers = [\"jrt\"]\n[workspace.package]\nversion = \"3.0.0\"\n",
        )
        .unwrap();
        std::fs::write(
            d.join("jrt/Cargo.toml"),
            "[package]\nname = \"j\"\nversion.workspace = true\n",
        )
        .unwrap();
        let w = cargo_versions(&d, &CargoSel::Mode("workspace".into())).unwrap();
        assert_eq!(w[0].version.as_deref(), Some("3.0.0"));
        let _ = std::fs::remove_dir_all(&d);
    }

    fn plan_for(repo: &Path, extra: &str) -> Plan {
        let text = format!(
            "[project]\nname = \"T\"\nrepo = \"{}\"\nversion = \"1.1.0\"\nbranch = \"main\"\nremote = \"origin\"\nlog_dir = \"{}\"\nheavy_run = \"\"\n{extra}",
            repo.display(),
            repo.join("../logs").display()
        );
        Plan::new(parse_config(&text).unwrap(), None, false)
    }

    #[test]
    fn a_failing_git_is_not_a_detached_head() {
        let d = scratch("head");
        let repo = d.join("repo");
        sh(&d, "git init -q -b main repo");
        sh(&repo, "echo a > a && git add a && git commit -qm a");
        sh(&repo, "git checkout -q --detach");
        let r = check_tree(&plan_for(&repo, ""));
        assert!(
            r.detail.contains("on a detached HEAD, not main"),
            "{}",
            r.detail
        );
        // a `.git` that points nowhere: git fails, it is no detached HEAD
        let broken = d.join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join(".git"), "gitdir: ../no-such-dir\n").unwrap();
        let r = check_tree(&plan_for(&broken, ""));
        assert_eq!(r.status, Status::Failed);
        assert!(r.detail.contains("git symbolic-ref HEAD:"), "{}", r.detail);
        assert!(!r.detail.contains("detached"), "{}", r.detail);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn tree_and_tag_on_a_real_repository() {
        let d = scratch("git");
        let repo = d.join("repo");
        sh(
            &d,
            "git init -q --bare -b main origin.git && git init -q -b main repo",
        );
        workspace(&repo, "1.1.0", "1.1.0");
        sh(&repo, "git add -A && git commit -qm one && git remote add origin ../origin.git && git push -q origin main && git branch feat/a && git branch feat/b");
        let p = plan_for(&repo, "must_merge = [\"feat/*\"]\n");
        let r = check_tree(&p);
        assert_eq!(r.status, Status::Ok, "{}", r.detail);
        // An unmerged branch, a commit not pushed, a changed file, an untracked one.
        sh(&repo, "git checkout -q feat/b && echo x > b && git add b && git commit -qm b && git checkout -q main");
        sh(
            &repo,
            "echo y > c && git add c && git commit -qm c && echo z >> c && echo u > untracked",
        );
        let r = check_tree(&p);
        assert_eq!(r.status, Status::Failed);
        for want in [
            "1 changed file(s): c",
            "1 untracked: untracked",
            "1 commit(s) of main not on origin/main",
            "not merged into main: feat/b",
        ] {
            assert!(r.detail.contains(want), "{want}: {}", r.detail);
        }
        assert!(!r.detail.contains("feat/a"), "{}", r.detail);
        // The tag: absent is fine before; a lightweight tag fails after.
        let t = check_tag(&p);
        assert_eq!(t.status, Status::Ok, "{}", t.detail);
        sh(&repo, "git tag v1.1.0 && git push -q origin v1.1.0");
        let t = check_tag(&p);
        assert_eq!(t.status, Status::Failed);
        assert!(
            t.detail.contains("here") && t.detail.contains("on origin"),
            "{}",
            t.detail
        );
        let after = Plan {
            after: true,
            ..plan_for(&repo, "")
        };
        let t = check_tag(&after);
        assert_eq!(t.status, Status::Failed);
        assert!(t.detail.contains("lightweight"), "{}", t.detail);
        assert!(
            t.detail.contains("on origin is a lightweight tag"),
            "{}",
            t.detail
        );
        // Annotated here and there, but another tag of the same name on the remote.
        sh(&repo, "git tag -d v1.1.0 >/dev/null && git tag -a v1.1.0 -m first && git push -q -f origin v1.1.0 && git tag -d v1.1.0 >/dev/null && git tag -a v1.1.0 -m second");
        let t = check_tag(&after);
        assert_eq!(t.status, Status::Failed);
        assert!(
            t.detail.contains("on origin is another tag"),
            "{}",
            t.detail
        );
        assert!(!t.detail.contains("lightweight"), "{}", t.detail);
        // The same annotated tag pushed: only the missing signature is left.
        sh(&repo, "git push -q -f origin v1.1.0");
        let t = check_tag(&after);
        assert!(!t.detail.contains("another tag"), "{}", t.detail);
        assert!(
            t.detail.contains("signature does not check"),
            "{}",
            t.detail
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn command_steps_ok_failed_and_timed_out() {
        let d = scratch("steps");
        let repo = d.join("repo");
        sh(&d, "git init -q -b main repo");
        let p = plan_for(
            &repo,
            "[[step]]\nname = \"good\"\nrun = \"echo fine\"\n\n[[step]]\nname = \"bad\"\nrun = \"echo broken; exit 3\"\n\n[[step]]\nname = \"slow\"\nrun = \"sleep 5\"\ntimeout = 1\n\n[[step]]\nname = \"queued\"\nrun = \"true\"\n",
        );
        assert_eq!(run_one(&p, "good").status, Status::Ok);
        let bad = run_one(&p, "bad");
        assert_eq!(bad.status, Status::Failed);
        assert_eq!(bad.detail, "exit 3: broken");
        assert!(std::fs::read_to_string(bad.log.unwrap())
            .unwrap()
            .contains("broken"));
        let slow = run_one(&p, "slow");
        assert_eq!(slow.status, Status::Failed);
        assert!(slow.detail.contains("time limit"), "{}", slow.detail);
        // The plan names the queue in front of a heavy step.
        let q = Plan {
            heavy: vec!["heavy-run".into()],
            ..plan_for(&repo, "[[step]]\nname = \"q\"\nrun = \"cargo test\"\n")
        };
        let pr = plan_row(&q, "q");
        assert_eq!(pr.status, Status::Plan);
        assert!(
            pr.detail.starts_with("heavy-run sh -c 'cargo test'"),
            "{}",
            pr.detail
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn logs_stay_outside_and_the_tree_is_checked_after_the_steps() {
        let d = scratch("after");
        let repo = d.join("repo");
        sh(&d, "git init -q -b main repo");
        std::fs::write(repo.join("a"), "a").unwrap();
        sh(&repo, "git add a && git commit -qm a");
        // A log directory inside the repository is refused, even spelled
        // through `..`; the default one next to it is fine.
        let mut p = plan_for(&repo, "[[step]]\nname = \"junk\"\nrun = \"echo x > junk && echo y >> a\"\n\n[[step]]\nname = \"clean\"\nrun = \"true\"\n\n[[step]]\nname = \"again\"\nrun = \"echo z >> a\"\n");
        assert_eq!(log_dir_problem(&p), None);
        p.log_dir = repo.join("x/../logs/new");
        assert!(log_dir_problem(&p)
            .unwrap()
            .contains("inside the repository"));
        p.log_dir = repo.join("nothing/../../logs");
        assert_eq!(log_dir_problem(&p), None, "{:?}", p.log_dir);
        p.log_dir = d.join("logs");
        // A step that writes into the tree: tree-after names the files.
        let junk = "junk".to_string();
        let rows = run_all(&p, &[&junk], false);
        let last = rows.last().unwrap();
        assert_eq!(last.step, "tree-after");
        assert_eq!(last.status, Status::Failed);
        assert!(
            last.detail.contains("2 file(s)")
                && last.detail.contains("junk")
                && last.detail.contains('a'),
            "{}",
            last.detail
        );
        // What was dirty before the steps is not counted again.
        let clean = "clean".to_string();
        let rows = run_all(&p, &[&clean], false);
        assert_eq!(rows.last().unwrap().status, Status::Ok, "{:?}", rows.last());
        // Codex on #61: a step that edits a file already dirty keeps its
        // porcelain row (` M a`) but not its bytes: still caught.
        let again = "again".to_string();
        let rows = run_all(&p, &[&again], false);
        let last = rows.last().unwrap();
        assert_eq!(last.status, Status::Failed, "{last:?}");
        assert!(last.detail.contains("1 file(s): a"), "{}", last.detail);
        // No command step: no tree-after.
        let tag = "versions".to_string();
        assert!(run_all(&p, &[&tag], false)
            .iter()
            .all(|r| r.step != "tree-after"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn bad_configs_are_refused() {
        let base = "[project]\nname = \"T\"\nrepo = \".\"\nversion = \"1.0.0\"\n";
        assert!(parse_config(base).is_ok());
        assert!(parse_config(&format!("{base}[[step]]\nname = \"tag\"\nrun = \"x\"\n")).is_err());
        assert!(parse_config(&format!(
            "{base}[[step]]\nname = \"a\"\nrun = \"x\"\n[[step]]\nname = \"a\"\nrun = \"y\"\n"
        ))
        .is_err());
        assert!(parse_config(&format!("{base}[versions]\ncargo = \"most\"\n")).is_err());
        assert!(parse_config(&format!("{base}typo = 1\n")).is_err());
        assert!(parse_config(&format!(
            "{base}[[step]]\nname = \"tree-after\"\nrun = \"x\"\n"
        ))
        .is_err());
        assert!(parse_config(&format!("{base}stage = \"during\"\n")).is_err());
    }

    #[test]
    fn the_example_config_parses() {
        let t = include_str!("../docs/release-check.arlecchino.example.toml");
        let c = parse_config(t).unwrap();
        assert_eq!(c.project.version, "2.1.0");
        assert!(c.steps.iter().any(|s| s.name == "brighella"));
    }
}
