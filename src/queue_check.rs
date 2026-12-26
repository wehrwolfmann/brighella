//! `brighella queue-check` — which items of a work queue are already done.
//!
//! A queue of tasks (a plan, a handoff, a to-do list) goes stale: a pull
//! request gets rebased, a branch merged, a document written, and the line
//! stays. Offering such a task again wastes a person's time. This command
//! looks at the signs each item names and says, per item, whether it is
//! **already done**, **partly done**, **not done**, or **can't be checked**
//! (and why): a sign it could not read is never taken for "not done".
//!
//! The signs:
//!
//! * `pr = "owner/repo#N"` — merged / open / closed (`want` says what counts
//!   as done: `merged`, the default; `open`, filed; `rebased`, open and not
//!   behind its base, or merged);
//! * `pr_head = "owner/repo@user:branch"` — the pull requests from that head,
//!   any state, read page by page;
//! * `issue = "owner/repo#N"` — closed as completed (a pull request behind
//!   the number is checked as one);
//! * `branch = "repo-path:branch"` (+ `into`, default the remote's HEAD) —
//!   merged into `into`, looked up locally and on every remote, also when it
//!   came in squashed or rebased;
//! * `commit = "repo-path:sha"` (+ `into`) — there, and in `into`;
//! * `file = "repo-path:path"` (+ `contains`, + `at = "rev"`) — the file
//!   holds the text, in the working tree or at a revision.
//!
//! See docs/queue-check.md.

use crate::gh::{run_once, short, Gh, Hand};
use crate::j2me::expand;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

const USAGE: &str = "usage: brighella queue-check FILE [--fetch] [--json] [--gh PATH]";

// ─────────────────────────────────────────────────────────────────────────────
// The queue
// ─────────────────────────────────────────────────────────────────────────────

/// One `[[item]]` of a TOML queue, or the keys of one list line.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemConfig {
    pub title: String,
    pub pr: Option<String>,
    pub pr_head: Option<String>,
    pub want: Option<String>,
    pub issue: Option<String>,
    pub branch: Option<String>,
    pub into: Option<String>,
    pub commit: Option<String>,
    pub file: Option<String>,
    pub contains: Option<String>,
    pub at: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueToml {
    #[serde(default)]
    item: Vec<ItemConfig>,
}

/// What counts as done for a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Want {
    Merged,
    Open,
    Rebased,
}

/// One thing to look at.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "sign", rename_all = "snake_case")]
pub enum Signal {
    Pr {
        repo: String,
        number: u64,
        want: Want,
    },
    PrHead {
        repo: String,
        head: String,
        want: Want,
    },
    /// An issue, or a pull request behind the number (a bare `owner/repo#N`).
    Issue {
        repo: String,
        number: u64,
        want: Want,
    },
    Branch {
        repo: PathBuf,
        branch: String,
        into: Option<String>,
    },
    Commit {
        repo: PathBuf,
        sha: String,
        into: Option<String>,
    },
    File {
        repo: PathBuf,
        path: String,
        contains: Option<String>,
        at: Option<String>,
    },
}

impl Signal {
    /// How it reads in the report.
    pub fn describe(&self) -> String {
        match self {
            Signal::Pr { repo, number, .. } => format!("pr {repo}#{number}"),
            Signal::PrHead { repo, head, .. } => format!("pr from {head} in {repo}"),
            Signal::Issue { repo, number, .. } => format!("{repo}#{number}"),
            Signal::Branch { repo, branch, .. } => {
                format!("branch {}:{branch}", short_path(repo))
            }
            Signal::Commit { repo, sha, .. } => format!("commit {}:{}", short_path(repo), sha),
            Signal::File {
                repo,
                path,
                contains,
                at,
            } => {
                let mut s = format!("file {}:{path}", short_path(repo));
                if let Some(a) = at {
                    s.push_str(&format!(" at {a}"));
                }
                if let Some(c) = contains {
                    s.push_str(&format!(" contains \"{}\"", short(c, 60)));
                }
                s
            }
        }
    }

    fn local_repo(&self) -> Option<&Path> {
        match self {
            Signal::Branch { repo, .. } | Signal::Commit { repo, .. } => Some(repo),
            Signal::File {
                repo, at: Some(_), ..
            } => Some(repo),
            _ => None,
        }
    }
}

/// One item: its title, where it stands in a list file, its signs.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub title: String,
    pub line: Option<usize>,
    pub signals: Vec<Signal>,
}

