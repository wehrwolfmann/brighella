//! `brighella land` — readies and merges a stack of our own pull requests.
//!
//! `--plan` only looks: for every open pull request of ours (or the ones
//! named) it tells the CI checks, GitHub's mergeable state, whether the head
//! still merges into the current base — and where not, whether only
//! `CHANGELOG.md` conflicts or the code — the Codex review notes nobody has
//! answered, and an order to merge them in.
//!
//! `--apply 32,34,35` takes exactly that list, in that order, and for each:
//! rebases its branch on the fresh base (a conflict in `CHANGELOG.md` alone is
//! resolved by keeping both sides' lines; anything else stops), pushes with
//! `--force-with-lease`, waits for the CI, stops on red or on a Codex note
//! newer than the PR's last commit that nobody answered, merges with
//! `gh pr merge --squash --delete-branch`, and waits until GitHub has
//! recomputed whether the next one is mergeable. The first stop ends the run.
//! Nothing outside the list is touched.

use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The login of the Codex reviewer (GraphQL gives bots without `[bot]`).
pub const CODEX: &str = "chatgpt-codex-connector";

/// The file whose conflicts are resolved by keeping both sides.
pub const CHANGELOG: &str = "CHANGELOG.md";

/// Why a PR from a fork is left alone: its branch is not in `origin`, and a
/// same-named branch there would be another one.
const FORK: &str = "from a fork: land works only on branches of the repository itself";

const PR_FIELDS: &str = "number,title,state,isDraft,headRefName,baseRefName,headRefOid,\
mergeable,mergeStateStatus,statusCheckRollup,files,commits,isCrossRepository";

const THREADS_QUERY: &str =
    "query($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) { pullRequest(number: $number) {
    reviewThreads(first: 100, after: $after) { pageInfo { hasNextPage endCursor }
      nodes { isResolved path
      comments(first: 50) { nodes { author { login } createdAt body } } } } } } }";

/// Tools, places and patience of one run.
#[derive(Debug, Clone)]
pub struct Opts {
    pub gh: String,
    pub git: String,
    /// OWNER/REPO; `None`: the repository of the checkout (`gh repo view`).
    pub repo: Option<String>,
    /// A local clone of the repository (remote `origin`): conflicts are
    /// found here, and its worktrees are used for the branches they hold.
    pub checkout: PathBuf,
    /// Where worktrees of our own are made for branches no worktree holds.
    pub work_dir: PathBuf,
    pub ci_timeout: Duration,
    pub poll: Duration,
    /// How long a push may stay without any check before a PR that had no
    /// checks before counts as one without CI.
    pub no_checks_grace: Duration,
    /// How long to wait for a merge to show and for the next PR's mergeable.
    pub mergeable_timeout: Duration,
}

impl Default for Opts {
    fn default() -> Self {
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
        Opts {
            gh: std::env::var("BRIGHELLA_GH").unwrap_or_else(|_| "gh".into()),
            git: "git".into(),
            repo: None,
            checkout: PathBuf::from("."),
            work_dir: home.join("build"),
            ci_timeout: Duration::from_secs(20 * 60),
            poll: Duration::from_secs(20),
            no_checks_grace: Duration::from_secs(120),
            mergeable_timeout: Duration::from_secs(5 * 60),
        }
    }
}

// ---------------------------------------------------------------- running tools

struct Out {
    ok: bool,
    code: i32,
    stdout: String,
    stderr: String,
}

fn exec(prog: &str, args: &[&str], cwd: &Path, env: &[(&str, &str)]) -> Result<Out, String> {
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let o = cmd
        .output()
        .map_err(|e| format!("{prog} {}: {e}", args.first().unwrap_or(&"")))?;
    Ok(Out {
        ok: o.status.success(),
        code: o.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    })
}

fn first_line(o: &Out) -> String {
    o.stderr
        .lines()
        .chain(o.stdout.lines())
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .chars()
        .take(200)
        .collect()
}

impl Opts {
    /// gh runs outside any checkout: `--delete-branch` then deletes only the
    /// branch on GitHub, never a local one a worktree holds.
    fn gh(&self, args: &[&str]) -> Result<String, String> {
        let env = [("GH_PROMPT_DISABLED", "1"), ("GH_NO_UPDATE_NOTIFIER", "1")];
        let o = exec(&self.gh, args, Path::new("/"), &env)?;
        if !o.ok {
            let what: Vec<&str> = args.iter().take(3).copied().collect();
            return Err(format!("gh {}: {}", what.join(" "), first_line(&o)));
        }
        Ok(o.stdout)
    }

