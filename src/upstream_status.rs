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

use crate::secret::{self, Attributes, Lookup, Secret};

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
    /// Whether a PR in conflict, or long quiet, is still needed.
    pub staleness: StalenessConfig,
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
            staleness: StalenessConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Tools {
    pub gh: String,
    pub glab: String,
    pub curl: String,
    /// Looks keys up in the keyring (see `secret` in `[gitlab]` and
    /// `[[bugzilla]]`).
    pub secret_tool: String,
}

impl Default for Tools {
    fn default() -> Self {
        Tools {
            gh: "gh".into(),
            glab: "glab".into(),
            curl: "curl".into(),
            secret_tool: "secret-tool".into(),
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
    /// Per host, the keyring attributes of a GitLab token
    /// (`[gitlab.secret."invent.kde.org"] service = "…"`): `glab` gets it as
    /// `GITLAB_TOKEN` in its own environment instead of its own login.
    pub secret: BTreeMap<String, Attributes>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bugzilla {
    /// The Bugzilla's address, e.g. `https://bugs.winehq.org`.
    pub url: String,
    /// Bugs always read, found by a search or not.
    #[serde(default)]
    pub bugs: Vec<u64>,
    /// The keyring attributes of an API key (`{ service = "bugs.winehq.org" }`).
    /// With it the bugs where we are the reporter, in CC or commented are
    /// found by themselves; without it (or when the keyring has none) only
    /// `bugs` are read, anonymously.
    #[serde(default)]
    pub secret: Option<Attributes>,
    /// Our login there (an e-mail address). When empty it is asked:
    /// `/rest/whoami`, else a user search by the key's `user` attribute.
    /// Never printed.
    #[serde(default)]
    pub login: String,
    /// Search our bugs when there is a key (default true).
    #[serde(default = "yes")]
    pub search: bool,
}

fn yes() -> bool {
    true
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
    /// An e-mail address (Bugzilla) is shown as its name part only.
    #[serde(serialize_with = "ser_masked")]
    pub who: String,
    /// The site itself says it is a bot account.
    #[serde(skip)]
    pub bot: bool,
    pub at: String,
    pub text: String,
}

/// `name@example.org` → `name@…`: reports do not carry e-mail addresses.
pub fn mask(who: &str) -> String {
    match who.split_once('@') {
        Some((name, _)) => format!("{name}@…"),
        None => who.to_string(),
    }
}

fn ser_masked<S: serde::Serializer>(who: &str, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&mask(who))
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
    /// Our login there (the author of what we searched by): not in reports.
    #[serde(skip)]
    pub author: String,
    /// More of our own logins on this item's site (Bugzilla: the login the
    /// key belongs to). Not in reports.
    #[serde(skip)]
    pub me_here: Vec<String>,
    /// Found because we watch it (in CC), not because we wrote it: on the
    /// first look nothing older counts as an answer to us.
    #[serde(skip)]
    pub quiet_first_look: bool,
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
    /// For a PR in conflict or long quiet: is the code it changed still there?
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staleness: Option<Staleness>,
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
            me_here: Vec::new(),
            quiet_first_look: false,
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
            staleness: None,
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
        self.me.contains(&l)
            || (!item.author.is_empty() && l == item.author.to_lowercase())
            || item.me_here.iter().any(|m| m.to_lowercase() == l)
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
                .max()
                // Only watched, never written to: nothing so far was an
                // answer to us.
                .or_else(|| {
                    item.quiet_first_look
                        .then(|| item.activity.iter().map(|a| ts(&a.at).to_string()).max())
                        .flatten()
                }),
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
                    mask(&a.who),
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
        // Long quiet and its code seems gone: a person should close it, so it
        // is not "unchanged" (in conflict it is a rebase item anyway).
        if item.conflict.is_none()
            && item
                .staleness
                .as_ref()
                .is_some_and(|s| s.verdict == "superseded?")
        {
            look.push("long quiet, and the code it changed seems gone".into());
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

/// What a child gets besides its arguments: text on its stdin, variables in
/// its own environment (keys go only these two ways), and the values to
/// scrub from any error that comes back.
#[derive(Default)]
struct Hand<'a> {
    input: Option<String>,
    env: Vec<(&'static str, &'a Secret)>,
    hide: Vec<&'a Secret>,
}

impl Runner {
    /// One call with a timeout; a failed call is tried once more.
    fn run(&self, prog: &str, args: &[String]) -> Result<String, String> {
        self.run_with(prog, args, &Hand::default())
    }

    fn run_with(&self, prog: &str, args: &[String], hand: &Hand) -> Result<String, String> {
        let scrub = |e: String| {
            hand.hide
                .iter()
                .chain(hand.env.iter().map(|(_, s)| s))
                .fold(e, |e, s| s.redact(&e))
        };
        match run_once(prog, args, self.timeout, hand) {
            Ok(s) => Ok(s),
            Err(first) => {
                std::thread::sleep(self.retry_delay);
                run_once(prog, args, self.timeout, hand).map_err(|_| scrub(first))
            }
        }
    }

    fn json(&self, prog: &str, args: &[String]) -> Result<Value, String> {
        self.json_with(prog, args, &Hand::default())
    }

    fn json_with(&self, prog: &str, args: &[String], hand: &Hand) -> Result<Value, String> {
        let out = self.run_with(prog, args, hand)?;
        serde_json::from_str(&out).map_err(|e| {
            let head: String = out.chars().take(80).collect();
            let head = hand.hide.iter().fold(head, |h, s| s.redact(&h));
            format!("{prog}: not JSON ({e}): {}", head.replace('\n', " "))
        })
    }
}

fn run_once(prog: &str, args: &[String], timeout: Duration, hand: &Hand) -> Result<String, String> {
    let what = || {
        let mut w = prog.to_string();
        for a in args.iter().take(2) {
            w.push(' ');
            w.push_str(a);
        }
        w
    };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(if hand.input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &hand.env {
        cmd.env(k, v.expose());
    }
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", what()))?;
    if let Some(input) = &hand.input {
        let mut si = child.stdin.take().expect("piped stdin");
        let input = input.clone();
        std::thread::spawn(move || {
            use std::io::Write;
            let _ = si.write_all(input.as_bytes());
        });
    }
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
    check_github_staleness(cfg, r, &mut src, &now_utc());
    src
}

// ---------------------------------------------------------------- is our PR still needed

/// When to ask whether a PR is still needed, and how much to read for it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StalenessConfig {
    pub enabled: bool,
    /// An open PR without a change for longer than this is checked too
    /// (a conflicting one always).
    pub stale_days: u64,
    /// At most this many PRs checked per source and run (conflicts first).
    pub max_prs: usize,
    /// At most this many files of one PR read from their base branch.
    pub max_files: usize,
    /// A removed line shorter than this (spaces squeezed) is no marker.
    pub min_marker_len: usize,
}

impl Default for StalenessConfig {
    fn default() -> Self {
        StalenessConfig {
            enabled: true,
            stale_days: 60,
            max_prs: 15,
            max_files: 20,
            min_marker_len: 12,
        }
    }
}

/// A file a PR changes, with its diff.
#[derive(Debug, Clone)]
pub struct ChangedFile {
    /// Its path in their base branch (the old path of a rename).
    pub path: String,
    /// New in the PR: nothing of theirs to look for.
    pub added: bool,
    pub patch: String,
}

/// Whether the code a PR changed is still in their base branch.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Staleness {
    /// `superseded?`, `still needed` or `unclear`.
    pub verdict: &'static str,
    /// Files of theirs the PR changes (new files left out), and how many
    /// of them are gone from the base branch.
    pub files: usize,
    pub files_gone: usize,
    /// Lines the PR removes or replaces — or, where it only adds, the lines
    /// it adds next to — in files still there, and how many of them the
    /// base branch still has.
    pub markers: usize,
    pub markers_left: usize,
    pub note: String,
}

impl Staleness {
    fn unclear(note: impl Into<String>) -> Staleness {
        Staleness {
            verdict: "unclear",
            files: 0,
            files_gone: 0,
            markers: 0,
            markers_left: 0,
            note: note.into(),
        }
    }

    /// One line for the summary.
    pub fn line(&self) -> String {
        match self.verdict {
            "superseded?" => format!("superseded? {}: check and close", self.note),
            "still needed" => format!("still needed: {}: rebase", self.note),
            _ => format!("unclear: {}", self.note),
        }
    }
}

fn squeeze(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A line that says nothing about the code: brackets, an import, too short.
fn trivial(line: &str, min: usize) -> bool {
    let l = line.trim_start();
    l.chars().count() < min
        || !l.chars().any(char::is_alphanumeric)
        || [
            "import ", "#include", "use ", "using ", "from ", "package ", "require", "//", "#",
        ]
        .iter()
        .any(|p| l.starts_with(p))
}

/// The lines of a diff starting with `sign` (`-` removed, `+` added, ` `
/// context), spaces squeezed, trivial ones left out, each once.
fn diff_lines(patch: &str, sign: char, min: usize) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for l in patch.lines() {
        if l.starts_with("---") || l.starts_with("+++") {
            continue;
        }
        if let Some(rest) = l.strip_prefix(sign) {
            let m = squeeze(rest);
            if !trivial(&m, min) && !v.contains(&m) {
                v.push(m);
            }
        }
    }
    v
}

/// The lines a diff removes (what the PR fixes), spaces squeezed, trivial
/// ones left out, each once.
pub fn markers(patch: &str, min: usize) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for l in patch.lines() {
        if l.starts_with("---") {
            continue;
        }
        if let Some(rest) = l.strip_prefix('-') {
            let m = squeeze(rest);
            if !trivial(&m, min) && !v.contains(&m) {
                v.push(m);
            }
        }
    }
    v
}

/// Reads every changed file from their base branch (`read`: `Ok(None)` when
/// it is not there) and says whether the code the PR changed is still there.
pub fn judge_staleness(
    files: &[ChangedFile],
    cfg: &StalenessConfig,
    base: &str,
    read: &dyn Fn(&str) -> Result<Option<String>, String>,
) -> Staleness {
    let theirs: Vec<&ChangedFile> = files.iter().filter(|f| !f.added).collect();
    if theirs.is_empty() {
        return Staleness::unclear("the PR only adds files: nothing of theirs to compare");
    }
    let mut st = Staleness::unclear("");
    let (mut added, mut added_there) = (0usize, 0usize);
    let mut errors = Vec::new();
    for f in theirs.iter().take(cfg.max_files) {
        st.files += 1;
        match read(&f.path) {
            Ok(None) => st.files_gone += 1,
            Ok(Some(content)) => {
                let now: String = content.lines().map(squeeze).collect::<Vec<_>>().join("\n");
                // What we fix; when the PR only adds, the lines it adds next to
                // (the place we edit).
                let mut ms = markers(&f.patch, cfg.min_marker_len);
                if ms.is_empty() {
                    ms = diff_lines(&f.patch, ' ', cfg.min_marker_len);
                }
                for m in ms {
                    st.markers += 1;
                    if now.contains(&m) {
                        st.markers_left += 1;
                    }
                }
                for a in diff_lines(&f.patch, '+', cfg.min_marker_len) {
                    added += 1;
                    if now.contains(&a) {
                        added_there += 1;
                    }
                }
            }
            Err(e) => errors.push(format!("{}: {e}", f.path)),
        }
    }
    let gone = if st.files_gone > 0 {
        format!(", {} of {} files gone", st.files_gone, st.files)
    } else {
        String::new()
    };
    let skipped = if theirs.len() > cfg.max_files {
        format!(" (first {} of {} files read)", cfg.max_files, theirs.len())
    } else {
        String::new()
    };
    if st.files_gone == st.files {
        st.verdict = "superseded?";
        st.note = format!("every file we changed ({}) is gone from {base}", st.files);
    } else if added > 0 && added_there == added {
        st.verdict = "superseded?";
        st.note = format!("every line we add ({added}) is already in {base}{gone}");
    } else if st.markers_left > 0 {
        st.verdict = "still needed";
        st.note = format!(
            "{} of {} lines we change or edit next to are still in {base}{gone}",
            st.markers_left, st.markers
        );
    } else if st.markers > 0 && errors.is_empty() {
        st.verdict = "superseded?";
        st.note = format!(
            "none of the {} lines we change or edit next to is left in {base}{gone}",
            st.markers
        );
    } else if !errors.is_empty() {
        st.note = format!("could not read {}", errors.join("; "));
    } else {
        st.note = format!("the PR changes no line long enough to look for{gone}");
    }
    st.note.push_str(&skipped);
    st
}

/// Days since 1970 of a `YYYY-MM-DD…` stamp.
fn day_number(stamp: &str) -> Option<i64> {
    let y: i64 = stamp.get(0..4)?.parse().ok()?;
    let m: i64 = stamp.get(5..7)?.parse().ok()?;
    let d: i64 = stamp.get(8..10)?.parse().ok()?;
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Open PRs worth the question: in conflict, or quiet for `stale_days`.
fn staleness_candidates(items: &[Item], cfg: &StalenessConfig, now: &str) -> Vec<usize> {
    let today = day_number(now);
    let mut v: Vec<(bool, usize)> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.state == ItemState::Open && matches!(it.kind, "pr" | "mr"))
        .filter_map(|(i, it)| {
            let quiet = match (today, day_number(&it.updated_at)) {
                (Some(t), Some(u)) => t - u > cfg.stale_days as i64,
                _ => false,
            };
            (it.conflict.is_some() || quiet).then_some((it.conflict.is_none(), i))
        })
        .collect();
    v.sort();
    v.into_iter().take(cfg.max_prs).map(|(_, i)| i).collect()
}

/// `path/with spaces` → `path/with%20spaces` (slashes kept).
fn path_enc(p: &str) -> String {
    p.split('/').map(query_enc).collect::<Vec<_>>().join("/")
}

fn not_found(e: &str) -> bool {
    e.contains("404") || e.contains("Not Found")
}

/// A GitHub PR's changed files (`pulls/N/files`, a page of 100 at a time).
fn github_pr_files(
    r: &Runner,
    gh: &str,
    repo: &str,
    number: &str,
) -> Result<Vec<ChangedFile>, String> {
    let mut v = Vec::new();
    for page in 1..=3 {
        let a = r.json(
            gh,
            &[
                "api".into(),
                format!("repos/{repo}/pulls/{number}/files?per_page=100&page={page}"),
            ],
        )?;
        let list = a.as_array().cloned().unwrap_or_default();
        let full = list.len() >= 100;
        for f in list {
            let status = f["status"].as_str().unwrap_or("");
            let path = match (status, f["previous_filename"].as_str()) {
                ("renamed", Some(p)) => p.to_string(),
                _ => s(&f, &["filename"]),
            };
            v.push(ChangedFile {
                path,
                added: status == "added",
                patch: s(&f, &["patch"]),
            });
        }
        if !full {
            break;
        }
    }
    Ok(v)
}

/// Is a GitHub PR still needed: its files against their base branch.
fn github_staleness(cfg: &Config, r: &Runner, reference: &str, base: &str) -> Staleness {
    let Some((repo, number)) = reference.split_once('#') else {
        return Staleness::unclear("not a PR reference");
    };
    let files = match github_pr_files(r, &cfg.tools.gh, repo, number) {
        Ok(f) => f,
        Err(e) => return Staleness::unclear(format!("its files unreadable: {e}")),
    };
    let read = |path: &str| -> Result<Option<String>, String> {
        let args = vec![
            "api".to_string(),
            "-H".into(),
            "Accept: application/vnd.github.raw".into(),
            format!(
                "repos/{repo}/contents/{}?ref={}",
                path_enc(path),
                query_enc(base)
            ),
        ];
        // No retry: a missing file is an answer, not a failure.
        match run_once(&cfg.tools.gh, &args, r.timeout, &Hand::default()) {
            Ok(c) => Ok(Some(c)),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    };
    judge_staleness(&files, &cfg.staleness, base, &read)
}

fn check_github_staleness(cfg: &Config, r: &Runner, src: &mut Source, now: &str) {
    if !cfg.staleness.enabled {
        return;
    }
    for i in staleness_candidates(&src.items, &cfg.staleness, now) {
        let it = &src.items[i];
        let st = github_staleness(cfg, r, &it.reference, &it.base);
        src.items[i].staleness = Some(st);
    }
}

/// `--staleness OWNER/REPO#N`: the check for one GitHub PR, open or not.
fn staleness_of_one(cfg: &Config, reference: &str) -> i32 {
    let r = Runner {
        timeout: Duration::from_secs(cfg.timeout_s.max(1)),
        retry_delay: Duration::from_secs(cfg.retry_delay_s),
    };
    let Some((repo, number)) = reference.split_once('#') else {
        eprintln!("upstream-status: --staleness takes OWNER/REPO#N");
        return 2;
    };
    let base = match r.run(
        &cfg.tools.gh,
        &[
            "api".into(),
            format!("repos/{repo}/pulls/{number}"),
            "--jq".into(),
            ".base.ref".into(),
        ],
    ) {
        Ok(b) => b.trim().to_string(),
        Err(e) => {
            eprintln!("upstream-status: {e}");
            return 1;
        }
    };
    let st = github_staleness(cfg, &r, reference, &base);
    println!("{reference}: {}", st.line());
    println!(
        "  files {} (gone {}), lines we changed {} (still there {})",
        st.files, st.files_gone, st.markers, st.markers_left
    );
    0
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
    // A token from the keyring goes to glab in its own environment only.
    let mut token: Option<Secret> = None;
    if let Some(attrs) = cfg.gitlab.secret.get(host) {
        let timeout = Duration::from_secs(cfg.timeout_s.clamp(1, 30));
        match secret::lookup(&cfg.tools.secret_tool, attrs, timeout) {
            Lookup::Found(t) => token = Some(t),
            Lookup::Missing => {
                src.errors.push(format!(
                    "no token in the keyring ({})",
                    secret::describe(attrs)
                ));
                return src;
            }
            Lookup::Unavailable(why) => {
                src.errors.push(format!("no token: {why}"));
                return src;
            }
        }
    }
    let hand = Hand {
        env: token.iter().map(|t| ("GITLAB_TOKEN", t)).collect(),
        ..Hand::default()
    };
    let glab = |endpoint: String| -> Result<Value, String> {
        r.json_with(
            &cfg.tools.glab,
            &["api".into(), "--hostname".into(), host.into(), endpoint],
            &hand,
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
    let mut checked_stale = 0;
    let today = now_utc();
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
            // In conflict or long quiet: is the code it changed still there?
            if it.state == ItemState::Open
                && cfg.staleness.enabled
                && checked_stale < cfg.staleness.max_prs
                && !staleness_candidates(std::slice::from_ref(&it), &cfg.staleness, &today)
                    .is_empty()
            {
                checked_stale += 1;
                it.staleness = Some(
                    match glab(format!("projects/{pid}/merge_requests/{iid}/changes")) {
                        Ok(c) => {
                            let files: Vec<ChangedFile> = c["changes"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|x| ChangedFile {
                                    path: s(x, &["old_path"]),
                                    added: x["new_file"].as_bool() == Some(true),
                                    patch: s(x, &["diff"]),
                                })
                                .collect();
                            let base = it.base.clone();
                            let read = |path: &str| -> Result<Option<String>, String> {
                                let args = vec![
                                    "api".to_string(),
                                    "--hostname".into(),
                                    host.into(),
                                    format!(
                                        "projects/{pid}/repository/files/{}/raw?ref={}",
                                        enc(path),
                                        query_enc(&base)
                                    ),
                                ];
                                match run_once(&cfg.tools.glab, &args, r.timeout, &hand) {
                                    Ok(c) => Ok(Some(c)),
                                    Err(e) if not_found(&e) => Ok(None),
                                    Err(e) => Err(e),
                                }
                            };
                            judge_staleness(&files, &cfg.staleness, &it.base, &read)
                        }
                        Err(e) => Staleness::unclear(format!("its changes unreadable: {e}")),
                    },
                );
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

/// Bugs per search page, and at most how many pages.
pub const BUGZILLA_PER_PAGE: usize = 200;
pub const BUGZILLA_MAX_PAGES: usize = 10;
/// Bugs whose comments are asked in one call.
const BUGZILLA_COMMENT_BATCH: usize = 20;
const BUG_FIELDS: &str = "id,summary,status,resolution,last_change_time,creator";

/// A value in a curl config file (`--config -`): quoted, `\` and `"` escaped.
fn curl_quote(v: &str) -> String {
    let mut q = String::from("\"");
    for c in v.chars() {
        match c {
            '\\' => q.push_str("\\\\"),
            '"' => q.push_str("\\\""),
            '\n' | '\r' => {}
            c => q.push(c),
        }
    }
    q.push('"');
    q
}

/// Talks to one Bugzilla through curl. With a key, the key (and our login,
/// when a query needs it) go to curl on its stdin as a config file — a
/// header and the `api_key` parameter, as some front proxies drop the
/// header — never in its arguments.
struct Bz<'a> {
    cfg: &'a Config,
    r: &'a Runner,
    base: String,
    key: Option<Secret>,
    /// Our login: kept as a secret too, so no error or report shows it.
    login: Option<Secret>,
}

impl Bz<'_> {
    /// `path` holds the plain query; `private` are parameters that must not
    /// be seen in curl's arguments (our login).
    fn get(&self, path: &str, private: &[(&str, &Secret)]) -> Result<Value, String> {
        let mut args: Vec<String> = vec![
            "-sS".into(),
            "-f".into(),
            "--max-time".into(),
            self.cfg.timeout_s.to_string(),
        ];
        let mut hand = Hand::default();
        if self.key.is_some() || !private.is_empty() {
            let mut conf = String::new();
            if let Some(k) = &self.key {
                conf.push_str(&format!(
                    "header = {}\n",
                    curl_quote(&format!("X-BUGZILLA-API-KEY: {}", k.expose()))
                ));
                conf.push_str(&format!(
                    "data-urlencode = {}\n",
                    curl_quote(&format!("api_key={}", k.expose()))
                ));
                hand.hide.push(k);
            }
            for (name, v) in private {
                conf.push_str(&format!(
                    "data-urlencode = {}\n",
                    curl_quote(&format!("{name}={}", v.expose()))
                ));
                hand.hide.push(v);
            }
            hand.input = Some(conf);
            args.extend(["--get".into(), "--config".into(), "-".into()]);
        }
        if let Some(l) = &self.login {
            hand.hide.push(l);
        }
        args.push(format!("{}/{path}", self.base));
        let v = self.r.json_with(&self.cfg.tools.curl, &args, &hand)?;
        // Bugzilla answers some errors with 200 and an error object.
        if v["error"].as_bool() == Some(true) {
            let msg = hand
                .hide
                .iter()
                .fold(s(&v, &["message"]), |m, sec| sec.redact(&m));
            return Err(format!("{path}: {msg}"));
        }
        Ok(v)
    }

    /// Our login: from the config, `/rest/whoami`, or a user search by the
    /// key's `user` attribute (exactly one match).
    fn find_login(&self, bz: &Bugzilla) -> Result<Secret, String> {
        if !bz.login.is_empty() {
            return Ok(Secret::new(bz.login.clone()));
        }
        if let Ok(v) = self.get("rest/whoami", &[]) {
            if let Some(n) = v["name"].as_str().filter(|n| !n.is_empty()) {
                return Ok(Secret::new(n));
            }
        }
        let user = bz
            .secret
            .as_ref()
            .and_then(|a| a.get("user"))
            .filter(|u| !u.is_empty());
        if let Some(u) = user {
            let v = self.get(
                &format!("rest/user?match={}&include_fields=name", query_enc(u)),
                &[],
            )?;
            let names: Vec<&str> = v["users"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x["name"].as_str())
                .collect();
            if let [one] = names.as_slice() {
                return Ok(Secret::new(*one));
            }
        }
        Err("cannot tell our login there: set `login` in [[bugzilla]], or a `user` attribute in its `secret`".into())
    }

    /// Every page of a bug search with our login.
    fn search(&self, query: &str, login: &Secret) -> Result<Vec<Value>, (Vec<Value>, String)> {
        let mut all = Vec::new();
        for page in 0..BUGZILLA_MAX_PAGES {
            let path = format!(
                "rest/bug?{query}&include_fields={BUG_FIELDS}&limit={BUGZILLA_PER_PAGE}&offset={}",
                page * BUGZILLA_PER_PAGE
            );
            let v = match self.get(&path, &[("email1", login)]) {
                Ok(v) => v,
                Err(e) => return Err((all, e)),
            };
            let bugs = v["bugs"].as_array().cloned().unwrap_or_default();
            let full = bugs.len() >= BUGZILLA_PER_PAGE;
            all.extend(bugs);
            if !full {
                return Ok(all);
            }
        }
        Err((
            all,
            format!("more than {BUGZILLA_MAX_PAGES} pages of {BUGZILLA_PER_PAGE} bugs; the rest is not read"),
        ))
    }
}

/// A query value with what a URL cannot hold as is percent-encoded.
fn query_enc(v: &str) -> String {
    v.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b => format!("%{b:02X}"),
        })
        .collect()
}

fn fetch_bugzilla(cfg: &Config, r: &Runner, state: &State, bz: &Bugzilla) -> Source {
    let host = bz_host(&bz.url);
    let prefix = format!("bugzilla:{host}#");
    let mut src = Source::new(&format!("Bugzilla {host}"), &prefix);
    let mut api = Bz {
        cfg,
        r,
        base: bz.url.trim_end_matches('/').to_string(),
        key: None,
        login: None,
    };
    if let Some(attrs) = &bz.secret {
        let timeout = Duration::from_secs(cfg.timeout_s.clamp(1, 30));
        match secret::lookup(&cfg.tools.secret_tool, attrs, timeout) {
            Lookup::Found(k) => api.key = Some(k),
            Lookup::Missing => src.notes.push(format!(
                "no key in the keyring ({}), reading anonymously",
                secret::describe(attrs)
            )),
            Lookup::Unavailable(why) => src
                .notes
                .push(format!("no key ({why}), reading anonymously")),
        }
    }
    // Bug JSON, and whether it was listed by hand.
    let mut raw: Vec<(Value, bool)> = Vec::new();
    if api.key.is_some() && bz.search {
        match api.find_login(bz) {
            Ok(login) => {
                api.login = Some(login.clone());
                let mine = "emailreporter1=1&emailcc1=1&emaillongdesc1=1&emailtype1=exact";
                match api.search(&format!("{mine}&resolution=---"), &login) {
                    Ok(b) => raw.extend(b.into_iter().map(|b| (b, false))),
                    Err((b, e)) => {
                        raw.extend(b.into_iter().map(|b| (b, false)));
                        src.errors.push(e);
                    }
                }
                if let Some(since) = state.since(&prefix) {
                    let q = format!("{mine}&last_change_time={}", query_enc(&since));
                    match api.search(&q, &login) {
                        Ok(b) => raw.extend(b.into_iter().map(|b| (b, false))),
                        Err((b, e)) => {
                            raw.extend(b.into_iter().map(|b| (b, false)));
                            src.errors.push(e);
                        }
                    }
                }
            }
            Err(e) => src.errors.push(e),
        }
    }
    let mut listed_read = false;
    if !bz.bugs.is_empty() {
        let ids: Vec<String> = bz.bugs.iter().map(u64::to_string).collect();
        match api.get(
            &format!("rest/bug?id={}&include_fields={BUG_FIELDS}", ids.join(",")),
            &[],
        ) {
            Ok(v) => {
                listed_read = true;
                raw.extend(
                    v["bugs"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|b| (b, true)),
                );
            }
            Err(e) => src.errors.push(e),
        }
    }
    let base = api.base.clone();
    let login = api.login.as_ref().map(|l| l.expose().to_string());
    let mut items: Vec<Item> = Vec::new();
    let mut by_id: BTreeMap<u64, usize> = BTreeMap::new();
    for (b, listed) in raw {
        let Some(id) = b["id"].as_u64() else {
            src.unreadable
                .push("a bug without an id in the answer".to_string());
            continue;
        };
        if let Some(&i) = by_id.get(&id) {
            items[i].explicit |= listed;
            continue;
        }
        let reference = format!("{host}#{id}");
        let mut it = Item::blank(format!("bugzilla:{reference}"), "bug", reference);
        it.explicit = listed;
        it.title = s(&b, &["summary"]);
        it.url = format!("{base}/show_bug.cgi?id={id}");
        it.author = s(&b, &["creator"]);
        if let Some(l) = &login {
            it.me_here.push(l.clone());
            // Found as a watcher (CC): older talk was not to us.
            it.quiet_first_look = !listed && it.author.to_lowercase() != l.to_lowercase();
        }
        it.updated_at = s(&b, &["last_change_time"]);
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
            it.resolution = s(&b, &["resolution"]);
            it.closed_at = it.updated_at.clone();
        }
        by_id.insert(id, items.len());
        items.push(it);
    }
    for id in bz
        .bugs
        .iter()
        .filter(|id| listed_read && !by_id.contains_key(id))
    {
        src.unreadable.push(format!(
            "bug {id}: not in the answer (no such bug, or not public)"
        ));
    }
    // Comments, a batch of bugs per call (`/rest/bug/N/comment?ids=…`).
    let ids: Vec<u64> = by_id.keys().copied().collect();
    for chunk in ids.chunks(BUGZILLA_COMMENT_BATCH) {
        let mut path = format!(
            "rest/bug/{}/comment?include_fields=count,creator,time,text",
            chunk[0]
        );
        for id in &chunk[1..] {
            path.push_str(&format!("&ids={id}"));
        }
        match api.get(&path, &[]) {
            Ok(c) => {
                for id in chunk {
                    let it = &mut items[by_id[id]];
                    let Some(list) = c["bugs"][id.to_string()]["comments"].as_array() else {
                        it.odd.push("its comments are not in the answer".into());
                        continue;
                    };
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
            }
            Err(e) => {
                for id in chunk {
                    items[by_id[id]]
                        .odd
                        .push(format!("its comments unreadable: {e}"));
                }
            }
        }
    }
    src.items = items;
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
    /// Worth knowing, not a failure ("no key, reading anonymously").
    pub notes: Vec<String>,
}

impl Source {
    fn new(name: &str, prefix: &str) -> Source {
        Source {
            name: name.into(),
            prefix: prefix.into(),
            items: Vec::new(),
            errors: Vec::new(),
            unreadable: Vec::new(),
            notes: Vec::new(),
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
    pub notes: Vec<String>,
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
            notes: src.notes,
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
        if let Some(st) = &e.item.staleness {
            l.push_str(&format!("\n    {}", st.line()));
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
                                mask(&h.who),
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
        for n in &s.notes {
            o.push_str(&format!("· {}: {n}\n", s.name));
        }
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
            rest.push(sc.spawn(move || fetch_bugzilla(cfg, r, state, bz)));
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

const USAGE: &str = "usage: brighella upstream-status [--config FILE] [--since-state FILE] [--json] [--all] [--no-save]\n       brighella upstream-status [--config FILE] --staleness OWNER/REPO#N";

pub fn main(args: &[String]) -> i32 {
    let mut config: Option<PathBuf> = None;
    let mut state_path = default_state();
    let (mut json, mut all, mut save) = (false, false, true);
    let mut one_pr: Option<String> = None;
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
            "--staleness" => match value() {
                Some(v) => one_pr = Some(v),
                None => {
                    eprintln!("upstream-status: --staleness needs OWNER/REPO#N\n{USAGE}");
                    return 2;
                }
            },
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
    if let Some(pr) = one_pr {
        return staleness_of_one(&cfg, &pr);
    }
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
                secret_tool: "/nonexistent/secret-tool".into(),
            };
            c.timeout_s = 5;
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
            text.contains("! Bugzilla bugs.winehq.org: ") && text.contains("no answer within 5 s"),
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
            &format!("for a; do last=$a; done\ncase \"$last\" in\n  */comment*) cat '{comments}' ;;\n  *) cat '{bugs}' ;;\nesac"),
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

    /// A Bugzilla behind a fake curl that writes down its arguments and, when
    /// it gets a config on stdin, that too.
    fn fake_bugzilla(f: &Fake) -> (String, PathBuf, PathBuf) {
        let args = f.dir.join("curl-args.txt");
        let stdin = f.dir.join("curl-stdin.txt");
        let open = f.file(
            "open.json",
            r#"{"bugs":[
              {"id":100,"summary":"Game crashes on start","status":"NEW","resolution":"","last_change_time":"2026-12-22T10:00:00Z","creator":"me@example.org"},
              {"id":101,"summary":"Watched bug","status":"NEW","resolution":"","last_change_time":"2026-12-21T10:00:00Z","creator":"other@example.org"}]}"#,
        );
        let listed = f.file(
            "listed.json",
            r#"{"bugs":[{"id":102,"summary":"Old crash","status":"RESOLVED","resolution":"FIXED","last_change_time":"2026-12-23T00:00:00Z","creator":"me@example.org"}]}"#,
        );
        let comments = f.file(
            "comments.json",
            r#"{"bugs":{
              "100":{"comments":[{"count":0,"creator":"me@example.org","time":"2026-12-01T00:00:00Z","text":"desc"},
                                 {"count":1,"creator":"me@example.org","time":"2026-12-20T00:00:00Z","text":"Still there"},
                                 {"count":2,"creator":"dev@winehq.org","time":"2026-12-22T00:00:00Z","text":"Please retest with wine-11.0"}]},
              "101":{"comments":[{"count":0,"creator":"other@example.org","time":"2026-12-01T00:00:00Z","text":"desc"},
                                 {"count":1,"creator":"third@example.org","time":"2026-12-21T00:00:00Z","text":"Same here"}]},
              "102":{"comments":[{"count":0,"creator":"me@example.org","time":"2026-12-01T00:00:00Z","text":"desc"}]}}}"#,
        );
        let curl = f.script(
            "curl",
            &format!(
                "printf '%s\\n' \"$@\" >> '{a}'\ncase \" $* \" in *' --config - '*) cat >> '{i}' ;; esac\nfor x; do last=$x; done\ncase \"$last\" in\n  */rest/whoami) echo '{{\"id\":7,\"name\":\"me@example.org\"}}' ;;\n  */comment*) cat '{comments}' ;;\n  *resolution=---*) cat '{open}' ;;\n  *rest/bug?id=*) cat '{listed}' ;;\n  *) echo '{{\"bugs\":[]}}' ;;\nesac",
                a = args.display(),
                i = stdin.display()
            ),
        );
        (curl, args, stdin)
    }

    const BZ_CONFIG: &str = "[github]\nenabled = false\n[[bugzilla]]\nurl = \"https://bugs.example\"\nbugs = [102]\nsecret = { service = \"bugs.example\" }\n";

    #[test]
    fn a_bugzilla_key_finds_our_bugs_and_is_never_shown() {
        let f = Fake::new("bz-key");
        let (curl, args, stdin) = fake_bugzilla(&f);
        let st = f.script(
            "secret-tool",
            "[ \"$*\" = 'lookup service bugs.example' ] && printf 'SEKRET-123' && exit 0\nexit 1",
        );
        let mut cfg = f.config("false", "false", &curl, BZ_CONFIG);
        cfg.tools.secret_tool = st;
        let (r, _, text) = run(&cfg, &State::default());
        assert_eq!(
            group_of(&r, "bugs.example#100"),
            Some(Group::Human),
            "{text}"
        );
        assert_eq!(
            group_of(&r, "bugs.example#101"),
            Some(Group::Unchanged),
            "a watched bug's old talk is not an answer to us: {text}"
        );
        assert_eq!(
            group_of(&r, "bugs.example#102"),
            Some(Group::Done),
            "{text}"
        );
        assert!(
            text.contains("dev@… 2026-12-22: «Please retest with wine-11.0»"),
            "{text}"
        );
        let argv = std::fs::read_to_string(&args).unwrap();
        let input = std::fs::read_to_string(&stdin).unwrap();
        assert!(
            !argv.contains("SEKRET"),
            "the key in curl's arguments:\n{argv}"
        );
        assert!(
            !argv.contains("me@example.org"),
            "our login in curl's arguments:\n{argv}"
        );
        assert!(
            input.contains("header = \"X-BUGZILLA-API-KEY: SEKRET-123\""),
            "{input}"
        );
        assert!(
            input.contains("data-urlencode = \"api_key=SEKRET-123\""),
            "{input}"
        );
        assert!(
            input.contains("data-urlencode = \"email1=me@example.org\""),
            "{input}"
        );
        let json = serde_json::to_string(&r).unwrap();
        for out in [&text, &json] {
            assert!(!out.contains("SEKRET"), "the key in the report:\n{out}");
            assert!(
                !out.contains("me@example.org"),
                "our login in the report:\n{out}"
            );
        }
    }

    #[test]
    fn no_key_in_the_keyring_reads_anonymously() {
        let f = Fake::new("bz-nokey");
        let (curl, args, _) = fake_bugzilla(&f);
        let st = f.script("secret-tool", "exit 1");
        let mut cfg = f.config("false", "false", &curl, BZ_CONFIG);
        cfg.tools.secret_tool = st;
        let (r, _, text) = run(&cfg, &State::default());
        assert!(
            text.contains("· Bugzilla bugs.example: no key in the keyring (service=bugs.example), reading anonymously"),
            "{text}"
        );
        assert_eq!(
            group_of(&r, "bugs.example#102"),
            Some(Group::Done),
            "{text}"
        );
        assert_eq!(
            group_of(&r, "bugs.example#100"),
            None,
            "no search without a key"
        );
        assert!(!std::fs::read_to_string(&args).unwrap().contains("--config"));
        assert!(!text.contains("! "), "{text}");
        // No secret-tool at all: the same, with the reason.
        cfg.tools.secret_tool = "/nonexistent/secret-tool".into();
        let (_, _, text) = run(&cfg, &State::default());
        assert!(
            text.contains("not installed), reading anonymously"),
            "{text}"
        );
    }

    #[test]
    fn a_gitlab_token_goes_to_glab_in_its_environment_only() {
        let f = Fake::new("gl-key");
        let tok = f.dir.join("token.txt");
        let args = f.dir.join("glab-args.txt");
        let glab = f.script(
            "glab",
            &format!(
                "printf '%s' \"$GITLAB_TOKEN\" > '{}'\nprintf '%s\\n' \"$@\" >> '{}'\necho '[]'",
                tok.display(),
                args.display()
            ),
        );
        let st = f.script(
            "secret-tool",
            "[ \"$*\" = 'lookup service gitlab.example' ] && printf 'GLTOKEN-9' && exit 0\nexit 1",
        );
        let toml = "[github]\nenabled = false\n[gitlab]\nhosts = [\"gitlab.example\"]\n[gitlab.secret.\"gitlab.example\"]\nservice = \"gitlab.example\"\n";
        let mut cfg = f.config("false", &glab, "false", toml);
        cfg.tools.secret_tool = st.clone();
        let (_, _, text) = run(&cfg, &State::default());
        assert!(!text.contains("! "), "{text}");
        assert_eq!(std::fs::read_to_string(&tok).unwrap(), "GLTOKEN-9");
        assert!(!std::fs::read_to_string(&args).unwrap().contains("GLTOKEN"));
        assert!(std::env::var("GITLAB_TOKEN").map_or(true, |v| v != "GLTOKEN-9"));
        // The key is configured but the keyring has none: a source error.
        let toml = toml.replace("service = \"gitlab.example\"", "service = \"other\"");
        let mut cfg = f.config("false", &glab, "false", &toml);
        cfg.tools.secret_tool = st;
        let (_, _, text) = run(&cfg, &State::default());
        assert!(
            text.contains("! GitLab gitlab.example: no token in the keyring (service=other)"),
            "{text}"
        );
        assert!(!text.contains("GLTOKEN"));
    }

    fn changed(path: &str, added: bool, patch: &str) -> ChangedFile {
        ChangedFile {
            path: path.into(),
            added,
            patch: patch.into(),
        }
    }

    const ZIG_PATCH: &str = "@@ -10,3 +10,3 @@\n-    try out.print(translations._(\"package(s)\"), .{});\n+    try out.print(translations.n_(\"package\", \"packages\", n), .{n});\n }\n";

    fn reader(files: &[(&str, &str)]) -> impl Fn(&str) -> Result<Option<String>, String> {
        let map: BTreeMap<String, String> = files
            .iter()
            .map(|(p, c)| (p.to_string(), c.to_string()))
            .collect();
        move |p: &str| Ok(map.get(p).cloned())
    }

    #[test]
    fn markers_are_the_lines_we_changed_not_trivia() {
        let p = "--- a/x\n+++ b/x\n-}\n-#include <QMessageBox>\n-    QMessageBox::warning(this, tr(\"Error\"), msg);\n-    QMessageBox::warning(this, tr(\"Error\"), msg);\n-  a = b;\n+new\n";
        assert_eq!(
            markers(p, 12),
            vec!["QMessageBox::warning(this, tr(\"Error\"), msg);".to_string()]
        );
    }

    #[test]
    fn superseded_still_needed_and_partial() {
        let cfg = StalenessConfig::default();
        // As CachyOS/packageinstaller: rewritten, our files are gone.
        let files = vec![
            changed(
                "src/mainwindow.cpp",
                false,
                "-    QMessageBox::critical(this, tr(\"Error\"), text);\n",
            ),
            changed(
                "lang/packageinstaller_ru.ts",
                false,
                "-        <translation type=\"unfinished\"></translation>\n",
            ),
        ];
        let st = judge_staleness(&files, &cfg, "develop", &reader(&[]));
        assert_eq!((st.verdict, st.files, st.files_gone), ("superseded?", 2, 2));
        assert!(st
            .line()
            .starts_with("superseded? every file we changed (2) is gone from develop"));
        // As Shelly-ALPM: the line we fix is still there, indented otherwise.
        let files = vec![changed("src/plan.zig", false, ZIG_PATCH)];
        let now =
            "fn plan() void {\n        try out.print(translations._(\"package(s)\"),   .{});\n}\n";
        let st = judge_staleness(
            &files,
            &cfg,
            "development",
            &reader(&[("src/plan.zig", now)]),
        );
        assert_eq!(
            (st.verdict, st.markers, st.markers_left),
            ("still needed", 1, 1)
        );
        assert_eq!(
            st.line(),
            "still needed: 1 of 1 lines we change or edit next to are still in development: rebase"
        );
        // The file is there but the line is not: rewritten in place.
        let st = judge_staleness(
            &files,
            &cfg,
            "development",
            &reader(&[("src/plan.zig", "try out.print(fmt.packages(n));\n")]),
        );
        assert_eq!(st.verdict, "superseded?");
        // Partial: one file gone, the other still has our line.
        let both = vec![files[0].clone(), changed("src/old.zig", false, ZIG_PATCH)];
        let st = judge_staleness(
            &both,
            &cfg,
            "development",
            &reader(&[("src/plan.zig", now)]),
        );
        assert_eq!(st.verdict, "still needed");
        assert!(st.note.ends_with(", 1 of 2 files gone"), "{}", st.note);
        // Only new files: nothing to compare; an unreadable file: unclear.
        let st = judge_staleness(&[changed("new.rs", true, "+x")], &cfg, "main", &reader(&[]));
        assert_eq!(st.verdict, "unclear");
        let err = |_: &str| -> Result<Option<String>, String> { Err("HTTP 502".into()) };
        let st = judge_staleness(&files, &cfg, "main", &err);
        assert_eq!(st.verdict, "unclear");
        assert!(st.note.contains("HTTP 502"));
    }

    #[test]
    fn days_and_candidates() {
        assert_eq!(day_number("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(day_number("2026-12-25"), Some(20_812));
        let mut quiet = pr("o/r#1");
        quiet.updated_at = "2026-09-01T00:00:00Z".into();
        let mut fresh = pr("o/r#2");
        fresh.updated_at = "2026-12-20T00:00:00Z".into();
        let mut conflict = pr("o/r#3");
        conflict.conflict = Some("DIRTY".into());
        let items = vec![quiet, fresh, conflict];
        let c = staleness_candidates(&items, &StalenessConfig::default(), "2026-12-25T00:00:00Z");
        assert_eq!(c, vec![2, 0], "conflicts first, then the quiet one");
    }

    #[test]
    fn a_conflicting_github_pr_is_checked_against_its_base() {
        let f = Fake::new("stale-gh");
        let open = f.page("open.json", &[GH_PR_CONFLICT]);
        let files = f.file(
            "files.json",
            &serde_json::json!([
                {"filename": "src/plan.zig", "status": "modified", "patch": ZIG_PATCH},
                {"filename": "src/gone.cpp", "status": "modified", "patch": "-    a_long_enough_line_of_code();\n"},
                {"filename": "src/new.zig", "status": "added", "patch": "+x"}
            ])
            .to_string(),
        );
        let plan = f.file(
            "plan.zig",
            "    try out.print(translations._(\"package(s)\"), .{});\n",
        );
        let gh = f.script(
            "gh",
            &format!(
                "case \"$*\" in\n  'api user'*) echo me ;;\n  *is:open*) cat '{open}' ;;\n  *pulls/1524/files*) cat '{files}' ;;\n  *contents/src/plan.zig?ref=master*) cat '{plan}' ;;\n  *contents/*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;\n  *) exit 1 ;;\nesac"
            ),
        );
        let cfg = f.config(&gh, "false", "false", "");
        let (r, _, text) = run(&cfg, &State::default());
        let e = r
            .entries
            .iter()
            .find(|e| e.item.reference == "linuxdeepin/treeland#1524")
            .expect(&text);
        let st = e.item.staleness.as_ref().expect("checked");
        assert_eq!(
            (st.verdict, st.files, st.files_gone),
            ("still needed", 2, 1),
            "{text}"
        );
        assert!(
            text.contains("still needed: 1 of 1 lines we change or edit next to are still in master, 1 of 2 files gone: rebase"),
            "{text}"
        );
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("\"verdict\":\"still needed\""), "{json}");
    }

    #[test]
    fn a_pr_that_only_adds_is_judged_by_its_place_and_its_lines() {
        let cfg = StalenessConfig::default();
        let patch = "@@ -138,4 +138,5 @@\n     QCoreApplication::setAttribute(Qt::AA_EnableHighDpiScaling);\n #endif\n+    QApplication::setAttribute(Qt::AA_DontUseNativeDialogs);\n     QApplication::setOrganizationName(\"cachyos\");\n";
        let files = vec![changed("src/main.cpp", false, patch)];
        // The place is there, our line is not: still needed.
        let old = "QCoreApplication::setAttribute(Qt::AA_EnableHighDpiScaling);\n#endif\nQApplication::setOrganizationName(\"cachyos\");\n";
        let st = judge_staleness(&files, &cfg, "develop", &reader(&[("src/main.cpp", old)]));
        assert_eq!(
            (st.verdict, st.markers, st.markers_left),
            ("still needed", 2, 2)
        );
        // The place is gone (main.cpp rewritten): superseded?
        let qml = "int main() { QQmlApplicationEngine engine; return app.exec(); }\n";
        let st = judge_staleness(&files, &cfg, "develop", &reader(&[("src/main.cpp", qml)]));
        assert_eq!(st.verdict, "superseded?");
        // Our line is already in (someone did it another way round): superseded?
        let done = format!("{old}QApplication::setAttribute(Qt::AA_DontUseNativeDialogs);\n");
        let st = judge_staleness(&files, &cfg, "develop", &reader(&[("src/main.cpp", &done)]));
        assert_eq!(st.verdict, "superseded?");
        assert!(st
            .note
            .starts_with("every line we add (1) is already in develop"));
    }

    #[test]
    fn a_quiet_superseded_pr_needs_a_look_not_unchanged() {
        let j = judge();
        let mut it = pr("o/r#20");
        it.staleness = Some(Staleness {
            verdict: "superseded?",
            files: 2,
            files_gone: 2,
            markers: 0,
            markers_left: 0,
            note: "every file we changed (2) is gone from main".into(),
        });
        let v = j.classify(&it, None, None).unwrap();
        assert_eq!(v.group, Group::Look);
        it.staleness.as_mut().unwrap().verdict = "still needed";
        assert_eq!(j.classify(&it, None, None).unwrap().group, Group::Unchanged);
    }
}
