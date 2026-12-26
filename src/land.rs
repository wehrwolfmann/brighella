//! `brighella land` — readies and merges a stack of our own pull requests.
//!
//! `--plan` only looks: for every open pull request of ours (or the ones
//! named) it tells the CI checks, GitHub's mergeable state, whether the head
//! still merges into the current base — and where not, whether both sides
//! only added lines to a list (`CHANGELOG.md`, `docs/*.md`, the `pub mod`
//! list of `src/lib.rs`, the table of `src/commands.rs`) or changed the
//! code — whether it is stacked on a PR merged by squash, where Codex's
//! review stands and the review notes nobody answered, and an order.
//!
//! `--apply 32,34,35` takes exactly that list, in that order, and for each:
//! waits for Codex's review to end (stops on a new unanswered note, on
//! "usage limits" or a failed review unless the owner said `--no-codex-ok`);
//! moves a PR stacked on a squash-merged PR onto that PR's base without the
//! base's commits (`git rebase --onto`) and changes its base; otherwise
//! rebases on the fresh base; unites conflicts where both sides only added
//! lines, runs the local checks after such a union, stops on anything else;
//! pushes with `--force-with-lease`, waits for the CI, merges with
//! `gh pr merge --squash --delete-branch` and believes the merge only when
//! GitHub shows the PR MERGED. The first stop ends the run. Nothing outside
//! the list is touched.
//!
//! `--rerequest-reviews` asks Codex again (`@codex review`, once per head)
//! in the PRs whose review failed on its usage limit, and in those whose
//! head is newer than the commit Codex reviewed (see [`limit`]); where
//! Codex's findings stand comes from the review threads (see [`findings`]).

pub mod findings;
pub mod limit;
pub mod resolve;
pub mod review;

use review::Review;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The login of the Codex reviewer (GraphQL gives bots without `[bot]`).
pub const CODEX: &str = "chatgpt-codex-connector";

/// The changelog: its conflicts are resolved by keeping both sides.
pub const CHANGELOG: &str = "CHANGELOG.md";

/// Why a PR from a fork is left alone: its branch is not in `origin`, and a
/// same-named branch there would be another one.
const FORK: &str = "from a fork: land works only on branches of the repository itself";

const PR_FIELDS: &str = "number,title,state,isDraft,headRefName,baseRefName,headRefOid,\
mergeable,mergeStateStatus,statusCheckRollup,files,commits,isCrossRepository,author";

const THREADS_QUERY: &str =
    "query($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) { pullRequest(number: $number) {
    reviewThreads(first: 100, after: $after) { pageInfo { hasNextPage endCursor }
      nodes { isResolved isOutdated path
      comments(first: 50) { nodes { author { login } createdAt body
        commit { oid } originalCommit { oid } } } } } } } }";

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
    /// How long Codex's review may stay running before `--apply` decides.
    pub codex_wait: Duration,
    /// The owner's word: merge although Codex made no review (usage limits,
    /// a failed review, still running after `codex_wait`).
    pub no_codex_ok: bool,
    /// The local checks run (`sh -c`, in the worktree) after a conflict was
    /// resolved by keeping both sides; empty: none.
    pub check: String,
    /// The most merged PRs read when looking for a stack's parent; a
    /// list this long counts as cut.
    pub merged_limit: usize,
    /// Where the Codex usage limit is remembered between runs (see
    /// [`limit`]); `None`: nowhere.
    pub limit_state: Option<PathBuf>,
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
            codex_wait: Duration::from_secs(15 * 60),
            no_codex_ok: false,
            check: DEFAULT_CHECK.into(),
            merged_limit: 1000,
            limit_state: Some(limit::default_path()),
        }
    }
}

/// The checks after a union: fmt, clippy with warnings as errors, the tests,
/// through `heavy-run` where there is one (the shared queue of heavy jobs).
/// A checkout without `Cargo.toml` has none.
pub const DEFAULT_CHECK: &str = "[ -f Cargo.toml ] || exit 0; \
H=; command -v heavy-run >/dev/null 2>&1 && H=heavy-run; \
$H sh -c 'cargo fmt --check && cargo clippy --all-targets -q -- -D warnings && cargo test -q'";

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
    /// Its commits as GitHub lists them (base...head), oldest first.
    pub commits: Vec<CommitInfo>,
    /// The login of its author.
    pub author: String,
}

/// One commit of a PR: besides its id, what survives a rebase (the headline
/// and the author date).
#[derive(Debug, Clone, PartialEq)]
pub struct CommitInfo {
    pub oid: String,
    pub headline: String,
    pub authored: String,
}

impl CommitInfo {
    /// The same commit, or the same commit rebased.
    fn same(&self, other: &CommitInfo) -> bool {
        (!self.oid.is_empty() && self.oid == other.oid)
            || (!self.authored.is_empty()
                // pre-review: allow look-alike — only a hint: stack_on confirms it with `git patch-id --verbatim`
                && self.authored == other.authored
                // pre-review: allow look-alike — only a hint, confirmed by patch-id in stack_on
                && self.headline == other.headline)
    }
}

fn commits_of(v: &Value) -> Vec<CommitInfo> {
    v.get("commits")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|c| CommitInfo {
                    oid: st(c, "oid"),
                    headline: st(c, "messageHeadline"),
                    authored: st(c, "authoredDate"),
                })
                .collect()
        })
        .unwrap_or_default()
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
        commits: commits_of(v),
        author: v
            .pointer("/author/login")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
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
    Ok(notes_of(&review_threads(o, repo, n)?, cutoff))
}

/// The unanswered Codex notes among threads read by [`review_threads`].
fn notes_of(threads: &[Value], cutoff: &str) -> Vec<CodexNote> {
    let v = serde_json::json!({"data": {"repository": {"pullRequest":
        {"reviewThreads": {"nodes": threads}}}}});
    unanswered_codex(&v, cutoff)
}

