//! `upstream-main` — is our merged change still in their main, and does it
//! work there?
//!
//! A pull request to another project is not done when it says "Merged": the
//! maintainer may have squashed it, rewritten it, reverted it later, or merged
//! it into a branch that never builds. Each `[[check]]` of a TOML file names
//! one merged change and what must be true of the other project's branch
//! because of it, from the cheapest proof to the heaviest:
//!
//! - `contains` — a file (or every file of a directory) of the branch has a
//!   line, a text or a regular expression — or, with `absent = true`, no
//!   longer has it. Read through the forge's API, no clone.
//! - `commit` — a commit (by SHA, or by its title, which survives a squash) is
//!   in the branch's history. Through the API, no clone.
//! - `build` — a shallow clone of the branch under the work directory, kept
//!   between runs (`git fetch --depth 1` + reset), the build command through
//!   `heavy-run`, then an optional command whose exit code and output say the
//!   change works. Only with `--build`, `build = true` at the top of the file,
//!   or `auto = true` in the check's `[check.build]`.
//!
//! Every verdict is `ok`, `FAILED` (the branch is not what it must be — with
//! the reason) or `error` (the branch could not be read: the network, the
//! forge, a missing tool — never a verdict about the change). And every check
//! proves it can fail: a negative control looks for a text no file can hold
//! (and a commit title no commit has, and judges the build's output against
//! an output it cannot have) and must get `FAILED`; a control that passes
//! makes the check `BLIND`.
//!
//! GitHub goes through `gh api` (its login, its rate limit), GitLab
//! instances through their REST API with `curl` (`GITLAB_TOKEN` if set), a
//! local path or `file://` URL through `git` itself (and the tests).

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long one API request may take.
const API_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a `git fetch` of a shallow branch may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(600);
/// How many commits of the branch a `commit` check by title reads.
const DEFAULT_TITLE_DEPTH: usize = 300;
/// How many files of a directory a `contains` check with `dir` reads.
const MAX_DIR_FILES: usize = 60;

// ---------------------------------------------------------------------------
// The file

/// The checks file.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Run every check's `build` (as `--build` does).
    #[serde(default)]
    pub build: bool,
    #[serde(default)]
    pub tools: Tools,
    #[serde(default, rename = "check")]
    pub checks: Vec<Check>,
}

/// `[tools]`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tools {
    /// The build queue the build and verify commands run through
    /// (default `heavy-run`; `""`: run them directly).
    #[serde(default)]
    pub heavy_run: Option<String>,
    /// Where the clones live (default `~/build/upstream-main`).
    #[serde(default)]
    pub work_dir: Option<String>,
}

/// `[[check]]`: one merged change.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    /// A short name (letters, digits, `.`, `_`, `-`): the clone's directory.
    pub name: String,
    /// The other project's git URL (`https://github.com/o/r`, a GitLab
    /// project's URL, a local path or `file://` URL).
    pub repo: String,
    /// The branch to check (default: the project's default branch).
    #[serde(default, rename = "ref")]
    pub git_ref: Option<String>,
    /// The pull/merge request, for the report.
    #[serde(default)]
    pub pr: Option<String>,
    /// `github`, `gitlab` or `git` when the URL does not say it.
    #[serde(default)]
    pub forge: Option<String>,
    #[serde(default)]
    pub contains: Vec<Contains>,
    #[serde(default)]
    pub commit: Vec<CommitCheck>,
    #[serde(default)]
    pub build: Option<BuildCheck>,
}

/// `[[check.contains]]`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contains {
    /// A file of the branch…
    #[serde(default)]
    pub file: Option<String>,
    /// …or a directory: any of its files (not its subdirectories).
    #[serde(default)]
    pub dir: Option<String>,
    /// The text that must be there (a plain substring)…
    #[serde(default)]
    pub text: Option<String>,
    /// …or a regular expression (Rust `regex` syntax, `(?m)` for lines).
    #[serde(default)]
    pub regex: Option<String>,
    /// The text must NOT be there (a line the change removed).
    #[serde(default)]
    pub absent: bool,
}

/// `[[check.commit]]`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitCheck {
    /// The commit (full or abbreviated SHA) must be in the branch's history…
    #[serde(default)]
    pub sha: Option<String>,
    /// …or a commit with this title (GitHub's squash suffix ` (#N)` allowed).
    #[serde(default)]
    pub title: Option<String>,
    /// How many commits of the branch a title search reads (default 300).
    #[serde(default)]
    pub depth: Option<usize>,
}

/// `[check.build]`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildCheck {
    /// Run without `--build`.
    #[serde(default)]
    pub auto: bool,
    /// The build, `sh -c` in the clone, through the build queue.
    pub command: String,
    /// A command that shows the change works (`sh -c` in the clone, through
    /// the build queue): a test, `desktop-file-validate`, the program itself.
    #[serde(default)]
    pub verify: Option<String>,
    /// The verify command's exit code (default 0).
    #[serde(default)]
    pub expect_exit: Option<i32>,
    /// A text the verify command's output (stdout and stderr) must have.
    #[serde(default)]
    pub expect_output: Option<String>,
    /// How long the build and the verify command may each take (default 3600 s).
    #[serde(default)]
    pub timeout_s: Option<u64>,
}

/// Reads and checks a checks file.
pub fn parse_config(text: &str) -> Result<Config, String> {
    let cfg: Config = toml::from_str(text).map_err(|e| e.to_string())?;
    if cfg.checks.is_empty() {
        return Err("no [[check]]: a checks file names at least one".into());
    }
    let mut seen = std::collections::HashSet::new();
    for c in &cfg.checks {
        if c.name.is_empty()
            || !c
                .name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "._-".contains(ch))
            || c.name.starts_with('.')
        {
            return Err(format!(
                "check {:?}: a name is letters, digits, '.', '_', '-' (it names a directory)",
                c.name
            ));
        }
        if !seen.insert(c.name.clone()) {
            return Err(format!("check {:?} appears twice", c.name));
        }
        if c.contains.is_empty() && c.commit.is_empty() && c.build.is_none() {
            return Err(format!("check {:?}: nothing to check", c.name));
        }
        for k in &c.contains {
            if k.file.is_some() == k.dir.is_some() {
                return Err(format!(
                    "check {:?}: contains needs file or dir (one)",
                    c.name
                ));
            }
            if k.text.is_some() == k.regex.is_some() {
                return Err(format!(
                    "check {:?}: contains needs text or regex (one)",
                    c.name
                ));
            }
            if let Some(r) = &k.regex {
                Regex::new(r).map_err(|e| format!("check {:?}: regex {r:?}: {e}", c.name))?;
            }
        }
        for k in &c.commit {
            if k.sha.is_some() == k.title.is_some() {
                return Err(format!(
                    "check {:?}: commit needs sha or title (one)",
                    c.name
                ));
            }
            if let Some(s) = &k.sha {
                if s.len() < 7 || !s.chars().all(|ch| ch.is_ascii_hexdigit()) {
                    return Err(format!(
                        "check {:?}: sha {s:?} is not a SHA (7+ hex)",
                        c.name
                    ));
                }
            }
        }
        if let Some(f) = &c.forge {
            if !["github", "gitlab", "git"].contains(&f.as_str()) {
                return Err(format!(
                    "check {:?}: forge is github, gitlab or git",
                    c.name
                ));
            }
        }
    }
    Ok(cfg)
}

// ---------------------------------------------------------------------------
// Verdicts

/// One verdict.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", content = "reason")]
pub enum Verdict {
    #[serde(rename = "ok")]
    Ok,
    /// The branch is not what it must be.
    #[serde(rename = "FAILED")]
    Failed(String),
    /// The branch could not be read.
    #[serde(rename = "error")]
    Error(String),
    /// Not run (a build without `--build`).
    #[serde(rename = "skipped")]
    Skipped(String),
}

impl Verdict {
    fn word(&self) -> &'static str {
        match self {
            Verdict::Ok => "ok",
            Verdict::Failed(_) => "FAILED",
            Verdict::Error(_) => "error",
            Verdict::Skipped(_) => "skipped",
        }
    }
    fn reason(&self) -> Option<&str> {
        match self {
            Verdict::Ok => None,
            Verdict::Failed(r) | Verdict::Error(r) | Verdict::Skipped(r) => Some(r),
        }
    }
}

/// A `Result` of reading the branch: `Err` is an `error`, never a `FAILED`.
type Read<T> = Result<T, String>;

/// Whether a text holds what a `contains` asks (`absent` turns it round).
pub fn judge_text(content: &str, text: Option<&str>, regex: Option<&Regex>, absent: bool) -> bool {
    let found = match (text, regex) {
        (Some(t), _) => content.contains(t),
        (None, Some(r)) => r.is_match(content),
        (None, None) => false,
    };
    found != absent
}

