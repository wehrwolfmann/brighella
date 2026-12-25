//! `brighella upstream-status` — what happened to our pull requests, merge
//! requests, issues and bugs in OTHER people's projects since the last look.
//!
//! Sources: GitHub through `gh` (one GraphQL search for every open PR and
//! issue of ours outside our own repositories), GitLab instances through
//! `glab api` (the merge requests we opened there, and any listed by URL),
//! Bugzilla through its REST API (`curl`, bugs listed in the config). Every
//! source runs on its own, with a timeout: one that fails is named in the
//! summary and the others still report.
//!
//! Every item lands in one group, first match wins:
//!
//! 1. merged / closed since the last summary;
//! 2. a PERSON answered — a comment or review newer than what we saw last
//!    time, by someone who is neither a bot nor us;
//! 3. needs a rebase — a merge conflict;
//! 4. CI red — with a note when the same check is red on their base branch
//!    too (then it is not our fault);
//! 5. unchanged.
//!
//! What was seen last time lives in a state file (by default
//! `~/.local/state/brighella/upstream-status.json`).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- config

/// Logins of review bots and CI robots that are not persons. A login ending
/// in `[bot]`, a GitHub `Bot` account and a GitLab account marked `bot` are
/// bots anyway.
pub const DEFAULT_BOTS: &[&str] = &[
    "deepin-ci-robot",
    "deepin-bot",
    "sourcery-ai",
    "chatgpt-codex-connector",
    "github-actions",
    "renovate",
    "dependabot",
    "codecov",
    "coderabbitai",
    "copilot",
    "claude",
    "gemini-code-assist",
    "sonarqubecloud",
    "netlify",
    "vercel",
    "mergify",
    "allcontributors",
    "stale",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// Our own logins and e-mail addresses on every site (Bugzilla knows us
    /// by e-mail). The author of each item counts as us anyway.
    pub me: Vec<String>,
    /// Replaces the built-in bot list when given.
    pub bots: Option<Vec<String>>,
    /// Added to the bot list (built-in or `bots`).
    pub extra_bots: Vec<String>,
    /// Seconds one call of `gh`, `glab` or `curl` may take.
    pub timeout_s: u64,
    /// Seconds before the one retry of a failed call.
    pub retry_delay_s: u64,
    pub tools: Tools,
    pub github: GitHub,
    pub gitlab: GitLab,
    pub bugzilla: Vec<Bugzilla>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            me: Vec::new(),
            bots: None,
            extra_bots: Vec::new(),
            timeout_s: 60,
            retry_delay_s: 3,
            tools: Tools::default(),
            github: GitHub::default(),
            gitlab: GitLab::default(),
            bugzilla: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Tools {
    pub gh: String,
    pub glab: String,
    pub curl: String,
}

impl Default for Tools {
    fn default() -> Self {
        Tools {
            gh: "gh".into(),
            glab: "glab".into(),
            curl: "curl".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GitHub {
    pub enabled: bool,
    /// Our GitHub login; asked from `gh api user` when empty.
    pub login: String,
    /// Repository owners left out (our own); default: our login.
    pub exclude_owners: Vec<String>,
}

impl Default for GitHub {
    fn default() -> Self {
        GitHub {
            enabled: true,
            login: String::new(),
            exclude_owners: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GitLab {
    /// Instances where every open merge request of ours is listed
    /// (`glab` must be logged in there: `glab auth status`).
    pub hosts: Vec<String>,
    /// Single merge requests by URL (`https://HOST/GROUP/PROJECT/-/merge_requests/N`).
    pub merge_requests: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bugzilla {
    /// The Bugzilla's address, e.g. `https://bugs.winehq.org`.
    pub url: String,
    pub bugs: Vec<u64>,
}

impl Config {
    fn bot_list(&self) -> Vec<String> {
        let mut v: Vec<String> = match &self.bots {
            Some(b) => b.clone(),
            None => DEFAULT_BOTS.iter().map(|s| s.to_string()).collect(),
        };
        v.extend(self.extra_bots.iter().cloned());
        v.iter().map(|s| s.to_lowercase()).collect()
    }
}

// ---------------------------------------------------------------- items

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemState {
    Open,
    Merged,
    Closed,
}

impl ItemState {
    fn word(self) -> &'static str {
        match self {
            ItemState::Open => "open",
            ItemState::Merged => "merged",
            ItemState::Closed => "closed",
        }
    }
}

/// A comment, a review or a note.
#[derive(Debug, Clone, Serialize)]
pub struct Activity {
    pub who: String,
    /// The site itself says it is a bot account.
    #[serde(skip)]
    pub bot: bool,
    pub at: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    /// `github:owner/repo#N`, `gitlab:HOST/group/project!N`, `bugzilla:HOST#N`.
    pub key: String,
    /// `pr`, `issue`, `mr`, `bug`.
    pub kind: &'static str,
    /// As a person writes it: `owner/repo#N`, `group/project!N`, `HOST#N`.
    pub reference: String,
    pub title: String,
    pub url: String,
    pub state: ItemState,
    /// `CLOSED` items: why (`FIXED`, `NOT_PLANNED`, …), when known.
    pub resolution: String,
    pub author: String,
    pub updated_at: String,
    pub closed_at: String,
    pub comments: u64,
    #[serde(skip)]
    pub activity: Vec<Activity>,
    /// Why it needs a rebase (`CONFLICTING`, `DIRTY`, `has_conflicts`, …).
    pub conflict: Option<String>,
    pub ci_red: bool,
    pub ci_failing: Vec<String>,
    pub base: String,
    pub base_failing: Vec<String>,
    /// Something the rules do not know (an unknown state, a part that could
    /// not be read): the item goes to "needs a look".
    pub odd: Vec<String>,
    /// A reviewer asked for changes and has not approved since.
    pub changes_requested: bool,
    /// Only the newest part of its comments was read, and that part starts
    /// here (the oldest comment read): anything older is unseen.
    pub history_cut: Option<String>,
    /// What was cut, for the reader ("comments: 10 of 25 read").
    pub history_note: String,
    /// Listed in the config by hand (not found by a search): a closed one is
    /// reported even on the first run.
    #[serde(skip)]
    pub explicit: bool,
}

impl Item {
    /// A window of the newest `shown` of `total` comments, starting at
    /// `oldest`: when it is cut, the item remembers the newest such start.
    fn window(&mut self, what: &str, total: u64, shown: u64, oldest: Option<String>) {
        if total <= shown {
            return;
        }
        // Nothing read at all: everything is unseen.
        let start = oldest.unwrap_or_else(|| "9999-12-31T23:59:59Z".into());
        if self
            .history_cut
            .as_deref()
            .is_none_or(|c| ts(&start) > ts(c))
        {
            self.history_cut = Some(start);
        }
        if !self.history_note.is_empty() {
            self.history_note.push_str(", ");
        }
        self.history_note
            .push_str(&format!("{what}: the newest {shown} of {total} read"));
    }

    fn blank(key: String, kind: &'static str, reference: String) -> Item {
        Item {
            key,
            kind,
            reference,
            title: String::new(),
            url: String::new(),
            state: ItemState::Open,
            resolution: String::new(),
            author: String::new(),
            updated_at: String::new(),
            closed_at: String::new(),
            comments: 0,
            activity: Vec::new(),
            conflict: None,
            ci_red: false,
            ci_failing: Vec::new(),
            base: String::new(),
            base_failing: Vec::new(),
            explicit: false,
            odd: Vec::new(),
            changes_requested: false,
            history_cut: None,
            history_note: String::new(),
        }
    }
}

// ---------------------------------------------------------------- state

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Seen {
    pub state: String,
    pub updated_at: String,
    pub comments: u64,
    /// The newest comment/review seen on it, of anybody.
    pub last_activity: String,
    /// Its title then: a changed title is worth a look.
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    /// Per source (its key prefix): when it was last asked without an error.
    #[serde(default)]
    pub checked: BTreeMap<String, String>,
    pub items: BTreeMap<String, Seen>,
}

impl State {
    pub fn load(path: &Path) -> Result<State, String> {
        match std::fs::read_to_string(path) {
            Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let tmp = path.with_extension("json.new");
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, body + "\n").map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// When one source was last asked in full (UTC, `YYYY-MM-DDTHH:MM:SSZ`):
    /// whatever was merged or closed after that is news.
    fn since(&self, prefix: &str) -> Option<String> {
        self.checked.get(prefix).cloned()
    }
}

/// Now, UTC, as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn now_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    utc(secs)
}

/// Seconds since 1970 as `YYYY-MM-DDTHH:MM:SSZ` (days to civil date after
/// Howard Hinnant's algorithm).
fn utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// A time stamp cut to `YYYY-MM-DDTHH:MM:SS` (all sources give UTC), so
/// `…:32Z` and `…:32.123Z` compare as the same second.
fn ts(s: &str) -> &str {
    s.get(..19).unwrap_or(s)
}

// ---------------------------------------------------------------- classify

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Done,
    Human,
    Look,
    Rebase,
    CiRed,
    Unchanged,
}

#[derive(Debug, Clone, Serialize)]
pub struct Verdict {
    pub group: Group,
    /// The person's newest comment, for `Human`.
    pub human: Option<Activity>,
    /// Further things true of it (`conflict`, `CI red`, `also red on main`).
    pub tags: Vec<String>,
    /// Why it needs a look: what the rules could not settle.
    pub look: Vec<String>,
    /// Every red check of ours is red on their base branch too.
    pub not_ours: bool,
}

pub struct Judge {
    me: HashSet<String>,
    bots: Vec<String>,
}

impl Judge {
    pub fn new(cfg: &Config, github_login: &str) -> Judge {
        let mut me: HashSet<String> = cfg.me.iter().map(|s| s.to_lowercase()).collect();
        if !github_login.is_empty() {
            me.insert(github_login.to_lowercase());
        }
        Judge {
            me,
            bots: cfg.bot_list(),
        }
    }

    pub fn is_bot(&self, a: &Activity) -> bool {
        let l = a.who.to_lowercase();
        a.bot || l.ends_with("[bot]") || self.bots.contains(&l)
    }

    fn is_me(&self, a: &Activity, item: &Item) -> bool {
        let l = a.who.to_lowercase();
        self.me.contains(&l) || (!item.author.is_empty() && l == item.author.to_lowercase())
    }

    /// The group of one item, or `None` when it is not worth a line (a
    /// closed item already reported, or closed long before we looked).
    /// `since`: when the item's source was last asked (UTC).
    pub fn classify(
        &self,
        item: &Item,
        prev: Option<&Seen>,
        since: Option<&str>,
    ) -> Option<Verdict> {
        let mut tags = Vec::new();
        // What the rules cannot settle: a person decides.
        let mut look: Vec<String> = item.odd.clone();
        if let Some(p) = prev {
            if !p.title.is_empty() && !item.title.is_empty() && p.title != item.title {
                look.push(format!("title changed from «{}»", snippet(&p.title, 80)));
            }
        }
        if item.state != ItemState::Open {
            let news = match prev {
                Some(p) => p.state == "open",
                None => {
                    item.explicit
                        || since.is_some_and(|d| {
                            let c = if item.closed_at.is_empty() {
                                &item.updated_at
                            } else {
                                &item.closed_at
                            };
                            ts(c) >= ts(d)
                        })
                }
            };
            if !news {
                return None;
            }
            // Closed without being merged or fixed: rejected, superseded,
            // moved? Only a person can tell.
            let res = item.resolution.to_uppercase();
            let unmerged = match item.kind {
                "pr" | "mr" => item.state == ItemState::Closed,
                "issue" => !matches!(res.as_str(), "" | "COMPLETED"),
                "bug" => res != "FIXED",
                _ => false,
            };
            if unmerged {
                let why = if res.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", res.to_lowercase())
                };
                look.insert(0, format!("closed without a merge{why}"));
            }
            let group = if unmerged { Group::Look } else { Group::Done };
            if group == Group::Done {
                tags = std::mem::take(&mut look);
            }
            return Some(Verdict {
                group,
                human: None,
                tags,
                look,
                not_ours: false,
            });
        }
        // A person answered: newer than what we saw last time, or — on the
        // first look at it — newer than our own last word.
        let threshold: Option<String> = match prev {
            Some(p) => Some(ts(&p.last_activity).to_string()),
            None => item
                .activity
                .iter()
                .filter(|a| self.is_me(a, item))
                .map(|a| ts(&a.at).to_string())
                .max(),
        };
        let new: Vec<&Activity> = item
            .activity
            .iter()
            .filter(|a| !self.is_bot(a) && !self.is_me(a, item))
            .filter(|a| threshold.as_deref().is_none_or(|t| ts(&a.at) > t))
            .collect();
        // Not on the bot list, yet named like a bot: neither dropped as a bot
        // nor trusted as a person.
        let mut unsure: Vec<&Activity> = new
            .iter()
            .copied()
            .filter(|a| looks_like_bot(&a.who))
            .collect();
        unsure.sort_by(|a, b| ts(&b.at).cmp(ts(&a.at)));
        let mut named = HashSet::new();
        for a in unsure {
            if named.insert(a.who.to_lowercase()) {
                look.push(format!(
                    "new comment by {} (named like a bot, not on the bot list): «{}»",
                    a.who,
                    snippet(&a.text, 120)
                ));
            }
        }
        let human = new
            .iter()
            .filter(|a| !looks_like_bot(&a.who))
            .max_by(|a, b| ts(&a.at).cmp(ts(&b.at)))
            .map(|a| (*a).clone());
        // Only the newest comments were read and they start after what we saw:
        // a person's answer may be among the unread ones. Never "unchanged".
        if human.is_none() {
            if let Some(cut) = &item.history_cut {
                if threshold.as_deref().is_none_or(|t| ts(cut) > t) {
                    look.push(format!(
                        "history truncated ({}): a person's answer may be among the older ones",
                        item.history_note
                    ));
                }
            }
        }
        if item.changes_requested {
            look.push("changes requested in a review".into());
        }
        if let Some(c) = &item.conflict {
            tags.push(format!("conflict ({c})"));
        }
        let mut not_ours = false;
        if item.ci_red {
            let base_too: Vec<&String> = item
                .ci_failing
                .iter()
                .filter(|n| item.base_failing.contains(n))
                .collect();
            not_ours = !base_too.is_empty() && base_too.len() == item.ci_failing.len();
            let base = if item.base.is_empty() {
                "the base branch"
            } else {
                item.base.as_str()
            };
            if not_ours {
                tags.push(format!("red on {base} too: not ours"));
            } else if !base_too.is_empty() {
                let names: Vec<&str> = base_too.iter().map(|s| s.as_str()).collect();
                tags.push(format!("{} red on {base} too", names.join(", ")));
            }
        }
        let group = if human.is_some() {
            if item.ci_red {
                tags.push("CI red".into());
            }
            Group::Human
        } else if item.conflict.is_some() {
            tags.retain(|t| !t.starts_with("conflict"));
            if item.ci_red {
                tags.push("CI red".into());
            }
            Group::Rebase
        } else if item.ci_red {
            Group::CiRed
        } else if !look.is_empty() {
            Group::Look
        } else {
            Group::Unchanged
        };
        // In a group of its own the doubts still ride along.
        if group != Group::Look {
            tags.append(&mut look);
        }
        Some(Verdict {
            group,
            human,
            tags,
            look,
            not_ours,
        })
    }
}

/// A login named like a bot (`…bot`, `…-bot-…`, `robot`, `ci`, `jenkins`,
/// `automation` as a part of it).
pub fn looks_like_bot(login: &str) -> bool {
    let l = login.to_lowercase();
    l.ends_with("bot")
        || l.split(|c: char| !c.is_ascii_alphanumeric()).any(|p| {
            matches!(
                p,
                "bot" | "robot" | "ci" | "jenkins" | "automation" | "bors"
            )
        })
}

/// The words of a comment without quoted lines, on one line, cut to `n`
/// characters.
fn snippet(t: &str, n: usize) -> String {
    let words: Vec<&str> = t
        .lines()
        .filter(|l| !l.trim_start().starts_with('>'))
        .flat_map(str::split_whitespace)
        .collect();
    let line = words.join(" ");
    let mut out: String = line.chars().take(n).collect();
    if line.chars().count() > n {
        out.push('…');
    }
    out
}

// ---------------------------------------------------------------- running tools

struct Runner {
    timeout: Duration,
    retry_delay: Duration,
}

impl Runner {
    /// One call with a timeout; a failed call is tried once more.
    fn run(&self, prog: &str, args: &[String]) -> Result<String, String> {
        match run_once(prog, args, self.timeout) {
            Ok(s) => Ok(s),
            Err(first) => {
                std::thread::sleep(self.retry_delay);
                run_once(prog, args, self.timeout).map_err(|_| first)
            }
        }
    }

    fn json(&self, prog: &str, args: &[String]) -> Result<Value, String> {
        let out = self.run(prog, args)?;
        serde_json::from_str(&out).map_err(|e| {
            let head: String = out.chars().take(80).collect();
            format!("{prog}: not JSON ({e}): {}", head.replace('\n', " "))
        })
    }
}

fn run_once(prog: &str, args: &[String], timeout: Duration) -> Result<String, String> {
    let what = || {
        let mut w = prog.to_string();
        for a in args.iter().take(2) {
            w.push(' ');
            w.push_str(a);
        }
        w
    };
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", what()))?;
    let mut so = child.stdout.take().expect("piped stdout");
    let mut se = child.stderr.take().expect("piped stderr");
    let to = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        b
    });
    let te = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                // The readers are left behind: a grandchild may still hold the pipes.
                return Err(format!(
                    "{}: no answer within {} s",
                    what(),
                    timeout.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("{}: {e}", what())),
        }
    };
    let out = String::from_utf8_lossy(&to.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&te.join().unwrap_or_default()).into_owned();
    if !status.success() {
        let msg = err
            .lines()
            .chain(out.lines())
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .chars()
            .take(160)
            .collect::<String>();
        return Err(format!(
            "{}: exit {}: {msg}",
            what(),
            status.code().unwrap_or(-1)
        ));
    }
    Ok(out)
}

// ---------------------------------------------------------------- GitHub

/// Results per page of the GitHub search (in the query), and at most how many
/// pages: the search gives at most 1000 results.
pub const GITHUB_PER_PAGE: usize = 20;
pub const GITHUB_MAX_PAGES: usize = 50;

const GITHUB_QUERY: &str = r#"query($q: String!, $after: String) {
  search(query: $q, type: ISSUE, first: 20, after: $after) {
    pageInfo { hasNextPage endCursor }
    nodes {
      __typename
      ... on PullRequest {
        number title url state updatedAt closedAt mergeable mergeStateStatus reviewDecision baseRefName
        repository { nameWithOwner }
        author { login }
        comments(last: 10) { totalCount nodes { author { __typename login } createdAt body } }
        reviews(last: 10) { totalCount nodes { author { __typename login } submittedAt state body } }
        commits(last: 1) { nodes { commit { statusCheckRollup { state contexts(first: 50) { nodes {
          __typename ... on CheckRun { name conclusion } ... on StatusContext { context state } } } } } } }
        baseRef { target { ... on Commit { statusCheckRollup { state contexts(first: 50) { nodes {
          __typename ... on CheckRun { name conclusion } ... on StatusContext { context state } } } } } } }
      }
      ... on Issue {
        number title url state stateReason updatedAt closedAt
        repository { nameWithOwner }
        author { login }
        comments(last: 10) { totalCount nodes { author { __typename login } createdAt body } }
      }
    }
  }
}"#;

fn s(v: &Value, path: &[&str]) -> String {
    let mut cur = v;
    for p in path {
        cur = &cur[*p];
    }
    cur.as_str().unwrap_or("").to_string()
}

/// The names of the red checks of a `statusCheckRollup`.
fn failing_checks(rollup: &Value) -> Vec<String> {
    let mut v = Vec::new();
    for c in rollup["contexts"]["nodes"].as_array().into_iter().flatten() {
        let (name, red) = match c["__typename"].as_str() {
            Some("CheckRun") => (
                s(c, &["name"]),
                matches!(
                    c["conclusion"].as_str(),
                    Some("FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE" | "ACTION_REQUIRED")
                ),
            ),
            Some("StatusContext") => (
                s(c, &["context"]),
                matches!(c["state"].as_str(), Some("FAILURE" | "ERROR")),
            ),
            _ => continue,
        };
        if red && !v.contains(&name) {
            v.push(name);
        }
    }
    v
}

fn github_activity(nodes: &Value, at_field: &str) -> Vec<Activity> {
    let mut v = Vec::new();
    for n in nodes.as_array().into_iter().flatten() {
        let mut text = s(n, &["body"]);
        if text.trim().is_empty() {
            match n["state"].as_str() {
                Some(st) => text = format!("(review: {st})"),
                None => continue,
            }
        }
        let who = match n["author"]["login"].as_str() {
            Some(l) => l.to_string(),
            None => "ghost".into(),
        };
        v.push(Activity {
            bot: n["author"]["__typename"].as_str() == Some("Bot"),
            who,
            at: s(n, &[at_field]),
            text,
        });
    }
    v
}

pub fn github_item(n: &Value) -> Option<Item> {
    let kind = match n["__typename"].as_str()? {
        "PullRequest" => "pr",
        "Issue" => "issue",
        _ => return None,
    };
    let reference = format!(
        "{}#{}",
        s(n, &["repository", "nameWithOwner"]),
        n["number"].as_u64()?
    );
    let mut it = Item::blank(format!("github:{reference}"), kind, reference);
    it.title = s(n, &["title"]);
    it.url = s(n, &["url"]);
    it.state = match n["state"].as_str() {
        Some("MERGED") => ItemState::Merged,
        Some("CLOSED") => ItemState::Closed,
        Some("OPEN") => ItemState::Open,
        other => {
            it.odd
                .push(format!("unknown state {}", other.unwrap_or("(none)")));
            ItemState::Open
        }
    };
    it.resolution = s(n, &["stateReason"]);
    it.author = s(n, &["author", "login"]);
    it.updated_at = s(n, &["updatedAt"]);
    it.closed_at = s(n, &["closedAt"]);
    it.comments = n["comments"]["totalCount"].as_u64().unwrap_or(0)
        + n["reviews"]["totalCount"].as_u64().unwrap_or(0);
    for (conn, at) in [("comments", "createdAt"), ("reviews", "submittedAt")] {
        let nodes = n[conn]["nodes"].as_array();
        let oldest = nodes
            .into_iter()
            .flatten()
            .map(|c| ts(c[at].as_str().unwrap_or("")).to_string())
            .filter(|t| !t.is_empty())
            .min();
        let shown = nodes.map_or(0, Vec::len) as u64;
        it.window(
            conn,
            n[conn]["totalCount"].as_u64().unwrap_or(0),
            shown,
            oldest,
        );
    }
    it.activity = github_activity(&n["comments"]["nodes"], "createdAt");
    it.activity
        .extend(github_activity(&n["reviews"]["nodes"], "submittedAt"));
    if kind == "pr" {
        if n["mergeable"].as_str() == Some("CONFLICTING") {
            it.conflict = Some("CONFLICTING".into());
        } else if n["mergeStateStatus"].as_str() == Some("DIRTY") {
            it.conflict = Some("DIRTY".into());
        }
        match n["mergeable"].as_str() {
            Some("MERGEABLE" | "CONFLICTING" | "UNKNOWN") | None => {}
            Some(m) => it.odd.push(format!("unknown mergeable {m}")),
        }
        match n["mergeStateStatus"].as_str() {
            Some(
                "BEHIND" | "BLOCKED" | "CLEAN" | "DIRTY" | "DRAFT" | "HAS_HOOKS" | "UNKNOWN"
                | "UNSTABLE",
            )
            | None => {}
            Some(m) => it.odd.push(format!("unknown merge state {m}")),
        }
        it.changes_requested = n["reviewDecision"].as_str() == Some("CHANGES_REQUESTED");
        let rollup = &n["commits"]["nodes"][0]["commit"]["statusCheckRollup"];
        it.ci_failing = failing_checks(rollup);
        it.ci_red = matches!(rollup["state"].as_str(), Some("FAILURE" | "ERROR"))
            || !it.ci_failing.is_empty();
        it.base = s(n, &["baseRefName"]);
        it.base_failing = failing_checks(&n["baseRef"]["target"]["statusCheckRollup"]);
    }
    Some(it)
}

fn github_search(r: &Runner, gh: &str, q: &str, src: &mut Source) -> Result<(), String> {
    let mut after: Option<String> = None;
    for _page in 0..GITHUB_MAX_PAGES {
        let mut args: Vec<String> = vec![
            "api".into(),
            "graphql".into(),
            "-f".into(),
            format!("query={GITHUB_QUERY}"),
            "-f".into(),
            format!("q={q}"),
        ];
        if let Some(a) = &after {
            args.push("-f".into());
            args.push(format!("after={a}"));
        }
        let v = r.json(gh, &args)?;
        if v["data"]["search"].is_null() {
            return Err(format!(
                "gh api graphql: no search in the answer: {}",
                short(&v["errors"].to_string(), 160)
            ));
        }
        let search = &v["data"]["search"];
        for n in search["nodes"].as_array().into_iter().flatten() {
            match github_item(n) {
                Some(it) => src.items.push(it),
                None => src.unreadable.push(format!(
                    "a search result that is not a PR or an issue: {}",
                    short(&n.to_string(), 120)
                )),
            }
        }
        if search["pageInfo"]["hasNextPage"].as_bool() != Some(true) {
            return Ok(());
        }
        after = search["pageInfo"]["endCursor"].as_str().map(str::to_string);
        if after.is_none() {
            return Err(format!("search «{q}»: more pages, but no cursor to them"));
        }
    }
    // Not the whole answer: the source must not count as read in full (its
    // time stamp would move past what it never saw).
    Err(format!(
        "search «{q}»: more than {GITHUB_MAX_PAGES} pages of {GITHUB_PER_PAGE}; the rest is not read"
    ))
}

fn fetch_github(cfg: &Config, r: &Runner, state: &State, login: &mut String) -> Source {
    let mut src = Source::new("GitHub", "github:");
    if login.is_empty() {
        match r.run(
            &cfg.tools.gh,
            &["api".into(), "user".into(), "--jq".into(), ".login".into()],
        ) {
            Ok(l) => *login = l.trim().to_string(),
            Err(e) => {
                src.errors.push(e);
                return src;
            }
        }
    }
    let mut owners = cfg.github.exclude_owners.clone();
    if owners.is_empty() {
        owners.push(login.clone());
    }
    let excl: String = owners.iter().map(|o| format!(" -user:{o}")).collect();
    if let Err(e) = github_search(
        r,
        &cfg.tools.gh,
        &format!("author:{login} is:open{excl}"),
        &mut src,
    ) {
        src.errors.push(e);
    }
    if let Some(day) = state.since("github:") {
        // The search knows days; a day of overlap is harmless.
        let day = day.get(..10).unwrap_or(&day);
        let q = format!("author:{login} is:closed updated:>={day}{excl}");
        if let Err(e) = github_search(r, &cfg.tools.gh, &q, &mut src) {
            src.errors.push(e);
        }
    }
    src
}

// ---------------------------------------------------------------- GitLab

fn enc(path: &str) -> String {
    path.replace('%', "%25").replace('/', "%2F")
}

/// `https://HOST/GROUP/PROJECT/-/merge_requests/N` → (HOST, GROUP/PROJECT, N).
pub fn parse_mr_url(url: &str) -> Option<(String, String, u64)> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let (project, tail) = path.split_once("/-/merge_requests/")?;
    let iid = tail
        .trim_end_matches('/')
        .split(['/', '#', '?'])
        .next()?
        .parse()
        .ok()?;
    Some((host.to_string(), project.to_string(), iid))
}