    fn gh_json(&self, args: &[&str]) -> Result<Value, String> {
        let out = self.gh(args)?;
        serde_json::from_str(&out).map_err(|e| format!("gh {}: not JSON ({e})", args.join(" ")))
    }

    fn git_in(&self, dir: &Path, args: &[&str]) -> Result<Out, String> {
        let env = [("GIT_EDITOR", "true"), ("GIT_TERMINAL_PROMPT", "0")];
        exec(&self.git, args, dir, &env)
    }

    /// A git command that must succeed; its stdout.
    fn git_ok(&self, dir: &Path, args: &[&str]) -> Result<String, String> {
        let o = self.git_in(dir, args)?;
        if !o.ok {
            return Err(format!(
                "git {}: {}",
                args.first().unwrap_or(&""),
                first_line(&o)
            ));
        }
        Ok(o.stdout)
    }

    fn repo_name(&self) -> Result<String, String> {
        if let Some(r) = &self.repo {
            return Ok(r.clone());
        }
        let env = [("GH_PROMPT_DISABLED", "1")];
        let o = exec(
            &self.gh,
            &[
                "repo",
                "view",
                "--json",
                "nameWithOwner",
                "-q",
                ".nameWithOwner",
            ],
            &self.checkout,
            &env,
        )?;
        let name = o.stdout.trim().to_string();
        if !o.ok || name.is_empty() {
            return Err(format!(
                "no --repo given and the checkout's repository is unknown: {}",
                first_line(&o)
            ));
        }
        Ok(name)
    }
}

// ---------------------------------------------------------------- what GitHub says

/// The CI checks of a PR's head commit.
#[derive(Debug, Clone, PartialEq)]
pub enum Ci {
    /// All finished and passed (how many).
    Green(usize),
    /// The ones that failed.
    Red(Vec<String>),
    /// None failed yet, this many still run.
    Running(usize),
    /// No checks at all.
    None,
}

impl Ci {
    fn word(&self) -> String {
        match self {
            Ci::Green(n) => format!("green ({n})"),
            Ci::Red(v) => format!("red: {}", v.join(", ")),
            Ci::Running(n) => format!("running ({n})"),
            Ci::None => "no checks".into(),
        }
    }
}

/// Reads `statusCheckRollup` of `gh pr view --json` (check runs and statuses).
pub fn ci_of(rollup: &Value) -> Ci {
    let Some(all) = rollup.as_array().filter(|a| !a.is_empty()) else {
        return Ci::None;
    };
    let (mut red, mut running, mut green) = (Vec::new(), 0, 0);
    for c in all {
        let t = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        if t("__typename") == "StatusContext" {
            match t("state").as_str() {
                "SUCCESS" => green += 1,
                "PENDING" | "EXPECTED" => running += 1,
                _ => red.push(t("context")),
            }
        } else if t("status") != "COMPLETED" {
            running += 1;
        } else {
            match t("conclusion").as_str() {
                "SUCCESS" | "NEUTRAL" | "SKIPPED" => green += 1,
                _ => red.push(t("name")),
            }
        }
    }
    if !red.is_empty() {
        Ci::Red(red)
    } else if running > 0 {
        Ci::Running(running)
    } else {
        Ci::Green(green)
    }
}

/// One pull request as `gh pr view --json` tells it.
#[derive(Debug, Clone)]
pub struct Pr {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub draft: bool,
    pub head: String,
    pub base: String,
    pub head_oid: String,
    pub mergeable: String,
    pub merge_state: String,
    pub ci: Ci,
    pub files: Vec<String>,
    /// The committer date of its last commit (UTC, ISO 8601).
    pub last_commit_at: String,
    /// Its head branch lives in another repository (a fork).
    pub fork: bool,
}

fn st(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

pub fn parse_pr(v: &Value) -> Pr {
    let files = v
        .get("files")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|f| st(f, "path")).collect())
        .unwrap_or_default();
    let last_commit_at = v
        .get("commits")
        .and_then(Value::as_array)
        .and_then(|a| a.last())
        .map(|c| st(c, "committedDate"))
        .unwrap_or_default();
    Pr {
        number: v.get("number").and_then(Value::as_u64).unwrap_or(0),
        title: st(v, "title"),
        state: st(v, "state"),
        draft: v.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
        head: st(v, "headRefName"),
        base: st(v, "baseRefName"),
        head_oid: st(v, "headRefOid"),
        mergeable: st(v, "mergeable"),
        merge_state: st(v, "mergeStateStatus"),
        ci: ci_of(v.get("statusCheckRollup").unwrap_or(&Value::Null)),
        files,
        last_commit_at,
        fork: v
            .get("isCrossRepository")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

fn view(o: &Opts, repo: &str, n: u64, fields: &str) -> Result<Value, String> {
    o.gh_json(&[
        "pr",
        "view",
        &n.to_string(),
        "--repo",
        repo,
        "--json",
        fields,
    ])
}

fn load_pr(o: &Opts, repo: &str, n: u64) -> Result<Pr, String> {
    view(o, repo, n, PR_FIELDS).map(|v| parse_pr(&v))
}

/// A Codex review note nobody but Codex has answered.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexNote {
    pub path: String,
    pub title: String,
    pub at: String,
    /// Written after the PR's last commit: the code it speaks of is still there.
    pub newer: bool,
}