/// Whether a commit title is ours: the same, or GitHub's squash of it
/// (`title (#123)`).
pub fn title_matches(have: &str, want: &str) -> bool {
    let (have, want) = (have.trim(), want.trim());
    if have == want {
        return true;
    }
    match have.strip_prefix(want) {
        Some(rest) => {
            let rest = rest.trim_start();
            rest.strip_prefix("(#")
                .and_then(|r| r.strip_suffix(')'))
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        }
        None => false,
    }
}

/// Whether a command's exit and output are what `verify` expects.
pub fn judge_run(
    code: i32,
    output: &str,
    expect_exit: i32,
    expect_output: Option<&str>,
) -> Verdict {
    if code != expect_exit {
        return Verdict::Failed(format!("exited {code}, expected {expect_exit}"));
    }
    if let Some(want) = expect_output {
        if !output.contains(want) {
            return Verdict::Failed(format!("output has no {want:?}"));
        }
    }
    Verdict::Ok
}

/// A text no file or commit holds: built at run time, so it is not even in
/// this source.
fn control_text() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!(
        "brighella {} control {:x}/{}",
        "negative",
        nanos,
        std::process::id()
    )
}

// ---------------------------------------------------------------------------
// Forges

/// What the checks need of a forge. `Ok(None)`: there is no such thing (a
/// verdict); `Err`: it could not be read (an error).
pub trait Forge {
    /// The branch (`None`: the default one) and its head commit.
    fn resolve(&self, git_ref: Option<&str>) -> Read<(String, String)>;
    /// A file at a commit.
    fn file(&self, sha: &str, path: &str) -> Read<Option<String>>;
    /// The files (not subdirectories) of a directory at a commit.
    fn list(&self, sha: &str, dir: &str) -> Read<Option<Vec<String>>>;
    /// The full SHA of a commit the repository has.
    fn commit(&self, sha: &str) -> Read<Option<String>>;
    /// Whether `sha` is in the history of `head`.
    fn is_ancestor(&self, sha: &str, head: &str) -> Read<bool>;
    /// The newest `limit` commits of `head`: (SHA, title).
    fn titles(&self, head: &str, limit: usize) -> Read<Vec<(String, String)>>;
}

/// An HTTP-ish getter: `Ok(None)` is a 404 (or 422, GitHub's "no such commit").
pub type Getter = Box<dyn Fn(&str) -> Read<Option<String>>>;

/// Percent-encodes a URL part (`keep_slash`: path separators stay).
pub fn pct(s: &str, keep_slash: bool) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b'/' if keep_slash => out.push('/'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn json(text: &str, what: &str) -> Read<Value> {
    serde_json::from_str(text).map_err(|e| format!("{what}: not JSON: {e}"))
}

fn need<T>(v: Option<T>, what: &str) -> Read<T> {
    v.ok_or_else(|| format!("{what}: not found"))
}

/// GitHub through its REST API. `get` takes an API path (`repos/o/r/...`);
/// a path starting with `raw:` asks for the file's bytes.
pub struct GitHub {
    pub slug: String,
    pub get: Getter,
}

impl Forge for GitHub {
    fn resolve(&self, git_ref: Option<&str>) -> Read<(String, String)> {
        let name = match git_ref {
            Some(r) => r.to_string(),
            None => {
                let v = json(
                    &need((self.get)(&format!("repos/{}", self.slug))?, "repository")?,
                    "repository",
                )?;
                v["default_branch"]
                    .as_str()
                    .ok_or("repository: no default_branch")?
                    .to_string()
            }
        };
        let body = (self.get)(&format!("repos/{}/commits/{}", self.slug, pct(&name, true)))?
            .ok_or_else(|| format!("no branch {name:?}"))?;
        let sha = json(&body, "branch head")?["sha"]
            .as_str()
            .ok_or("branch head: no sha")?
            .to_string();
        Ok((name, sha))
    }
    fn file(&self, sha: &str, path: &str) -> Read<Option<String>> {
        (self.get)(&format!(
            "raw:repos/{}/contents/{}?ref={sha}",
            self.slug,
            pct(path, true)
        ))
    }
    fn list(&self, sha: &str, dir: &str) -> Read<Option<Vec<String>>> {
        let Some(body) = (self.get)(&format!(
            "repos/{}/contents/{}?ref={sha}",
            self.slug,
            pct(dir.trim_end_matches('/'), true)
        ))?
        else {
            return Ok(None);
        };
        let v = json(&body, "directory")?;
        let Some(items) = v.as_array() else {
            return Ok(None); // a file, not a directory
        };
        Ok(Some(
            items
                .iter()
                .filter(|i| i["type"] == "file")
                .filter_map(|i| i["path"].as_str().map(str::to_string))
                .collect(),
        ))
    }
    fn commit(&self, sha: &str) -> Read<Option<String>> {
        match (self.get)(&format!("repos/{}/commits/{sha}", self.slug))? {
            None => Ok(None),
            Some(b) => Ok(json(&b, "commit")?["sha"].as_str().map(str::to_string)),
        }
    }
    fn is_ancestor(&self, sha: &str, head: &str) -> Read<bool> {
        let body = (self.get)(&format!("repos/{}/compare/{sha}...{head}", self.slug))?
            .ok_or("compare: not found")?;
        let v = json(&body, "compare")?;
        match v["status"].as_str() {
            Some("ahead") | Some("identical") => Ok(true),
            Some("behind") | Some("diverged") => Ok(false),
            other => Err(format!("compare: unknown status {other:?}")),
        }
    }
    fn titles(&self, head: &str, limit: usize) -> Read<Vec<(String, String)>> {
        let mut out = Vec::new();
        let mut page = 1;
        while out.len() < limit {
            let body = (self.get)(&format!(
                "repos/{}/commits?sha={head}&per_page=100&page={page}",
                self.slug
            ))?
            .ok_or("commits: not found")?;
            let v = json(&body, "commits")?;
            let items = v.as_array().ok_or("commits: not a list")?;
            for i in items {
                let sha = i["sha"].as_str().unwrap_or_default().to_string();
                let msg = i["commit"]["message"].as_str().unwrap_or_default();
                out.push((sha, msg.lines().next().unwrap_or_default().to_string()));
            }
            if items.len() < 100 {
                break;
            }
            page += 1;
        }
        out.truncate(limit);
        Ok(out)
    }
}

/// A GitLab instance through its REST API (v4). `get` takes a URL.
pub struct GitLab {
    /// `https://host/api/v4/projects/<encoded path>`.
    pub base: String,
    pub get: Getter,
}

impl Forge for GitLab {
    fn resolve(&self, git_ref: Option<&str>) -> Read<(String, String)> {
        let name = match git_ref {
            Some(r) => r.to_string(),
            None => {
                let v = json(&need((self.get)(&self.base)?, "project")?, "project")?;
                v["default_branch"]
                    .as_str()
                    .ok_or("project: no default_branch")?
                    .to_string()
            }
        };
        let body = (self.get)(&format!(
            "{}/repository/commits/{}",
            self.base,
            pct(&name, false)
        ))?
        .ok_or_else(|| format!("no branch {name:?}"))?;
        let sha = json(&body, "branch head")?["id"]
            .as_str()
            .ok_or("branch head: no id")?
            .to_string();
        Ok((name, sha))
    }
    fn file(&self, sha: &str, path: &str) -> Read<Option<String>> {
        (self.get)(&format!(
            "{}/repository/files/{}/raw?ref={sha}",
            self.base,
            pct(path, false)
        ))
    }
    fn list(&self, sha: &str, dir: &str) -> Read<Option<Vec<String>>> {
        let Some(body) = (self.get)(&format!(
            "{}/repository/tree?path={}&ref={sha}&per_page=100",
            self.base,
            pct(dir.trim_end_matches('/'), false)
        ))?
        else {
            return Ok(None);
        };
        let v = json(&body, "tree")?;
        let items = v.as_array().ok_or("tree: not a list")?;
        if items.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            items
                .iter()
                .filter(|i| i["type"] == "blob")
                .filter_map(|i| i["path"].as_str().map(str::to_string))
                .collect(),
        ))
    }
    fn commit(&self, sha: &str) -> Read<Option<String>> {
        match (self.get)(&format!("{}/repository/commits/{sha}", self.base))? {
            None => Ok(None),
            Some(b) => Ok(json(&b, "commit")?["id"].as_str().map(str::to_string)),
        }
    }
    fn is_ancestor(&self, sha: &str, head: &str) -> Read<bool> {
        let body = (self.get)(&format!(
            "{}/repository/merge_base?refs%5B%5D={sha}&refs%5B%5D={head}",
            self.base
        ))?
        .ok_or("merge_base: not found")?;
        Ok(json(&body, "merge_base")?["id"].as_str() == Some(sha))
    }
    fn titles(&self, head: &str, limit: usize) -> Read<Vec<(String, String)>> {
        let mut out = Vec::new();
        let mut page = 1;
        while out.len() < limit {
            let body = (self.get)(&format!(
                "{}/repository/commits?ref_name={head}&per_page=100&page={page}",
                self.base
            ))?
            .ok_or("commits: not found")?;
            let v = json(&body, "commits")?;
            let items = v.as_array().ok_or("commits: not a list")?;
            for i in items {
                out.push((
                    i["id"].as_str().unwrap_or_default().to_string(),
                    i["title"].as_str().unwrap_or_default().to_string(),
                ));
            }
            if items.len() < 100 {
                break;
            }
            page += 1;
        }
        out.truncate(limit);
        Ok(out)
    }
}