pub fn gitlab_item(host: &str, m: &Value) -> Option<Item> {
    let full = s(m, &["references", "full"]);
    if full.is_empty() {
        return None;
    }
    let mut it = Item::blank(format!("gitlab:{host}/{full}"), "mr", full);
    it.title = s(m, &["title"]);
    it.url = s(m, &["web_url"]);
    it.state = match m["state"].as_str() {
        Some("merged") => ItemState::Merged,
        Some("closed") => ItemState::Closed,
        Some("opened") => ItemState::Open,
        other => {
            it.odd.push(format!("state {}", other.unwrap_or("(none)")));
            ItemState::Open
        }
    };
    it.author = s(m, &["author", "username"]);
    it.updated_at = s(m, &["updated_at"]);
    it.closed_at = if it.state == ItemState::Merged {
        s(m, &["merged_at"])
    } else {
        s(m, &["closed_at"])
    };
    it.comments = m["user_notes_count"].as_u64().unwrap_or(0);
    let dms = m["detailed_merge_status"].as_str().unwrap_or("");
    if m["has_conflicts"].as_bool() == Some(true) {
        it.conflict = Some("has_conflicts".into());
    } else if matches!(dms, "conflict" | "need_rebase") {
        it.conflict = Some(dms.into());
    }
    if m["head_pipeline"]["status"].as_str() == Some("failed") {
        it.ci_red = true;
        it.ci_failing = vec!["pipeline".into()];
    }
    it.base = s(m, &["target_branch"]);
    Some(it)
}

