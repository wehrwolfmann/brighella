//! Codex's usage limit across runs, and asking Codex again once it is over.
//!
//! When Codex is out of quota it answers a review with "You have reached
//! your Codex usage limits…" and marks its review `failed`. `land --plan`
//! then says "Codex on its limit (since HH:MM), waiting" instead of a bare
//! "no review", and remembers when the limit began in a state file of its
//! own (`$XDG_CACHE_HOME/brighella/codex-limit.json`), so a PR that Codex
//! has not answered at all yet is told the same.
//!
//! `land --rerequest-reviews` is for after the reset: it writes
//! `@codex review` into every open PR of ours whose last review attempt
//! failed on the limit — once per head (the state file keeps the head it
//! asked for, and an ask of ours newer than the last limit notice counts as
//! asked too). It asks as well where Codex's last review (finished or
//! failed) is of an older commit than the head — commits pushed after it,
//! or a force-push/rebase that replaced it ([`Since`], by history, not by
//! "another SHA") — once per head too; there an ask of ours newer than both
//! Codex's last finished review and the last commit counts as asked. Where
//! the findings stand comes from the review threads ([`Findings`]), not
//! from Codex's summary flag. It asks the first PR, waits for Codex's answer, and when
//! Codex is still on its limit it stops there: the other PRs are not asked.
//! Without the network it is an error, not an empty list.

use super::findings::Findings;
use super::review::{self, Review};
use super::{issue_comments, load_pr, log, short, Opts};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What one run of `land` leaves for the next.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LimitState {
    /// When Codex went on its limit (UTC); `None`: it is not, as far as we
    /// saw last.
    #[serde(default)]
    pub since: Option<String>,
    /// `OWNER/REPO#N` → the head we asked Codex to review there.
    #[serde(default)]
    pub asked: BTreeMap<String, String>,
}

/// `$XDG_CACHE_HOME/brighella/codex-limit.json` (`~/.cache/…` without it).
pub fn default_path() -> PathBuf {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    match std::env::var("XDG_CACHE_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => home.join(".cache"),
    }
    .join("brighella/codex-limit.json")
}

/// The state in `path`; a missing file is an empty state, a broken one an
/// error (it must not be taken for "never asked").
pub fn load(path: &Path) -> Result<LimitState, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(LimitState::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Writes the state whole (a file beside it, then a rename).
pub fn save(path: &Path, st: &LimitState) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let tmp = path.with_extension("json.new");
    let text = serde_json::to_string_pretty(st).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text + "\n").map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// What a look at the PRs of a repository saw of the limit.
#[derive(Debug, Clone, Default)]
pub struct Seen {
    /// `since` of every PR whose review is [`Review::Limit`].
    pub limits: Vec<String>,
    /// The newest limit notice in any PR.
    pub last_limit: Option<String>,
    /// The newest review Codex finished in any PR.
    pub last_done: Option<String>,
}

impl Seen {
    pub fn add(&mut self, r: &Review, comments: &[Value]) {
        if let Review::Limit { since, .. } = r {
            if !since.is_empty() {
                self.limits.push(since.clone());
            }
        }
        self.last_limit = self.last_limit.take().max(review::last_limit(comments));
        self.last_done = self.last_done.take().max(review::last_done(comments));
    }
}

impl LimitState {
    /// Folds in what a look saw: on the limit while the newest limit notice
    /// is newer than the newest finished review; `since` is then the
    /// earliest start after that review (an earlier remembered one kept).
    pub fn observe(&mut self, seen: &Seen) {
        let done = seen.last_done.clone().unwrap_or_default();
        let on = seen.last_limit.as_ref().is_some_and(|l| *l > done);
        if !on {
            if seen.last_done.is_some() {
                self.since = None;
            }
            return;
        }
        self.since = self
            .since
            .iter()
            .chain(&seen.limits)
            .chain(&seen.last_limit)
            .filter(|s| **s > done)
            .min()
            .cloned();
    }

    /// "Codex on its limit (since HH:MM), waiting", when it is.
    pub fn word(&self) -> Option<String> {
        self.since.as_ref().map(|s| {
            format!(
                "Codex on its limit (usage limits, since {}), waiting",
                review::local_hm(s)
            )
        })
    }
}