/// The headline of a Codex note: its first line without badges and markup.
pub fn note_title(body: &str) -> String {
    let line = body.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut out = String::new();
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        if c == '<' {
            match rest.find('>') {
                Some(e) => rest = &rest[e + 1..],
                None => break,
            }
        } else if rest.starts_with("![") {
            match rest.find(')') {
                Some(e) => rest = &rest[e + 1..],
                None => break,
            }
        } else {
            if c != '*' {
                out.push(c);
            }
            rest = &rest[c.len_utf8()..];
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > 90 {
        out.chars().take(89).collect::<String>() + "…"
    } else {
        out
    }
}

/// The unanswered Codex notes in a `reviewThreads` answer: a thread Codex
/// started, not resolved, with no comment by anyone else. `cutoff` is the
/// PR's last commit date; a note after it is `newer`.
pub fn unanswered_codex(threads: &Value, cutoff: &str) -> Vec<CodexNote> {
    let nodes = threads
        .pointer("/data/repository/pullRequest/reviewThreads/nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let author = |c: &Value| {
        c.pointer("/author/login")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let is_codex = |login: &str| login.starts_with(CODEX);
    let mut out = Vec::new();
    for t in nodes {
        if t.get("isResolved")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let comments = t
            .pointer("/comments/nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(first) = comments.first() else {
            continue;
        };
        if !is_codex(&author(first)) || comments.iter().skip(1).any(|c| !is_codex(&author(c))) {
            continue;
        }
        let at = st(first, "createdAt");
        out.push(CodexNote {
            path: st(&t, "path"),
            title: note_title(&st(first, "body")),
            newer: !cutoff.is_empty() && at.as_str() > cutoff,
            at,
        });
    }
    out
}

fn codex_notes(o: &Opts, repo: &str, n: u64, cutoff: &str) -> Result<Vec<CodexNote>, String> {
    let (owner, name) = repo
        .split_once('/')
        .ok_or_else(|| format!("--repo {repo}: not OWNER/REPO"))?;
    // Every page of the threads: a note on a page not read would pass as none.
    let mut all = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..MAX_THREAD_PAGES {
        let mut args = vec![
            "api".to_string(),
            "graphql".into(),
            "-f".into(),
            format!("query={THREADS_QUERY}"),
            "-F".into(),
            format!("owner={owner}"),
            "-F".into(),
            format!("name={name}"),
            "-F".into(),
            format!("number={n}"),
        ];
        if let Some(c) = &after {
            args.push("-f".into());
            args.push(format!("after={c}"));
        }
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let v = o.gh_json(&a)?;
        let threads = v
            .pointer("/data/repository/pullRequest/reviewThreads")
            .ok_or_else(|| format!("#{n}: no review threads in the answer"))?;
        if let Some(nodes) = threads.get("nodes").and_then(Value::as_array) {
            all.extend(nodes.iter().cloned());
        }
        let more = threads
            .pointer("/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !more {
            let v = serde_json::json!({"data": {"repository": {"pullRequest":
                {"reviewThreads": {"nodes": all}}}}});
            return Ok(unanswered_codex(&v, cutoff));
        }
        let cursor = threads
            .pointer("/pageInfo/endCursor")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty() && after.as_deref() != Some(*c))
            .ok_or_else(|| format!("#{n}: review threads go on, but without a new cursor"))?;
        after = Some(cursor.to_string());
    }
    Err(format!(
        "#{n}: more than {MAX_THREAD_PAGES} pages of review threads"
    ))
}

/// At most this many pages of 100 review threads are read.
const MAX_THREAD_PAGES: usize = 100;

fn codex_stop(notes: &[CodexNote]) -> Option<String> {
    let newer: Vec<String> = notes
        .iter()
        .filter(|n| n.newer)
        .map(|n| format!("{}: {}", n.path, n.title))
        .collect();
    (!newer.is_empty()).then(|| {
        format!(
            "{} unanswered Codex note(s) newer than the last commit: {}",
            newer.len(),
            newer.join("; ")
        )
    })
}

// ---------------------------------------------------------------- conflicts

/// Whether a head still merges into its base.
#[derive(Debug, Clone, PartialEq)]
pub enum Conflict {
    None,
    /// Only `CHANGELOG.md` conflicts: `--apply` keeps both sides.
    ChangelogOnly,
    /// These files conflict (`CHANGELOG.md` among them if it does).
    Code(Vec<String>),
    Unknown(String),
}

impl Conflict {
    fn word(&self) -> String {
        match self {
            Conflict::None => "none".into(),
            Conflict::ChangelogOnly => format!("only {CHANGELOG} (both sides kept)"),
            Conflict::Code(f) => format!("in code: {}", f.join(", ")),
            Conflict::Unknown(e) => format!("unknown ({e})"),
        }
    }
}

fn conflict_of_files(files: Vec<String>) -> Conflict {
    if files.is_empty() {
        Conflict::Unknown("a conflict without files".into())
    } else if files.iter().all(|f| f == CHANGELOG) {
        Conflict::ChangelogOnly
    } else {
        Conflict::Code(files)
    }
}

/// `git merge-tree --write-tree` of two commits: changes nothing on disk.
pub fn merge_conflict(o: &Opts, repo_dir: &Path, base: &str, head: &str) -> Conflict {
    let r = o.git_in(
        repo_dir,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            base,
            head,
        ],
    );
    match r {
        Ok(out) if out.code == 0 => Conflict::None,
        Ok(out) if out.code == 1 => {
            let files: BTreeSet<String> = out
                .stdout
                .lines()
                .skip(1)
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect();
            conflict_of_files(files.into_iter().collect())
        }
        Ok(out) => Conflict::Unknown(first_line(&out)),
        Err(e) => Conflict::Unknown(e),
    }
}