fn gitlab_notes(notes: &Value) -> Vec<Activity> {
    notes
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["system"].as_bool() != Some(true))
        .map(|n| Activity {
            who: s(n, &["author", "username"]),
            bot: n["author"]["bot"].as_bool() == Some(true),
            at: s(n, &["created_at"]),
            text: s(n, &["body"]),
        })
        .collect()
}

/// Merge requests per page of a GitLab list, and at most how many pages.
pub const GITLAB_PER_PAGE: usize = 100;
pub const GITLAB_MAX_PAGES: usize = 20;
/// The newest notes read of a merge request.
pub const GITLAB_NOTES: usize = 20;

/// Every page of a GitLab list (`page=1, 2, …` until a page is not full).
/// On an error, or when pages remain after the last one allowed, gives what
/// was read and why it is not the whole list.
fn gitlab_list(
    glab: &dyn Fn(String) -> Result<Value, String>,
    endpoint: &str,
) -> Result<Vec<Value>, (Vec<Value>, String)> {
    let mut all = Vec::new();
    for page in 1..=GITLAB_MAX_PAGES {
        let v = match glab(format!("{endpoint}&per_page={GITLAB_PER_PAGE}&page={page}")) {
            Ok(v) => v,
            Err(e) => return Err((all, e)),
        };
        let Value::Array(a) = v else {
            return Err((all, format!("page {page} of {endpoint} is not a list")));
        };
        let full = a.len() >= GITLAB_PER_PAGE;
        all.extend(a);
        if !full {
            return Ok(all);
        }
    }
    Err((
        all,
        format!(
            "{endpoint}: more than {GITLAB_MAX_PAGES} pages of {GITLAB_PER_PAGE}; the rest is not read"
        ),
    ))
}