/// Every review thread of PR `n` (GraphQL, all pages); an answer without
/// the threads, or one that goes on without a new cursor, is an error — a
/// page not read would pass for no threads.
fn review_threads(o: &Opts, repo: &str, n: u64) -> Result<Vec<Value>, String> {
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
        let nodes = threads
            .get("nodes")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("#{n}: review threads without their list"))?;
        all.extend(nodes.iter().cloned());
        let more = threads
            .pointer("/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !more {
            return Ok(all);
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

// ---------------------------------------------------------------- Codex's review

/// Codex's comments of a PR, every page (REST issue comments).
fn issue_comments(o: &Opts, repo: &str, n: u64) -> Result<Vec<Value>, String> {
    let mut all = Vec::new();
    for page in 1..=MAX_COMMENT_PAGES {
        let path = format!("repos/{repo}/issues/{n}/comments?per_page=100&page={page}");
        let v = o.gh_json(&["api", &path])?;
        let items = v
            .as_array()
            .ok_or_else(|| format!("#{n}: the comments are not a list"))?;
        all.extend(items.iter().cloned());
        if items.len() < 100 {
            return Ok(all);
        }
    }
    Err(format!(
        "#{n}: more than {MAX_COMMENT_PAGES} pages of comments"
    ))
}

/// At most this many pages of 100 PR comments are read.
const MAX_COMMENT_PAGES: usize = 50;

/// What to do about a review state: `Ok` goes on (with what to log), `Err`
/// stops. `Running` is decided by the caller.
fn review_verdict(o: &Opts, r: &Review) -> Result<String, String> {
    let owner_ok = |why: &str| {
        if o.no_codex_ok {
            Ok(format!(
                "Codex: {why}; merging without its review (--no-codex-ok)"
            ))
        } else {
            Err(format!(
                "Codex: {why} — that is no clean review; --no-codex-ok merges without it"
            ))
        }
    };
    match r {
        Review::Limit { since, .. } => owner_ok(&format!(
            "usage limits reached (since {}), no review",
            review::local_hm(since)
        )),
        Review::Failed { .. } => owner_ok(&r.word()),
        Review::Running { .. } => owner_ok(&format!(
            "the review still runs after {} min",
            o.codex_wait.as_secs().div_ceil(60)
        )),
        _ => Ok(format!("Codex: {}", r.word())),
    }
}

/// Waits while Codex's review runs (at most `codex_wait`); the state then.
fn wait_review(o: &Opts, repo: &str, n: u64, cutoff: &str) -> Result<Review, String> {
    let start = Instant::now();
    let mut said = false;
    loop {
        let r = review::review_of(&issue_comments(o, repo, n)?, cutoff);
        if !matches!(r, Review::Running { .. }) || start.elapsed() >= o.codex_wait {
            return Ok(r);
        }
        if !said {
            log(&format!(
                "#{n}: Codex {}; waiting (at most {} min)",
                r.word(),
                o.codex_wait.as_secs().div_ceil(60)
            ));
            said = true;
        }
        std::thread::sleep(o.poll);
    }
}

fn short(s: &str) -> String {
    s.chars().take(10).collect()
}

/// Whether the whole PR at `reviewed` and at `head` is the same change:
/// equal patch-ids of each against where it left `onto`. A head that moved
/// only by our own rebase keeps the review made before it.
fn same_pr_change(o: &Opts, n: u64, onto: &str, reviewed: &str, head: &str) -> bool {
    if !have_commit(o, Some(n), reviewed) || !have_commit(o, None, head) {
        return false;
    }
    let pid = |c: &str| -> Option<String> {
        let mb = o.git_ok(&o.checkout, &["merge-base", onto, c]).ok()?;
        patch_id(o, &["diff", mb.trim(), c]).ok().flatten()
    };
    let a = pid(reviewed);
    a.is_some() && a == pid(head)
}

/// What a finished review of another commit than `head` means for it:
/// `None` when the review is of `head` (or not finished); else whether it
/// stands (the same change) or is stale, in words.
fn stale_review(o: &Opts, pr: &Pr, onto: &str, r: &Review, head: &str) -> Option<String> {
    let Review::Done { commit, .. } = r else {
        return None;
    };
    if commit.is_empty() || commit == head {
        return None;
    }
    let onto = format!("refs/remotes/origin/{onto}");
    if same_pr_change(o, pr.number, &onto, commit, head) {
        Some(format!(
            "review is for {}, head is {}: the same change (patch-id of the whole PR equal), the review stands",
            short(commit),
            short(head)
        ))
    } else {
        Some(format!(
            "review is for {}, head is {}: another change, the review is stale",
            short(commit),
            short(head)
        ))
    }
}

/// Asks Codex once (`@codex review`, only in a PR of ours) and waits for
/// its review of `head`, at most `codex_wait`.
fn ask_review(o: &Opts, repo: &str, pr: &Pr, head: &str) -> Result<String, String> {
    let n = pr.number;
    let me = o.gh(&["api", "user", "--jq", ".login"])?.trim().to_string();
    if me.is_empty() || pr.author != me {
        return Err(format!(
            "Codex's review is stale and #{n} is not ours ({}): not asking Codex there",
            pr.author
        ));
    }
    // A second early: a limit notice in the same second as the ask counts.
    let asked = crate::gh::utc(crate::gh::now_secs().saturating_sub(1));
    o.gh(&[
        "pr",
        "comment",
        &n.to_string(),
        "--repo",
        repo,
        "--body",
        "@codex review",
    ])
    .map_err(|e| format!("could not ask Codex for a review: {e}"))?;
    log(&format!("#{n}: asked Codex to review {}", short(head)));
    let start = Instant::now();
    loop {
        let comments = issue_comments(o, repo, n)?;
        if review::limit_since(&comments, &asked) {
            let since = review::last_limit(&comments).unwrap_or_default();
            let commit = String::new();
            return review_verdict(o, &Review::Limit { since, commit });
        }
        let r = review::review_of(&comments, &pr.last_commit_at);
        match &r {
            Review::Done { commit, .. } | Review::Failed { commit } if commit == head => {
                return review_verdict(o, &r)
            }
            Review::Limit { .. } => return review_verdict(o, &r),
            _ => {}
        }
        if start.elapsed() >= o.codex_wait {
            let why = format!(
                "asked to review {}, no review of it within {} min",
                short(head),
                o.codex_wait.as_secs().div_ceil(60)
            );
            return if o.no_codex_ok {
                Ok(format!("Codex: {why}; merging without it (--no-codex-ok)"))
            } else {
                Err(format!("Codex: {why} — --no-codex-ok merges without it"))
            };
        }
        std::thread::sleep(o.poll);
    }
}

/// Waits while Codex's review runs (at most `codex_wait`), then decides:
/// usage limits, a failed review or one still running stop unless
/// `no_codex_ok`. A finished review of another commit than `head` stands
/// when the whole PR is the same change (our own rebase); otherwise Codex
/// is asked once to review `head` and waited for. An unanswered inline
/// note newer than the PR's last commit stops.
fn codex_gate(o: &Opts, repo: &str, pr: &Pr, onto: &str, head: &str) -> Result<String, String> {
    let n = pr.number;
    let review = wait_review(o, repo, n, &pr.last_commit_at)?;
    let mut word = review_verdict(o, &review)?;
    if let Some(stale) = stale_review(o, pr, onto, &review, head) {
        log(&format!("#{n}: Codex {stale}"));
        word = if stale.contains("the review stands") {
            format!("Codex: {stale}")
        } else {
            ask_review(o, repo, pr, head)?
        };
    }
    if let Some(s) = codex_stop(&codex_notes(o, repo, n, &pr.last_commit_at)?) {
        return Err(s);
    }
    Ok(word)
}

// ---------------------------------------------------------------- conflicts

/// Whether a head still merges into its base.
#[derive(Debug, Clone, PartialEq)]
pub enum Conflict {
    None,
    /// Only files where both sides added lines to a list (see
    /// [`resolve`]): `--apply` keeps both sides.
    Resolvable(Vec<String>),
    /// These files conflict (all of them, the resolvable ones too).
    Code(Vec<String>),
    Unknown(String),
}

impl Conflict {
    fn word(&self) -> String {
        match self {
            Conflict::None => "none".into(),
            Conflict::Resolvable(f) => {
                format!("only added lines in {} (both sides kept)", f.join(", "))
            }
            Conflict::Code(f) => format!("in code: {}", f.join(", ")),
            Conflict::Unknown(e) => format!("unknown ({e})"),
        }
    }
}

/// `git merge-tree --write-tree` of two commits: changes nothing on disk.
/// With `merge_base`, only the changes from it to `head` are merged — the
/// rebase of a stacked PR without its base's commits. Each conflicted file
/// of the result tree is tried with [`resolve::resolve`].
pub fn merge_conflict(
    o: &Opts,
    repo_dir: &Path,
    base: &str,
    head: &str,
    merge_base: Option<&str>,
) -> Conflict {
    let mb = merge_base.map(|m| format!("--merge-base={m}"));
    let mut args = vec![
        "-c",
        "merge.conflictStyle=diff3",
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
    ];
    if let Some(m) = &mb {
        args.push(m);
    }
    args.extend([base, head]);
    match o.git_in(repo_dir, &args) {
        Ok(out) if out.code == 0 => Conflict::None,
        Ok(out) if out.code == 1 => {
            let mut lines = out.stdout.lines();
            let tree = lines.next().unwrap_or("").trim().to_string();
            let files: Vec<String> = lines
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            if files.is_empty() {
                return Conflict::Unknown("a conflict without files".into());
            }
            let resolvable = files.iter().all(|f| {
                o.git_ok(repo_dir, &["cat-file", "-p", &format!("{tree}:{f}")])
                    .is_ok_and(|text| resolve::resolve(f, &text).is_ok())
            });
            if resolvable {
                Conflict::Resolvable(files)
            } else {
                Conflict::Code(files)
            }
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

// ---------------------------------------------------------------- stacked PRs

/// A PR built on another PR of ours that was merged by squash: its own
/// commits are the ones after `old_base`; they go onto `onto` (the merged
/// PR's base) without the base's commits, which squashed are on `onto`
/// already as one other commit.
#[derive(Debug, Clone, PartialEq)]
pub struct Stack {
    /// The merged PR it was built on.
    pub on: u64,
    /// The last commit of that PR in this PR's history.
    pub old_base: String,
    /// The branch the merged PR went into.
    pub onto: String,
    /// How many commits are its own (0: told by ancestry, not counted).
    pub own: usize,
}

/// Merged PRs of one branch, newest first, with only what [`stack_on`] reads:
/// no commit authors (those made `gh pr list --json commits` ask for a
/// million possible nodes).
const MERGED_QUERY: &str = "query($owner: String!, $name: String!, $first: Int!, $after: String, $head: String, $base: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(states: MERGED, headRefName: $head, baseRefName: $base, first: $first, after: $after,
                 orderBy: {field: CREATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes { number state headRefName baseRefName headRefOid
        commits(first: 100) { nodes { commit { oid messageHeadline authoredDate } } } } } } }";

/// PRs a page of [`MERGED_QUERY`]: 50 + 50 × 100 commits possible nodes.
const MERGED_PAGE: usize = 50;

/// The `gh api graphql` arguments of one page of merged PRs with `key`
/// (`--head` or `--base`) `branch`.
pub fn merged_query_args(
    owner: &str,
    name: &str,
    key: &str,
    branch: &str,
    first: usize,
    after: Option<&str>,
) -> Vec<String> {
    let var = if key == "--head" { "head" } else { "base" };
    let mut args = vec![
        "api".to_string(),
        "graphql".into(),
        "-f".into(),
        format!("query={MERGED_QUERY}"),
        "-F".into(),
        format!("owner={owner}"),
        "-F".into(),
        format!("name={name}"),
        "-F".into(),
        format!("first={first}"),
        "-f".into(),
        format!("{var}={branch}"),
    ];
    if let Some(c) = after {
        args.push("-f".into());
        args.push(format!("after={c}"));
    }
    args
}

/// A PR node of [`MERGED_QUERY`] in the shape `gh pr list --json` gives
/// (`commits` a flat list), as [`stack_on`] reads it.
fn flat_pr(node: &Value) -> Value {
    let mut v = node.clone();
    let commits: Vec<Value> = node
        .pointer("/commits/nodes")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|c| c["commit"].clone()).collect())
        .unwrap_or_default();
    v["commits"] = Value::Array(commits);
    v
}