fn fetch(o: &Opts, branches: &[&str]) -> Result<(), String> {
    let mut args = vec!["fetch".to_string(), "-q".into(), "origin".into()];
    for b in branches.iter().collect::<BTreeSet<_>>() {
        args.push(format!("+refs/heads/{b}:refs/remotes/origin/{b}"));
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    o.git_ok(&o.checkout, &a).map(|_| ())
}

// ---------------------------------------------------------------- the order

/// The order to merge in: a PR whose base is another listed PR's branch comes
/// after it; otherwise the PR sharing fewer files with the others first
/// (`CHANGELOG.md` does not count), then the lower number.
pub fn merge_order(prs: &[Pr]) -> Vec<u64> {
    let overlap = |p: &Pr| -> usize {
        let mine: BTreeSet<&String> = p.files.iter().filter(|f| *f != CHANGELOG).collect();
        prs.iter()
            .filter(|q| q.number != p.number)
            .map(|q| q.files.iter().filter(|f| mine.contains(f)).count())
            .sum()
    };
    let mut sorted: Vec<(usize, u64, &Pr)> =
        prs.iter().map(|p| (overlap(p), p.number, p)).collect();
    sorted.sort_by_key(|(o, n, _)| (*o, *n));
    let mut left: Vec<&Pr> = sorted.into_iter().map(|(_, _, p)| p).collect();
    let mut out = Vec::new();
    while !left.is_empty() {
        let waits = |p: &Pr, left: &[&Pr]| {
            left.iter()
                .any(|q| q.number != p.number && q.head == p.base)
        };
        let i = (0..left.len())
            .find(|&i| !waits(left[i], &left))
            .unwrap_or(0);
        out.push(left.remove(i).number);
    }
    out
}

// ---------------------------------------------------------------- --plan

/// One row of the plan.
#[derive(Debug, Clone)]
pub struct PlanRow {
    pub pr: Pr,
    pub conflict: Conflict,
    pub codex: Vec<CodexNote>,
    /// Why `--apply` would stop on it now (empty: it would go).
    pub blockers: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub repo: String,
    pub rows: Vec<PlanRow>,
    pub order: Vec<u64>,
}

impl Plan {
    /// The PRs `--apply` would take now, in the order: no blockers, and not
    /// stacked on a PR that has some.
    pub fn ready(&self) -> Vec<u64> {
        let mut bad: BTreeSet<String> = BTreeSet::new();
        let mut out = Vec::new();
        for n in &self.order {
            let Some(r) = self.rows.iter().find(|r| r.pr.number == *n) else {
                continue;
            };
            if r.blockers.is_empty() && !bad.contains(&r.pr.base) {
                out.push(*n);
            } else {
                bad.insert(r.pr.head.clone());
            }
        }
        out
    }
}

pub fn plan(o: &Opts, numbers: &[u64]) -> Result<Plan, String> {
    let repo = o.repo_name()?;
    let numbers: Vec<u64> = if numbers.is_empty() {
        let v = o.gh_json(&[
            "pr", "list", "--repo", &repo, "--state", "open", "--author", "@me", "--json",
            "number", "--limit", "200",
        ])?;
        let mut n: Vec<u64> = v
            .as_array()
            .map(|a| a.iter().filter_map(|p| p.get("number")?.as_u64()).collect())
            .unwrap_or_default();
        n.sort_unstable();
        n
    } else {
        numbers.to_vec()
    };
    let prs = numbers
        .iter()
        .map(|n| load_pr(o, &repo, *n))
        .collect::<Result<Vec<_>, _>>()?;
    let open: Vec<&Pr> = prs.iter().filter(|p| p.state == "OPEN").collect();
    let mut rows = Vec::new();
    for p in &prs {
        // Each PR fetches its own two branches: one that cannot be fetched
        // leaves the others' conflicts known.
        let conflict = if p.state != "OPEN" {
            Conflict::Unknown(format!("the PR is {}", p.state))
        } else if p.fork {
            Conflict::Unknown(FORK.into())
        } else {
            match fetch(o, &[&p.base, &p.head]) {
                Err(e) => Conflict::Unknown(e),
                Ok(()) => merge_conflict(
                    o,
                    &o.checkout,
                    &format!("refs/remotes/origin/{}", p.base),
                    &format!("refs/remotes/origin/{}", p.head),
                ),
            }
        };
        let codex = codex_notes(o, &repo, p.number, &p.last_commit_at)?;
        let mut blockers = Vec::new();
        if p.state != "OPEN" {
            blockers.push(format!("it is {}", p.state.to_lowercase()));
        }
        if p.draft {
            blockers.push("a draft".into());
        }
        if let Ci::Red(v) = &p.ci {
            blockers.push(format!("CI red: {}", v.join(", ")));
        }
        match &conflict {
            Conflict::Code(f) => blockers.push(format!("conflict in code: {}", f.join(", "))),
            Conflict::Unknown(e) if p.fork => blockers.push(e.clone()),
            Conflict::Unknown(e) if p.state == "OPEN" => {
                blockers.push(format!("conflict unknown: {e}"))
            }
            _ => {}
        }
        if let Some(s) = codex_stop(&codex) {
            blockers.push(s);
        }
        rows.push(PlanRow {
            pr: p.clone(),
            conflict,
            codex,
            blockers,
        });
    }
    let order = merge_order(&open.into_iter().cloned().collect::<Vec<_>>());
    Ok(Plan { repo, rows, order })
}

pub fn render_plan(p: &Plan) -> String {
    let mut s = format!("land --plan: {} open PR(s) in {}\n", p.rows.len(), p.repo);
    for r in &p.rows {
        let pr = &r.pr;
        s += &format!(
            "\n#{} {}{}\n  {} → {}   CI: {}   mergeable: {} ({})\n  conflict with {}: {}\n",
            pr.number,
            pr.title,
            if pr.draft { " [draft]" } else { "" },
            pr.head,
            pr.base,
            pr.ci.word(),
            pr.mergeable,
            pr.merge_state,
            pr.base,
            r.conflict.word()
        );
        if r.codex.is_empty() {
            s += "  Codex: no unanswered notes\n";
        } else {
            s += &format!("  Codex: {} unanswered\n", r.codex.len());
            for n in &r.codex {
                let when = if n.newer {
                    "newer than the last commit"
                } else {
                    "older than the last commit"
                };
                s += &format!("    - {}: {} ({when})\n", n.path, n.title);
            }
        }
        let shared: Vec<String> = p
            .rows
            .iter()
            .filter(|q| q.pr.number != pr.number && q.pr.state == "OPEN")
            .filter_map(|q| {
                let both: Vec<&String> = pr
                    .files
                    .iter()
                    .filter(|f| *f != CHANGELOG && q.pr.files.contains(f))
                    .collect();
                (!both.is_empty()).then(|| {
                    format!(
                        "#{} ({})",
                        q.pr.number,
                        both.iter()
                            .map(|f| f.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })
            })
            .collect();
        s += &format!(
            "  files: {}{}\n",
            pr.files.len(),
            if shared.is_empty() {
                String::new()
            } else {
                format!(", shared with {}", shared.join(", "))
            }
        );
        if r.blockers.is_empty() {
            s += "  → ready\n";
        } else {
            s += &format!("  → would stop: {}\n", r.blockers.join("; "));
        }
    }
    let list = |v: &[u64]| v.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
    s += &format!("\nOrder: {}\n", list(&p.order));
    let ready = p.ready();
    if ready.is_empty() {
        s += "Ready now: none\n";
    } else {
        s += &format!(
            "Ready now: brighella land --apply {} --repo {}\n",
            list(&ready),
            p.repo
        );
    }
    s
}

// ---------------------------------------------------------------- --apply

/// What became of one PR of the list.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Merged,
    Stopped(String),
    NotStarted,
}

/// A worktree of our own, removed when dropped.
struct OwnWorktree<'a> {
    o: &'a Opts,
    dir: PathBuf,
}

impl Drop for OwnWorktree<'_> {
    fn drop(&mut self) {
        let d = self.dir.to_string_lossy().into_owned();
        let _ = self
            .o
            .git_in(&self.o.checkout, &["worktree", "remove", "--force", &d]);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The worktree of the checkout that has `branch` checked out.
fn find_worktree(o: &Opts, branch: &str) -> Result<Option<PathBuf>, String> {
    let out = o.git_ok(&o.checkout, &["worktree", "list", "--porcelain"])?;
    let want = format!("branch refs/heads/{branch}");
    let mut path = None;
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        } else if line == want {
            return Ok(path);
        }
    }
    Ok(None)
}