fn fetch_gitlab_host(
    cfg: &Config,
    r: &Runner,
    state: &State,
    host: &str,
    explicit: &[(String, u64)],
    list: bool,
) -> Source {
    let prefix = format!("gitlab:{host}/");
    let mut src = Source::new(&format!("GitLab {host}"), &prefix);
    let glab = |endpoint: String| -> Result<Value, String> {
        r.json(
            &cfg.tools.glab,
            &["api".into(), "--hostname".into(), host.into(), endpoint],
        )
    };
    let mut raw: Vec<(Value, bool)> = Vec::new();
    if list {
        match gitlab_list(&glab, "merge_requests?scope=created_by_me&state=opened") {
            Ok(a) => raw.extend(a.into_iter().map(|m| (m, false))),
            Err((part, e)) => {
                // What was read is still shown; the source counts as failed
                // (its old records kept, its time stamp not moved).
                raw.extend(part.into_iter().map(|m| (m, false)));
                src.errors.push(format!("glab {host}: {e}"));
                if raw.is_empty() {
                    return src;
                }
            }
        }
        if let Some(day) = state.since(&prefix) {
            let since = format!("merge_requests?scope=created_by_me&state=all&updated_after={day}");
            let closed = match gitlab_list(&glab, &since) {
                Ok(a) => a,
                Err((part, e)) => {
                    src.errors.push(format!("glab {host}: {e}"));
                    part
                }
            };
            raw.extend(
                closed
                    .into_iter()
                    .filter(|m| m["state"].as_str() != Some("opened"))
                    .map(|m| (m, false)),
            );
        }
    }
    for (project, iid) in explicit {
        match glab(format!("projects/{}/merge_requests/{iid}", enc(project))) {
            Ok(m) => raw.push((m, true)),
            Err(e) => src.unreadable.push(format!("{project}!{iid}: {e}")),
        }
    }
    let mut seen = HashSet::new();
    for (m, is_explicit) in raw {
        let Some(mut it) = gitlab_item(host, &m) else {
            src.unreadable.push(format!(
                "a merge request without a reference: {}",
                short(&m.to_string(), 120)
            ));
            continue;
        };
        if !seen.insert(it.key.clone()) {
            continue;
        }
        it.explicit = is_explicit;
        let pid = m["project_id"].as_u64().unwrap_or(0);
        let iid = m["iid"].as_u64().unwrap_or(0);
        if it.state == ItemState::Open {
            // The list has no pipeline; the single merge request has.
            if m.get("head_pipeline").is_none() {
                match glab(format!("projects/{pid}/merge_requests/{iid}")) {
                    Ok(full) => {
                        if let Some(f) = gitlab_item(host, &full) {
                            it.ci_red = f.ci_red;
                            it.ci_failing = f.ci_failing;
                            if f.conflict.is_some() {
                                it.conflict = f.conflict;
                            }
                        }
                    }
                    Err(e) => it
                        .odd
                        .push(format!("its pipeline and conflicts unreadable: {e}")),
                }
            }
            if it.comments > 0 {
                match glab(format!("projects/{pid}/merge_requests/{iid}/notes?sort=desc&order_by=created_at&per_page={GITLAB_NOTES}")) {
                    Ok(n) => {
                        it.activity = gitlab_notes(&n);
                        // A full page of the newest notes: older ones are unread.
                        let read = n.as_array().map_or(0, Vec::len);
                        if read >= GITLAB_NOTES {
                            let oldest = n
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|x| ts(x["created_at"].as_str().unwrap_or("")).to_string())
                                .filter(|t| !t.is_empty())
                                .min();
                            let shown = it.activity.len() as u64;
                            it.window("notes", it.comments.max(shown + 1), shown, oldest);
                        }
                    }
                    Err(e) => it.odd.push(format!("its notes unreadable: {e}")),
                }
            }
            if it.ci_red && !it.base.is_empty() {
                match glab(format!(
                    "projects/{pid}/pipelines?ref={}&per_page=1",
                    enc(&it.base)
                )) {
                    Ok(p) => {
                        if p[0]["status"].as_str() == Some("failed") {
                            it.base_failing = vec!["pipeline".into()];
                        }
                    }
                    Err(e) => it
                        .odd
                        .push(format!("the base branch pipeline unreadable: {e}")),
                }
            }
        }
        src.items.push(it);
    }
    src
}

// ---------------------------------------------------------------- Bugzilla

fn bz_host(url: &str) -> String {
    url.trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_string()
}