/// Reads the state of `o`, folds in `seen` and writes it back; the state
/// (an empty one when `o` keeps none). A state that cannot be read or
/// written is said on stderr: the plan itself does not hang on it.
pub fn remember(o: &Opts, seen: &Seen) -> LimitState {
    let Some(path) = &o.limit_state else {
        let mut st = LimitState::default();
        st.observe(seen);
        return st;
    };
    let mut st = match load(path) {
        Ok(s) => s,
        Err(e) => {
            log(&format!("Codex limit state: {e} (not used)"));
            let mut st = LimitState::default();
            st.observe(seen);
            return st;
        }
    };
    st.observe(seen);
    if let Err(e) = save(path, &st) {
        log(&format!("Codex limit state: {e}"));
    }
    st
}

// ---------------------------------------------------------------- asking again

/// What `--rerequest-reviews` does with one PR.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    /// To be asked: its last review failed on the limit, or is of an older
    /// commit than the head.
    Ask { head: String, why: String },
    /// Left alone, and why.
    Skip(String),
}

/// One PR of the list.
#[derive(Debug, Clone)]
pub struct Row {
    pub number: u64,
    pub title: String,
    pub ask: Ask,
}

/// How the run ended.
#[derive(Debug, Clone, PartialEq)]
pub enum End {
    /// Nothing was to be asked.
    Nothing,
    /// Only listed (`--dry-run`).
    DryRun,
    /// These PRs were asked, and Codex took the first.
    Asked(Vec<u64>),
    /// Codex answered the first ask with its limit again: nothing else asked.
    StillLimit { pr: u64, at: String },
    /// Codex said nothing about the first ask within the wait: nothing else
    /// asked (that head counts as asked).
    NoAnswer { pr: u64 },
}

#[derive(Debug, Clone)]
pub struct Rerequest {
    pub repo: String,
    pub since: Option<String>,
    pub rows: Vec<Row>,
    pub end: End,
}

fn key(repo: &str, n: u64) -> String {
    format!("{repo}#{n}")
}

/// Whether `login` wrote `@codex review` in a comment after `after` (UTC).
fn asked_since(comments: &[Value], login: &str, after: &str) -> Option<String> {
    comments
        .iter()
        .filter(|c| c.pointer("/user/login").and_then(Value::as_str) == Some(login))
        .filter(|c| {
            c.get("body")
                .and_then(Value::as_str)
                .is_some_and(|b| b.contains("@codex review"))
        })
        .filter_map(|c| c.get("created_at").and_then(Value::as_str))
        .filter(|t| *t > after)
        .max()
        .map(str::to_string)
}

/// How the head of a PR stands to the commit Codex reviewed — by history,
/// not by "another SHA".
#[derive(Debug, Clone, PartialEq)]
pub enum Since {
    /// The head is the reviewed commit.
    Same,
    /// The head descends from it, this many commits after it.
    Ahead(u64),
    /// The reviewed commit is no longer in the branch (force-push, rebase);
    /// this many commits of the head are not in it.
    Replaced(u64),
    /// The head is an ancestor of the reviewed commit (the branch was set
    /// back): Codex saw this code and more.
    Behind(u64),
}

/// Whether two commit ids name the same commit (one may be abbreviated).
fn same_oid(a: &str, b: &str) -> bool {
    a.len().min(b.len()) >= 7 && (a.starts_with(b) || b.starts_with(a))
}