/// Rebases the worktree's HEAD on `onto`, keeping both sides of a conflict
/// in `CHANGELOG.md`; any other conflict aborts the rebase and is the error.
fn rebase(o: &Opts, wt: &Path, onto: &str, scratch: &Path) -> Result<(), String> {
    let mut r = o.git_in(wt, &["rebase", "--no-autostash", onto])?;
    for _ in 0..10_000 {
        if r.ok {
            return Ok(());
        }
        let abort = |why: String| -> Result<(), String> {
            let _ = o.git_in(wt, &["rebase", "--abort"]);
            Err(why)
        };
        let u = o.git_ok(wt, &["diff", "--name-only", "--diff-filter=U"])?;
        let files: Vec<String> = u
            .lines()
            .map(String::from)
            .filter(|l| !l.is_empty())
            .collect();
        if files.is_empty() {
            return abort(format!("rebase failed: {}", first_line(&r)));
        }
        if files.iter().any(|f| f != CHANGELOG) {
            return abort(format!("conflict in code: {}", files.join(", ")));
        }
        let stage = |n: u8| o.git_ok(wt, &["show", &format!(":{n}:{CHANGELOG}")]);
        let (Ok(ours), Ok(theirs)) = (stage(2), stage(3)) else {
            return abort(format!("{CHANGELOG} is deleted on one side"));
        };
        let base = stage(1).unwrap_or_default();
        std::fs::create_dir_all(scratch).map_err(|e| e.to_string())?;
        let put = |name: &str, text: &str| -> Result<String, String> {
            let p = scratch.join(name);
            std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))?;
            Ok(p.to_string_lossy().into_owned())
        };
        let (po, pb, pt) = (
            put("ours", &ours)?,
            put("base", &base)?,
            put("theirs", &theirs)?,
        );
        let merged = o.git_in(wt, &["merge-file", "-p", "--union", &po, &pb, &pt])?;
        if merged.code < 0 {
            return abort(format!("git merge-file: {}", first_line(&merged)));
        }
        std::fs::write(wt.join(CHANGELOG), merged.stdout).map_err(|e| e.to_string())?;
        o.git_ok(wt, &["add", CHANGELOG])?;
        r = o.git_in(wt, &["rebase", "--continue"])?;
    }
    let _ = o.git_in(wt, &["rebase", "--abort"]);
    Err("rebase did not end".into())
}