fn fetch_bugzilla(cfg: &Config, r: &Runner, bz: &Bugzilla) -> Source {
    let host = bz_host(&bz.url);
    let base = bz.url.trim_end_matches('/');
    let mut src = Source::new(&format!("Bugzilla {host}"), &format!("bugzilla:{host}#"));
    if bz.bugs.is_empty() {
        return src;
    }
    let curl = |url: String| -> Result<Value, String> {
        r.json(
            &cfg.tools.curl,
            &[
                "-sS".into(),
                "-f".into(),
                "--max-time".into(),
                cfg.timeout_s.to_string(),
                url,
            ],
        )
    };
    let ids: Vec<String> = bz.bugs.iter().map(u64::to_string).collect();
    let list = match curl(format!(
        "{base}/rest/bug?id={}&include_fields=id,summary,status,resolution,last_change_time,creator",
        ids.join(",")
    )) {
        Ok(v) => v,
        Err(e) => {
            src.errors.push(e);
            return src;
        }
    };
    let mut answered = HashSet::new();
    for b in list["bugs"].as_array().into_iter().flatten() {
        let Some(id) = b["id"].as_u64() else {
            src.unreadable.push(format!(
                "a bug without an id: {}",
                short(&b.to_string(), 120)
            ));
            continue;
        };
        answered.insert(id);
        let reference = format!("{host}#{id}");
        let mut it = Item::blank(format!("bugzilla:{reference}"), "bug", reference);
        it.explicit = true;
        it.title = s(b, &["summary"]);
        it.url = format!("{base}/show_bug.cgi?id={id}");
        it.author = s(b, &["creator"]);
        it.updated_at = s(b, &["last_change_time"]);
        let status = b["status"].as_str().unwrap_or("");
        if !matches!(
            status,
            "UNCONFIRMED"
                | "NEW"
                | "ASSIGNED"
                | "REOPENED"
                | "STAGED"
                | "RESOLVED"
                | "VERIFIED"
                | "CLOSED"
        ) {
            it.odd.push(format!("status {status}"));
        }
        if matches!(status, "RESOLVED" | "VERIFIED" | "CLOSED") {
            it.state = ItemState::Closed;
            it.resolution = s(b, &["resolution"]);
            it.closed_at = it.updated_at.clone();
        }
        match curl(format!("{base}/rest/bug/{id}/comment")) {
            Ok(c) => {
                let list = c["bugs"][id.to_string()]["comments"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                // Comment 0 is the description.
                it.comments = list.len().saturating_sub(1) as u64;
                it.activity = list
                    .iter()
                    .filter(|c| c["count"].as_u64() != Some(0))
                    .map(|c| Activity {
                        who: s(c, &["creator"]),
                        bot: false,
                        at: s(c, &["time"]),
                        text: s(c, &["text"]),
                    })
                    .collect();
            }
            Err(e) => it.odd.push(format!("its comments unreadable: {e}")),
        }
        src.items.push(it);
    }
    for id in bz.bugs.iter().filter(|id| !answered.contains(id)) {
        src.unreadable.push(format!(
            "bug {id}: not in the answer (no such bug, or not public)"
        ));
    }
    src
}

// ---------------------------------------------------------------- the summary

pub struct Source {
    pub name: String,
    /// Keys of its items start so (its records in the state file).
    pub prefix: String,
    pub items: Vec<Item>,
    pub errors: Vec<String>,
    /// Items that could not be read at all (each counts as failed to load).
    pub unreadable: Vec<String>,
}

impl Source {
    fn new(name: &str, prefix: &str) -> Source {
        Source {
            name: name.into(),
            prefix: prefix.into(),
            items: Vec::new(),
            errors: Vec::new(),
            unreadable: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    #[serde(flatten)]
    pub item: Item,
    #[serde(flatten)]
    pub verdict: Verdict,
}

#[derive(Debug, Serialize)]
pub struct SourceReport {
    pub name: String,
    pub items: usize,
    pub errors: Vec<String>,
    pub unreadable: Vec<String>,
}

/// How the checked items were split: every one is in exactly one count.
#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct Counts {
    pub checked: usize,
    /// A person answered, a rebase, CI red that is ours.
    pub action: usize,
    pub look: usize,
    pub done: usize,
    /// CI red only as their base branch is.
    pub red_not_ours: usize,
    pub unchanged: usize,
    /// Closed earlier and told already (or before the first summary).
    pub closed_earlier: usize,
    pub failed_to_load: usize,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub entries: Vec<Entry>,
    pub sources: Vec<SourceReport>,
    pub counts: Counts,
    pub first_run: bool,
}

/// Classifies everything the sources brought and gives the new state.
pub fn summarize(
    cfg: &Config,
    github_login: &str,
    sources: Vec<Source>,
    old: &State,
    now: &str,
) -> (Report, State) {
    let judge = Judge::new(cfg, github_login);
    let mut entries = Vec::new();
    let mut new = State {
        version: 1,
        checked: BTreeMap::new(),
        items: BTreeMap::new(),
    };
    let mut reports = Vec::new();
    let mut counts = Counts::default();
    for src in sources {
        let since = old.since(&src.prefix);
        let mut fresh = HashSet::new();
        counts.checked += src.items.len() + src.unreadable.len();
        counts.failed_to_load += src.unreadable.len();
        for it in &src.items {
            fresh.insert(it.key.clone());
            let prev = old.items.get(&it.key);
            match judge.classify(it, prev, since.as_deref()) {
                Some(v) => entries.push(Entry {
                    item: it.clone(),
                    verdict: v,
                }),
                None => counts.closed_earlier += 1,
            }
            let newest = it
                .activity
                .iter()
                .map(|a| ts(&a.at).to_string())
                .max()
                .unwrap_or_default();
            let last_activity = prev
                .map(|p| p.last_activity.clone())
                .unwrap_or_default()
                .max(newest);
            new.items.insert(
                it.key.clone(),
                Seen {
                    state: it.state.word().into(),
                    updated_at: it.updated_at.clone(),
                    comments: it.comments,
                    last_activity,
                    title: it.title.clone(),
                },
            );
        }
        if src.errors.is_empty() {
            new.checked.insert(src.prefix.clone(), now.to_string());
        } else if let Some(t) = old.checked.get(&src.prefix) {
            new.checked.insert(src.prefix.clone(), t.clone());
        }
        // A source that failed in part keeps what it saw before of the rest.
        if !src.errors.is_empty() || !src.unreadable.is_empty() {
            for (k, v) in old.items.iter().filter(|(k, _)| k.starts_with(&src.prefix)) {
                if !fresh.contains(k) {
                    new.items.insert(k.clone(), v.clone());
                }
            }
        }
        reports.push(SourceReport {
            name: src.name,
            items: src.items.len(),
            errors: src.errors,
            unreadable: src.unreadable,
        });
    }
    for e in &entries {
        match e.verdict.group {
            Group::Human | Group::Rebase => counts.action += 1,
            Group::CiRed if e.verdict.not_ours => counts.red_not_ours += 1,
            Group::CiRed => counts.action += 1,
            Group::Look => counts.look += 1,
            Group::Done => counts.done += 1,
            Group::Unchanged => counts.unchanged += 1,
        }
    }
    // Sources not asked this time (taken out of the config) are forgotten.
    entries.sort_by(|a, b| {
        (a.verdict.group, a.verdict.not_ours, &a.item.reference).cmp(&(
            b.verdict.group,
            b.verdict.not_ours,
            &b.item.reference,
        ))
    });
    (
        Report {
            entries,
            sources: reports,
            counts,
            first_run: old.items.is_empty(),
        },
        new,
    )
}

fn short(t: &str, n: usize) -> String {
    let line = t
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('>'))
        .unwrap_or("");
    let mut out: String = line.chars().take(n).collect();
    if line.chars().count() > n {
        out.push('…');
    }
    out
}

/// At most two check names, each cut short, and how many more.
fn checks(names: &[String]) -> String {
    let mut v: Vec<String> = names.iter().take(2).map(|n| short(n, 40)).collect();
    if names.len() > 2 {
        v.push(format!("+{} more", names.len() - 2));
    }
    v.join(", ")
}

pub fn render_text(r: &Report, all: bool) -> String {
    let mut o = String::new();
    let c = &r.counts;
    let per: Vec<String> = r
        .sources
        .iter()
        .map(|s| format!("{} {}", s.name, s.items))
        .collect();
    o.push_str(&format!(
        "upstream-status ({}): {} to act on, {} to look at{}\n",
        per.join(", "),
        c.action,
        c.look,
        if r.first_run {
            " · first run: no earlier summary"
        } else {
            ""
        }
    ));
    // `extra` on the line itself; `below` on a line of its own (what a
    // person said, why it needs a look).
    let line = |e: &Entry, extra: &str, below: &str| -> String {
        let mut l = format!("  {} {}", e.item.reference, short(&e.item.title, 60));
        if !extra.is_empty() {
            l.push_str(" — ");
            l.push_str(extra);
        }
        if !e.verdict.tags.is_empty() {
            l.push_str(&format!(" [{}]", e.verdict.tags.join("; ")));
        }
        if !below.is_empty() {
            l.push_str(&format!("\n    {below}"));
        }
        l.push_str(&format!("\n    {}\n", e.item.url));
        l
    };
    let groups = [
        (Group::Human, "A person answered"),
        (Group::Look, "Needs a look (the rules could not settle it)"),
        (Group::Rebase, "Needs a rebase / conflict"),
        (Group::CiRed, "CI red"),
        (Group::Done, "Merged / closed since the last summary"),
    ];
    for (g, title) in groups {
        let es: Vec<&Entry> = r.entries.iter().filter(|e| e.verdict.group == g).collect();
        if es.is_empty() {
            continue;
        }
        o.push_str(&format!("{title} ({}):\n", es.len()));
        for e in es {
            let (extra, below) = match g {
                Group::Human => (
                    String::new(),
                    e.verdict
                        .human
                        .as_ref()
                        .map(|h| {
                            format!(
                                "{} {}: «{}»",
                                h.who,
                                &ts(&h.at)[..ts(&h.at).len().min(10)],
                                snippet(&h.text, 200)
                            )
                        })
                        .unwrap_or_default(),
                ),
                Group::Look => (String::new(), e.verdict.look.join("; ")),
                Group::CiRed => (checks(&e.item.ci_failing), String::new()),
                Group::Done => {
                    let mut w = e.item.state.word().to_string();
                    if !e.item.resolution.is_empty() {
                        w.push_str(&format!(" ({})", e.item.resolution.to_lowercase()));
                    }
                    (w, String::new())
                }
                _ => (String::new(), String::new()),
            };
            o.push_str(&line(e, &extra, &below));
        }
    }
    let same: Vec<&Entry> = r
        .entries
        .iter()
        .filter(|e| e.verdict.group == Group::Unchanged)
        .collect();
    if !same.is_empty() {
        if all {
            o.push_str(&format!("Unchanged ({}):\n", same.len()));
            for e in same {
                o.push_str(&line(e, "", ""));
            }
        } else {
            o.push_str(&format!("Unchanged: {} (--all lists them)\n", same.len()));
        }
    }
    let mut failed_sources = 0;
    for s in &r.sources {
        for e in &s.unreadable {
            o.push_str(&format!("? {}: could not read {e}\n", s.name));
        }
        failed_sources += usize::from(!s.errors.is_empty());
        for e in &s.errors {
            o.push_str(&format!("! {}: {e}\n", s.name));
        }
    }
    // Nothing is dropped unsaid: every checked item is in one of these.
    let mut tail = format!(
        "checked {} items: {} need action, {} need a look, {} unchanged, {} failed to load",
        c.checked, c.action, c.look, c.unchanged, c.failed_to_load
    );
    if c.done > 0 {
        tail.push_str(&format!(", {} merged/closed", c.done));
    }
    if c.red_not_ours > 0 {
        tail.push_str(&format!(", {} red only as their base", c.red_not_ours));
    }
    if c.closed_earlier > 0 {
        tail.push_str(&format!(
            ", {} closed earlier (told before)",
            c.closed_earlier
        ));
    }
    if failed_sources > 0 {
        tail.push_str(&format!(
            " · {failed_sources} source(s) answered with errors (! above): their other items are not counted"
        ));
    }
    o.push_str(&tail);
    o.push('\n');
    o
}

// ---------------------------------------------------------------- command line

fn default_state() -> PathBuf {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    match std::env::var("XDG_STATE_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => home.join(".local/state"),
    }
    .join("brighella/upstream-status.json")
}

fn default_config() -> PathBuf {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => home.join(".config"),
    }
    .join("brighella/upstream-status.toml")
}