/// A repository on this machine (a path or `file://` URL), through `git`.
pub struct LocalGit {
    pub dir: PathBuf,
}

impl LocalGit {
    fn git(&self, args: &[&str]) -> Read<(i32, String)> {
        let mut argv = vec!["git".to_string(), "-C".to_string()];
        argv.push(self.dir.to_string_lossy().into_owned());
        argv.extend(args.iter().map(|a| a.to_string()));
        let r = run(&argv, None, API_TIMEOUT)?;
        Ok((r.code, r.stdout))
    }
}

impl Forge for LocalGit {
    fn resolve(&self, git_ref: Option<&str>) -> Read<(String, String)> {
        let name = match git_ref {
            Some(r) => r.to_string(),
            None => {
                let (c, out) = self.git(&["symbolic-ref", "--short", "HEAD"])?;
                if c != 0 {
                    return Err(format!("{}: no default branch", self.dir.display()));
                }
                out.trim().to_string()
            }
        };
        let (c, out) = self.git(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{name}^{{commit}}"),
        ])?;
        if c != 0 {
            return Err(format!("no branch {name:?}"));
        }
        Ok((name, out.trim().to_string()))
    }
    fn file(&self, sha: &str, path: &str) -> Read<Option<String>> {
        let spec = format!("{sha}:{path}");
        if self.git(&["cat-file", "-e", &spec])?.0 != 0 {
            return Ok(None);
        }
        let (c, out) = self.git(&["show", &spec])?;
        if c != 0 {
            return Err(format!("git show {spec} failed"));
        }
        Ok(Some(out))
    }
    fn list(&self, sha: &str, dir: &str) -> Read<Option<Vec<String>>> {
        let d = format!("{}/", dir.trim_end_matches('/'));
        let (c, out) = self.git(&["ls-tree", sha, "--", &d])?;
        if c != 0 || out.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(
            out.lines()
                .filter_map(|l| {
                    let (meta, path) = l.split_once('\t')?;
                    (meta.split_whitespace().nth(1) == Some("blob")).then(|| path.to_string())
                })
                .collect(),
        ))
    }
    fn commit(&self, sha: &str) -> Read<Option<String>> {
        let (c, out) = self.git(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{sha}^{{commit}}"),
        ])?;
        Ok((c == 0).then(|| out.trim().to_string()))
    }
    fn is_ancestor(&self, sha: &str, head: &str) -> Read<bool> {
        match self.git(&["merge-base", "--is-ancestor", sha, head])?.0 {
            0 => Ok(true),
            1 => Ok(false),
            c => Err(format!("git merge-base exited {c}")),
        }
    }
    fn titles(&self, head: &str, limit: usize) -> Read<Vec<(String, String)>> {
        let (c, out) = self.git(&["log", "--format=%H%x09%s", "-n", &limit.to_string(), head])?;
        if c != 0 {
            return Err(format!("git log {head} failed"));
        }
        Ok(out
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect())
    }
}

/// What a repository URL is: (forge kind, host, project path). A local
/// repository (a path or `file://` URL) has no host, and its path is made
/// absolute here: a relative path means the one from Brighella's working
/// directory wherever it is used later (the build clone fetches it from a
/// directory of its own).
pub fn classify_repo(repo: &str, forge: Option<&str>) -> Result<(String, String, String), String> {
    if let Some(p) = local_path(repo) {
        return Ok(("git".into(), String::new(), absolute(&p)?));
    }
    let rest = repo
        .strip_prefix("https://")
        .or_else(|| repo.strip_prefix("http://"))
        .ok_or_else(|| format!("repo {repo:?}: an https:// URL, a path or file://"))?;
    let rest = rest.trim_end_matches('/').trim_end_matches(".git");
    let (host, path) = rest
        .split_once('/')
        .ok_or_else(|| format!("repo {repo:?}: no project path"))?;
    let kind = match forge {
        Some(f) => f.to_string(),
        None if host == "github.com" => "github".into(),
        None => "gitlab".into(),
    };
    match kind.as_str() {
        "github" | "gitlab" => Ok((kind, host.to_string(), path.to_string())),
        _ => Err(format!(
            "repo {repo:?}: forge git is for local repositories"
        )),
    }
}

/// The forge for a check, with the real transports.
fn forge_for(check: &Check) -> Result<Box<dyn Forge>, String> {
    let (kind, host, path) = classify_repo(&check.repo, check.forge.as_deref())?;
    Ok(match kind.as_str() {
        "github" => Box::new(GitHub {
            slug: path,
            get: Box::new(move |p: &str| gh_get(&host, p)),
        }),
        "gitlab" => Box::new(GitLab {
            base: format!("https://{host}/api/v4/projects/{}", pct(&path, false)),
            get: Box::new(curl_get),
        }),
        _ => Box::new(LocalGit {
            dir: PathBuf::from(path),
        }),
    })
}

/// The `gh api` command for an API path on a host: a GitHub Enterprise host
/// is named with `--hostname` (`gh` asks github.com otherwise).
pub fn gh_argv(host: &str, path: &str) -> Vec<String> {
    let (raw, path) = match path.strip_prefix("raw:") {
        Some(p) => (true, p),
        None => (false, path),
    };
    let mut argv: Vec<String> = vec!["gh".into(), "api".into()];
    if !host.is_empty() && host != "github.com" {
        argv.extend(["--hostname".into(), host.to_string()]);
    }
    if raw {
        argv.extend(["-H".into(), "Accept: application/vnd.github.raw".into()]);
    }
    argv.push(path.to_string());
    argv
}

/// `gh api`, once more after a pause when the network stumbles.
fn gh_get(host: &str, path: &str) -> Read<Option<String>> {
    let argv = gh_argv(host, path);
    let path = path.strip_prefix("raw:").unwrap_or(path);
    let mut last = String::new();
    for attempt in 0..2 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(3));
        }
        let r = match run(&argv, None, API_TIMEOUT) {
            Ok(r) => r,
            Err(e) if e.contains("not found") && e.contains("gh") => {
                return Err("gh is not installed (GitHub checks read through `gh api`)".into())
            }
            Err(e) => {
                last = e;
                continue;
            }
        };
        if r.code == 0 {
            return Ok(Some(r.stdout));
        }
        let err = format!("{}{}", r.stderr, r.stdout);
        if err.contains("HTTP 404") || err.contains("HTTP 422") {
            return Ok(None);
        }
        last = format!("gh api {path}: {}", err.trim());
        if err.contains("HTTP 401") || err.contains("HTTP 403") {
            break; // a login or a rate limit: another try will not help
        }
    }
    Err(last)
}

/// `curl` for GitLab, once more after a pause when the network stumbles.
/// The token (`GITLAB_TOKEN`) goes on stdin, not on the command line.
fn curl_get(url: &str) -> Read<Option<String>> {
    let mut last = String::new();
    for attempt in 0..2 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(3));
        }
        let mut cfg = format!(
            "silent\nshow-error\nlocation\nmax-time = {}\nwrite-out = \"\\n%{{http_code}}\"\nurl = \"{}\"\n",
            API_TIMEOUT.as_secs(),
            url.replace('"', "%22")
        );
        if let Ok(t) = std::env::var("GITLAB_TOKEN") {
            cfg.push_str(&format!("header = \"PRIVATE-TOKEN: {}\"\n", t.trim()));
        }
        let argv = vec!["curl".to_string(), "-K".to_string(), "-".to_string()];
        let r = match run(
            &argv,
            Some(cfg.as_bytes()),
            API_TIMEOUT + Duration::from_secs(5),
        ) {
            Ok(r) => r,
            Err(e) => {
                last = e;
                continue;
            }
        };
        if r.code != 0 {
            last = format!("curl {url}: {}", r.stderr.trim());
            continue;
        }
        let (body, code) = r
            .stdout
            .rsplit_once('\n')
            .unwrap_or(("", r.stdout.as_str()));
        match code.trim() {
            "200" => return Ok(Some(body.to_string())),
            "404" => return Ok(None),
            c => {
                last = format!("{url}: HTTP {c}");
                if c == "401" || c == "403" {
                    break;
                }
            }
        }
    }
    Err(last)
}

// ---------------------------------------------------------------------------
// Running commands