/// `owner/repo#N` or a GitHub link to an issue or a pull request.
pub fn parse_gh_ref(s: &str) -> Option<(String, u64)> {
    let s = s.trim();
    let re = Regex::new(
        r"^(?:https://github\.com/)?([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)(?:#|/pull/|/issues/)(\d+)/?$",
    )
    .unwrap();
    let c = re.captures(s)?;
    Some((c[1].to_string(), c[2].parse().ok()?))
}

/// `repo-path:rest` → (the path, `~/` expanded; rest).
fn split_local(key: &str, s: &str) -> Result<(PathBuf, String), String> {
    match s.split_once(':') {
        Some((p, rest)) if !p.is_empty() && !rest.is_empty() => Ok((expand(p), rest.to_string())),
        _ => Err(format!(
            "{key} = \"{s}\": not REPO-PATH:{}",
            key.to_uppercase()
        )),
    }
}

fn parse_want(w: Option<&str>) -> Result<Want, String> {
    match w {
        None | Some("merged") => Ok(Want::Merged),
        Some("open") => Ok(Want::Open),
        Some("rebased") => Ok(Want::Rebased),
        Some(o) => Err(format!("want = \"{o}\": one of merged, open, rebased")),
    }
}

/// The signs of one item's keys.
pub fn signals_of(c: &ItemConfig) -> Result<Vec<Signal>, String> {
    let want = parse_want(c.want.as_deref())?;
    let mut out = Vec::new();
    let gh_ref = |key: &str, v: &str| {
        parse_gh_ref(v).ok_or_else(|| format!("{key} = \"{v}\": not OWNER/REPO#N"))
    };
    if let Some(v) = &c.pr {
        let (repo, number) = gh_ref("pr", v)?;
        out.push(Signal::Pr { repo, number, want });
    }
    if let Some(v) = &c.issue {
        let (repo, number) = gh_ref("issue", v)?;
        out.push(Signal::Issue { repo, number, want });
    }
    if let Some(v) = &c.pr_head {
        match v.split_once('@') {
            Some((repo, head))
                if repo.split('/').count() == 2 && head.contains(':') && !head.ends_with(':') =>
            {
                out.push(Signal::PrHead {
                    repo: repo.to_string(),
                    head: head.to_string(),
                    want,
                })
            }
            _ => return Err(format!("pr_head = \"{v}\": not OWNER/REPO@USER:BRANCH")),
        }
    }
    let (has_branch, has_commit) = (c.branch.is_some(), c.commit.is_some());
    if has_branch && has_commit && c.into.is_some() {
        return Err("into: give branch or commit in one item, not both".into());
    }
    if let Some(v) = &c.branch {
        let (repo, branch) = split_local("branch", v)?;
        out.push(Signal::Branch {
            repo,
            branch,
            into: c.into.clone(),
        });
    }
    if let Some(v) = &c.commit {
        let (repo, sha) = split_local("commit", v)?;
        if sha.len() < 4 || !sha.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Err(format!("commit = \"{v}\": {sha} is not a commit id"));
        }
        out.push(Signal::Commit {
            repo,
            sha,
            into: c.into.clone(),
        });
    }
    if let Some(v) = &c.file {
        let (repo, path) = split_local("file", v)?;
        out.push(Signal::File {
            repo,
            path,
            contains: c.contains.clone(),
            at: c.at.clone(),
        });
    }
    if c.into.is_some() && !has_branch && !has_commit {
        return Err("into needs branch or commit".into());
    }
    if (c.contains.is_some() || c.at.is_some()) && c.file.is_none() {
        return Err("contains and at need file".into());
    }
    if c.want.is_some() && c.pr.is_none() && c.issue.is_none() && c.pr_head.is_none() {
        return Err("want needs pr, pr_head or issue".into());
    }
    Ok(out)
}

/// A TOML queue: `[[item]]` tables.
pub fn parse_toml(text: &str) -> Result<Vec<Item>, String> {
    let q: QueueToml = toml::from_str(text).map_err(|e| e.to_string())?;
    q.item
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if c.title.trim().is_empty() {
                return Err(format!("item {}: no title", i + 1));
            }
            Ok(Item {
                title: c.title.clone(),
                line: None,
                signals: signals_of(c).map_err(|e| format!("item {} ({}): {e}", i + 1, c.title))?,
            })
        })
        .collect()
}