/// Waits until the PR's head is `oid` and its checks are done.
fn wait_ci(o: &Opts, repo: &str, n: u64, oid: &str, had_checks: bool) -> Result<Ci, String> {
    let start = Instant::now();
    loop {
        let v = view(o, repo, n, "headRefOid,statusCheckRollup,state")?;
        if st(&v, "headRefOid") == oid {
            match ci_of(v.get("statusCheckRollup").unwrap_or(&Value::Null)) {
                Ci::Red(names) => return Err(format!("CI red: {}", names.join(", "))),
                Ci::Green(k) => return Ok(Ci::Green(k)),
                Ci::None if !had_checks && start.elapsed() >= o.no_checks_grace => {
                    return Ok(Ci::None)
                }
                _ => {}
            }
        }
        if start.elapsed() >= o.ci_timeout {
            return Err(format!(
                "CI did not finish within {} min",
                o.ci_timeout.as_secs().div_ceil(60)
            ));
        }
        std::thread::sleep(o.poll);
    }
}

fn wait_merged(o: &Opts, repo: &str, n: u64) -> Result<(), String> {
    let start = Instant::now();
    loop {
        if st(&view(o, repo, n, "state")?, "state") == "MERGED" {
            return Ok(());
        }
        if start.elapsed() >= o.mergeable_timeout {
            return Err("merge requested, but the PR is not merged".into());
        }
        std::thread::sleep(o.poll);
    }
}