pub fn load_config(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Asks every source. Each one fails on its own.
pub fn fetch_all(cfg: &Config, state: &State) -> (String, Vec<Source>) {
    let r = Runner {
        timeout: Duration::from_secs(cfg.timeout_s.max(1)),
        retry_delay: Duration::from_secs(cfg.retry_delay_s),
    };
    let mut login = cfg.github.login.clone();
    // GitLab: per instance, the listed hosts and those of single merge requests.
    let mut hosts: Vec<String> = cfg.gitlab.hosts.clone();
    let mut explicit: BTreeMap<String, Vec<(String, u64)>> = BTreeMap::new();
    let mut bad = Source::new("GitLab config", "gitlab-config:");
    for u in &cfg.gitlab.merge_requests {
        match parse_mr_url(u) {
            Some((h, p, n)) => {
                if !hosts.contains(&h) {
                    hosts.push(h.clone());
                }
                explicit.entry(h).or_default().push((p, n));
            }
            None => bad.errors.push(format!("not a merge request URL: {u}")),
        }
    }
    // Every source at once, each in a thread of its own: the slow GitHub
    // search does not hold up the rest, and a hanging one only itself.
    let r = &r;
    let mut sources = std::thread::scope(|sc| {
        let github = cfg.github.enabled.then(|| {
            let mut l = login.clone();
            sc.spawn(move || {
                let s = fetch_github(cfg, r, state, &mut l);
                (l, s)
            })
        });
        let mut rest = Vec::new();
        for h in &hosts {
            let list = cfg.gitlab.hosts.contains(h);
            let ex = explicit.get(h).cloned().unwrap_or_default();
            rest.push(sc.spawn(move || fetch_gitlab_host(cfg, r, state, h, &ex, list)));
        }
        for bz in &cfg.bugzilla {
            rest.push(sc.spawn(move || fetch_bugzilla(cfg, r, bz)));
        }
        let mut out = Vec::new();
        if let Some(g) = github {
            let (l, s) = g.join().expect("the GitHub thread");
            login = l;
            out.push(s);
        }
        out.extend(rest.into_iter().map(|t| t.join().expect("a source thread")));
        out
    });
    if !bad.errors.is_empty() {
        sources.push(bad);
    }
    (login, sources)
}

const USAGE: &str = "usage: brighella upstream-status [--config FILE] [--since-state FILE] [--json] [--all] [--no-save]";

pub fn main(args: &[String]) -> i32 {
    let mut config: Option<PathBuf> = None;
    let mut state_path = default_state();
    let (mut json, mut all, mut save) = (false, false, true);
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a, None),
        };
        let mut value = || -> Option<String> {
            inline.clone().or_else(|| {
                i += 1;
                args.get(i).cloned()
            })
        };
        match flag {
            "--config" => config = value().map(PathBuf::from),
            "--since-state" | "--state" => match value() {
                Some(v) => state_path = PathBuf::from(v),
                None => {
                    eprintln!("upstream-status: {flag} needs a file\n{USAGE}");
                    return 2;
                }
            },
            "--json" => json = true,
            "--all" => all = true,
            "--no-save" => save = false,
            "-h" | "--help" => {
                eprintln!("{USAGE}\n(see docs/robot.md, \"Our pull requests elsewhere\")");
                return 0;
            }
            _ => {
                eprintln!("upstream-status: unknown argument {a}\n{USAGE}");
                return 2;
            }
        }
        i += 1;
    }
    let cfg = match config {
        Some(p) => match load_config(&p) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("upstream-status: {e}");
                return 2;
            }
        },
        None => {
            let p = default_config();
            if p.exists() {
                match load_config(&p) {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("upstream-status: {e}");
                        return 2;
                    }
                }
            } else {
                Config::default()
            }
        }
    };
    let old = match State::load(&state_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("upstream-status: the state file is unreadable, starting afresh: {e}");
            State::default()
        }
    };
    let now = now_utc();
    let (login, sources) = fetch_all(&cfg, &old);
    let every_failed = !sources.is_empty()
        && sources
            .iter()
            .all(|s| s.items.is_empty() && !s.errors.is_empty());
    let (report, new) = summarize(&cfg, &login, sources, &old, &now);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        print!("{}", render_text(&report, all));
    }
    if save && !every_failed {
        if let Err(e) = new.save(&state_path) {
            eprintln!("upstream-status: {e}");
        }
    }
    if every_failed {
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn act(who: &str, at: &str) -> Activity {
        Activity {
            who: who.into(),
            bot: false,
            at: at.into(),
            text: format!("comment by {who}"),
        }
    }

    fn pr(reference: &str) -> Item {
        let mut it = Item::blank(format!("github:{reference}"), "pr", reference.into());
        it.author = "me".into();
        it.updated_at = "2026-12-20T10:00:00Z".into();
        it
    }

    fn judge() -> Judge {
        Judge::new(&Config::default(), "me")
    }

    fn seen(state: &str, last: &str) -> Seen {
        Seen {
            state: state.into(),
            updated_at: "2026-12-20T10:00:00Z".into(),
            comments: 1,
            last_activity: last.into(),
            title: String::new(),
        }
    }

    #[test]
    fn a_person_after_our_last_word_is_an_answer_a_bot_is_not() {
        let j = judge();
        let mut it = pr("o/r#1");
        it.activity = vec![
            act("me", "2026-12-20T09:00:00Z"),
            act("deepin-ci-robot", "2026-12-21T09:00:00Z"),
        ];
        it.activity
            .push(act("sourcery-ai[bot]", "2026-12-21T10:00:00Z"));
        let mut b = act("codex", "2026-12-21T11:00:00Z");
        b.bot = true; // a GitHub Bot account
        it.activity.push(b);
        assert_eq!(
            j.classify(&it, None, None).unwrap().group,
            Group::Unchanged,
            "bots are not persons"
        );
        it.activity.push(act("Groveer", "2026-12-22T08:00:00Z"));
        let v = j.classify(&it, None, None).unwrap();
        assert_eq!(v.group, Group::Human);
        assert_eq!(v.human.unwrap().who, "Groveer");
        // Already seen last time: no news.
        let p = seen("open", "2026-12-22T08:00:00Z");
        assert_eq!(
            j.classify(&it, Some(&p), None).unwrap().group,
            Group::Unchanged
        );
        // A person before our own last word is answered already.
        it.activity.push(act("me", "2026-12-23T08:00:00Z"));
        assert_eq!(j.classify(&it, None, None).unwrap().group, Group::Unchanged);
    }

    #[test]
    fn the_bot_list_comes_from_the_config() {
        let cfg: Config = toml::from_str("bots = [\"helper\"]\nextra_bots = [\"Other\"]").unwrap();
        let j = Judge::new(&cfg, "me");
        assert!(j.is_bot(&act("helper", "")));
        assert!(j.is_bot(&act("other", "")));
        assert!(
            !j.is_bot(&act("deepin-bot", "")),
            "bots replaces the built-in list"
        );
        assert!(j.is_bot(&act("renovate[bot]", "")));
    }

    #[test]
    fn a_login_named_like_a_bot_needs_a_look_not_silence() {
        let j = judge();
        let mut it = pr("o/r#9");
        it.activity = vec![act("me", "2026-12-20T09:00:00Z")];
        // Not on the bot list, no [bot], not a Bot account: unsure.
        let mut c = act("something-bot", "2026-12-21T09:00:00Z");
        c.text = "Please sign the CLA before we can look at this.".into();
        it.activity.push(c);
        let v = j.classify(&it, None, None).unwrap();
        assert_eq!(v.group, Group::Look, "{v:?}");
        assert!(v.look[0].contains("something-bot") && v.look[0].contains("sign the CLA"));
        assert!(looks_like_bot("kde-ci") && looks_like_bot("Robot-X") && looks_like_bot("mybot"));
        assert!(!looks_like_bot("Groveer") && !looks_like_bot("hypengw"));
        // Known bots stay quiet; a person next to it wins, the doubt rides along.
        it.activity.push(act("lukefromdc", "2026-12-22T09:00:00Z"));
        let v = j.classify(&it, None, None).unwrap();
        assert_eq!(v.group, Group::Human);
        assert!(v.tags.iter().any(|t| t.contains("something-bot")), "{v:?}");
    }

    #[test]
    fn what_the_rules_do_not_know_needs_a_look() {
        let j = judge();
        // Closed without a merge.
        let mut it = pr("o/r#10");
        it.state = ItemState::Closed;
        let v = j.classify(&it, Some(&seen("open", "")), None).unwrap();
        assert_eq!(v.group, Group::Look);
        assert_eq!(v.look, vec!["closed without a merge".to_string()]);
        // An issue closed as not planned; a bug closed as a duplicate.
        let mut is = pr("o/r#11");
        is.kind = "issue";
        is.state = ItemState::Closed;
        is.resolution = "NOT_PLANNED".into();
        assert_eq!(
            j.classify(&is, Some(&seen("open", "")), None)
                .unwrap()
                .group,
            Group::Look
        );
        is.resolution = "COMPLETED".into();
        assert_eq!(
            j.classify(&is, Some(&seen("open", "")), None)
                .unwrap()
                .group,
            Group::Done
        );
        // A changed title.
        let mut it = pr("o/r#12");
        it.title = "New title".into();
        let mut p = seen("open", "");
        p.title = "Old title".into();
        let v = j.classify(&it, Some(&p), None).unwrap();
        assert_eq!(v.group, Group::Look);
        assert!(v.look[0].contains("Old title"));
        // Changes requested; a part that could not be read; an unknown state.
        let mut it = pr("o/r#13");
        it.changes_requested = true;
        assert_eq!(j.classify(&it, None, None).unwrap().group, Group::Look);
        let mut it = pr("o/r#14");
        it.odd.push("its notes unreadable: 401".into());
        assert_eq!(j.classify(&it, None, None).unwrap().group, Group::Look);
        let n: Value = serde_json::from_str(&GH_ISSUE.replace("\"OPEN\"", "\"LOCKED\"")).unwrap();
        let it = github_item(&n).unwrap();
        assert_eq!(j.classify(&it, None, None).unwrap().group, Group::Look);
    }

    #[test]
    fn a_conflict_needs_a_rebase() {
        let mut it = pr("o/r#2");
        it.conflict = Some("CONFLICTING".into());
        it.ci_red = true;
        it.ci_failing = vec!["build".into()];
        let v = judge().classify(&it, None, None).unwrap();
        assert_eq!(v.group, Group::Rebase);
        assert!(v.tags.contains(&"CI red".to_string()));
    }

    #[test]
    fn merged_since_the_last_summary_and_only_then() {
        let j = judge();
        let mut it = pr("o/r#3");
        it.state = ItemState::Merged;
        it.closed_at = "2026-12-24T10:00:00Z".into();
        assert_eq!(
            j.classify(&it, Some(&seen("open", "")), None)
                .unwrap()
                .group,
            Group::Done
        );
        assert!(
            j.classify(&it, Some(&seen("merged", "")), None).is_none(),
            "reported once"
        );
        assert!(j.classify(&it, None, None).is_none(), "first run: old news");
        assert_eq!(
            j.classify(&it, None, Some("2026-12-23")).unwrap().group,
            Group::Done
        );
        assert!(j.classify(&it, None, Some("2026-12-25")).is_none());
    }

    #[test]
    fn red_ci_and_red_on_their_main_too() {
        let j = judge();
        let mut it = pr("o/r#4");
        it.ci_red = true;
        it.ci_failing = vec!["build".into()];
        it.base = "main".into();
        let v = j.classify(&it, None, None).unwrap();
        assert_eq!((v.group, v.not_ours), (Group::CiRed, false));
        it.base_failing = vec!["build".into(), "lint".into()];
        let v = j.classify(&it, None, None).unwrap();
        assert_eq!((v.group, v.not_ours), (Group::CiRed, true));
        assert_eq!(v.tags, vec!["red on main too: not ours".to_string()]);
        it.ci_failing.push("test".into());
        let v = j.classify(&it, None, None).unwrap();
        assert!(!v.not_ours, "test is red only with us");
        assert_eq!(v.tags, vec!["build red on main too".to_string()]);
    }

    #[test]
    fn a_github_node_reads() {
        let n: Value = serde_json::from_str(GH_PR_CONFLICT).unwrap();
        let it = github_item(&n).unwrap();
        assert_eq!(it.reference, "linuxdeepin/treeland#1524");
        assert_eq!(it.conflict.as_deref(), Some("CONFLICTING"));
        assert_eq!(it.ci_failing, vec!["build".to_string()]);
        assert_eq!(it.base_failing, vec!["build".to_string()]);
        assert!(it.activity.iter().any(|a| a.who == "deepin-ci-robot"));
        assert!(it.activity.iter().any(|a| a.who == "sourcery-ai" && a.bot));
    }

    #[test]
    fn utc_stamps() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc(1_798_243_199), "2026-12-25T23:59:59Z");
        assert!(now_utc().as_str() > "2026-01-01");
    }

    #[test]
    fn closed_before_the_last_look_is_old_news() {
        // Merged earlier, unknown to the state (never seen open), but found
        // by the search of closed items because someone commented since.
        let j = judge();
        let mut it = pr("o/r#5");
        it.state = ItemState::Merged;
        it.closed_at = "2026-11-26T22:19:53.766Z".into();
        it.updated_at = "2026-12-24T10:00:00Z".into();
        assert!(j
            .classify(&it, None, Some("2026-12-21T00:00:00Z"))
            .is_none());
        it.closed_at = "2026-12-22T00:00:00Z".into();
        assert_eq!(
            j.classify(&it, None, Some("2026-12-21T00:00:00Z"))
                .unwrap()
                .group,
            Group::Done,
            "opened and merged between two looks"
        );
    }

    /// A PR with `total` comments of which the newest bot comments are read,
    /// one a second from `start` on.
    fn pr_with_window(total: u64, read: usize, start: &str) -> Value {
        let nodes: Vec<String> = (0..read)
            .map(|i| {
                format!(
                    r#"{{"author":{{"__typename":"User","login":"deepin-ci-robot"}},"createdAt":"{start}:{i:02}Z","body":"ci {i}"}}"#
                )
            })
            .collect();
        let j = GH_PR_HUMAN
            .replace(
                r#""comments":{"totalCount":2,"nodes":[{"author":{"__typename":"User","login":"me"},"createdAt":"2026-12-20T07:00:00Z","body":"ping"},
        {"author":{"__typename":"User","login":"hypengw"},"createdAt":"2026-12-24T07:58:00Z","body":"need to rebase."}]}"#,
                &format!(r#""comments":{{"totalCount":{total},"nodes":[{}]}}"#, nodes.join(",")),
            );
        serde_json::from_str(&j).unwrap()
    }

    #[test]
    fn a_cut_comment_history_is_never_unchanged() {
        let j = judge();
        // 25 comments since the last look, only the newest 10 (bots) read.
        let it = github_item(&pr_with_window(25, 10, "2026-12-22T10:00")).unwrap();
        assert_eq!(it.comments, 25);
        let p = seen("open", "2026-12-20T00:00:00Z");
        let v = j.classify(&it, Some(&p), None).unwrap();
        assert_eq!(v.group, Group::Look, "{v:?}");
        assert!(v.look[0].starts_with("history truncated (comments: the newest 10 of 25 read)"));
        // The window reaches back past what was seen: nothing is unread.
        let p = seen("open", "2026-12-22T10:00:05Z");
        assert_eq!(
            j.classify(&it, Some(&p), None).unwrap().group,
            Group::Unchanged
        );
        // Not cut at all.
        let it = github_item(&pr_with_window(10, 10, "2026-12-22T10:00")).unwrap();
        let p = seen("open", "2026-12-20T00:00:00Z");
        assert_eq!(
            j.classify(&it, Some(&p), None).unwrap().group,
            Group::Unchanged
        );
    }

    #[test]
    fn a_github_search_that_does_not_end_is_not_complete() {
        let f = Fake::new("gh-pages");
        let page = f.file(
            "page.json",
            &format!(
                r#"{{"data":{{"search":{{"pageInfo":{{"hasNextPage":true,"endCursor":"c"}},"nodes":[{GH_ISSUE}]}}}}}}"#
            ),
        );
        let gh = f.script(
            "gh",
            &format!("case \"$*\" in\n  'api user'*) echo me ;;\n  *) cat '{page}' ;;\nesac"),
        );
        let cfg = f.config(&gh, "false", "false", "");
        let mut old = State::default();
        old.checked
            .insert("github:".into(), "2026-12-20T00:00:00Z".into());
        old.items.insert("github:x/y#1".into(), seen("open", ""));
        let (r, s, text) = run(&cfg, &old);
        assert!(
            text.contains("! GitHub: search «author:me is:open -user:me»: more than 50 pages"),
            "{text}"
        );
        assert_eq!(
            group_of(&r, "a/b#7"),
            Some(Group::Unchanged),
            "what was read is shown"
        );
        assert_eq!(
            s.checked.get("github:").map(String::as_str),
            Some("2026-12-20T00:00:00Z"),
            "the time stamp does not move past what was never read"
        );
        assert!(s.items.contains_key("github:x/y#1"), "old records kept");
    }

    fn mr_page(from: usize, n: usize) -> String {
        let v: Vec<String> = (from..from + n)
            .map(|i| {
                format!(
                    r#"{{"project_id":5,"iid":{i},"title":"MR {i}","web_url":"https://h/p/-/merge_requests/{i}","state":"opened","updated_at":"2026-12-24T10:00:00Z","user_notes_count":0,"has_conflicts":false,"head_pipeline":null,"target_branch":"main","author":{{"username":"me"}},"references":{{"full":"g/p!{i}"}}}}"#
                )
            })
            .collect();
        format!("[{}]", v.join(","))
    }

    #[test]
    fn gitlab_lists_are_read_page_by_page() {
        let f = Fake::new("gl-pages");
        let p1 = f.file("p1.json", &mr_page(1, GITLAB_PER_PAGE));
        let p2 = f.file("p2.json", &mr_page(1000, 1));
        let glab = f.script(
            "glab",
            &format!("case \"$*\" in\n  *'&page=2') cat '{p2}' ;;\n  *) cat '{p1}' ;;\nesac"),
        );
        let cfg = f.config(
            "false",
            &glab,
            "false",
            "[github]\nenabled = false\n[gitlab]\nhosts = [\"h\"]\n",
        );
        let (r, s, text) = run(&cfg, &State::default());
        assert_eq!(r.sources[0].items, GITLAB_PER_PAGE + 1, "{text}");
        assert!(r.sources[0].errors.is_empty(), "{text}");
        assert_eq!(
            s.checked.get("gitlab:h/").map(String::as_str),
            Some("2026-12-21T00:00:00Z")
        );
        // A list that never ends: read up to the limit, the source not complete.
        let glab = f.script("glab", &format!("cat '{p1}'"));
        let cfg = f.config(
            "false",
            &glab,
            "false",
            "[github]\nenabled = false\n[gitlab]\nhosts = [\"h\"]\n",
        );
        let mut old = State::default();
        old.checked
            .insert("gitlab:h/".into(), "2026-12-20T00:00:00Z".into());
        let (_, s, text) = run(&cfg, &old);
        assert!(
            text.contains("more than 20 pages of 100; the rest is not read"),
            "{text}"
        );
        assert_eq!(
            s.checked.get("gitlab:h/").map(String::as_str),
            Some("2026-12-20T00:00:00Z")
        );
    }

    #[test]
    fn mr_urls_parse() {
        assert_eq!(
            parse_mr_url("https://invent.kde.org/plasma/libplasma/-/merge_requests/1601"),
            Some(("invent.kde.org".into(), "plasma/libplasma".into(), 1601))
        );
        assert_eq!(
            parse_mr_url("https://invent.kde.org/plasma/libplasma"),
            None
        );
    }

    // ---- the whole command on fake gh / glab / curl

    const GH_PR_CONFLICT: &str = r#"{"__typename":"PullRequest","number":1524,"title":"Add a thing",
      "url":"https://github.com/linuxdeepin/treeland/pull/1524","state":"OPEN","updatedAt":"2026-12-23T07:59:00Z",
      "mergeable":"CONFLICTING","mergeStateStatus":"DIRTY","baseRefName":"master",
      "repository":{"nameWithOwner":"linuxdeepin/treeland"},"author":{"login":"me"},
      "comments":{"totalCount":2,"nodes":[{"author":{"__typename":"User","login":"deepin-ci-robot"},"createdAt":"2026-12-22T07:00:00Z","body":"CLA ok"}]},
      "reviews":{"totalCount":1,"nodes":[{"author":{"__typename":"Bot","login":"sourcery-ai"},"submittedAt":"2026-12-22T07:01:00Z","state":"COMMENTED","body":"Looks fine"}]},
      "commits":{"nodes":[{"commit":{"statusCheckRollup":{"state":"FAILURE","contexts":{"nodes":[{"__typename":"CheckRun","name":"build","conclusion":"FAILURE"},{"__typename":"CheckRun","name":"lint","conclusion":"SUCCESS"}]}}}}]},
      "baseRef":{"target":{"statusCheckRollup":{"state":"FAILURE","contexts":{"nodes":[{"__typename":"CheckRun","name":"build","conclusion":"FAILURE"}]}}}}}"#;

    const GH_PR_HUMAN: &str = r#"{"__typename":"PullRequest","number":519,"title":"i18n: make UI error messages translatable",
      "url":"https://github.com/waywallen/waywallen/pull/519","state":"OPEN","updatedAt":"2026-12-24T07:59:00Z",
      "mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","baseRefName":"main",
      "repository":{"nameWithOwner":"waywallen/waywallen"},"author":{"login":"me"},
      "comments":{"totalCount":2,"nodes":[{"author":{"__typename":"User","login":"me"},"createdAt":"2026-12-20T07:00:00Z","body":"ping"},
        {"author":{"__typename":"User","login":"hypengw"},"createdAt":"2026-12-24T07:58:00Z","body":"need to rebase."}]},
      "reviews":{"totalCount":0,"nodes":[]},
      "commits":{"nodes":[{"commit":{"statusCheckRollup":{"state":"SUCCESS","contexts":{"nodes":[]}}}}]},
      "baseRef":{"target":{"statusCheckRollup":null}}}"#;

    const GH_ISSUE: &str = r#"{"__typename":"Issue","number":7,"title":"A quiet issue","url":"https://github.com/a/b/issues/7",
      "state":"OPEN","stateReason":null,"updatedAt":"2026-12-01T00:00:00Z","repository":{"nameWithOwner":"a/b"},
      "author":{"login":"me"},"comments":{"totalCount":0,"nodes":[]}}"#;

    const GH_MERGED: &str = r#"{"__typename":"PullRequest","number":7,"title":"Was open","url":"https://github.com/a/c/pull/7",
      "state":"MERGED","updatedAt":"2026-12-24T12:00:00Z","closedAt":"2026-12-24T12:00:00Z","mergeable":"UNKNOWN",
      "mergeStateStatus":"UNKNOWN","baseRefName":"main","repository":{"nameWithOwner":"a/c"},"author":{"login":"me"},
      "comments":{"totalCount":0,"nodes":[]},"reviews":{"totalCount":0,"nodes":[]},"commits":{"nodes":[]},"baseRef":null}"#;

    struct Fake {
        dir: PathBuf,
    }

    impl Fake {
        fn new(name: &str) -> Fake {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/upstream-status-tests")
                .join(format!("{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Fake { dir }
        }

        fn file(&self, name: &str, body: &str) -> String {
            let p = self.dir.join(name);
            std::fs::write(&p, body).unwrap();
            p.to_string_lossy().into_owned()
        }

        fn script(&self, name: &str, body: &str) -> String {
            let p = self.file(name, &format!("#!/bin/sh\n{body}\n"));
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        }

        fn page(&self, name: &str, nodes: &[&str]) -> String {
            self.file(
                name,
                &format!(
                    r#"{{"data":{{"search":{{"pageInfo":{{"hasNextPage":false,"endCursor":null}},"nodes":[{}]}}}}}}"#,
                    nodes.join(",")
                ),
            )
        }

        /// A `gh` answering the open search, the closed search and `api user`.
        fn gh(&self, open: &[&str], closed: &[&str]) -> String {
            let o = self.page("open.json", open);
            let c = self.page("closed.json", closed);
            self.script(
                "gh",
                &format!(
                    "case \"$*\" in\n  'api user'*) echo me ;;\n  *is:open*) cat '{o}' ;;\n  *is:closed*) cat '{c}' ;;\n  *) echo \"fake gh: $*\" >&2; exit 1 ;;\nesac"
                ),
            )
        }

        fn config(&self, gh: &str, glab: &str, curl: &str, extra: &str) -> Config {
            let mut c: Config = toml::from_str(extra).unwrap();
            c.tools = Tools {
                gh: gh.into(),
                glab: glab.into(),
                curl: curl.into(),
            };
            c.timeout_s = 2;
            c.retry_delay_s = 0;
            c
        }
    }

    fn run(cfg: &Config, old: &State) -> (Report, State, String) {
        let (login, sources) = fetch_all(cfg, old);
        let (r, s) = summarize(cfg, &login, sources, old, "2026-12-21T00:00:00Z");
        let text = render_text(&r, true);
        (r, s, text)
    }

    fn group_of(r: &Report, reference: &str) -> Option<Group> {
        r.entries
            .iter()
            .find(|e| e.item.reference == reference)
            .map(|e| e.verdict.group)
    }

    #[test]
    fn one_failed_source_leaves_the_others() {
        let f = Fake::new("partial");
        let gh = f.gh(&[GH_PR_CONFLICT, GH_PR_HUMAN, GH_ISSUE], &[]);
        let glab = f.script("glab", "echo 'glab: 401 Unauthorized' >&2; exit 1");
        let curl = f.script("curl", "exec sleep 30");
        let cfg = f.config(
            &gh,
            &glab,
            &curl,
            "[gitlab]\nhosts = [\"invent.kde.org\"]\n[[bugzilla]]\nurl = \"https://bugs.winehq.org\"\nbugs = [1]\n",
        );
        let t0 = Instant::now();
        let (r, _, text) = run(&cfg, &State::default());
        assert!(
            t0.elapsed() < Duration::from_secs(20),
            "the hanging curl is cut off"
        );
        assert_eq!(
            group_of(&r, "linuxdeepin/treeland#1524"),
            Some(Group::Rebase),
            "{text}"
        );
        assert_eq!(
            group_of(&r, "waywallen/waywallen#519"),
            Some(Group::Human),
            "{text}"
        );
        assert_eq!(group_of(&r, "a/b#7"), Some(Group::Unchanged), "{text}");
        assert!(
            text.contains(
                "checked 3 items: 2 need action, 0 need a look, 1 unchanged, 0 failed to load"
            ),
            "{text}"
        );
        assert!(
            text.contains("! GitLab invent.kde.org: ") && text.contains("401"),
            "{text}"
        );
        assert!(
            text.contains("! Bugzilla bugs.winehq.org: ") && text.contains("no answer within 2 s"),
            "{text}"
        );
        assert!(
            text.contains("hypengw 2026-12-24: «need to rebase.»"),
            "{text}"
        );
        assert!(
            text.contains("red on master too: not ours") || text.contains("CI red"),
            "{text}"
        );
    }

    #[test]
    fn merged_since_the_last_run_through_the_state_file() {
        let f = Fake::new("state");
        let open_pr = GH_MERGED
            .replace("\"MERGED\"", "\"OPEN\"")
            .replace("2026-12-24T12:00:00Z", "2026-12-20T12:00:00Z");
        let gh = f.gh(&[&open_pr], &[]);
        let cfg = f.config(&gh, "false", "false", "");
        let (r1, s1, _) = run(&cfg, &State::default());
        assert!(r1.first_run);
        assert_eq!(group_of(&r1, "a/c#7"), Some(Group::Unchanged));
        let path = f.dir.join("state.json");
        s1.save(&path).unwrap();
        let s1 = State::load(&path).unwrap();
        assert_eq!(s1.since("github:").as_deref(), Some("2026-12-21T00:00:00Z"));

        let gh = f.gh(&[], &[GH_MERGED]);
        let cfg = f.config(&gh, "false", "false", "");
        let (r2, s2, text) = run(&cfg, &s1);
        assert_eq!(group_of(&r2, "a/c#7"), Some(Group::Done), "{text}");
        assert!(
            text.contains("Merged / closed since the last summary (1)"),
            "{text}"
        );
        // The third look: told already.
        let (r3, _, _) = run(&cfg, &s2);
        assert_eq!(group_of(&r3, "a/c#7"), None);
    }

    #[test]
    fn a_failed_source_keeps_its_old_records() {
        let f = Fake::new("keep");
        let gh = f.script("gh", "echo 'HTTP 502' >&2; exit 1");
        let cfg = f.config(&gh, "false", "false", "");
        let mut old = State::default();
        old.items
            .insert("github:a/c#7".into(), seen("open", "2026-12-20T00:00:00Z"));
        let (r, s, text) = run(&cfg, &old);
        assert!(
            text.contains("! GitHub: ") && text.contains("HTTP 502"),
            "{text}"
        );
        assert!(r.entries.is_empty());
        assert_eq!(s.items.get("github:a/c#7"), old.items.get("github:a/c#7"));
    }

    #[test]
    fn gitlab_and_bugzilla_through_fakes() {
        let f = Fake::new("gl-bz");
        let mr_list = f.file(
            "mrs.json",
            r#"[{"project_id":5,"iid":1601,"title":"Allow a thing","web_url":"https://invent.kde.org/plasma/libplasma/-/merge_requests/1601",
               "state":"opened","updated_at":"2026-12-24T10:00:00.123Z","user_notes_count":2,"has_conflicts":false,
               "detailed_merge_status":"need_rebase","target_branch":"master","author":{"username":"me"},
               "references":{"full":"plasma/libplasma!1601"}}]"#,
        );
        let mr_one = f.file(
            "mr.json",
            r#"{"project_id":5,"iid":1601,"head_pipeline":{"status":"failed"},"state":"opened","references":{"full":"plasma/libplasma!1601"}}"#,
        );
        let notes = f.file(
            "notes.json",
            r#"[{"author":{"username":"kde-bot","bot":true},"system":false,"created_at":"2026-12-24T09:00:00Z","body":"pipeline"},
                {"author":{"username":"ngraham"},"system":true,"created_at":"2026-12-24T09:30:00Z","body":"approved"},
                {"author":{"username":"me"},"system":false,"created_at":"2026-12-23T09:00:00Z","body":"updated"}]"#,
        );
        let pipes = f.file("pipes.json", r#"[{"status":"success"}]"#);
        let glab = f.script(
            "glab",
            &format!(
                "case \"$*\" in\n  *notes*) cat '{notes}' ;;\n  *pipelines*) cat '{pipes}' ;;\n  *merge_requests/1601*) cat '{mr_one}' ;;\n  *scope=created_by_me*) cat '{mr_list}' ;;\n  *) exit 1 ;;\nesac"
            ),
        );
        let bugs = f.file(
            "bugs.json",
            r#"{"bugs":[{"id":42,"summary":"Crash","status":"RESOLVED","resolution":"FIXED","last_change_time":"2026-12-24T00:00:00Z","creator":"me@example.org"}]}"#,
        );
        let comments = f.file(
            "comments.json",
            r#"{"bugs":{"42":{"comments":[{"count":0,"creator":"me@example.org","time":"2026-12-01T00:00:00Z","text":"desc"},
               {"count":1,"creator":"dev@winehq.org","time":"2026-12-24T00:00:00Z","text":"Fixed upstream"}]}}}"#,
        );
        let curl = f.script(
            "curl",
            &format!("for a; do last=$a; done\ncase \"$last\" in\n  */comment) cat '{comments}' ;;\n  *) cat '{bugs}' ;;\nesac"),
        );
        let cfg = f.config(
            "false",
            &glab,
            &curl,
            "me = [\"me@example.org\"]\n[github]\nenabled = false\n[gitlab]\nhosts = [\"invent.kde.org\"]\n[[bugzilla]]\nurl = \"https://bugs.winehq.org\"\nbugs = [42]\n",
        );
        let (r, _, text) = run(&cfg, &State::default());
        let mr = r
            .entries
            .iter()
            .find(|e| e.item.reference == "plasma/libplasma!1601")
            .expect(&text);
        assert_eq!(mr.verdict.group, Group::Rebase, "{text}");
        assert!(mr.item.ci_red && mr.item.base_failing.is_empty(), "{text}");
        assert_eq!(
            group_of(&r, "bugs.winehq.org#42"),
            Some(Group::Done),
            "{text}"
        );
        assert!(text.contains("closed (fixed)"), "{text}");
        assert!(!text.contains("! "), "{text}");
    }
}