/// The merged PR among `candidates` (merged PRs read by [`merged_prs`])
/// whose commits `pr` carries — the same commit, or the same commit rebased —
/// and where they end in `pr`'s list. Of several, the one ending last. A PR
/// made only of such commits is an error.
///
/// A headline and author date alike under another id is only a hint:
/// `same_patch(theirs, ours)` must confirm it (`git patch-id --verbatim`).
/// Two different changes that look alike would otherwise make a commit of
/// this PR the old base, and `rebase --onto` would drop it without a word;
/// so a hint not confirmed is an error, not a guess.
/// And the cut is made only when every commit before it is the merged
/// PR's too (by id or confirmed patch): one of this PR's own earlier in
/// the list would be dropped with them.
pub fn stack_on(
    pr: &Pr,
    candidates: &[Value],
    same_patch: &mut dyn FnMut(&str, &str) -> Result<bool, String>,
) -> Result<Option<Stack>, String> {
    let mut best: Option<(usize, Stack)> = None;
    for c in candidates {
        let n = c.get("number").and_then(Value::as_u64).unwrap_or(0);
        if st(c, "state") != "MERGED" || n == pr.number {
            continue;
        }
        let mut theirs = commits_of(c);
        theirs.push(CommitInfo {
            oid: st(c, "headRefOid"),
            headline: String::new(),
            authored: String::new(),
        });
        let mut found = None;
        for (i, m) in pr.commits.iter().enumerate().rev() {
            let Some(t) = theirs.iter().find(|t| t.same(m)) else {
                continue;
            };
            if t.oid != m.oid {
                let short = |s: &str| s.chars().take(10).collect::<String>();
                let why = match same_patch(&t.oid, &m.oid) {
                    Ok(true) => None,
                    Ok(false) => Some("but another change (patch-id differs)".to_string()),
                    Err(e) => Some(format!("and it cannot be confirmed ({e})")),
                };
                if let Some(why) = why {
                    return Err(format!(
                        "commit {} of #{} \"{}\" has the headline and author date of {} of merged #{n}, {why}: not cutting the PR on a guess",
                        short(&m.oid),
                        pr.number,
                        m.headline,
                        short(&t.oid)
                    ));
                }
            }
            found = Some(i);
            break;
        }
        let Some(i) = found else {
            continue;
        };
        // Everything up to the cut must be the merged PR's: a commit of this
        // PR's own before it would be dropped by `rebase --onto`.
        for m in &pr.commits[..i] {
            let short = |s: &str| s.chars().take(10).collect::<String>();
            let mine = match theirs.iter().find(|t| t.same(m)) {
                None => false,
                Some(t) if t.oid == m.oid => true,
                Some(t) => same_patch(&t.oid, &m.oid).unwrap_or(false),
            };
            if !mine {
                return Err(format!(
                    "commit {} of #{} \"{}\" comes before merged #{n}'s commits but is not one of them: cutting at {} would drop it",
                    short(&m.oid),
                    pr.number,
                    m.headline,
                    short(&pr.commits[i].oid)
                ));
            }
        }
        if i + 1 >= pr.commits.len() {
            return Err(format!(
                "every commit of #{} is in merged #{n} already: nothing of its own to land",
                pr.number
            ));
        }
        if best.as_ref().is_none_or(|(b, _)| i > *b) {
            let stack = Stack {
                on: n,
                old_base: pr.commits[i].oid.clone(),
                onto: st(c, "baseRefName"),
                own: pr.commits.len() - 1 - i,
            };
            best = Some((i, stack));
        }
    }
    Ok(best.map(|(_, s)| s))
}