/// Waits while GitHub still computes whether `n` is mergeable (UNKNOWN).
fn wait_mergeable(o: &Opts, repo: &str, n: u64) -> String {
    let start = Instant::now();
    loop {
        let m = view(o, repo, n, "mergeable")
            .map(|v| st(&v, "mergeable"))
            .unwrap_or_default();
        if (!m.is_empty() && m != "UNKNOWN") || start.elapsed() >= o.mergeable_timeout {
            return m;
        }
        std::thread::sleep(o.poll);
    }
}

fn log(msg: &str) {
    eprintln!("land: {msg}");
}

/// One PR: rebase, push, CI, Codex, merge. `Err` is the reason to stop.
fn land_one(o: &Opts, repo: &str, n: u64) -> Result<(), String> {
    let pr = load_pr(o, repo, n)?;
    if pr.state != "OPEN" {
        return Err(format!("the PR is {}", pr.state.to_lowercase()));
    }
    if pr.draft {
        return Err("the PR is a draft".into());
    }
    if pr.fork {
        return Err(FORK.into());
    }
    if pr.head.is_empty() || pr.base.is_empty() || pr.head_oid.is_empty() {
        return Err("gh gave no head or base".into());
    }
    if let Some(s) = codex_stop(&codex_notes(o, repo, n, &pr.last_commit_at)?) {
        return Err(s);
    }
    fetch(o, &[&pr.base, &pr.head])?;
    let remote_head = o.git_ok(
        &o.checkout,
        &["rev-parse", &format!("refs/remotes/origin/{}", pr.head)],
    )?;
    if remote_head.trim() != pr.head_oid {
        return Err(format!(
            "branch {} moved on GitHub while reading it",
            pr.head
        ));
    }
    let mut own = None;
    let wt = match find_worktree(o, &pr.head)? {
        Some(dir) => {
            let dirty = o.git_ok(&dir, &["status", "--porcelain", "--untracked-files=no"])?;
            if !dirty.trim().is_empty() {
                return Err(format!("{} has uncommitted changes", dir.display()));
            }
            let at = o.git_ok(&dir, &["rev-parse", "HEAD"])?;
            if at.trim() != pr.head_oid {
                return Err(format!(
                    "{} is at {}, the PR at {}",
                    dir.display(),
                    &at.trim()[..at.trim().len().min(10)],
                    &pr.head_oid[..pr.head_oid.len().min(10)]
                ));
            }
            log(&format!("#{n}: using the worktree {}", dir.display()));
            dir
        }
        None => {
            let slug = repo.replace('/', "-");
            let dir = o
                .work_dir
                .join(format!("land-{slug}-{n}-{}", std::process::id()));
            std::fs::create_dir_all(&o.work_dir).map_err(|e| e.to_string())?;
            let d = dir.to_string_lossy().into_owned();
            o.git_ok(
                &o.checkout,
                &["worktree", "add", "-q", "--detach", &d, &pr.head_oid],
            )?;
            log(&format!("#{n}: a worktree of its own in {d}"));
            own = Some(OwnWorktree {
                o,
                dir: dir.clone(),
            });
            dir
        }
    };
    let scratch = o
        .work_dir
        .join(format!("land-merge-{n}-{}", std::process::id()));
    let rebased = rebase(
        o,
        &wt,
        &format!("refs/remotes/origin/{}", pr.base),
        &scratch,
    );
    let _ = std::fs::remove_dir_all(&scratch);
    rebased?;
    let new = o.git_ok(&wt, &["rev-parse", "HEAD"])?.trim().to_string();
    if new != pr.head_oid {
        let lease = format!("--force-with-lease=refs/heads/{}:{}", pr.head, pr.head_oid);
        let dst = format!("HEAD:refs/heads/{}", pr.head);
        o.git_ok(&wt, &["push", "-q", &lease, "origin", &dst])?;
        log(&format!(
            "#{n}: rebased on {} and pushed {}",
            pr.base,
            &new[..10]
        ));
    } else {
        log(&format!("#{n}: already on {}", pr.base));
    }
    drop(own);
    let ci = wait_ci(o, repo, n, &new, pr.ci != Ci::None)?;
    log(&format!("#{n}: CI {}", ci.word()));
    if let Some(s) = codex_stop(&codex_notes(o, repo, n, &pr.last_commit_at)?) {
        return Err(s);
    }
    o.gh(&[
        "pr",
        "merge",
        &n.to_string(),
        "--repo",
        repo,
        "--squash",
        "--delete-branch",
        "--match-head-commit",
        &new,
    ])?;
    wait_merged(o, repo, n)?;
    log(&format!("#{n}: merged"));
    Ok(())
}