/// A Markdown or text queue. In Markdown (`every_line` false) only list
/// items count (`- `, `* `, `+ `, `1. `, with or without `[ ]`); in a text
/// file every line that is not empty or a `#` comment. A line's signs:
/// `` `key=value` `` code spans with the TOML keys, bare `owner/repo#N` and
/// GitHub links to issues and pull requests.
pub fn parse_list(text: &str, every_line: bool) -> Result<Vec<Item>, String> {
    let bullet = Regex::new(r"^(?:[-*+]|\d+[.)])\s+").unwrap();
    let check = Regex::new(r"^\[[ xX]\]\s+").unwrap();
    let span = Regex::new(r"`([a-z_]+)=([^`]+)`").unwrap();
    let link =
        Regex::new(r"https://github\.com/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/(pull|issues)/(\d+)")
            .unwrap();
    let bare = Regex::new(r"(?:^|[\s(\[,;`])([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)#(\d+)\b").unwrap();
    let mut items = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        let body = match bullet.find(t) {
            Some(m) => &t[m.end()..],
            None if every_line && !t.starts_with('#') => t,
            None => continue,
        };
        let body = check.find(body).map_or(body, |m| &body[m.end()..]);
        let mut c = ItemConfig::default();
        let mut title = body.to_string();
        for cap in span.captures_iter(body) {
            let (k, v) = (&cap[1], cap[2].trim().to_string());
            let slot = match k {
                "pr" => &mut c.pr,
                "pr_head" => &mut c.pr_head,
                "want" => &mut c.want,
                "issue" => &mut c.issue,
                "branch" => &mut c.branch,
                "into" => &mut c.into,
                "commit" => &mut c.commit,
                "file" => &mut c.file,
                "contains" => &mut c.contains,
                "at" => &mut c.at,
                _ => continue,
            };
            if slot.replace(v).is_some() {
                return Err(format!("line {}: {k} given twice", i + 1));
            }
            title = title.replace(&cap[0], "");
        }
        // want may go with a link or a bare reference: checked after them.
        let want_text = c.want.take();
        let want = parse_want(want_text.as_deref()).map_err(|e| format!("line {}: {e}", i + 1))?;
        let mut signals = signals_of(&c).map_err(|e| format!("line {}: {e}", i + 1))?;
        for s in &mut signals {
            if let Signal::Pr { want: w, .. }
            | Signal::Issue { want: w, .. }
            | Signal::PrHead { want: w, .. } = s
            {
                *w = want;
            }
        }
        let mut seen: Vec<(String, u64)> = signals
            .iter()
            .filter_map(|s| match s {
                Signal::Pr { repo, number, .. } | Signal::Issue { repo, number, .. } => {
                    Some((repo.clone(), *number))
                }
                _ => None,
            })
            .collect();
        let rest = span.replace_all(body, "");
        for cap in link.captures_iter(&rest) {
            let (repo, number) = (cap[1].to_string(), cap[3].parse().unwrap_or(0));
            if seen.contains(&(repo.clone(), number)) {
                continue;
            }
            seen.push((repo.clone(), number));
            signals.push(if &cap[2] == "pull" {
                Signal::Pr { repo, number, want }
            } else {
                Signal::Issue { repo, number, want }
            });
        }
        let rest = link.replace_all(&rest, "");
        for cap in bare.captures_iter(&rest) {
            let (repo, number) = (cap[1].to_string(), cap[2].parse().unwrap_or(0));
            if seen.contains(&(repo.clone(), number)) {
                continue;
            }
            seen.push((repo.clone(), number));
            signals.push(Signal::Issue { repo, number, want });
        }
        let github = signals.iter().any(|s| {
            matches!(
                s,
                Signal::Pr { .. } | Signal::Issue { .. } | Signal::PrHead { .. }
            )
        });
        if want_text.is_some() && !github {
            return Err(format!(
                "line {}: want needs pr, pr_head, issue or a GitHub reference",
                i + 1
            ));
        }
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        items.push(Item {
            title,
            line: Some(i + 1),
            signals,
        });
    }
    Ok(items)
}

/// A queue file by its name: `.toml` is a config, `.txt` a text list,
/// anything else Markdown.
pub fn parse_file(path: &Path, text: &str) -> Result<Vec<Item>, String> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("toml") => parse_toml(text),
        Some("txt") => parse_list(text, true),
        _ => parse_list(text, false),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Verdicts
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Done,
    Partial,
    NotDone,
    Unknown,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Done => "already done",
            Verdict::Partial => "partly done",
            Verdict::NotDone => "not done",
            Verdict::Unknown => "can't check",
        }
    }
}