/// Whether the checkout has the commit `oid`; if not, tries to fetch it
/// (`refs/pull/N/head` keeps a merged PR's head on GitHub, then the id).
fn have_commit(o: &Opts, pr: Option<u64>, oid: &str) -> bool {
    let has = |o: &Opts| {
        o.git_in(
            &o.checkout,
            &["cat-file", "-e", &format!("{oid}^{{commit}}")],
        )
        .is_ok_and(|r| r.ok)
    };
    if oid.is_empty() {
        return false;
    }
    if has(o) {
        return true;
    }
    if let Some(n) = pr {
        let spec = format!("+refs/pull/{n}/head:refs/land/pull/{n}");
        let _ = o.git_in(&o.checkout, &["fetch", "-q", "origin", &spec]);
        if has(o) {
            return true;
        }
    }
    let _ = o.git_in(&o.checkout, &["fetch", "-q", "origin", oid]);
    has(o)
}

/// `git patch-id --verbatim` (whitespace kept: it can matter) of the diff `git <args>` prints; `None` for an
/// empty diff.
fn patch_id(o: &Opts, args: &[&str]) -> Result<Option<String>, String> {
    use std::io::Write;
    let diff = o.git_ok(&o.checkout, args)?;
    if diff.trim().is_empty() {
        return Ok(None);
    }
    let mut child = Command::new(&o.git)
        .args(["patch-id", "--verbatim"])
        .current_dir(&o.checkout)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("git patch-id: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("git patch-id: no stdin")?;
    let writer = std::thread::spawn(move || stdin.write_all(diff.as_bytes()));
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git patch-id: {e}"))?;
    let _ = writer.join();
    Ok(String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .map(String::from))
}

/// Whether two commits make the same change (equal patch-ids).
fn same_commit_patch(o: &Opts, merged: u64, theirs: &str, ours: &str) -> Result<bool, String> {
    for (who, oid) in [(Some(merged), theirs), (None, ours)] {
        if !have_commit(o, who, oid) {
            return Err(format!("commit {oid} is not here"));
        }
    }
    let a = patch_id(o, &["diff-tree", "-p", "--no-commit-id", theirs])?;
    let b = patch_id(o, &["diff-tree", "-p", "--no-commit-id", ours])?;
    Ok(a.is_some() && a == b)
}

/// The number of the merged PR among `prs` that has the commit `oid`.
fn merged_number(prs: &[Value], oid: &str) -> u64 {
    prs.iter()
        .find(|c| st(c, "headRefOid") == oid || commits_of(c).iter().any(|k| k.oid == oid))
        .and_then(|c| c.get("number").and_then(Value::as_u64))
        .unwrap_or(0)
}

fn is_ancestor(o: &Opts, a: &str, b: &str) -> bool {
    o.git_in(&o.checkout, &["merge-base", "--is-ancestor", a, b])
        .is_ok_and(|r| r.code == 0)
}

/// One page of [`MERGED_QUERY`]: its PRs (as [`flat_pr`]) and the cursor of
/// the next page — None when this is the last (`hasNextPage` false or not
/// there). A list that goes on without a new cursor is an error.
pub fn merged_page(v: &Value, after: Option<&str>) -> Result<(Vec<Value>, Option<String>), String> {
    let prs = v
        .pointer("/data/repository/pullRequests")
        .ok_or("no pullRequests in the answer")?;
    let nodes = prs
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or("no nodes")?;
    let got = nodes.iter().map(flat_pr).collect();
    let more = prs
        .pointer("/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !more {
        return Ok((got, None));
    }
    let cursor = prs
        .pointer("/pageInfo/endCursor")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty() && after != Some(*c))
        .ok_or("the list goes on, but without a new cursor")?;
    Ok((got, Some(cursor.to_string())))
}