/// How the head of `pr` stands to `reviewed`: from the PR's commit list
/// when the reviewed commit is in it, else from GitHub's compare (a
/// force-push or a rebase). A compare that fails is an error, not "same".
pub fn head_since(o: &Opts, repo: &str, pr: &super::Pr, reviewed: &str) -> Result<Since, String> {
    if same_oid(reviewed, &pr.head_oid) {
        return Ok(Since::Same);
    }
    if let Some(i) = pr.commits.iter().position(|c| same_oid(&c.oid, reviewed)) {
        let after = (pr.commits.len() - 1 - i) as u64;
        // The list may lag behind the head: the head itself is after it.
        let head_listed = pr
            .commits
            .last()
            .is_some_and(|c| same_oid(&c.oid, &pr.head_oid));
        return Ok(Since::Ahead(after + u64::from(!head_listed)));
    }
    let path = format!("repos/{repo}/compare/{reviewed}...{}", pr.head_oid);
    let v = o
        .gh_json(&["api", &path, "--jq", "{status, ahead_by, behind_by}"])
        .map_err(|e| format!("#{}: compare {}: {e}", pr.number, short7(reviewed)))?;
    let n = |k: &str| v.get(k).and_then(Value::as_u64);
    let bad = || {
        format!(
            "#{}: compare {}...{}: an incomplete answer ({v})",
            pr.number,
            short7(reviewed),
            short7(&pr.head_oid)
        )
    };
    let (ahead, behind) = (
        n("ahead_by").ok_or_else(bad)?,
        n("behind_by").ok_or_else(bad)?,
    );
    match v.get("status").and_then(Value::as_str) {
        Some("identical") => Ok(Since::Same),
        Some("ahead") => Ok(Since::Ahead(ahead)),
        Some("behind") => Ok(Since::Behind(behind)),
        Some("diverged") => Ok(Since::Replaced(ahead)),
        _ => Err(bad()),
    }
}

fn short7(s: &str) -> String {
    s.chars().take(7).collect()
}

/// What was looked up for one PR besides its comments.
#[derive(Debug, Clone, Default)]
pub struct Look {
    /// How the head stands to the commit of Codex's last finished or failed
    /// review (when that is another commit).
    pub since: Option<Since>,
    /// Where Codex's findings stand by the review threads (a finished
    /// review with findings).
    pub findings: Option<Findings>,
}

/// Whether `pr` is one `--rerequest-reviews` may ask in at all; why not.
fn not_ours(pr: &super::Pr, me: &str) -> Option<String> {
    if pr.state != "OPEN" {
        return Some(format!("it is {}", pr.state.to_lowercase()));
    }
    if pr.fork {
        return Some("from a fork".into());
    }
    if pr.author != me {
        return Some(format!("not ours ({})", pr.author));
    }
    None
}

/// What to look up for `pr` before [`decide`]: the head against the
/// reviewed commit, and the review threads for findings.
pub fn look(o: &Opts, repo: &str, pr: &super::Pr, me: &str, r: &Review) -> Result<Look, String> {
    let mut l = Look::default();
    if not_ours(pr, me).is_some() {
        return Ok(l);
    }
    if let Review::Done { commit, .. } | Review::Failed { commit } = r {
        if !commit.is_empty() && !same_oid(commit, &pr.head_oid) {
            l.since = Some(head_since(o, repo, pr, commit)?);
        }
    }
    if let Review::Done { findings: true, .. } = r {
        let threads = super::review_threads(o, repo, pr.number)?;
        l.findings = Some(Findings::of(&threads, &pr.head_oid, &pr.last_commit_at));
    }
    Ok(l)
}