/// A finished command.
pub struct Ran {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Runs a command in its own process group; the whole group is killed when
/// `timeout` passes (an `Err`).
pub fn run_in(
    argv: &[String],
    dir: Option<&Path>,
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> Read<Ran> {
    use std::os::unix::process::CommandExt as _;
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("{}: not found", argv[0])
        } else {
            format!("{}: {e}", argv[0])
        }
    })?;
    if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
        use std::io::Write as _;
        let _ = pipe.write_all(data);
    }
    // The readers hand their text over a channel, so that a descendant still
    // holding a pipe can never keep us waiting past the deadline.
    let reader = |p: Option<Box<dyn std::io::Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = p {
                let _ = p.read_to_end(&mut buf);
            }
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
        });
        rx
    };
    let out = reader(child.stdout.take().map(|p| Box::new(p) as _));
    let err = reader(child.stderr.take().map(|p| Box::new(p) as _));
    let pgid = child.id() as libc::pid_t;
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() > timeout => {
                // SAFETY: a signal to the child's own process group.
                unsafe { libc::killpg(pgid, libc::SIGKILL) };
                let _ = child.wait();
                return Err(format!(
                    "{}: no answer in {} s (stopped)",
                    argv[0],
                    timeout.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("{}: {e}", argv[0])),
        }
    };
    // The command is done; what it left running in its group (`cmd &`) goes
    // with it. A descendant that left the group may still hold a pipe: its
    // output is waited for only until the deadline (and a moment at least).
    // SAFETY: a signal to the child's own process group.
    unsafe { libc::killpg(pgid, libc::SIGKILL) };
    let rest = || {
        timeout
            .saturating_sub(start.elapsed())
            .max(Duration::from_millis(500))
    };
    let stdout = out.recv_timeout(rest()).unwrap_or_default();
    let stderr = err.recv_timeout(rest()).unwrap_or_default();
    Ok(Ran {
        code: status.code().unwrap_or(-1),
        stdout,
        stderr,
    })
}

fn run(argv: &[String], stdin: Option<&[u8]>, timeout: Duration) -> Read<Ran> {
    run_in(argv, None, stdin, timeout)
}

fn expand_home(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME").unwrap_or_default()),
        None => p.to_string(),
    }
}

/// The path of a local repository (`file://`, `/`, `./`, `../`, `~/`).
fn local_path(repo: &str) -> Option<String> {
    if let Some(p) = repo.strip_prefix("file://") {
        return Some(p.to_string());
    }
    ["/", "./", "../", "~/"]
        .iter()
        .any(|p| repo.starts_with(p))
        .then(|| repo.to_string())
}

/// A local path made absolute: `~/` expanded, a relative one taken from the
/// working directory.
fn absolute(p: &str) -> Read<String> {
    let p = PathBuf::from(expand_home(p));
    if p.is_absolute() {
        return Ok(p.to_string_lossy().into_owned());
    }
    let cwd = std::env::current_dir().map_err(|e| format!("the working directory: {e}"))?;
    Ok(cwd.join(p).to_string_lossy().into_owned())
}

// ---------------------------------------------------------------------------
// One check

/// One line of a check's report.
#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub kind: &'static str,
    pub what: String,
    #[serde(flatten)]
    pub verdict: Verdict,
}

/// A check's report.
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub name: String,
    pub repo: String,
    #[serde(rename = "ref")]
    pub git_ref: Option<String>,
    pub sha: Option<String>,
    pub pr: Option<String>,
    /// `ok`, `FAILED`, `BLIND`, `error` or `unverified`.
    pub status: &'static str,
    pub items: Vec<Item>,
    /// The negative controls: each must have failed.
    pub controls: Vec<Item>,
}

/// How the build part runs.
pub struct BuildEnv {
    /// Run builds at all (`--build`, `build = true`).
    pub enabled: bool,
    /// The build queue (`None`: directly).
    pub heavy_run: Option<String>,
    pub work_dir: PathBuf,
}

/// The status of a check from its items and controls: a definite `FAILED`
/// first, then a control that passed (`BLIND`: its `ok`s prove nothing),
/// then an `error`, then `unverified` when nothing was proved.
pub fn status_of(items: &[Item], controls: &[Item]) -> &'static str {
    if items
        .iter()
        .any(|i| matches!(i.verdict, Verdict::Failed(_)))
    {
        "FAILED"
    } else if controls.iter().any(|c| c.verdict == Verdict::Ok) {
        "BLIND"
    } else if items
        .iter()
        .chain(controls)
        .any(|i| matches!(i.verdict, Verdict::Error(_)))
    {
        "error"
    } else if !items.iter().any(|i| i.verdict == Verdict::Ok) {
        // Nothing was proved: only skipped lines (a build-only check in a
        // light run). Not `ok`.
        "unverified"
    } else {
        "ok"
    }
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(8)]
}

/// Runs one check against a forge.
pub fn run_check(check: &Check, forge: &dyn Forge, build: &BuildEnv) -> Report {
    let mut items = Vec::new();
    let mut controls = Vec::new();
    let mut report = Report {
        name: check.name.clone(),
        repo: check.repo.clone(),
        git_ref: check.git_ref.clone(),
        sha: None,
        pr: check.pr.clone(),
        status: "error",
        items: Vec::new(),
        controls: Vec::new(),
    };
    let head = forge.resolve(check.git_ref.as_deref());
    let (git_ref, sha) = match head {
        Ok(h) => h,
        Err(e) => {
            items.push(Item {
                kind: "ref",
                what: check
                    .git_ref
                    .clone()
                    .unwrap_or_else(|| "default branch".into()),
                verdict: Verdict::Error(e),
            });
            report.status = status_of(&items, &controls);
            report.items = items;
            return report;
        }
    };
    report.git_ref = Some(git_ref.clone());
    report.sha = Some(sha.clone());
    let control = control_text();

    // contains: every file read once.
    let mut files: HashMap<String, Read<Option<String>>> = HashMap::new();
    let mut control_file: Option<(String, String)> = None;
    for c in &check.contains {
        let pattern = match (&c.text, &c.regex) {
            (Some(t), _) => format!("{t:?}"),
            (None, Some(r)) => format!("/{r}/"),
            _ => String::new(),
        };
        let what = format!(
            "{}{}: {}{pattern}",
            c.file.as_deref().or(c.dir.as_deref()).unwrap_or_default(),
            if c.dir.is_some() { "/*" } else { "" },
            if c.absent { "no " } else { "" },
        );
        let regex = c
            .regex
            .as_deref()
            .map(|r| Regex::new(r).expect("checked in parse_config"));
        let paths: Read<Option<Vec<String>>> = match (&c.file, &c.dir) {
            (Some(f), _) => Ok(Some(vec![f.clone()])),
            (None, Some(d)) => forge.list(&sha, d),
            _ => Ok(None),
        };
        let verdict = match paths {
            Err(e) => Verdict::Error(e),
            Ok(None) => Verdict::Failed(format!(
                "no {} in {git_ref}",
                c.file.as_deref().or(c.dir.as_deref()).unwrap_or_default()
            )),
            Ok(Some(paths)) => {
                let mut texts = Vec::new();
                let mut err = None;
                let mut missing = None;
                for p in paths.iter().take(MAX_DIR_FILES) {
                    let got = files
                        .entry(p.clone())
                        .or_insert_with(|| forge.file(&sha, p))
                        .clone();
                    match got {
                        Ok(Some(t)) => texts.push((p.clone(), t)),
                        Ok(None) => missing = Some(p.clone()),
                        Err(e) => err = Some(e),
                    }
                }
                if let Some(e) = err {
                    Verdict::Error(e)
                } else if c.file.is_some() && missing.is_some() {
                    Verdict::Failed(format!("no {} in {git_ref}", missing.unwrap_or_default()))
                } else {
                    if control_file.is_none() {
                        control_file = texts.first().cloned();
                    }
                    let hits: Vec<&str> = texts
                        .iter()
                        .filter(|(_, t)| judge_text(t, c.text.as_deref(), regex.as_ref(), false))
                        .map(|(p, _)| p.as_str())
                        .collect();
                    let ok = if c.absent {
                        hits.is_empty()
                    } else {
                        !hits.is_empty()
                    };
                    if ok {
                        Verdict::Ok
                    } else if c.absent {
                        Verdict::Failed(format!("still there, in {}", hits.join(", ")))
                    } else if texts.is_empty() {
                        Verdict::Failed("the directory has no files".into())
                    } else {
                        Verdict::Failed(format!("not there at {}", short(&sha)))
                    }
                }
            }
        };
        items.push(Item {
            kind: "contains",
            what,
            verdict,
        });
    }
    if let Some((path, text)) = &control_file {
        controls.push(Item {
            kind: "contains",
            what: format!("{path}: a text no file holds"),
            verdict: if judge_text(text, Some(&control), None, false) {
                Verdict::Ok
            } else {
                Verdict::Failed("absent, as it must be".into())
            },
        });
    }

    // commit
    let mut titles: Option<Read<Vec<(String, String)>>> = None;
    let mut deepest = 0;
    for c in &check.commit {
        let depth = c.depth.unwrap_or(DEFAULT_TITLE_DEPTH);
        let (what, verdict) = match (&c.sha, &c.title) {
            (Some(s), _) => {
                let v = match forge.commit(s) {
                    Err(e) => Verdict::Error(e),
                    Ok(None) => Verdict::Failed("the repository has no such commit".into()),
                    Ok(Some(full)) => match forge.is_ancestor(&full, &sha) {
                        Err(e) => Verdict::Error(e),
                        Ok(true) => Verdict::Ok,
                        Ok(false) => Verdict::Failed(format!(
                            "{} is not in the history of {git_ref} (reverted, rebased, squashed? check by title)",
                            short(&full)
                        )),
                    },
                };
                (format!("sha {s}"), v)
            }
            (None, Some(t)) => {
                if titles.is_none() || depth > deepest {
                    titles = Some(forge.titles(&sha, depth));
                    deepest = depth;
                }
                let v = match titles.as_ref().expect("just read") {
                    Err(e) => Verdict::Error(e.clone()),
                    Ok(list) => match list
                        .iter()
                        .take(depth)
                        .find(|(_, have)| title_matches(have, t))
                    {
                        Some(_) => Verdict::Ok,
                        None => Verdict::Failed(format!(
                            "not among the last {} commits of {git_ref}",
                            list.len().min(depth)
                        )),
                    },
                };
                (format!("title {t:?}"), v)
            }
            _ => continue,
        };
        items.push(Item {
            kind: "commit",
            what,
            verdict,
        });
    }
    if !check.commit.is_empty() {
        let list = match &titles {
            Some(l) => l.clone(),
            None => forge.titles(&sha, 50),
        };
        controls.push(Item {
            kind: "commit",
            what: "a title no commit has".into(),
            verdict: match list {
                Err(e) => Verdict::Error(e),
                Ok(l) if l.is_empty() => Verdict::Error("the branch has no commits to read".into()),
                Ok(l) if l.iter().any(|(_, t)| title_matches(t, &control)) => Verdict::Ok,
                Ok(_) => Verdict::Failed("not found, as it must be".into()),
            },
        });
    }

    // build
    if let Some(b) = &check.build {
        if build.enabled || b.auto {
            let (item, ctl) = run_build(check, b, &git_ref, &sha, build, &control);
            items.push(item);
            controls.extend(ctl);
        } else {
            items.push(Item {
                kind: "build",
                what: b.command.clone(),
                verdict: Verdict::Skipped("light run (--build to build)".into()),
            });
        }
    }

    report.status = status_of(&items, &controls);
    report.items = items;
    report.controls = controls;
    report
}