/// What one sign showed.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Check {
    pub what: String,
    pub verdict: Verdict,
    pub detail: String,
}

fn check(s: &Signal, verdict: Verdict, detail: impl Into<String>) -> Check {
    Check {
        what: s.describe(),
        verdict,
        detail: detail.into(),
    }
}

/// An item's verdict from its signs: a sign that could not be read makes
/// the whole item unchecked (what the others showed is still listed).
pub fn combine(checks: &[Check]) -> Verdict {
    if checks.is_empty() || checks.iter().any(|c| c.verdict == Verdict::Unknown) {
        return Verdict::Unknown;
    }
    if checks.iter().all(|c| c.verdict == Verdict::Done) {
        Verdict::Done
    } else if checks.iter().all(|c| c.verdict == Verdict::NotDone) {
        Verdict::NotDone
    } else {
        Verdict::Partial
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// GitHub
// ─────────────────────────────────────────────────────────────────────────────

fn date(v: &Value, key: &str) -> String {
    v[key]
        .as_str()
        .map(|s| s.get(..10).unwrap_or(s).to_string())
        .unwrap_or_default()
}

/// The verdict of one pull request (as `pulls/N` or a list gives it).
fn pr_verdict(gh: &Gh, s: &Signal, repo: &str, v: &Value, want: Want) -> Check {
    let n = v["number"].as_u64().unwrap_or(0);
    let title = short(v["title"].as_str().unwrap_or(""), 60);
    let merged = v["merged"].as_bool().unwrap_or(false) || v["merged_at"].is_string();
    if merged {
        return check(
            s,
            Verdict::Done,
            format!("#{n} merged {} — {title}", date(v, "merged_at")),
        );
    }
    if v["state"].as_str() == Some("closed") {
        return check(
            s,
            Verdict::NotDone,
            format!(
                "#{n} closed without merging {} — {title}",
                date(v, "closed_at")
            ),
        );
    }
    match want {
        Want::Open => check(s, Verdict::Done, format!("#{n} open (filed) — {title}")),
        Want::Merged => check(
            s,
            Verdict::Partial,
            format!("#{n} open, not merged yet — {title}"),
        ),
        Want::Rebased => {
            let base = v["base"]["ref"].as_str().unwrap_or("");
            let sha = v["head"]["sha"].as_str().unwrap_or("");
            if base.is_empty() || sha.is_empty() {
                return check(
                    s,
                    Verdict::Unknown,
                    format!("#{n}: no base or head in the answer"),
                );
            }
            match gh.api(&format!("repos/{repo}/compare/{base}...{sha}")) {
                Err(e) => check(
                    s,
                    Verdict::Unknown,
                    format!("#{n} open; compare with {base}: {e}"),
                ),
                Ok(c) => match c["behind_by"].as_u64() {
                    Some(0) => check(
                        s,
                        Verdict::Done,
                        format!("#{n} open, on top of {base} (0 behind) — {title}"),
                    ),
                    Some(b) => check(
                        s,
                        Verdict::Partial,
                        format!("#{n} open, {b} commits behind {base} now — {title}"),
                    ),
                    None => check(
                        s,
                        Verdict::Unknown,
                        format!("#{n}: compare gave no behind_by"),
                    ),
                },
            }
        }
    }
}

fn check_github(gh: &Gh, s: &Signal) -> Check {
    match s {
        Signal::Pr { repo, number, want } => {
            match gh.api(&format!("repos/{repo}/pulls/{number}")) {
                Ok(v) => pr_verdict(gh, s, repo, &v, *want),
                Err(e) => check(s, Verdict::Unknown, e),
            }
        }
        Signal::Issue { repo, number, want } => {
            let v = match gh.api(&format!("repos/{repo}/issues/{number}")) {
                Ok(v) => v,
                Err(e) => return check(s, Verdict::Unknown, e),
            };
            if v["pull_request"].is_object() {
                return match gh.api(&format!("repos/{repo}/pulls/{number}")) {
                    Ok(p) => pr_verdict(gh, s, repo, &p, *want),
                    Err(e) => check(s, Verdict::Unknown, e),
                };
            }
            let title = short(v["title"].as_str().unwrap_or(""), 60);
            match (v["state"].as_str(), v["state_reason"].as_str()) {
                (Some("closed"), Some("not_planned")) => check(
                    s,
                    Verdict::NotDone,
                    format!(
                        "issue closed as not planned {} — {title}",
                        date(&v, "closed_at")
                    ),
                ),
                (Some("closed"), _) => check(
                    s,
                    Verdict::Done,
                    format!("issue closed {} — {title}", date(&v, "closed_at")),
                ),
                (Some("open"), _) => check(s, Verdict::NotDone, format!("issue open — {title}")),
                _ => check(s, Verdict::Unknown, "no state in the answer"),
            }
        }
        Signal::PrHead { repo, head, want } => {
            match gh.api_pages(
                &format!("repos/{repo}/pulls?state=all&head={head}"),
                100,
                10,
            ) {
                Err(cut) => check(s, Verdict::Unknown, cut.error),
                Ok(list) if list.is_empty() => {
                    check(s, Verdict::NotDone, format!("no pull request from {head}"))
                }
                Ok(list) => list
                    .iter()
                    .map(|v| pr_verdict(gh, s, repo, v, *want))
                    .min_by_key(|c| c.verdict)
                    .unwrap(),
            }
        }
        _ => unreachable!("not a GitHub sign"),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// git
// ─────────────────────────────────────────────────────────────────────────────

/// `git -C dir ARGS…`: (exit code, stdout, the last line of stderr).
fn git(dir: &Path, args: &[&str]) -> (i32, String, String) {
    match Command::new("git")
        .arg("-C")
        .arg(dir)
        .arg("--no-optional-locks")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
    {
        Ok(o) => (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .last()
                .unwrap_or("")
                .trim()
                .to_string(),
        ),
        Err(e) => (-1, String::new(), format!("git: {e}")),
    }
}

fn git_ok(dir: &Path, args: &[&str]) -> Option<String> {
    let (code, out, _) = git(dir, args);
    (code == 0).then(|| out.trim().to_string())
}

/// The remotes of `dir`, `origin` first.
fn remotes(dir: &Path) -> Vec<String> {
    // No remotes print nothing too; the name as given is always tried first,
    // and a broken repository fails earlier (`rev-parse --git-dir`).
    let out = git_ok(dir, &["remote"]);
    // pre-review: allow swallowed-failure — see above
    let mut list: Vec<String> = out
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    list.sort_by_key(|r| (r != "origin", r.clone()));
    list
}

/// A revision as given, else as `<remote>/<rev>` of any remote (`origin`
/// first): its name.
fn resolve(dir: &Path, rev: &str) -> Option<String> {
    let mut tries = vec![rev.to_string()];
    tries.extend(remotes(dir).iter().map(|r| format!("{r}/{rev}")));
    tries.into_iter().find(|r| {
        git_ok(
            dir,
            &["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")],
        )
        .is_some()
    })
}

/// `into`, or a remote's HEAD (`origin/main`…; `origin` first), or main /
/// master locally or on a remote.
fn resolve_into(dir: &Path, into: Option<&str>) -> Result<String, String> {
    if let Some(i) = into {
        return resolve(dir, i).ok_or_else(|| format!("{i} is not here, nor on any remote"));
    }
    for r in remotes(dir) {
        let head = format!("refs/remotes/{r}/HEAD");
        if let Some(h) = git_ok(dir, &["symbolic-ref", "-q", "--short", &head]) {
            return Ok(h);
        }
    }
    for b in ["main", "master"] {
        if let Some(r) = resolve(dir, b) {
            return Ok(r);
        }
    }
    Err("no into given, and no remote HEAD, main or master".into())
}

/// How long ago the remotes of `dir` were last fetched.
fn fetched_ago(dir: &Path) -> Option<String> {
    let common = git_ok(dir, &["rev-parse", "--git-common-dir"])?;
    let common = if Path::new(&common).is_absolute() {
        PathBuf::from(common)
    } else {
        dir.join(common)
    };
    let m = std::fs::metadata(common.join("FETCH_HEAD"))
        .ok()?
        .modified()
        .ok()?;
    let min = SystemTime::now().duration_since(m).ok()?.as_secs() / 60;
    Some(match min {
        m if m < 120 => format!("{m}m"),
        m if m < 48 * 60 => format!("{}h", m / 60),
        m => format!("{}d", m / 1440),
    })
}

fn is_ancestor(dir: &Path, a: &str, b: &str) -> Result<bool, String> {
    match git(dir, &["merge-base", "--is-ancestor", a, b]) {
        (0, ..) => Ok(true),
        (1, ..) => Ok(false),
        (_, _, e) => Err(format!("git merge-base: {e}")),
    }
}

/// Whether merging `r` into `into` would change nothing: its content is
/// already there (squashed, rebased, cherry-picked).
fn content_in(dir: &Path, r: &str, into: &str) -> bool {
    let (code, out, _) = git(
        dir,
        &["merge-tree", "--write-tree", "--no-messages", into, r],
    );
    let tree = out.lines().next().unwrap_or("").trim().to_string();
    code == 0
        && !tree.is_empty()
        && git_ok(dir, &["rev-parse", &format!("{into}^{{tree}}")]).as_deref() == Some(&tree)
}

/// (commits of `r` not in `into` by content, those that are).
fn cherry(dir: &Path, into: &str, r: &str, limit: Option<&str>) -> Option<(usize, usize)> {
    let mut args = vec!["cherry", into, r];
    if let Some(l) = limit {
        args.push(l);
    }
    let out = git_ok(dir, &args)?;
    let plus = out.lines().filter(|l| l.starts_with('+')).count();
    let minus = out.lines().filter(|l| l.starts_with('-')).count();
    Some((plus, minus))
}

fn check_branch(s: &Signal, repo: &Path, branch: &str, into: Option<&str>) -> Check {
    if git_ok(repo, &["rev-parse", "--git-dir"]).is_none() {
        return check(
            s,
            Verdict::Unknown,
            format!("{}: not a git repository", short_path(repo)),
        );
    }
    let into = match resolve_into(repo, into) {
        Ok(i) => i,
        Err(e) => return check(s, Verdict::Unknown, e),
    };
    // The branch locally and on every remote, by the remote's full name (a
    // remote may have a slash in its name).
    let mut cands: Vec<String> = Vec::new();
    let mut names = vec![format!("refs/heads/{branch}")];
    names.extend(
        remotes(repo)
            .iter()
            .map(|r| format!("refs/remotes/{r}/{branch}")),
    );
    for name in names {
        match git(repo, &["show-ref", "--verify", "-q", &name]) {
            (0, ..) => cands.push(name),
            (1, ..) => {}
            (_, _, e) => return check(s, Verdict::Unknown, format!("git show-ref {name}: {e}")),
        }
    }
    let fetched =
        fetched_ago(repo).map_or(String::new(), |a| format!(" (remotes fetched {a} ago)"));
    if cands.is_empty() {
        return check(
            s,
            Verdict::Unknown,
            format!(
                "no {branch} here, locally or on any remote: deleted after a merge, or not fetched?{fetched}"
            ),
        );
    }
    let mut best: Option<Check> = None;
    for c in &cands {
        let name = c
            .strip_prefix("refs/heads/")
            .or_else(|| c.strip_prefix("refs/remotes/"))
            .unwrap_or(c);
        let got = match is_ancestor(repo, c, &into) {
            Err(e) => check(s, Verdict::Unknown, e),
            Ok(true) => check(s, Verdict::Done, format!("{name} is merged into {into}")),
            Ok(false) if content_in(repo, c, &into) => check(
                s,
                Verdict::Done,
                format!("{name}: its content is already in {into} (squashed or rebased)"),
            ),
            Ok(false) => match cherry(repo, &into, c, None) {
                Some((0, m)) if m > 0 => check(
                    s,
                    Verdict::Done,
                    format!("{name}: all {m} commits are in {into} by content"),
                ),
                Some((p, m)) if m > 0 => check(
                    s,
                    Verdict::Partial,
                    format!("{name}: {m} of {} commits in {into}, {p} not", p + m),
                ),
                Some((p, _)) => check(
                    s,
                    Verdict::NotDone,
                    format!("{name}: {p} commits not in {into}"),
                ),
                None => check(s, Verdict::NotDone, format!("{name} is not in {into}")),
            },
        };
        if best.as_ref().is_none_or(|b| got.verdict < b.verdict) {
            best = Some(got);
        }
    }
    let mut b = best.unwrap();
    if cands.iter().any(|c| c.starts_with("refs/remotes/")) {
        b.detail.push_str(&fetched);
    }
    b
}

fn check_commit(s: &Signal, repo: &Path, sha: &str, into: Option<&str>) -> Check {
    if git_ok(repo, &["rev-parse", "--git-dir"]).is_none() {
        return check(
            s,
            Verdict::Unknown,
            format!("{}: not a git repository", short_path(repo)),
        );
    }
    let Some(full) = git_ok(
        repo,
        &["rev-parse", "--verify", "-q", &format!("{sha}^{{commit}}")],
    ) else {
        let fetched =
            fetched_ago(repo).map_or(String::new(), |a| format!(" (remotes fetched {a} ago)"));
        return check(
            s,
            Verdict::NotDone,
            format!("no commit {sha} in this repository{fetched}"),
        );
    };
    let Some(into) = into else {
        return check(
            s,
            Verdict::Done,
            format!("commit {} is here", &full[..full.len().min(12)]),
        );
    };
    let into = match resolve_into(repo, Some(into)) {
        Ok(i) => i,
        Err(e) => return check(s, Verdict::Unknown, e),
    };
    match is_ancestor(repo, &full, &into) {
        Err(e) => check(s, Verdict::Unknown, e),
        Ok(true) => check(s, Verdict::Done, format!("in {into}")),
        Ok(false) => match cherry(repo, &into, &full, Some(&format!("{full}~1"))) {
            Some((0, 1)) => check(
                s,
                Verdict::Done,
                format!("in {into} by content (another commit)"),
            ),
            _ => check(
                s,
                Verdict::Partial,
                format!("the commit is here, not in {into}"),
            ),
        },
    }
}

fn check_file(
    s: &Signal,
    repo: &Path,
    path: &str,
    contains: Option<&str>,
    at: Option<&str>,
) -> Check {
    let (text, place) = match at {
        None => match std::fs::read(repo.join(path)) {
            Ok(b) => (
                String::from_utf8_lossy(&b).into_owned(),
                "the working tree".to_string(),
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return check(s, Verdict::NotDone, "no such file in the working tree")
            }
            Err(e) => return check(s, Verdict::Unknown, e.to_string()),
        },
        Some(rev) => {
            let Some(r) = resolve(repo, rev) else {
                return check(
                    s,
                    Verdict::Unknown,
                    format!("{rev} is not here (nor origin/{rev})"),
                );
            };
            match git(repo, &["cat-file", "-e", &format!("{r}:{path}")]) {
                (0, ..) => {}
                _ => return check(s, Verdict::NotDone, format!("no such file at {r}")),
            }
            match git(repo, &["show", &format!("{r}:{path}")]) {
                (0, out, _) => (out, r),
                (_, _, e) => return check(s, Verdict::Unknown, format!("git show: {e}")),
            }
        }
    };
    match contains {
        None => check(s, Verdict::Done, format!("the file is there in {place}")),
        Some(c) if text.contains(c) => {
            let line = text
                .lines()
                .position(|l| l.contains(c))
                .map_or(0, |i| i + 1);
            check(s, Verdict::Done, format!("found in {place}, line {line}"))
        }
        Some(_) => check(
            s,
            Verdict::NotDone,
            format!("the file in {place} has no such text"),
        ),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The report
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Serialize)]
pub struct ItemReport {
    pub title: String,
    pub line: Option<usize>,
    pub verdict: Verdict,
    pub checks: Vec<Check>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub queue: String,
    pub items: Vec<ItemReport>,
    pub done: usize,
    pub partial: usize,
    pub not_done: usize,
    pub unknown: usize,
}

/// Options of a run.
pub struct Options {
    /// `git fetch --all --prune` in every local repository first.
    pub fetch: bool,
    pub fetch_timeout: Duration,
}

/// Fetches every repository once: its error, if any.
fn fetch_all(items: &[Item], timeout: Duration) -> HashMap<PathBuf, String> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut errors = HashMap::new();
    for s in items.iter().flat_map(|i| &i.signals) {
        let Some(r) = s.local_repo() else { continue };
        if seen.iter().any(|p| p == r) {
            continue;
        }
        seen.push(r.to_path_buf());
        let args: Vec<String> = [
            "-C",
            &r.to_string_lossy(),
            "fetch",
            "--all",
            "--prune",
            "--quiet",
        ]
        .iter()
        .map(|a| a.to_string())
        .collect();
        if let Err(e) = run_once("git", &args, timeout, &Hand::default()) {
            errors.insert(r.to_path_buf(), e);
        }
    }
    errors
}

/// Every item, checked.
pub fn run(queue: &str, items: &[Item], gh: &Gh, opts: &Options) -> Report {
    let fetch_errors = if opts.fetch {
        fetch_all(items, opts.fetch_timeout)
    } else {
        HashMap::new()
    };
    let mut out = Vec::new();
    for it in items {
        let checks: Vec<Check> = it
            .signals
            .iter()
            .map(|s| {
                if let Some(e) = s.local_repo().and_then(|r| fetch_errors.get(r)) {
                    return check(s, Verdict::Unknown, format!("git fetch failed: {e}"));
                }
                match s {
                    Signal::Branch { repo, branch, into } => {
                        check_branch(s, repo, branch, into.as_deref())
                    }
                    Signal::Commit { repo, sha, into } => {
                        check_commit(s, repo, sha, into.as_deref())
                    }
                    Signal::File {
                        repo,
                        path,
                        contains,
                        at,
                    } => check_file(s, repo, path, contains.as_deref(), at.as_deref()),
                    _ => check_github(gh, s),
                }
            })
            .collect();
        let mut verdict = combine(&checks);
        let checks = if checks.is_empty() {
            verdict = Verdict::Unknown;
            vec![Check {
                what: "-".into(),
                verdict,
                detail: "no sign to check: give pr, pr_head, issue, branch, commit or file".into(),
            }]
        } else {
            checks
        };
        out.push(ItemReport {
            title: it.title.clone(),
            line: it.line,
            verdict,
            checks,
        });
    }
    let count = |v: Verdict| out.iter().filter(|i| i.verdict == v).count();
    Report {
        queue: queue.to_string(),
        done: count(Verdict::Done),
        partial: count(Verdict::Partial),
        not_done: count(Verdict::NotDone),
        unknown: count(Verdict::Unknown),
        items: out,
    }
}

fn short_path(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && s.starts_with(&format!("{h}/")) => format!("~{}", &s[h.len()..]),
        _ => s,
    }
}

/// The text report.
pub fn render(r: &Report) -> String {
    let mut out = format!(
        "queue-check: {} — {} items: {} already done, {} partly done, {} not done, {} can't check\n",
        r.queue,
        r.items.len(),
        r.done,
        r.partial,
        r.not_done,
        r.unknown
    );
    for it in &r.items {
        let at = it.line.map_or(String::new(), |l| format!(" (line {l})"));
        out.push_str(&format!("\n{:<13} {}{at}\n", it.verdict.label(), it.title));
        for c in &it.checks {
            let mark = match c.verdict {
                Verdict::Done => "+",
                Verdict::Partial => "~",
                Verdict::NotDone => "-",
                Verdict::Unknown => "?",
            };
            out.push_str(&format!("  {mark} {}: {}\n", c.what, c.detail));
        }
    }
    out
}

/// `brighella queue-check …`: the exit code.
pub fn main(args: &[String]) -> i32 {
    let mut file = None;
    let mut json = false;
    let mut fetch = false;
    let mut gh_prog = "gh".to_string();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "--fetch" => fetch = true,
            "--gh" => match it.next() {
                Some(v) => gh_prog = v.clone(),
                None => {
                    eprintln!("{USAGE}");
                    return 2;
                }
            },
            "-h" | "--help" => {
                println!("{USAGE}\n(see docs/queue-check.md)");
                return 0;
            }
            s if s.starts_with('-') => {
                eprintln!("brighella queue-check: unknown argument {s}\n{USAGE}");
                return 2;
            }
            s if file.is_none() => file = Some(expand(s)),
            s => {
                eprintln!("brighella queue-check: one queue file, not also {s}\n{USAGE}");
                return 2;
            }
        }
    }
    let Some(file) = file else {
        eprintln!("{USAGE}");
        return 2;
    };
    let items = match std::fs::read_to_string(&file)
        .map_err(|e| e.to_string())
        .and_then(|t| parse_file(&file, &t))
    {
        Ok(i) => i,
        Err(e) => {
            eprintln!("brighella queue-check: {}: {e}", file.display());
            return 2;
        }
    };
    let opts = Options {
        fetch,
        fetch_timeout: Duration::from_secs(120),
    };
    let report = run(&short_path(&file), &items, &Gh::new(&gh_prog), &opts);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        print!("{}", render(&report));
    }
    i32::from(report.unknown > 0)
}

#[cfg(test)]
mod tests;