/// What to do with one PR, from its review, comments and what [`look`]
/// found.
pub fn decide(
    repo: &str,
    pr: &super::Pr,
    me: &str,
    comments: &[Value],
    st: &LimitState,
    look: &Look,
) -> (Ask, Review) {
    let r = review::review_of(comments, &pr.last_commit_at);
    let skip = |s: String| (Ask::Skip(s), r.clone());
    if let Some(why) = not_ours(pr, me) {
        return skip(why);
    }
    let head = pr.head_oid.clone();
    let word = r.word_with(look.findings.as_ref());
    // Why to ask, and since when an ask of ours counts for this head.
    let (why, after) = match (&r, &look.since) {
        (Review::Limit { since, .. }, _) => (
            format!(
                "its last review failed on the limit (since {}), head {}",
                review::local_hm(since),
                short(&head)
            ),
            review::last_limit(comments).unwrap_or_default(),
        ),
        (
            Review::Done { commit, .. } | Review::Failed { commit },
            Some(s @ (Since::Ahead(_) | Since::Replaced(_))),
        ) => {
            let how = match s {
                Since::Ahead(n) => format!(
                    "head {} is newer than the reviewed {} ({n} commit{} since)",
                    short7(&head),
                    short7(commit),
                    if *n == 1 { "" } else { "s" }
                ),
                _ => format!(
                    "head {} replaces the reviewed {} (force-push or rebase)",
                    short7(&head),
                    short7(commit)
                ),
            };
            let what = match &r {
                Review::Failed { .. } => "its review failed".to_string(),
                _ => word.clone(),
            };
            let after = review::last_done(comments)
                .unwrap_or_default()
                .max(pr.last_commit_at.clone());
            (format!("{how}; Codex: {what}"), after)
        }
        (Review::Done { commit, .. } | Review::Failed { commit }, Some(Since::Behind(n))) => {
            return skip(format!(
                "head {} is {n} commit(s) behind the reviewed {} (set back): {word}",
                short7(&head),
                short7(commit)
            ))
        }
        (Review::Done { .. }, _) => return skip(format!("the head is reviewed: {word}")),
        _ => return skip(format!("not on the limit: {word}")),
    };
    if st.asked.get(&key(repo, pr.number)) == Some(&head) {
        return skip(format!("asked for {} already", short(&head)));
    }
    if let Some(t) = asked_since(comments, me, &after) {
        let since = if matches!(r, Review::Limit { .. }) {
            "after the last limit notice"
        } else {
            "for this head"
        };
        return skip(format!(
            "asked already at {} {since}, no answer yet",
            review::local_hm(&t)
        ));
    }
    (Ask::Ask { head, why }, r)
}

/// How Codex answered an ask made at `asked` (UTC): `Some(Ok(()))` it took
/// it (a state comment or receipt newer than the ask), `Some(Err(at))` the
/// limit again, `None` nothing yet.
pub fn answer(comments: &[Value], asked: &str) -> Option<Result<(), String>> {
    if review::limit_since(comments, asked) {
        return Some(Err(review::last_limit(comments).unwrap_or_default()));
    }
    let took = comments.iter().any(|c| {
        let login = c
            .pointer("/user/login")
            .and_then(Value::as_str)
            .unwrap_or("");
        let body = c.get("body").and_then(Value::as_str).unwrap_or("");
        let at = c
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .max(c.get("created_at").and_then(Value::as_str).unwrap_or(""));
        login.starts_with(super::CODEX)
            && at > asked
            && (review::state_of(body).is_some() || body.contains("codex-review-receipt"))
    });
    took.then_some(Ok(()))
}