/// The clone, the build and the verify command of one check.
fn run_build(
    check: &Check,
    b: &BuildCheck,
    git_ref: &str,
    sha: &str,
    env: &BuildEnv,
    control: &str,
) -> (Item, Option<Item>) {
    let item = |v| Item {
        kind: "build",
        what: b.command.clone(),
        verdict: v,
    };
    let dir = env.work_dir.join(&check.name);
    let timeout = Duration::from_secs(b.timeout_s.unwrap_or(3600));
    if let Err(e) = fetch_clone(&check.repo, git_ref, sha, &dir) {
        return (item(Verdict::Error(e)), None);
    }
    let queued = |cmd: &str| -> Vec<String> {
        let mut argv = Vec::new();
        if let Some(h) = env.heavy_run.as_deref().filter(|h| !h.is_empty()) {
            argv.push(h.to_string());
        }
        argv.extend(["sh".to_string(), "-c".to_string(), cmd.to_string()]);
        argv
    };
    let log = |what: &str, r: &Ran| {
        let path = env.work_dir.join(format!("{}.{what}.log", check.name));
        let _ = std::fs::write(&path, format!("{}{}", r.stdout, r.stderr));
        path
    };
    let r = match run_in(&queued(&b.command), Some(&dir), None, timeout) {
        Ok(r) => r,
        Err(e) => return (item(Verdict::Failed(format!("build: {e}"))), None),
    };
    let build_log = log("build", &r);
    if r.code != 0 {
        return (
            item(Verdict::Failed(format!(
                "the build exited {} at {}, see {}",
                r.code,
                short(sha),
                build_log.display()
            ))),
            None,
        );
    }
    let Some(verify) = &b.verify else {
        return (item(Verdict::Ok), None);
    };
    let r = match run_in(&queued(verify), Some(&dir), None, timeout) {
        Ok(r) => r,
        Err(e) => return (item(Verdict::Failed(format!("verify: {e}"))), None),
    };
    let verify_log = log("verify", &r);
    let output = format!("{}{}", r.stdout, r.stderr);
    let expect_exit = b.expect_exit.unwrap_or(0);
    let verdict = match judge_run(r.code, &output, expect_exit, b.expect_output.as_deref()) {
        Verdict::Failed(why) => Verdict::Failed(format!(
            "verify {why} at {}, see {}",
            short(sha),
            verify_log.display()
        )),
        v => v,
    };
    // The control judges the same run against an output it cannot have.
    let ctl = Item {
        kind: "build",
        what: "verify judged against an output it cannot have".into(),
        verdict: match judge_run(r.code, &output, expect_exit, Some(control)) {
            Verdict::Ok => Verdict::Ok,
            _ => Verdict::Failed("rejected, as it must be".into()),
        },
    };
    (item(verdict), Some(ctl))
}

fn git_out(dir: &Path, args: &[&str]) -> Option<String> {
    let mut argv = vec!["git".to_string()];
    argv.extend(args.iter().map(|a| a.to_string()));
    let r = run_in(&argv, Some(dir), None, API_TIMEOUT).ok()?;
    (r.code == 0).then(|| r.stdout.trim().to_string())
}