/// Lands exactly `list`, in its order; the first stop ends the run.
pub fn apply(o: &Opts, list: &[u64]) -> Result<Vec<(u64, Outcome)>, String> {
    let repo = o.repo_name()?;
    let mut out: Vec<(u64, Outcome)> = list.iter().map(|n| (*n, Outcome::NotStarted)).collect();
    for i in 0..list.len() {
        let n = list[i];
        match land_one(o, &repo, n) {
            Ok(()) => out[i].1 = Outcome::Merged,
            Err(why) => {
                log(&format!("#{n}: STOP: {why}"));
                out[i].1 = Outcome::Stopped(why);
                break;
            }
        }
        if let Some(next) = list.get(i + 1) {
            let m = wait_mergeable(o, &repo, *next);
            log(&format!("#{next}: mergeable {m}"));
        }
    }
    Ok(out)
}

pub fn render_outcomes(v: &[(u64, Outcome)]) -> String {
    let mut s = String::from("PR     result\n");
    for (n, r) in v {
        let what = match r {
            Outcome::Merged => "merged".to_string(),
            Outcome::Stopped(w) => format!("stopped: {w}"),
            Outcome::NotStarted => "not started".into(),
        };
        s += &format!("#{n:<5} {what}\n");
    }
    s
}

// ---------------------------------------------------------------- the command

pub fn parse_list(s: &str) -> Result<Vec<u64>, String> {
    s.split([',', ' '])
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(|x| {
            x.trim_start_matches('#')
                .parse::<u64>()
                .map_err(|_| format!("not a PR number: {x}"))
        })
        .collect()
}

const USAGE: &str = "usage: brighella land --plan [--repo OWNER/REPO] [PR…]
       brighella land --apply N,N,… [--repo OWNER/REPO]
  --checkout DIR     the local clone (default: the current folder)
  --work-dir DIR     where worktrees of our own go (default: ~/build)
  --ci-timeout MIN   wait for the CI at most this long (default: 20)
  --poll SECS        between looks at GitHub (default: 20)";

pub fn main(args: &[String]) -> i32 {
    let mut o = Opts::default();
    let (mut plan_mode, mut apply_list, mut numbers) = (false, None::<Vec<u64>>, Vec::new());
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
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
        let r: Result<(), String> = (|| {
            match key {
                "--plan" => plan_mode = true,
                "--apply" => apply_list = Some(parse_list(&value()?)?),
                "--repo" => o.repo = Some(value()?),
                "--checkout" => o.checkout = PathBuf::from(value()?),
                "--work-dir" => o.work_dir = PathBuf::from(value()?),
                "--ci-timeout" => {
                    let m: u64 = value()?.parse().map_err(|_| "--ci-timeout: minutes")?;
                    o.ci_timeout = Duration::from_secs(m * 60);
                }
                "--poll" => {
                    let s: u64 = value()?.parse().map_err(|_| "--poll: seconds")?;
                    o.poll = Duration::from_secs(s);
                }
                "-h" | "--help" => return Err(String::new()),
                x if x.starts_with('-') => return Err(format!("unknown option {x}")),
                x => numbers.extend(parse_list(x)?),
            }
            Ok(())
        })();
        if let Err(e) = r {
            if !e.is_empty() {
                eprintln!("brighella land: {e}");
            }
            eprintln!("{USAGE}");
            return 2;
        }
        i += 1;
    }
    match (plan_mode, apply_list) {
        (true, None) => match plan(&o, &numbers) {
            Ok(p) => {
                print!("{}", render_plan(&p));
                0
            }
            Err(e) => {
                eprintln!("brighella land: {e}");
                1
            }
        },
        (false, Some(list)) if !list.is_empty() && numbers.is_empty() => match apply(&o, &list) {
            Ok(v) => {
                print!("{}", render_outcomes(&v));
                i32::from(v.iter().any(|(_, r)| *r != Outcome::Merged))
            }
            Err(e) => {
                eprintln!("brighella land: {e}");
                1
            }
        },
        _ => {
            eprintln!("brighella land: give --plan [PR…] or --apply N,N,… (only that list)");
            eprintln!("{USAGE}");
            2
        }
    }
}

#[cfg(test)]
mod tests;