/// Lists the open PRs of ours (or `numbers`), decides for each, and unless
/// `dry_run` asks Codex: the first PR, then — when Codex took it — the rest.
pub fn rerequest(
    o: &Opts,
    numbers: &[u64],
    dry_run: bool,
    wait: Duration,
) -> Result<Rerequest, String> {
    let repo = o.repo_name()?;
    let numbers = if numbers.is_empty() {
        super::open_ours(o, &repo)?
    } else {
        numbers.to_vec()
    };
    let me = o.gh(&["api", "user", "--jq", ".login"])?.trim().to_string();
    if me.is_empty() {
        return Err("gh api user: no login".into());
    }
    // A state that cannot be read would make every head look never asked.
    let mut st = match &o.limit_state {
        Some(p) => load(p)?,
        None => LimitState::default(),
    };
    let mut seen = Seen::default();
    let mut rows = Vec::new();
    for n in &numbers {
        let pr = load_pr(o, &repo, *n)?;
        let comments = issue_comments(o, &repo, *n)?;
        let l = look(
            o,
            &repo,
            &pr,
            &me,
            &review::review_of(&comments, &pr.last_commit_at),
        )?;
        let (ask, r) = decide(&repo, &pr, &me, &comments, &st, &l);
        seen.add(&r, &comments);
        rows.push(Row {
            number: *n,
            title: pr.title.clone(),
            ask,
        });
    }
    st.observe(&seen);
    let since = st.since.clone();
    let todo: Vec<(u64, String)> = rows
        .iter()
        .filter_map(|r| match &r.ask {
            Ask::Ask { head, .. } => Some((r.number, head.clone())),
            Ask::Skip(_) => None,
        })
        .collect();
    let save_st = |st: &LimitState| match &o.limit_state {
        Some(p) => save(p, st),
        None => Ok(()),
    };
    let end = if todo.is_empty() {
        save_st(&st)?;
        End::Nothing
    } else if dry_run {
        End::DryRun
    } else {
        let mut asked = Vec::new();
        let mut end = None;
        for (i, (n, head)) in todo.iter().enumerate() {
            // A second early: an answer in the same second as the ask counts.
            let at = crate::gh::utc(crate::gh::now_secs().saturating_sub(1));
            o.gh(&[
                "pr",
                "comment",
                &n.to_string(),
                "--repo",
                &repo,
                "--body",
                "@codex review",
            ])
            .map_err(|e| format!("#{n}: could not ask Codex: {e}"))?;
            // Recorded at once: a run cut short never asks this head again.
            st.asked.insert(key(&repo, *n), head.clone());
            save_st(&st)?;
            asked.push(*n);
            log(&format!("#{n}: asked Codex to review {}", short(head)));
            if i > 0 {
                continue;
            }
            match wait_answer(o, &repo, *n, &at, wait)? {
                Some(Ok(())) => {
                    st.since = None;
                    save_st(&st)?;
                }
                Some(Err(limit_at)) => {
                    // The head was not reviewed: a later run may ask it again.
                    st.asked.remove(&key(&repo, *n));
                    st.since = st.since.take().or(Some(limit_at.clone()));
                    save_st(&st)?;
                    end = Some(End::StillLimit {
                        pr: *n,
                        at: limit_at,
                    });
                    break;
                }
                None => {
                    end = Some(End::NoAnswer { pr: *n });
                    break;
                }
            }
        }
        end.unwrap_or(End::Asked(asked))
    };
    Ok(Rerequest {
        repo,
        since,
        rows,
        end,
    })
}

/// Looks at the PR's comments until Codex answers the ask made at `at`, at
/// most `wait`.
fn wait_answer(
    o: &Opts,
    repo: &str,
    n: u64,
    at: &str,
    wait: Duration,
) -> Result<Option<Result<(), String>>, String> {
    let start = Instant::now();
    loop {
        if let Some(a) = answer(&issue_comments(o, repo, n)?, at) {
            return Ok(Some(a));
        }
        if start.elapsed() >= wait {
            return Ok(None);
        }
        std::thread::sleep(o.poll.min(wait));
    }
}

pub fn render(r: &Rerequest) -> String {
    let mut s = format!("land --rerequest-reviews: {}", r.repo);
    match &r.since {
        Some(t) => s += &format!(" — Codex on its limit since {}\n", review::local_hm(t)),
        None => s += "\n",
    }
    for row in &r.rows {
        match &row.ask {
            Ask::Ask { why, .. } => s += &format!("  #{} ask: {why}\n", row.number),
            Ask::Skip(why) => s += &format!("  #{} skip: {why}\n", row.number),
        }
    }
    let list = |v: &[u64]| {
        v.iter()
            .map(|n| format!("#{n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    s += &match &r.end {
        End::Nothing => "Nothing to ask: no open PR of ours failed on the limit or has a head Codex did not review.\n".to_string(),
        End::DryRun => "Dry run: nothing written.\n".to_string(),
        End::Asked(v) => format!("Asked `@codex review` in {} (once per head).\n", list(v)),
        End::StillLimit { pr, at } => format!(
            "Codex is still on its limit: it answered #{pr} with usage limits at {}. Nothing else asked; run again after the reset.\n",
            review::local_hm(at)
        ),
        End::NoAnswer { pr } => format!(
            "Codex did not answer #{pr} in time: nothing else asked. That head counts as asked; look at #{pr} before running again.\n"
        ),
    };
    s
}

/// The exit code: 0 asked or nothing to ask, 3 still on the limit or no
/// answer.
pub fn code(r: &Rerequest) -> i32 {
    match r.end {
        End::StillLimit { .. } | End::NoAnswer { .. } => 3,
        _ => 0,
    }
}

#[cfg(test)]
mod tests;