/// A shallow clone of the commit `sha` (the head the light checks read) at
/// `dir`, kept between runs: fetched again and reset; ignored files (build
/// trees) stay. The commit is fetched by its SHA, so a branch that moves on
/// meanwhile does not change what is built; a server that refuses to give a
/// commit by SHA gets the branch `git_ref` fetched instead, and if its head
/// is no longer `sha`, that is an `Err`: the build would check another
/// commit than the light checks did.
pub fn fetch_clone(repo: &str, git_ref: &str, sha: &str, dir: &Path) -> Read<()> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let url = match local_path(repo) {
        Some(p) => format!("file://{}", absolute(&p)?),
        None => repo.to_string(),
    };
    let git = |args: &[&str], timeout: Duration| -> Read<()> {
        let mut argv = vec!["git".to_string()];
        argv.extend(args.iter().map(|a| a.to_string()));
        let r = run_in(&argv, Some(dir), None, timeout)?;
        if r.code != 0 {
            return Err(format!("git {}: {}", args.join(" "), r.stderr.trim()));
        }
        Ok(())
    };
    if !dir.join(".git").exists() {
        git(&["init", "-q"], API_TIMEOUT)?;
    }
    if git(&["remote", "set-url", "origin", &url], API_TIMEOUT).is_err() {
        git(&["remote", "add", "origin", &url], API_TIMEOUT)?;
    }
    let fetch = |what: &str| -> Read<()> {
        let mut last = String::new();
        for attempt in 0..2 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_secs(5));
            }
            let args = ["fetch", "-q", "--depth", "1", "--no-tags", "origin", what];
            match git(&args, FETCH_TIMEOUT) {
                Ok(()) => return Ok(()),
                Err(e) => last = e,
            }
        }
        Err(last)
    };
    if let Err(by_sha) = fetch(sha) {
        fetch(git_ref).map_err(|e| format!("{by_sha}; by branch: {e}"))?;
    }
    git(&["reset", "-q", "--hard", "FETCH_HEAD"], API_TIMEOUT)?;
    git(&["clean", "-q", "-fd"], API_TIMEOUT)?;
    let head = git_out(dir, &["rev-parse", "HEAD"]).unwrap_or_default();
    if head != sha {
        return Err(format!(
            "the branch moved on to {} after the light checks read {}; run again",
            short(&head),
            short(sha)
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The command

/// The text report.
pub fn render(reports: &[Report], builds: bool) -> String {
    let mut s = String::new();
    let wide = reports.iter().map(|r| r.name.len()).max().unwrap_or(0);
    for r in reports {
        s.push_str(&format!(
            "{:<7} {:<wide$}  {} {}@{}\n",
            r.status,
            r.name,
            r.repo,
            r.git_ref.as_deref().unwrap_or("?"),
            r.sha.as_deref().map(short).unwrap_or("?"),
        ));
        if let Some(pr) = &r.pr {
            s.push_str(&format!("        {:<wide$}  {pr}\n", ""));
        }
        for i in &r.items {
            s.push_str(&format!(
                "          {:<7} {} {}",
                i.verdict.word(),
                i.kind,
                i.what
            ));
            if let Some(why) = i.verdict.reason() {
                s.push_str(&format!(" — {why}"));
            }
            s.push('\n');
        }
        for c in &r.controls {
            let word = match &c.verdict {
                Verdict::Ok => "BLIND",
                Verdict::Failed(_) => "ok",
                Verdict::Error(_) => "error",
                Verdict::Skipped(_) => "skipped",
            };
            s.push_str(&format!(
                "          {word:<7} control {}: {}",
                c.kind, c.what
            ));
            match &c.verdict {
                Verdict::Ok => s.push_str(" — passed, so its check proves nothing"),
                Verdict::Error(e) => s.push_str(&format!(" — {e}")),
                _ => {}
            }
            s.push('\n');
        }
    }
    let count = |w: &str| reports.iter().filter(|r| r.status == w).count();
    let skipped = reports
        .iter()
        .flat_map(|r| &r.items)
        .filter(|i| matches!(i.verdict, Verdict::Skipped(_)))
        .count();
    s.push_str(&format!(
        "upstream-main: {} ok, {} FAILED, {} BLIND, {} error, {} unverified of {} checks ({})\n",
        count("ok"),
        count("FAILED"),
        count("BLIND"),
        count("error"),
        count("unverified"),
        reports.len(),
        if builds {
            "with builds".to_string()
        } else if skipped > 0 {
            format!("light; {skipped} build(s) skipped, --build to run them")
        } else {
            "light".to_string()
        }
    ));
    s
}

/// The exit code: 1 any `FAILED`, 4 any `BLIND`, 3 any `error`, 5 any
/// `unverified` (a check that proved nothing), else 0.
pub fn exit_code(reports: &[Report]) -> i32 {
    let any = |w: &str| reports.iter().any(|r| r.status == w);
    if any("FAILED") {
        1
    } else if any("BLIND") {
        4
    } else if any("error") {
        3
    } else if any("unverified") {
        5
    } else {
        0
    }
}

const USAGE: &str = "usage: brighella upstream-main --config FILE [--only NAME]… [--build] [--json] [--work-dir DIR]";

/// `brighella upstream-main …`: the exit code.
pub fn main(args: &[String]) -> i32 {
    let mut config = None;
    let mut only = Vec::new();
    let mut build = false;
    let mut as_json = false;
    let mut work_dir = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (key, inline) = match a.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = |name: &str| {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or(name.to_string())
        };
        match key {
            "--config" => match value("--config") {
                Ok(v) => config = Some(v),
                Err(_) => return usage("--config needs a file"),
            },
            "--only" => match value("--only") {
                Ok(v) => only.extend(v.split(',').map(str::to_string)),
                Err(_) => return usage("--only needs a name"),
            },
            "--work-dir" => match value("--work-dir") {
                Ok(v) => work_dir = Some(v),
                Err(_) => return usage("--work-dir needs a directory"),
            },
            "--build" => build = true,
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("{USAGE}\n(see docs/upstream-main.md)");
                return 0;
            }
            other => return usage(&format!("unknown argument {other:?}")),
        }
    }
    let Some(config) = config else {
        return usage("--config FILE is required");
    };
    let text = match std::fs::read_to_string(&config) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("upstream-main: {config}: {e}");
            return 2;
        }
    };
    let cfg = match parse_config(&text) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("upstream-main: {config}: {e}");
            return 2;
        }
    };
    for o in &only {
        if !cfg.checks.iter().any(|c| &c.name == o) {
            eprintln!("upstream-main: no check named {o:?} in {config}");
            return 2;
        }
    }
    let env = BuildEnv {
        enabled: build || cfg.build,
        heavy_run: Some(
            cfg.tools
                .heavy_run
                .clone()
                .unwrap_or_else(|| "heavy-run".into()),
        ),
        work_dir: PathBuf::from(expand_home(
            work_dir
                .as_deref()
                .or(cfg.tools.work_dir.as_deref())
                .unwrap_or("~/build/upstream-main"),
        )),
    };
    let mut reports = Vec::new();
    for c in cfg
        .checks
        .iter()
        .filter(|c| only.is_empty() || only.contains(&c.name))
    {
        let report = match forge_for(c) {
            Ok(f) => run_check(c, f.as_ref(), &env),
            Err(e) => Report {
                name: c.name.clone(),
                repo: c.repo.clone(),
                git_ref: c.git_ref.clone(),
                sha: None,
                pr: c.pr.clone(),
                status: "error",
                items: vec![Item {
                    kind: "repo",
                    what: c.repo.clone(),
                    verdict: Verdict::Error(e),
                }],
                controls: Vec::new(),
            },
        };
        if !as_json {
            eprint!(
                "{}",
                render(std::slice::from_ref(&report), env.enabled)
                    .lines()
                    .next()
                    .map(|l| format!("{l}\n"))
                    .unwrap_or_default()
            );
        }
        reports.push(report);
    }
    if as_json {
        let count = |w: &str| reports.iter().filter(|r| r.status == w).count();
        let v = serde_json::json!({
            "checks": reports,
            "summary": {
                "ok": count("ok"), "failed": count("FAILED"),
                "blind": count("BLIND"), "error": count("error"),
                "unverified": count("unverified"),
                "builds": env.enabled,
            },
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        print!("{}", render(&reports, env.enabled));
    }
    exit_code(&reports)
}

fn usage(why: &str) -> i32 {
    eprintln!("upstream-main: {why}\n{USAGE}");
    2
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// A forge whose API answers come from a table (path → body; absent: 404;
    /// a body `ERR:…`: a network error).
    fn fixture(answers: &[(&str, &str)]) -> Getter {
        let map: HashMap<String, String> = answers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Box::new(move |p: &str| match map.get(p) {
            None => Ok(None),
            Some(v) => match v.strip_prefix("ERR:") {
                Some(e) => Err(e.to_string()),
                None => Ok(Some(v.clone())),
            },
        })
    }

    const HEAD: &str = "1111111111111111111111111111111111111111";
    const OURS: &str = "98df94c1834813f9876833d1d0e32bf310b260f7";

    fn github(extra: &[(&str, &str)]) -> GitHub {
        let mut a: Vec<(&str, &str)> = vec![
            ("repos/o/r", r#"{"default_branch":"main"}"#),
            ("repos/o/r/commits/main", r#"{"sha":"1111111111111111111111111111111111111111"}"#),
            (
                "raw:repos/o/r/contents/app.desktop?ref=1111111111111111111111111111111111111111",
                "[Desktop Entry]\nName=App\nKeywords[ru]=обои;\nOnlyShowIn=Deepin;DDE;\n",
            ),
            (
                "repos/o/r/commits/98df94c",
                r#"{"sha":"98df94c1834813f9876833d1d0e32bf310b260f7"}"#,
            ),
            (
                "repos/o/r/compare/98df94c1834813f9876833d1d0e32bf310b260f7...1111111111111111111111111111111111111111",
                r#"{"status":"ahead"}"#,
            ),
            (
                "repos/o/r/commits?sha=1111111111111111111111111111111111111111&per_page=100&page=1",
                r#"[{"sha":"1111111111111111111111111111111111111111","commit":{"message":"profiles: replace baka-mplayer with haruna in LXQt (#68)\n\nbody"}},
                    {"sha":"2222222222222222222222222222222222222222","commit":{"message":"older"}}]"#,
            ),
        ];
        a.extend_from_slice(extra);
        GitHub {
            slug: "o/r".into(),
            get: fixture(&a),
        }
    }

    fn light() -> BuildEnv {
        BuildEnv {
            enabled: false,
            heavy_run: None,
            work_dir: PathBuf::from("/nonexistent"),
        }
    }

    fn check(toml_text: &str) -> Check {
        let cfg = parse_config(toml_text).unwrap();
        cfg.checks.into_iter().next().unwrap()
    }

    #[test]
    fn judges_text_regex_and_absence() {
        let t = "Name=App\nOnlyShowIn=Deepin;DDE;\n";
        assert!(judge_text(t, Some("OnlyShowIn=Deepin;DDE;"), None, false));
        assert!(!judge_text(t, Some("OnlyShowIn=GNOME;"), None, false));
        assert!(judge_text(t, Some("baka-mplayer"), None, true));
        assert!(!judge_text(t, Some("Name=App"), None, true));
        let r = Regex::new(r"(?m)^OnlyShowIn=.*DDE;$").unwrap();
        assert!(judge_text(t, None, Some(&r), false));
        let r = Regex::new(r"(?m)^Keywords\[ru\]=").unwrap();
        assert!(!judge_text(t, None, Some(&r), false));
    }

    #[test]
    fn titles_match_squashes_only() {
        assert!(title_matches(
            "ui: grow the field (#520)",
            "ui: grow the field"
        ));
        assert!(title_matches("ui: grow the field", "ui: grow the field"));
        assert!(!title_matches(
            "ui: grow the field more",
            "ui: grow the field"
        ));
        assert!(!title_matches(
            "ui: grow the field (#x)",
            "ui: grow the field"
        ));
        assert!(!title_matches(
            "Revert \"ui: grow the field\"",
            "ui: grow the field"
        ));
    }

    #[test]
    fn verify_judged_by_exit_and_output() {
        assert_eq!(judge_run(0, "valid", 0, Some("valid")), Verdict::Ok);
        assert!(matches!(judge_run(1, "valid", 0, None), Verdict::Failed(_)));
        assert!(matches!(
            judge_run(0, "nope", 0, Some("valid")),
            Verdict::Failed(_)
        ));
    }

    #[test]
    fn a_merged_change_on_github_is_ok_and_its_controls_fail() {
        let c = check(
            r#"
            [[check]]
            name = "x"
            repo = "https://github.com/o/r"
            [[check.contains]]
            file = "app.desktop"
            text = "Keywords[ru]="
            [[check.contains]]
            file = "app.desktop"
            text = "baka-mplayer"
            absent = true
            [[check.commit]]
            sha = "98df94c"
            [[check.commit]]
            title = "profiles: replace baka-mplayer with haruna in LXQt"
            "#,
        );
        let r = run_check(&c, &github(&[]), &light());
        assert_eq!(
            r.status,
            "ok",
            "{}",
            render(std::slice::from_ref(&r), false)
        );
        assert_eq!(r.git_ref.as_deref(), Some("main"));
        assert_eq!(r.items.len(), 4);
        assert_eq!(r.controls.len(), 2);
        assert!(r
            .controls
            .iter()
            .all(|c| matches!(c.verdict, Verdict::Failed(_))));
    }

    #[test]
    fn a_lost_change_is_failed_not_error() {
        let c = check(
            r#"
            [[check]]
            name = "x"
            repo = "https://github.com/o/r"
            [[check.contains]]
            file = "app.desktop"
            text = "OnlyShowIn=GNOME;"
            [[check.contains]]
            file = "gone.desktop"
            text = "x"
            [[check.commit]]
            sha = "deadbeef"
            [[check.commit]]
            title = "a title nobody wrote"
            "#,
        );
        let r = run_check(&c, &github(&[]), &light());
        assert_eq!(r.status, "FAILED");
        assert!(
            r.items
                .iter()
                .all(|i| matches!(i.verdict, Verdict::Failed(_))),
            "{:?}",
            r.items
        );
        assert_eq!(exit_code(&[r]), 1);
    }

    #[test]
    fn a_commit_out_of_the_branch_is_failed() {
        let c = check(
            "[[check]]\nname = \"x\"\nrepo = \"https://github.com/o/r\"\n[[check.commit]]\nsha = \"98df94c\"\n",
        );
        let f = github(&[(
            "repos/o/r/compare/98df94c1834813f9876833d1d0e32bf310b260f7...1111111111111111111111111111111111111111",
            r#"{"status":"diverged"}"#,
        )]);
        let r = run_check(&c, &f, &light());
        assert!(
            matches!(&r.items[0].verdict, Verdict::Failed(w) if w.contains("not in the history"))
        );
    }

    #[test]
    fn an_unreadable_branch_is_error_not_failed() {
        let c = check(
            "[[check]]\nname = \"x\"\nrepo = \"https://github.com/o/r\"\n[[check.contains]]\nfile = \"app.desktop\"\ntext = \"x\"\n",
        );
        let f = github(&[(
            "raw:repos/o/r/contents/app.desktop?ref=1111111111111111111111111111111111111111",
            "ERR:gh api: connection reset",
        )]);
        let r = run_check(&c, &f, &light());
        assert_eq!(r.status, "error");
        assert!(matches!(&r.items[0].verdict, Verdict::Error(e) if e.contains("connection reset")));
        assert_eq!(exit_code(&[r]), 3);
        // The repository itself unreachable.
        let f = GitHub {
            slug: "o/r".into(),
            get: fixture(&[("repos/o/r", "ERR:timeout")]),
        };
        let r = run_check(&c, &f, &light());
        assert_eq!(r.status, "error");
        assert_eq!(r.items[0].kind, "ref");
    }

    #[test]
    fn a_control_that_passes_makes_the_check_blind() {
        let ok = |kind| Item {
            kind,
            what: String::new(),
            verdict: Verdict::Ok,
        };
        let failed = |kind| Item {
            kind,
            what: String::new(),
            verdict: Verdict::Failed("absent".into()),
        };
        assert_eq!(status_of(&[ok("contains")], &[failed("contains")]), "ok");
        assert_eq!(status_of(&[ok("contains")], &[ok("contains")]), "BLIND");
        assert_eq!(
            status_of(&[failed("contains")], &[ok("contains")]),
            "FAILED"
        );
    }

    #[test]
    fn a_directory_is_searched_file_by_file() {
        let c = check(
            "[[check]]\nname = \"x\"\nrepo = \"https://github.com/o/r\"\n[[check.contains]]\ndir = \"x11\"\ntext = \"_NET_WM_ICON\"\n",
        );
        let f = github(&[
            (
                "repos/o/r/contents/x11?ref=1111111111111111111111111111111111111111",
                r#"[{"type":"file","path":"x11/a.cpp"},{"type":"dir","path":"x11/ffi"},{"type":"file","path":"x11/icon.cppm"}]"#,
            ),
            (
                "raw:repos/o/r/contents/x11/a.cpp?ref=1111111111111111111111111111111111111111",
                "nothing",
            ),
            (
                "raw:repos/o/r/contents/x11/icon.cppm?ref=1111111111111111111111111111111111111111",
                "XInternAtom(native, \"_NET_WM_ICON\", 0)",
            ),
        ]);
        let r = run_check(&c, &f, &light());
        assert_eq!(r.status, "ok", "{:?}", r.items);
    }

    #[test]
    fn gitlab_answers_are_read() {
        let base = "https://gitlab.example/api/v4/projects/g%2Fp";
        let f =
            GitLab {
                base: base.into(),
                get: {
                    let a: Vec<(String, String)> =
                        vec![
                    (base.into(), r#"{"default_branch":"main"}"#.into()),
                    (format!("{base}/repository/commits/main"), format!(r#"{{"id":"{HEAD}"}}"#)),
                    (
                        format!("{base}/repository/files/data%2Fapp.desktop/raw?ref={HEAD}"),
                        "OnlyShowIn=Deepin;DDE;".into(),
                    ),
                    (format!("{base}/repository/commits/98df94c"), format!(r#"{{"id":"{OURS}"}}"#)),
                    (
                        format!("{base}/repository/merge_base?refs%5B%5D={OURS}&refs%5B%5D={HEAD}"),
                        format!(r#"{{"id":"{OURS}"}}"#),
                    ),
                    (
                        format!("{base}/repository/commits?ref_name={HEAD}&per_page=100&page=1"),
                        format!(r#"[{{"id":"{HEAD}","title":"fix: the thing"}}]"#),
                    ),
                ];
                    let map: HashMap<String, String> = a.into_iter().collect();
                    Box::new(move |p: &str| Ok(map.get(p).cloned()))
                },
            };
        let c = check(
            r#"
            [[check]]
            name = "x"
            repo = "https://gitlab.example/g/p"
            [[check.contains]]
            file = "data/app.desktop"
            text = "OnlyShowIn=Deepin;DDE;"
            [[check.commit]]
            sha = "98df94c"
            [[check.commit]]
            title = "fix: the thing"
            "#,
        );
        let r = run_check(&c, &f, &light());
        assert_eq!(r.status, "ok", "{:?}", r.items);
    }

    #[test]
    fn repo_urls_are_classified() {
        assert_eq!(
            classify_repo("https://github.com/vecren/vui.git", None).unwrap(),
            ("github".into(), "github.com".into(), "vecren/vui".into())
        );
        assert_eq!(
            classify_repo(
                "https://gitlab.archlinux.org/archlinux/packaging/packages/po4a",
                None
            )
            .unwrap(),
            (
                "gitlab".into(),
                "gitlab.archlinux.org".into(),
                "archlinux/packaging/packages/po4a".into()
            )
        );
        assert_eq!(classify_repo("file:///srv/r", None).unwrap().0, "git");
        assert!(classify_repo("git@github.com:o/r", None).is_err());
        assert_eq!(pct("a b/ü", true), "a%20b/%C3%BC");
        assert_eq!(pct("g/p", false), "g%2Fp");
    }

    #[test]
    fn bad_files_are_refused() {
        let bad = [
            "[[check]]\nname = \"../x\"\nrepo = \"/r\"\n[[check.commit]]\ntitle = \"t\"\n",
            "[[check]]\nname = \"x\"\nrepo = \"/r\"\n",
            "[[check]]\nname = \"x\"\nrepo = \"/r\"\n[[check.contains]]\nfile = \"f\"\n",
            "[[check]]\nname = \"x\"\nrepo = \"/r\"\n[[check.contains]]\nfile = \"f\"\nregex = \"(\"\n",
            "[[check]]\nname = \"x\"\nrepo = \"/r\"\n[[check.commit]]\nsha = \"zz\"\n",
            "[[check]]\nname = \"x\"\nrepo = \"/r\"\n[[check.commit]]\ntitle = \"t\"\n[[check]]\nname = \"x\"\nrepo = \"/r\"\n[[check.commit]]\ntitle = \"t\"\n",
            "[[check]]\nname = \"x\"\nrepo = \"/r\"\nsurprise = 1\n[[check.commit]]\ntitle = \"t\"\n",
        ];
        for b in bad {
            assert!(parse_config(b).is_err(), "accepted: {b}");
        }
    }

    #[test]
    fn the_example_file_parses() {
        let text = include_str!("../docs/upstream-main.example.toml");
        let cfg = parse_config(text).unwrap();
        assert!(cfg.checks.len() >= 5);
    }

    // --- A local repository: commit, contains and build through real git.

    fn scratch(name: &str) -> PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-upstream-main")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sh(dir: &Path, script: &str) {
        let o = Command::new("sh")
            .args(["-c", script])
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{script}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }

    /// A repository with our change merged, then a later commit on top.
    fn upstream(name: &str) -> (PathBuf, String) {
        let root = scratch(name);
        let repo = root.join("upstream");
        std::fs::create_dir_all(&repo).unwrap();
        sh(
            &repo,
            "git init -q -b main && printf 'Name=App\\n' > app.desktop && git add . && git commit -qm 'initial' \
             && printf 'Name=App\\nKeywords[ru]=обои;\\n' > app.desktop \
             && printf '#!/bin/sh\\ngrep -c Keywords app.desktop\\n' > check.sh && git add . \
             && git commit -qm 'packaging: findable by keywords' \
             && echo later > NEWS && git add . && git commit -qm 'later work'",
        );
        let ours = Command::new("git")
            .args(["-C", repo.to_str().unwrap(), "rev-parse", "HEAD~1"])
            .output()
            .unwrap();
        (
            root,
            String::from_utf8_lossy(&ours.stdout).trim().to_string(),
        )
    }

    #[test]
    fn a_local_repository_through_git() {
        let (root, ours) = upstream("local");
        let repo = root.join("upstream");
        let c = check(&format!(
            r#"
            [[check]]
            name = "local"
            repo = "file://{}"
            [[check.contains]]
            file = "app.desktop"
            regex = '(?m)^Keywords\[ru\]='
            [[check.commit]]
            sha = "{}"
            [[check.commit]]
            title = "packaging: findable by keywords"
            "#,
            repo.display(),
            &ours[..10]
        ));
        let f = LocalGit { dir: repo.clone() };
        let r = run_check(&c, &f, &light());
        assert_eq!(
            r.status,
            "ok",
            "{}",
            render(std::slice::from_ref(&r), false)
        );
        assert_eq!(r.controls.len(), 2);

        // The change reverted upstream: the same check now fails.
        sh(&repo, "git revert --no-edit HEAD~1 >/dev/null");
        let c = check(&format!(
            "[[check]]\nname = \"local\"\nrepo = \"file://{}\"\n[[check.contains]]\nfile = \"app.desktop\"\ntext = \"Keywords[ru]=\"\n",
            repo.display()
        ));
        let r = run_check(&c, &f, &light());
        assert_eq!(r.status, "FAILED");

        // A commit on another branch is in the repository but not in main.
        sh(&repo, "git checkout -q -b side && echo x > side && git add . && git commit -qm side && git checkout -q main");
        let side = Command::new("git")
            .args(["-C", repo.to_str().unwrap(), "rev-parse", "side"])
            .output()
            .unwrap();
        let side = String::from_utf8_lossy(&side.stdout).trim().to_string();
        let c = check(&format!(
            "[[check]]\nname = \"local\"\nrepo = \"file://{}\"\n[[check.commit]]\nsha = \"{side}\"\n",
            repo.display()
        ));
        let r = run_check(&c, &f, &light());
        assert!(
            matches!(&r.items[0].verdict, Verdict::Failed(w) if w.contains("not in the history"))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_build_clones_builds_verifies_and_is_kept() {
        let (root, _) = upstream("build");
        let repo = root.join("upstream");
        let env = BuildEnv {
            enabled: true,
            heavy_run: None,
            work_dir: root.join("work"),
        };
        let toml_text = |verify: &str, expect: &str| {
            format!(
                r#"
                [[check]]
                name = "b"
                repo = "file://{}"
                [check.build]
                command = "mkdir -p out && cp app.desktop out/ && echo built"
                verify = "{verify}"
                expect_output = "{expect}"
                timeout_s = 60
                "#,
                repo.display()
            )
        };
        let f = LocalGit { dir: repo.clone() };
        let c = check(&toml_text("sh check.sh", "1"));
        let r = run_check(&c, &f, &env);
        assert_eq!(r.status, "ok", "{}", render(std::slice::from_ref(&r), true));
        assert!(matches!(r.controls[0].verdict, Verdict::Failed(_)));
        assert!(env.work_dir.join("b/out/app.desktop").exists());
        assert!(env.work_dir.join("b.build.log").exists());

        // Upstream moves on; the kept clone follows it.
        sh(
            &repo,
            "sed -i '/Keywords/d' app.desktop && git commit -qam 'drop keywords'",
        );
        let r = run_check(&c, &f, &env);
        assert_eq!(
            r.status,
            "FAILED",
            "{}",
            render(std::slice::from_ref(&r), true)
        );
        let head = Command::new("git")
            .args(["-C", repo.to_str().unwrap(), "rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert_eq!(
            git_out(&env.work_dir.join("b"), &["rev-parse", "HEAD"]).unwrap(),
            String::from_utf8_lossy(&head.stdout).trim()
        );

        // A build that breaks is FAILED; a repository that cannot be fetched
        // is error.
        let mut c2 = c.clone();
        c2.build.as_mut().unwrap().command = "exit 7".into();
        let r = run_check(&c2, &f, &env);
        assert!(matches!(&r.items[0].verdict, Verdict::Failed(w) if w.contains("exited 7")));
        let mut c3 = c.clone();
        c3.repo = format!("file://{}/nowhere", root.display());
        let r = run_check(&c3, &f, &env);
        assert!(
            matches!(r.items[0].verdict, Verdict::Error(_)),
            "{:?}",
            r.items
        );

        // Without --build the build is skipped and the check stays light.
        let r = run_check(&c, &f, &light());
        assert!(matches!(r.items[0].verdict, Verdict::Skipped(_)));
        // A check whose only line is that build proved nothing: not ok.
        assert_eq!(r.status, "unverified");
        assert_eq!(exit_code(&[r]), 5);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_hanging_command_is_stopped() {
        let argv: Vec<String> = ["sh", "-c", "sleep 30"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let t = Instant::now();
        let e = run(&argv, None, Duration::from_millis(300)).err().unwrap();
        assert!(e.contains("stopped"));
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn an_empty_checks_file_is_refused() {
        assert!(parse_config("").is_err());
        assert!(parse_config("build = true\n[tools]\nheavy_run = \"\"\n").is_err());
    }

    #[test]
    fn a_github_enterprise_host_is_kept() {
        assert_eq!(
            classify_repo("https://ghe.example.org/team/tool", Some("github")).unwrap(),
            (
                "github".into(),
                "ghe.example.org".into(),
                "team/tool".into()
            )
        );
        let argv = gh_argv("ghe.example.org", "raw:repos/team/tool/contents/f");
        let at = argv
            .iter()
            .position(|a| a == "--hostname")
            .expect("--hostname");
        assert_eq!(argv[at + 1], "ghe.example.org");
        assert_eq!(argv.last().unwrap(), "repos/team/tool/contents/f");
        assert!(!gh_argv("github.com", "repos/o/r").contains(&"--hostname".to_string()));
    }

    #[test]
    fn a_relative_local_repository_is_found_from_the_working_directory() {
        let (root, _) = upstream("relative");
        // Tests run in the package's directory; the path is relative to it.
        let rel = format!(
            "./{}",
            root.join("upstream")
                .strip_prefix(env!("CARGO_MANIFEST_DIR"))
                .unwrap()
                .display()
        );
        let (kind, _, path) = classify_repo(&rel, None).unwrap();
        assert_eq!(kind, "git");
        assert!(Path::new(&path).is_absolute());
        let f = LocalGit { dir: path.into() };
        let (_, head) = f.resolve(None).unwrap();
        let work = root.join("work/rel");
        fetch_clone(&rel, "main", &head, &work).unwrap();
        assert_eq!(git_out(&work, &["rev-parse", "HEAD"]).unwrap(), head);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_build_is_pinned_to_the_commit_the_light_checks_read() {
        let (root, _) = upstream("pinned");
        let repo = root.join("upstream");
        let url = format!("file://{}", repo.display());
        let f = LocalGit { dir: repo.clone() };
        let (_, read) = f.resolve(None).unwrap();
        // The branch moves on after the light checks read it.
        sh(&repo, "echo newer > NEWS && git commit -qam 'newer'");
        let work = root.join("work/p");
        fetch_clone(&url, "main", &read, &work).unwrap();
        assert_eq!(git_out(&work, &["rev-parse", "HEAD"]).unwrap(), read);
        // A commit the server does not give: the branch's head is not it, so
        // the build must not go on as if it were.
        let e = fetch_clone(&url, "main", &"0".repeat(40), &work).unwrap_err();
        assert!(e.contains("moved on"), "{e}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_background_child_holding_the_pipes_does_not_outlast_the_deadline() {
        let argv: Vec<String> = ["sh", "-c", "sleep 30 & echo done"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let t = Instant::now();
        let r = run(&argv, None, Duration::from_secs(2)).unwrap();
        assert_eq!(r.code, 0);
        assert_eq!(r.stdout.trim(), "done");
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }
}