/// Our merged PRs with `key branch` (`--head` or `--base`), all of them: `gh`
/// pages up to `merged_limit`; a list that long may be cut, and a parent
/// past the cut would pass for none — so that is an error, not a guess.
///
/// Read with an own GraphQL query, not `gh pr list --json commits`: that one
/// asks every commit for its authors (100 × 100 × 100 possible nodes a page)
/// and GitHub refuses it past 500,000 nodes.
fn merged_prs(o: &Opts, repo: &str, key: &str, branch: &str) -> Result<Vec<Value>, String> {
    let (owner, name) = repo
        .split_once('/')
        .ok_or_else(|| format!("--repo {repo}: not OWNER/REPO"))?;
    let mut all: Vec<Value> = Vec::new();
    let mut after: Option<String> = None;
    while all.len() < o.merged_limit {
        let first = MERGED_PAGE.min(o.merged_limit - all.len());
        let args = merged_query_args(owner, name, key, branch, first, after.as_deref());
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let v = o.gh_json(&a)?;
        let (nodes, next) = merged_page(&v, after.as_deref())
            .map_err(|e| format!("merged PRs with {key} {branch}: {e}"))?;
        all.extend(nodes);
        match next {
            Some(c) => after = Some(c),
            None => break,
        }
    }
    if all.len() >= o.merged_limit {
        return Err(format!(
            "{} or more merged PRs with {key} {branch}: the list may be cut, a merged parent past it would be missed",
            o.merged_limit
        ));
    }
    Ok(all)
}

/// Whether `pr` stands on a PR of ours merged by squash. Two ways it shows:
/// its base is still the merged PR's branch; or GitHub moved its base to
/// the merged PR's base when that branch was deleted, and its commits still
/// carry the merged PR's ones. `origin/<head>` must be fetched.
pub fn find_stack(o: &Opts, repo: &str, pr: &Pr) -> Result<Option<Stack>, String> {
    let mut on_base = merged_prs(o, repo, "--head", &pr.base)?;
    if !on_base.is_empty() {
        let mut confirm = |t: &str, m: &str| {
            let n = merged_number(&on_base, t);
            same_commit_patch(o, n, t, m)
        };
        if let Some(s) = stack_on(pr, &on_base, &mut confirm)? {
            return Ok(Some(s));
        }
        // Its list leaves the base's commits out (they are on the base
        // branch); the merged head is then in its history.
        on_base.sort_by_key(|c| std::cmp::Reverse(c.get("number").and_then(Value::as_u64)));
        let head = format!("refs/remotes/origin/{}", pr.head);
        for c in &on_base {
            let h = st(c, "headRefOid");
            if !h.is_empty() && is_ancestor(o, &h, &head) {
                return Ok(Some(Stack {
                    on: c.get("number").and_then(Value::as_u64).unwrap_or(0),
                    old_base: h,
                    onto: st(c, "baseRefName"),
                    own: 0,
                }));
            }
        }
        let n = on_base[0]
            .get("number")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        return Err(format!(
            "its base {} is the branch of merged #{n}, but where #{n}'s commits end in it is not known",
            pr.base
        ));
    }
    // One commit is its own: nothing of another PR to leave out.
    if pr.commits.len() < 2 {
        return Ok(None);
    }
    let into = merged_prs(o, repo, "--base", &pr.base)?;
    let mut confirm = |t: &str, m: &str| {
        let n = merged_number(&into, t);
        same_commit_patch(o, n, t, m)
    };
    stack_on(pr, &into, &mut confirm)
}

impl Stack {
    fn word(&self) -> String {
        let own = if self.own > 0 {
            format!("its {} commit(s)", self.own)
        } else {
            "its own commits".into()
        };
        format!(
            "stacked on merged #{}: {own} go onto {} without #{}'s (after {})",
            self.on,
            self.onto,
            self.on,
            &self.old_base[..self.old_base.len().min(10)]
        )
    }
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
    /// Where Codex's review stands.
    pub review: Review,
    /// Where Codex's findings stand by the review threads (a finished
    /// review with findings).
    pub findings: Option<findings::Findings>,
    /// A finished review of another commit than the head: whether it stands.
    pub review_note: Option<String>,
    /// Built on a PR of ours merged by squash.
    pub stack: Option<Stack>,
    /// Why `--apply` would stop on it now (empty: it would go).
    pub blockers: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub repo: String,
    pub rows: Vec<PlanRow>,
    pub order: Vec<u64>,
    /// "Codex on its limit (since HH:MM), waiting" while it is (from this
    /// look and the state file).
    pub limit: Option<String>,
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

/// The conflict of an open PR of the repository itself with what it would
/// be rebased on; a stack found on the way, or why it could not be told.
fn conflict_of(o: &Opts, repo: &str, p: &Pr) -> (Conflict, Option<Stack>, Option<String>) {
    if let Err(e) = fetch(o, &[&p.base, &p.head]) {
        return (Conflict::Unknown(e), None, None);
    }
    let (stack, err) = match find_stack(o, repo, p) {
        Ok(s) => (s, None),
        Err(e) => (None, Some(format!("stacked: {e}"))),
    };
    let onto = stack.as_ref().map_or(p.base.clone(), |s| s.onto.clone());
    if onto != p.base {
        if let Err(e) = fetch(o, &[&onto]) {
            return (Conflict::Unknown(e), stack, err);
        }
    }
    let c = merge_conflict(
        o,
        &o.checkout,
        &format!("refs/remotes/origin/{onto}"),
        &format!("refs/remotes/origin/{}", p.head),
        stack.as_ref().map(|s| s.old_base.as_str()),
    );
    (c, stack, err)
}

/// The most open PRs of ours read at once.
const OPEN_LIMIT: usize = 200;

/// The open PRs of ours in `repo`, by number.
fn open_ours(o: &Opts, repo: &str) -> Result<Vec<u64>, String> {
    let v = o.gh_json(&[
        "pr",
        "list",
        "--repo",
        repo,
        "--state",
        "open",
        "--author",
        "@me",
        "--json",
        "number",
        "--limit",
        &OPEN_LIMIT.to_string(),
    ])?;
    let mut n: Vec<u64> = v
        .as_array()
        .ok_or("gh pr list: the answer is not a list")?
        .iter()
        .map(|p| p.get("number").and_then(Value::as_u64))
        .collect::<Option<_>>()
        .ok_or("gh pr list: a PR without a number")?;
    // A full list may be cut: name the PRs rather than act on a part.
    if n.len() >= OPEN_LIMIT {
        return Err(format!(
            "{OPEN_LIMIT} or more open PRs of ours in {repo}: the list may be cut; name the PRs"
        ));
    }
    n.sort_unstable();
    Ok(n)
}

pub fn plan(o: &Opts, numbers: &[u64]) -> Result<Plan, String> {
    let repo = o.repo_name()?;
    let numbers: Vec<u64> = if numbers.is_empty() {
        open_ours(o, &repo)?
    } else {
        numbers.to_vec()
    };
    let prs = numbers
        .iter()
        .map(|n| load_pr(o, &repo, *n))
        .collect::<Result<Vec<_>, _>>()?;
    let open: Vec<&Pr> = prs.iter().filter(|p| p.state == "OPEN").collect();
    let mut seen = limit::Seen::default();
    let mut rows = Vec::new();
    for p in &prs {
        let mut blockers = Vec::new();
        // Each PR fetches its own branches: one that cannot be fetched
        // leaves the others' conflicts known.
        let (conflict, stack) = if p.state != "OPEN" {
            (Conflict::Unknown(format!("the PR is {}", p.state)), None)
        } else if p.fork {
            (Conflict::Unknown(FORK.into()), None)
        } else {
            let (c, s, err) = conflict_of(o, &repo, p);
            blockers.extend(err);
            (c, s)
        };
        let threads = review_threads(o, &repo, p.number)?;
        let codex = notes_of(&threads, &p.last_commit_at);
        let comments = issue_comments(o, &repo, p.number)?;
        let review = review::review_of(&comments, &p.last_commit_at);
        let findings = matches!(review, Review::Done { findings: true, .. })
            .then(|| findings::Findings::of(&threads, &p.head_oid, &p.last_commit_at));
        seen.add(&review, &comments);
        let review_note = if p.state == "OPEN" && !p.fork {
            let onto = stack.as_ref().map_or(p.base.as_str(), |s| s.onto.as_str());
            stale_review(o, p, onto, &review, &p.head_oid)
        } else {
            None
        };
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
        // A running review is waited for; the rest is decided now.
        if !matches!(review, Review::Running { .. }) {
            if let Err(e) = review_verdict(o, &review) {
                blockers.push(e);
            }
        }
        if let Some(s) = codex_stop(&codex) {
            blockers.push(s);
        }
        rows.push(PlanRow {
            pr: p.clone(),
            conflict,
            codex,
            review,
            review_note,
            findings,
            stack,
            blockers,
        });
    }
    let order = merge_order(&open.into_iter().cloned().collect::<Vec<_>>());
    let limit = limit::remember(o, &seen).word();
    Ok(Plan {
        repo,
        rows,
        order,
        limit,
    })
}

pub fn render_plan(p: &Plan) -> String {
    let mut s = format!("land --plan: {} open PR(s) in {}\n", p.rows.len(), p.repo);
    if let Some(l) = &p.limit {
        s += &format!("{l}; after the reset `land --rerequest-reviews` asks again\n");
    }
    for r in &p.rows {
        let pr = &r.pr;
        s += &format!(
            "\n#{} {}{}\n  {} → {}   CI: {}   mergeable: {} ({})\n",
            pr.number,
            pr.title,
            if pr.draft { " [draft]" } else { "" },
            pr.head,
            pr.base,
            pr.ci.word(),
            pr.mergeable,
            pr.merge_state,
        );
        if let Some(st) = &r.stack {
            s += &format!("  {}\n", st.word());
        }
        let onto = r.stack.as_ref().map_or(&pr.base, |s| &s.onto);
        s += &format!("  conflict with {onto}: {}\n", r.conflict.word());
        let wait = if matches!(r.review, Review::Running { .. }) {
            " — --apply waits for it"
        } else {
            ""
        };
        match (&r.review, &p.limit) {
            (Review::None, Some(l)) => s += &format!("  Codex review: none yet — {l}\n"),
            _ => {
                s += &format!(
                    "  Codex review: {}{wait}\n",
                    r.review.word_with(r.findings.as_ref())
                )
            }
        }
        if let Some(note) = &r.review_note {
            let ask = if note.contains("stale") {
                " — --apply asks `@codex review` once and waits"
            } else {
                ""
            };
            s += &format!("  Codex: {note}{ask}\n");
        }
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

/// Rebases the worktree's HEAD on `onto` — with `upstream`, only the commits
/// after it (`git rebase --onto`). A conflict where both sides only added
/// lines to a list is resolved by keeping both ([`resolve`]); any other
/// aborts the rebase and is the error. `Ok`: the files resolved so.
fn rebase(o: &Opts, wt: &Path, onto: &str, upstream: Option<&str>) -> Result<Vec<String>, String> {
    let mut args = vec![
        "-c",
        "merge.conflictStyle=diff3",
        "rebase",
        "--no-autostash",
    ];
    match upstream {
        Some(u) => args.extend(["--onto", onto, u]),
        None => args.push(onto),
    }
    let mut r = o.git_in(wt, &args)?;
    let mut resolved: BTreeSet<String> = BTreeSet::new();
    for _ in 0..10_000 {
        if r.ok {
            return Ok(resolved.into_iter().collect());
        }
        let abort = |why: String| -> Result<Vec<String>, String> {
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
        let code: Vec<&String> = files
            .iter()
            .filter(|f| resolve::kind_of(f).is_none())
            .collect();
        if !code.is_empty() {
            let names: Vec<&str> = code.iter().map(|s| s.as_str()).collect();
            return abort(format!("conflict in code: {}", names.join(", ")));
        }
        for f in &files {
            let Ok(text) = std::fs::read_to_string(wt.join(f)) else {
                return abort(format!("conflict in {f}: one side deleted it"));
            };
            match resolve::resolve(f, &text) {
                Ok(t) => std::fs::write(wt.join(f), t).map_err(|e| format!("{f}: {e}"))?,
                Err(why) => {
                    return abort(format!("conflict in {f} is not only added lines: {why}"))
                }
            }
            o.git_ok(wt, &["add", "--", f])?;
            resolved.insert(f.clone());
        }
        r = o.git_in(
            wt,
            &["-c", "merge.conflictStyle=diff3", "rebase", "--continue"],
        )?;
    }
    let _ = o.git_in(wt, &["rebase", "--abort"]);
    Err("rebase did not end".into())
}

/// The local checks after a union ([`Opts::check`]); `Err` on red.
fn run_check(o: &Opts, wt: &Path) -> Result<(), String> {
    if o.check.trim().is_empty() {
        return Ok(());
    }
    let r = exec("sh", &["-c", &o.check], wt, &[])?;
    if r.ok {
        return Ok(());
    }
    let all = format!("{}{}", r.stdout, r.stderr);
    let tail: Vec<&str> = all.lines().filter(|l| !l.trim().is_empty()).collect();
    for l in &tail[tail.len().saturating_sub(15)..] {
        log(&format!("  | {l}"));
    }
    Err(format!(
        "the local checks are red (exit {}): {}",
        r.code,
        tail.last().copied().unwrap_or("")
    ))
}

/// Closes and reopens a PR: a new head whose push started no checks gets
/// them on `reopened`, one of the events a `pull_request` workflow runs on
/// by default. Believed only when GitHub shows it open again.
fn restart_ci(o: &Opts, repo: &str, n: u64) -> Result<(), String> {
    let num = n.to_string();
    let closed = o.gh(&["pr", "close", &num, "--repo", repo]);
    let reopened = o.gh(&["pr", "reopen", &num, "--repo", repo]);
    let start = Instant::now();
    loop {
        if st(&view(o, repo, n, "state")?, "state") == "OPEN" {
            return Ok(());
        }
        if start.elapsed() >= o.mergeable_timeout {
            let said = [closed.err(), reopened.err()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("; ");
            return Err(format!(
                "closed #{n} to start its CI, but it is not open again — reopen it by hand ({said})"
            ));
        }
        std::thread::sleep(o.poll);
    }
}

/// Waits until the PR's head is `oid` and its checks are done. A PR that
/// had checks and gets none on the new head within `no_checks_grace` is
/// closed and reopened once to start them.
fn wait_ci(o: &Opts, repo: &str, n: u64, oid: &str, had_checks: bool) -> Result<Ci, String> {
    let start = Instant::now();
    let mut since = Instant::now();
    let mut restarted = false;
    loop {
        let v = view(o, repo, n, "headRefOid,statusCheckRollup,state")?;
        if st(&v, "headRefOid") == oid {
            match ci_of(v.get("statusCheckRollup").unwrap_or(&Value::Null)) {
                Ci::Red(names) => return Err(format!("CI red: {}", names.join(", "))),
                Ci::Green(k) => return Ok(Ci::Green(k)),
                Ci::None if since.elapsed() >= o.no_checks_grace => {
                    if !had_checks {
                        return Ok(Ci::None);
                    }
                    if !restarted {
                        log(&format!(
                            "#{n}: no checks on the new head; closing and reopening to start them"
                        ));
                        restart_ci(o, repo, n)?;
                        restarted = true;
                        since = Instant::now();
                    }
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
        // The network may drop one look; only the answer counts.
        if let Ok(v) = view(o, repo, n, "state") {
            if st(&v, "state") == "MERGED" {
                return Ok(());
            }
        }
        if start.elapsed() >= o.mergeable_timeout {
            return Err("merge requested, but GitHub does not show the PR merged".into());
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

/// Changes the PR's base on GitHub; believed when GitHub shows it.
fn set_base(o: &Opts, repo: &str, n: u64, base: &str) -> Result<(), String> {
    let said = o.gh(&["pr", "edit", &n.to_string(), "--repo", repo, "--base", base]);
    let start = Instant::now();
    loop {
        if let Ok(v) = view(o, repo, n, "baseRefName") {
            if st(&v, "baseRefName") == base {
                return Ok(());
            }
        }
        if start.elapsed() >= o.mergeable_timeout {
            return Err(format!(
                "the base of #{n} did not become {base}{}",
                said.err().map(|e| format!(" ({e})")).unwrap_or_default()
            ));
        }
        std::thread::sleep(o.poll);
    }
}

/// Pushes `new` over the PR's branch, leased on its old head. A push whose
/// answer was lost counts when `origin` shows the branch at `new`.
fn push(o: &Opts, wt: &Path, pr: &Pr, new: &str) -> Result<(), String> {
    let lease = format!("--force-with-lease=refs/heads/{}:{}", pr.head, pr.head_oid);
    let dst = format!("HEAD:refs/heads/{}", pr.head);
    let Err(e) = o.git_ok(wt, &["push", "-q", &lease, "origin", &dst]) else {
        return Ok(());
    };
    let there = fetch(o, &[&pr.head])
        .and_then(|_| {
            o.git_ok(
                &o.checkout,
                &["rev-parse", &format!("refs/remotes/origin/{}", pr.head)],
            )
        })
        .map(|s| s.trim() == new)
        .unwrap_or(false);
    if there {
        log(&format!(
            "#{}: push said {e}, but the branch is there",
            pr.number
        ));
        Ok(())
    } else {
        Err(e)
    }
}

/// One PR: Codex, rebase (or move off a merged base), checks, push, CI,
/// merge. `Err` is the reason to stop.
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
    fetch(o, &[&pr.head])?;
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
    let stack = find_stack(o, repo, &pr).map_err(|e| format!("stacked: {e}"))?;
    let onto = stack.as_ref().map_or(pr.base.clone(), |s| s.onto.clone());
    fetch(o, &[&onto])?;
    if let Some(s) = &stack {
        log(&format!("#{n}: {}", s.word()));
    }
    log(&format!(
        "#{n}: {}",
        codex_gate(o, repo, &pr, &onto, &pr.head_oid)?
    ));
    let mut own = None;
    let mut users = false;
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
            users = true;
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
    // A stop after the rebase leaves a person's worktree where it was.
    let undo = |why: String| -> Result<(), String> {
        if users {
            let _ = o.git_in(&wt, &["reset", "-q", "--hard", &pr.head_oid]);
        }
        Err(why)
    };
    let resolved = rebase(
        o,
        &wt,
        &format!("refs/remotes/origin/{onto}"),
        stack.as_ref().map(|s| s.old_base.as_str()),
    )?;
    if !resolved.is_empty() {
        log(&format!(
            "#{n}: kept both sides in {}; running the local checks",
            resolved.join(", ")
        ));
        if let Err(e) = run_check(o, &wt) {
            return undo(e);
        }
    }
    let new = o.git_ok(&wt, &["rev-parse", "HEAD"])?.trim().to_string();
    // The base first, the push second: the push then starts the CI against
    // the new base (a base change alone sends only `edited`).
    if onto != pr.base {
        if let Err(e) = set_base(o, repo, n, &onto) {
            return undo(e);
        }
        log(&format!("#{n}: base is now {onto}"));
    }
    if new != pr.head_oid {
        if let Err(e) = push(o, &wt, &pr, &new) {
            return undo(e);
        }
        log(&format!(
            "#{n}: rebased on {onto} and pushed {}",
            &new[..10]
        ));
    } else {
        log(&format!("#{n}: already on {onto}"));
    }
    drop(own);
    let ci = wait_ci(o, repo, n, &new, pr.ci != Ci::None)?;
    log(&format!("#{n}: CI {}", ci.word()));
    log(&format!("#{n}: {}", codex_gate(o, repo, &pr, &onto, &new)?));
    // gh's exit status is not believed either way: the network drops
    // answers. Only GitHub showing the PR merged counts.
    let said = o.gh(&[
        "pr",
        "merge",
        &n.to_string(),
        "--repo",
        repo,
        "--squash",
        "--delete-branch",
        "--match-head-commit",
        &new,
    ]);
    if let Err(e) = &said {
        log(&format!("#{n}: gh pr merge said: {e}; asking GitHub"));
    }
    wait_merged(o, repo, n).map_err(|e| match said {
        Err(said) => format!("{e} ({said})"),
        Ok(_) => e,
    })?;
    log(&format!("#{n}: merged"));
    Ok(())
}

/// Lands exactly `list`, one by one in its order; the first stop ends the
/// run.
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
       brighella land --rerequest-reviews [--dry-run] [--repo OWNER/REPO] [PR…]
  --checkout DIR     the local clone (default: the current folder)
  --work-dir DIR     where worktrees of our own go (default: ~/build)
  --ci-timeout MIN   wait for the CI at most this long (default: 20)
  --codex-wait MIN   wait for a running Codex review at most this long (default: 15)
  --no-codex-ok      the owner's word: merge although Codex made no review
                     (usage limits, failed, still running after --codex-wait)
  --check CMD        the local checks after a conflict resolved by keeping
                     both sides (sh -c, in the worktree; '' for none;
                     default: fmt --check, clippy -D warnings, tests via heavy-run)
  --poll SECS        between looks at GitHub (default: 20)
  --rerequest-reviews  after Codex's limit is reset: `@codex review` in every
                     open PR of ours whose last review failed on the limit
                     or is of an older commit than the head (by history),
                     once per head; stops (exit 3) when Codex answers the
                     first with its limit again
  --dry-run          with --rerequest-reviews: only tell what would be asked
  --answer-wait MIN  wait for Codex to answer the first ask (default: 3)
  --state FILE       where the Codex limit is remembered
                     (default: $XDG_CACHE_HOME/brighella/codex-limit.json)";

pub fn main(args: &[String]) -> i32 {
    let mut o = Opts::default();
    let (mut plan_mode, mut apply_list, mut numbers) = (false, None::<Vec<u64>>, Vec::new());
    let (mut rerequest, mut dry_run) = (false, false);
    let mut answer_wait = Duration::from_secs(3 * 60);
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
        let minutes = |v: String, k: &str| -> Result<Duration, String> {
            let m: u64 = v.parse().map_err(|_| format!("{k}: minutes"))?;
            Ok(Duration::from_secs(m * 60))
        };
        let r: Result<(), String> = (|| {
            match key {
                "--plan" => plan_mode = true,
                "--apply" => apply_list = Some(parse_list(&value()?)?),
                "--repo" => o.repo = Some(value()?),
                "--checkout" => o.checkout = PathBuf::from(value()?),
                "--work-dir" => o.work_dir = PathBuf::from(value()?),
                "--ci-timeout" => o.ci_timeout = minutes(value()?, key)?,
                "--codex-wait" => o.codex_wait = minutes(value()?, key)?,
                "--no-codex-ok" => o.no_codex_ok = true,
                "--rerequest-reviews" => rerequest = true,
                "--dry-run" => dry_run = true,
                "--answer-wait" => answer_wait = minutes(value()?, key)?,
                "--state" => o.limit_state = Some(PathBuf::from(value()?)),
                "--check" => o.check = value()?,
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
    if rerequest {
        if plan_mode || apply_list.is_some() {
            eprintln!("brighella land: --rerequest-reviews goes alone, without --plan or --apply");
            eprintln!("{USAGE}");
            return 2;
        }
        return match limit::rerequest(&o, &numbers, dry_run, answer_wait) {
            Ok(r) => {
                print!("{}", limit::render(&r));
                limit::code(&r)
            }
            Err(e) => {
                eprintln!("brighella land: {e}");
                1
            }
        };
    }
    if dry_run {
        eprintln!(
            "brighella land: --dry-run goes with --rerequest-reviews (--plan only looks anyway)"
        );
        eprintln!("{USAGE}");
        return 2;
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
