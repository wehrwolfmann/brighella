//! `brighella inbox` — what people wait for from us in OUR repositories,
//! over all time, read from the issues and pull requests themselves, not from
//! notifications (a notification can be read by mistake or lost: that is how
//! a question in arlecchino#1 went unanswered for weeks).
//!
//! The repositories are every repository of the owner that is neither a fork
//! nor archived (the owner is the `gh` user, or `--owner`), or the `repos`
//! of `~/.config/brighella/inbox.toml`. Every open issue and pull request is
//! read with its comments, and for a pull request also its review comments
//! and reviews, page by page. Bots (type `Bot`, logins with `[bot]`, the
//! `bots` of the config) do not count as people; we are the `gh` user and the
//! `us` of the config. The groups:
//!
//! 1. **Waiting for our answer** — the last word of a person is not ours: how
//!    many days it has been waiting.
//! 2. **New contributors** — the author's first contribution to the
//!    repository (`author_association` `FIRST_TIME_CONTRIBUTOR`,
//!    `FIRST_TIMER`, or `NONE` on a pull request).
//! 3. **We promised and went quiet** — the last word is ours, it promises
//!    something (`will`, `I'll`, `after`, `once`, `soon`, `посмотрю`,
//!    `сделаю`, …) and nothing happened for `quiet_days` (7) or more: check.
//! 4. **People's pull requests that need help** — red CI (or CI waiting for
//!    our approval to run), a conflict with the base, or a merge state GitHub
//!    has not computed yet (unknown is never taken for clean).
//! 5. **The rest** of what is open, one line with counts.
//!
//! An item can be in more than one group. A repository that cannot be read
//! is named, the others still report, and the report is INCOMPLETE (exit 1);
//! its last line counts everything that was checked. Reading only: nothing
//! is written anywhere.

use crate::gh::{gist, is_bot_login, now_secs, short, ts, Gh};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

const PER_PAGE: usize = 100;
const MAX_PAGES: usize = 30;
const QUIET_DAYS: u64 = 7;
const WORD_CHARS: usize = 120;

/// Words that promise something to come. Matched as whole words of a
/// comment without its quoted lines, case and apostrophes ignored.
const PROMISES: &[&str] = &[
    "will",
    "i'll",
    "we'll",
    "after",
    "once",
    "soon",
    "later",
    "tomorrow",
    "посмотрю",
    "сделаю",
    "проверю",
    "исправлю",
    "отвечу",
    "позже",
    "завтра",
    "после",
    "скоро",
];

/// `~/.config/brighella/inbox.toml`, every key optional.
#[derive(Deserialize, Default, Debug)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Whose repositories (default: the `gh` user).
    #[serde(default)]
    pub owner: Option<String>,
    /// `OWNER/REPO`s instead of the owner's list.
    #[serde(default)]
    pub repos: Vec<String>,
    /// More logins that are bots.
    #[serde(default)]
    pub bots: Vec<String>,
    /// More logins that are us (besides the `gh` user).
    #[serde(default)]
    pub us: Vec<String>,
    /// Silence after our promise before it is shown (days).
    #[serde(default)]
    pub quiet_days: Option<u64>,
}

/// Who is who: us and the bots.
pub struct People {
    us: Vec<String>,
    bots: Vec<String>,
}

impl People {
    pub fn new(us: &[String], bots: &[String]) -> People {
        let low = |v: &[String]| v.iter().map(|s| s.to_lowercase()).collect();
        People {
            us: low(us),
            bots: low(bots),
        }
    }

    pub fn is_us(&self, login: &str) -> bool {
        self.us.contains(&login.to_lowercase())
    }

    /// A GitHub user object of a bot.
    pub fn is_bot(&self, user: &Value) -> bool {
        let login = user["login"].as_str().unwrap_or("");
        user["type"].as_str() == Some("Bot")
            || is_bot_login(login)
            || self.bots.contains(&login.to_lowercase())
    }
}

/// How the reading goes: page sizes, the silence after a promise, now.
pub struct Opts {
    pub per_page: usize,
    pub max_pages: usize,
    pub quiet_days: u64,
    pub now: u64,
    /// Reads of a PR whose `mergeable` is still null (GitHub computes it in
    /// the background after the first read), and the pause between them.
    pub merge_tries: usize,
    pub merge_wait: Duration,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts {
            per_page: PER_PAGE,
            max_pages: MAX_PAGES,
            quiet_days: QUIET_DAYS,
            now: now_secs(),
            merge_tries: 3,
            merge_wait: Duration::from_secs(2),
        }
    }
}

/// One word of a person in an issue or a pull request.
#[derive(Serialize, Clone, Debug)]
pub struct Word {
    pub who: String,
    pub at: String,
    /// opened, comment, review-comment, review.
    pub kind: &'static str,
    pub text: String,
    #[serde(skip)]
    pub body: String,
}

/// Whether the last word is ours, why an item needs help, and so on.
#[derive(Serialize, Clone, Debug, Default)]
pub struct Item {
    pub repo: String,
    pub number: u64,
    /// issue or pr.
    pub kind: &'static str,
    pub title: String,
    pub author: String,
    pub association: String,
    pub url: String,
    pub by_bot: bool,
    pub by_us: bool,
    /// The author's first contribution to the repository.
    pub newcomer: bool,
    /// The last word of a person is not ours.
    pub waiting: bool,
    /// Days since the last word of a person.
    pub days: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<Word>,
    /// Our last word promises something and the silence is long.
    pub promised: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub promise_word: String,
    /// Why a person's pull request needs help: red CI, a conflict.
    pub help: Vec<String>,
}

impl Item {
    /// In none of the groups shown one by one.
    pub fn is_rest(&self) -> bool {
        !self.waiting && !self.newcomer && !self.promised && self.help.is_empty()
    }
}

// ---------------------------------------------------------------- deciding

/// `YYYY-MM-DDTHH:MM:SS…` as seconds since 1970 (Howard Hinnant's
/// days_from_civil).
pub fn secs_of(s: &str) -> Option<u64> {
    let b = ts(s);
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| b.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (hh, mm, ss) = (n(11..13)?, n(14..16)?, n(17..19)?);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()
}

fn days_since(at: &str, now: u64) -> u64 {
    secs_of(at)
        .map(|t| now.saturating_sub(t) / 86_400)
        .unwrap_or(0)
}

/// The first promise word of a comment (its quoted lines left out).
pub fn promise_in(body: &str) -> Option<&'static str> {
    let text = gist(body, 4000).to_lowercase().replace('’', "'");
    text.split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .find_map(|w| PROMISES.iter().find(|p| **p == w).copied())
}

/// The words of people in one item, oldest first: its opening, its comments,
/// and for a pull request its review comments and reviews. Bots are left out.
pub fn words_of(
    issue: &Value,
    comments: &[Value],
    review_comments: &[Value],
    reviews: &[Value],
    people: &People,
) -> Vec<Word> {
    let mut out = Vec::new();
    let mut add = |v: &Value, at_key: &str, kind: &'static str| {
        let user = &v["user"];
        if people.is_bot(user) {
            return;
        }
        let at = v[at_key].as_str().unwrap_or("");
        if at.is_empty() {
            return;
        }
        let body = v["body"].as_str().unwrap_or("").to_string();
        out.push(Word {
            who: user["login"].as_str().unwrap_or("").to_string(),
            at: at.to_string(),
            kind,
            text: gist(&body, WORD_CHARS),
            body,
        });
    };
    add(issue, "created_at", "opened");
    for c in comments {
        add(c, "created_at", "comment");
    }
    for c in review_comments {
        add(c, "created_at", "review-comment");
    }
    for r in reviews
        .iter()
        .filter(|r| r["state"].as_str() != Some("PENDING"))
    {
        add(r, "submitted_at", "review");
    }
    // Stable: the opening stays first among words of the same second.
    out.sort_by(|a, b| ts(&a.at).cmp(ts(&b.at)));
    out
}

/// An item from its issue object and the words in it; `ours` tells our words.
pub fn classify_with(
    repo: &str,
    issue: &Value,
    words: Vec<Word>,
    people: &People,
    o: &Opts,
    ours: &dyn Fn(&Word) -> bool,
) -> Item {
    let user = &issue["user"];
    let author = user["login"].as_str().unwrap_or("").to_string();
    let kind = if issue["pull_request"].is_object() {
        "pr"
    } else {
        "issue"
    };
    let association = issue["author_association"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let by_bot = people.is_bot(user);
    let by_us = people.is_us(&author);
    let first = match association.as_str() {
        "FIRST_TIME_CONTRIBUTOR" | "FIRST_TIMER" => true,
        "NONE" => kind == "pr",
        _ => false,
    };
    let mut it = Item {
        repo: repo.to_string(),
        number: issue["number"].as_u64().unwrap_or(0),
        kind,
        title: issue["title"].as_str().unwrap_or("").to_string(),
        newcomer: first && !by_bot && !by_us,
        author,
        association,
        url: issue["html_url"].as_str().unwrap_or("").to_string(),
        by_bot,
        by_us,
        ..Item::default()
    };
    if by_bot {
        return it;
    }
    if let Some(last) = words.last() {
        it.days = days_since(&last.at, o.now);
        if !ours(last) {
            it.waiting = true;
        } else if last.kind != "opened" {
            // Our own opening is no promise to anyone; our answer can be.
            if let Some(p) = promise_in(&last.body) {
                if it.days >= o.quiet_days {
                    it.promised = true;
                    it.promise_word = p.to_string();
                }
            }
        }
        it.last = Some(last.clone());
    }
    it
}

pub fn classify(repo: &str, issue: &Value, words: Vec<Word>, people: &People, o: &Opts) -> Item {
    classify_with(repo, issue, words, people, o, &|w: &Word| {
        people.is_us(&w.who)
    })
}

/// Why a pull request needs help, from its own object (`mergeable`), its
/// head's check runs and its combined status.
pub fn help_of(pull: &Value, checks: &Value, status: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut red = Vec::new();
    let mut approval = false;
    let mut running = Vec::new();
    for c in checks["check_runs"].as_array().into_iter().flatten() {
        let name = c["name"].as_str().unwrap_or("?");
        // A run not finished yet has no conclusion: it is still going, not green.
        if matches!(
            c["status"].as_str(),
            Some("queued" | "in_progress" | "waiting" | "requested" | "pending")
        ) {
            running.push(name.to_string());
            continue;
        }
        match c["conclusion"].as_str() {
            Some("failure" | "timed_out" | "cancelled" | "startup_failure") => {
                red.push(name.to_string())
            }
            Some("action_required") => approval = true,
            _ => {}
        }
    }
    let mut named = false;
    for s in status["statuses"].as_array().into_iter().flatten() {
        if matches!(s["state"].as_str(), Some("failure" | "error")) {
            red.push(s["context"].as_str().unwrap_or("?").to_string());
            named = true;
        }
    }
    // The combined state covers every status of the commit, read or not.
    let combined = status["state"].as_str();
    if matches!(combined, Some("failure" | "error")) && !named {
        red.push(format!("the combined status ({})", combined.unwrap_or("")));
    }
    // GitHub says `pending` for a commit with no statuses at all, too.
    let any = status["total_count"].as_u64().unwrap_or(0) > 0
        || status["statuses"].as_array().is_some_and(|a| !a.is_empty());
    let pending = combined == Some("pending") && any;
    red.sort();
    red.dedup();
    if !red.is_empty() {
        out.push(format!("CI red: {}", red.join(", ")));
    }
    running.sort();
    running.dedup();
    if pending {
        running.push("status pending".to_string());
    }
    if !running.is_empty() && red.is_empty() {
        out.push(format!("CI still running ({})", running.join(", ")));
    }
    if approval {
        out.push("CI waits for our approval to run".to_string());
    }
    if pull["mergeable"].as_bool() == Some(false)
        || pull["mergeable_state"].as_str() == Some("dirty")
    {
        out.push("conflict with the base".to_string());
    } else if pull["mergeable"].is_null() || pull["mergeable_state"].as_str() == Some("unknown") {
        // GitHub computes it in the background: unknown is no clean bill.
        out.push("merge state unknown (GitHub is still computing it): check".to_string());
    }
    out
}

// ---------------------------------------------------------------- reading

#[derive(Serialize, Debug, Default)]
pub struct Checked {
    pub repos: usize,
    pub failed: usize,
    pub issues: usize,
    pub prs: usize,
    /// Comments, review comments and reviews read.
    pub words: usize,
}

#[derive(Serialize, Debug, Default)]
pub struct Report {
    pub repos: Vec<String>,
    pub complete: bool,
    pub errors: Vec<String>,
    pub quiet_days: u64,
    pub items: Vec<Item>,
    pub checked: Checked,
}

/// The owner's repositories that are neither forks nor archived. `me`'s own
/// list includes the private ones.
pub fn list_repos(g: &Gh, owner: &str, me: &str, o: &Opts) -> (Vec<String>, Option<String>) {
    let path = if owner.eq_ignore_ascii_case(me) {
        "user/repos?affiliation=owner".to_string()
    } else {
        format!("users/{owner}/repos?type=owner")
    };
    let (got, err) = match g.api_pages(&path, o.per_page, o.max_pages) {
        Ok(v) => (v, None),
        Err(c) => (
            c.got,
            Some(format!("the repositories of {owner}: {}", c.error)),
        ),
    };
    let mut repos: Vec<String> = got
        .iter()
        .filter(|r| {
            r["fork"].as_bool() != Some(true)
                && r["archived"].as_bool() != Some(true)
                && r["disabled"].as_bool() != Some(true)
        })
        .filter_map(|r| r["full_name"].as_str().map(str::to_string))
        .collect();
    repos.sort();
    (repos, err)
}

/// Every page of `path`; a cut list is an error of the repository.
fn pages(g: &Gh, path: &str, o: &Opts) -> Result<Vec<Value>, String> {
    g.api_pages(path, o.per_page, o.max_pages)
        .map_err(|c| c.error)
}

/// Every item of a paged list that GitHub answers as an object (`key` and
/// `total_count`: the check runs and the combined status of a commit), page
/// by page; the other fields are those of page 1 (the combined `state`). A
/// page that fails, or more pages than allowed, is an error: CI cut half-way
/// is unknown, never green.
fn paged_object(g: &Gh, path: &str, key: &str, o: &Opts) -> Result<Value, String> {
    let mut first: Option<Value> = None;
    let mut got: Vec<Value> = Vec::new();
    for page in 1..=o.max_pages {
        let v = g.api(&format!("{path}?per_page={}&page={page}", o.per_page))?;
        let Some(items) = v[key].as_array() else {
            return Err(format!("{path}: no {key}: {}", short(&v.to_string(), 120)));
        };
        got.extend(items.iter().cloned());
        let n = items.len();
        let all = v["total_count"]
            .as_u64()
            .is_some_and(|t| got.len() as u64 >= t);
        let first = first.get_or_insert(v);
        if n < o.per_page || all {
            first[key] = Value::Array(got);
            return Ok(first.take());
        }
    }
    Err(format!(
        "{path}: more than {} pages of {}; the rest is not read",
        o.max_pages, o.per_page
    ))
}

/// A PR object read again (up to `tries` reads) while its `mergeable` is
/// null: GitHub starts computing it on the first read. Still null after the
/// last read — `help_of` says "unknown", never clean.
fn settled_pull(
    mut read: impl FnMut() -> Result<Value, String>,
    tries: usize,
    wait: Duration,
) -> Result<Value, String> {
    let mut pull = read()?;
    for _ in 1..tries {
        if !pull["mergeable"].is_null() {
            break;
        }
        std::thread::sleep(wait);
        pull = read()?;
    }
    Ok(pull)
}

/// The items of one repository; an error means the repository could not be
/// read whole (what was read is not reported as its whole).
fn read_repo(
    g: &Gh,
    repo: &str,
    people: &People,
    o: &Opts,
    checked: &mut Checked,
) -> Result<Vec<Item>, String> {
    let open = pages(g, &format!("repos/{repo}/issues?state=open"), o)?;
    let mut items = Vec::new();
    for issue in &open {
        let n = issue["number"].as_u64().unwrap_or(0);
        let pr = issue["pull_request"].is_object();
        if pr {
            checked.prs += 1;
        } else {
            checked.issues += 1;
        }
        if people.is_bot(&issue["user"]) {
            items.push(classify(repo, issue, Vec::new(), people, o));
            continue;
        }
        let comments = if issue["comments"].as_u64() == Some(0) {
            Vec::new()
        } else {
            pages(g, &format!("repos/{repo}/issues/{n}/comments"), o)
                .map_err(|e| format!("#{n} comments: {e}"))?
        };
        let (review_comments, reviews) = if pr {
            (
                pages(g, &format!("repos/{repo}/pulls/{n}/comments"), o)
                    .map_err(|e| format!("#{n} review comments: {e}"))?,
                pages(g, &format!("repos/{repo}/pulls/{n}/reviews"), o)
                    .map_err(|e| format!("#{n} reviews: {e}"))?,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        checked.words += comments.len() + review_comments.len() + reviews.len();
        let words = words_of(issue, &comments, &review_comments, &reviews, people);
        let mut it = classify(repo, issue, words, people, o);
        if pr && !it.by_us {
            let path = format!("repos/{repo}/pulls/{n}");
            let pull = settled_pull(|| g.api(&path), o.merge_tries, o.merge_wait)
                .map_err(|e| format!("#{n}: {e}"))?;
            let sha = pull["head"]["sha"].as_str().unwrap_or("");
            let commit = format!("repos/{repo}/commits/{sha}");
            let checks = paged_object(g, &format!("{commit}/check-runs"), "check_runs", o)
                .map_err(|e| format!("#{n} checks: {e}"))?;
            let status = paged_object(g, &format!("{commit}/status"), "statuses", o)
                .map_err(|e| format!("#{n} status: {e}"))?;
            it.help = help_of(&pull, &checks, &status);
        }
        items.push(it);
    }
    Ok(items)
}

/// Reads every repository; one that fails is named and the rest go on.
pub fn collect(g: &Gh, repos: &[String], people: &People, o: &Opts) -> Report {
    let mut r = Report {
        repos: repos.to_vec(),
        quiet_days: o.quiet_days,
        ..Report::default()
    };
    for repo in repos {
        r.checked.repos += 1;
        let mut part = Checked::default();
        match read_repo(g, repo, people, o, &mut part) {
            Ok(items) => {
                r.items.extend(items);
                r.checked.issues += part.issues;
                r.checked.prs += part.prs;
                r.checked.words += part.words;
            }
            Err(e) => {
                r.checked.failed += 1;
                r.errors.push(format!("{repo}: {e}"));
            }
        }
    }
    r.complete = r.errors.is_empty();
    r
}

// ---------------------------------------------------------------- text

fn line_of(it: &Item) -> String {
    format!(
        "  {}#{} [{}] {} — {}",
        it.repo,
        it.number,
        it.kind,
        short(&it.title, 70),
        it.author
    )
}

fn last_of(it: &Item) -> String {
    match &it.last {
        Some(w) if w.text.is_empty() => format!("{} ({})", w.who, w.kind),
        Some(w) => format!("{} ({}): «{}»", w.who, w.kind, w.text),
        None => String::new(),
    }
}

pub fn render_text(r: &Report) -> String {
    let mut o = format!("inbox: {} repositories\n", r.repos.len());
    let group = |o: &mut String, title: &str, items: Vec<&Item>, more: &dyn Fn(&Item) -> String| {
        if items.is_empty() {
            return;
        }
        o.push_str(&format!("{title} ({}):\n", items.len()));
        for it in items {
            o.push_str(&line_of(it));
            o.push('\n');
            let m = more(it);
            if !m.is_empty() {
                o.push_str(&format!("      {m}\n"));
            }
            o.push_str(&format!("      {}\n", it.url));
        }
    };
    let mut waiting: Vec<&Item> = r.items.iter().filter(|i| i.waiting).collect();
    waiting.sort_by_key(|a| std::cmp::Reverse(a.days));
    group(&mut o, "Waiting for our answer", waiting, &|it| {
        format!("{} days; last: {}", it.days, last_of(it))
    });
    group(
        &mut o,
        "New contributors",
        r.items.iter().filter(|i| i.newcomer).collect(),
        &|it| format!("first contribution ({})", it.association),
    );
    group(
        &mut o,
        "We promised and went quiet — check",
        r.items.iter().filter(|i| i.promised).collect(),
        &|it| {
            format!(
                "our last word {} days ago, «{}»: {}",
                it.days,
                it.promise_word,
                last_of(it)
            )
        },
    );
    group(
        &mut o,
        "People's pull requests that need help",
        r.items.iter().filter(|i| !i.help.is_empty()).collect(),
        &|it| it.help.join("; "),
    );
    let rest: Vec<&Item> = r.items.iter().filter(|i| i.is_rest()).collect();
    let bots = rest.iter().filter(|i| i.by_bot).count();
    let ours = rest.iter().filter(|i| i.by_us).count();
    let answered = rest.len() - bots - ours;
    o.push_str(&format!(
        "The rest open: {} ({answered} of people answered by us last, {ours} ours, {bots} of bots)\n",
        rest.len()
    ));
    if !r.complete {
        o.push_str(
            "INCOMPLETE — not everything could be read (what is missing is not «nothing»):\n",
        );
        for e in &r.errors {
            o.push_str(&format!("  ! {e}\n"));
        }
    }
    let c = &r.checked;
    o.push_str(&format!(
        "checked: {} repositories ({} failed), {} open issues, {} open PRs, {} comments and reviews\n",
        c.repos, c.failed, c.issues, c.prs, c.words
    ));
    o
}

// ---------------------------------------------------------------- main

const USAGE: &str =
    "usage: brighella inbox [--owner LOGIN] [--repo OWNER/REPO]… [--config FILE] [--quiet-days N] [--json] [--gh PATH]";

fn default_config() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_default()
        .join("brighella/inbox.toml")
}

pub fn main(args: &[String]) -> i32 {
    let mut owner = None;
    let mut repos = Vec::new();
    let mut config_path = None;
    let mut quiet = None;
    let mut json = false;
    let mut gh_prog = "gh".to_string();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--owner" | "--repo" | "--config" | "--quiet-days" | "--gh" => {
                let Some(v) = it.next() else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                match a.as_str() {
                    "--owner" => owner = Some(v.clone()),
                    "--repo" if !v.contains('/') => {
                        eprintln!("brighella inbox: --repo {v}: not OWNER/REPO");
                        return 2;
                    }
                    "--repo" => repos.push(v.clone()),
                    "--config" => config_path = Some(PathBuf::from(v)),
                    "--quiet-days" => match v.parse::<u64>() {
                        Ok(n) => quiet = Some(n),
                        Err(_) => {
                            eprintln!("brighella inbox: --quiet-days {v}: not a number");
                            return 2;
                        }
                    },
                    _ => gh_prog = v.clone(),
                }
            }
            "--json" => json = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("brighella inbox: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    let explicit = config_path.is_some();
    let path = config_path.unwrap_or_else(default_config);
    let config: Config = match std::fs::read_to_string(&path) {
        Ok(t) => match toml::from_str(&t) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("brighella inbox: {}: {e}", path.display());
                return 2;
            }
        },
        Err(e) if explicit || e.kind() != std::io::ErrorKind::NotFound => {
            eprintln!("brighella inbox: {}: {e}", path.display());
            return 2;
        }
        Err(_) => Config::default(),
    };
    let g = Gh::new(&gh_prog);
    let me = match g.login() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("brighella inbox: who are we? {e}");
            return 1;
        }
    };
    let o = Opts {
        quiet_days: quiet.or(config.quiet_days).unwrap_or(QUIET_DAYS),
        ..Opts::default()
    };
    let mut us = vec![me.clone()];
    us.extend(config.us.iter().cloned());
    let people = People::new(&us, &config.bots);
    let mut list_error = None;
    if repos.is_empty() {
        repos = config.repos.clone();
    }
    if repos.is_empty() {
        let owner = owner.or(config.owner.clone()).unwrap_or_else(|| me.clone());
        let (got, err) = list_repos(&g, &owner, &me, &o);
        repos = got;
        list_error = err;
    }
    let mut r = collect(&g, &repos, &people, &o);
    if let Some(e) = list_error {
        r.errors.insert(0, e);
        r.complete = false;
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
    } else {
        print!("{}", render_text(&r));
    }
    if r.complete {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gh::utc;
    use serde_json::json;
    use std::time::Duration;

    const ME: &str = "wehrwolfmann";
    /// 2026-12-25T12:00:00Z.
    const NOW: u64 = 1_798_200_000;

    fn people() -> People {
        People::new(&[ME.to_string()], &["ci-helper".to_string()])
    }

    fn opts() -> Opts {
        Opts {
            per_page: 2,
            max_pages: 10,
            quiet_days: 7,
            now: NOW,
            merge_tries: 2,
            merge_wait: Duration::ZERO,
        }
    }

    fn user(login: &str) -> Value {
        let t = if login.ends_with("[bot]") {
            "Bot"
        } else {
            "User"
        };
        json!({"login": login, "type": t})
    }

    fn issue(n: u64, who: &str, at: &str, comments: u64) -> Value {
        json!({"number": n, "title": format!("item {n}"), "user": user(who), "created_at": at,
               "author_association": if who == ME { "OWNER" } else { "CONTRIBUTOR" },
               "comments": comments, "body": "Please look",
               "html_url": format!("https://github.com/o/a/issues/{n}")})
    }

    fn pr(n: u64, who: &str, at: &str, assoc: &str) -> Value {
        let mut v = issue(n, who, at, 0);
        v["pull_request"] = json!({"url": "x"});
        v["author_association"] = json!(assoc);
        v
    }

    fn comment(who: &str, at: &str, body: &str) -> Value {
        json!({"user": user(who), "created_at": at, "body": body})
    }

    fn item(i: &Value, comments: &[Value]) -> Item {
        let p = people();
        classify("o/a", i, words_of(i, comments, &[], &[], &p), &p, &opts())
    }

    #[test]
    fn time_stamps_read_back() {
        assert_eq!(utc(NOW), "2026-12-25T12:00:00Z");
        for t in [0, 951_782_400, NOW, NOW + 86_399] {
            assert_eq!(secs_of(&utc(t)), Some(t));
        }
        assert_eq!(secs_of("2026-12-25T12:00:00.123Z"), Some(NOW));
        assert_eq!(secs_of("soon"), None);
    }

    #[test]
    fn a_question_after_our_answer_is_waiting_and_counts_days() {
        let i = issue(1, "alice", "2026-12-01T10:00:00Z", 2);
        let it = item(
            &i,
            &[
                comment(ME, "2026-12-02T10:00:00Z", "Thanks!"),
                comment("alice", "2026-12-20T11:00:00Z", "Any news?"),
            ],
        );
        assert!(it.waiting);
        assert_eq!(it.days, 5);
        assert_eq!(it.last.as_ref().unwrap().who, "alice");
        assert!(!it.is_rest());
    }

    /// The scenario every check of «our last word» must pass: alice asked, we
    /// answered last — not waiting; alice asked last — waiting.
    fn last_word_scenario(ours: &dyn Fn(&Word) -> bool) -> Result<(), String> {
        let p = people();
        let o = opts();
        let i = issue(30, "hourianto", "2026-12-10T10:00:00Z", 1);
        let answered = vec![comment(ME, "2026-12-11T10:00:00Z", "Done in 2.0.3, thanks")];
        let it = classify_with(
            "o/a",
            &i,
            words_of(&i, &answered, &[], &[], &p),
            &p,
            &o,
            ours,
        );
        if it.waiting || !it.is_rest() {
            return Err("our answer is the last word, yet the item waits".into());
        }
        let asked = vec![comment("hourianto", "2026-12-11T10:00:00Z", "How?")];
        let it = classify_with("o/a", &i, words_of(&i, &asked, &[], &[], &p), &p, &o, ours);
        if !it.waiting {
            return Err("a person's question is the last word, yet nothing waits".into());
        }
        Ok(())
    }

    #[test]
    fn our_last_word_is_not_waiting() {
        let p = people();
        last_word_scenario(&|w: &Word| p.is_us(&w.who)).unwrap();
    }

    #[test]
    fn the_last_word_check_can_fail() {
        // Spoiled recognition of «ours»: the scenario must notice.
        assert!(last_word_scenario(&|_: &Word| false).is_err());
        assert!(last_word_scenario(&|_: &Word| true).is_err());
        // Taking the first word instead of the last is caught as well.
        let p = people();
        let i = issue(30, "hourianto", "2026-12-10T10:00:00Z", 1);
        let words = words_of(
            &i,
            &[comment(ME, "2026-12-11T10:00:00Z", "Done")],
            &[],
            &[],
            &p,
        );
        let first_only: Vec<Word> = words.into_iter().take(1).collect();
        let it = classify("o/a", &i, first_only, &p, &opts());
        assert!(it.waiting, "with the answer lost the item would wait");
    }

    #[test]
    fn bots_are_not_people() {
        let i = issue(2, "alice", "2026-12-01T10:00:00Z", 2);
        let it = item(
            &i,
            &[
                comment(ME, "2026-12-02T10:00:00Z", "Looking"),
                comment(
                    "chatgpt-codex-connector[bot]",
                    "2026-12-20T10:00:00Z",
                    "Review",
                ),
                comment("ci-helper", "2026-12-21T10:00:00Z", "rebuild"),
            ],
        );
        assert!(!it.waiting, "a bot's word is nobody waiting");
        assert_eq!(it.last.unwrap().who, ME);
        let b = pr(3, "dependabot[bot]", "2026-12-01T10:00:00Z", "NONE");
        let it = item(&b, &[]);
        assert!(it.by_bot && !it.newcomer && !it.waiting && it.is_rest());
    }

    #[test]
    fn a_review_counts_as_our_word() {
        let p = people();
        let i = pr(4, "bob", "2026-12-20T10:00:00Z", "CONTRIBUTOR");
        let rc = vec![comment("bob", "2026-12-21T10:00:00Z", "fixed")];
        let reviews = vec![
            json!({"user": user(ME), "submitted_at": "2026-12-22T10:00:00Z", "state": "APPROVED", "body": ""}),
            json!({"user": user("bob"), "submitted_at": null, "state": "PENDING", "body": ""}),
        ];
        let it = classify("o/a", &i, words_of(&i, &[], &rc, &reviews, &p), &p, &opts());
        assert!(!it.waiting);
        assert_eq!(it.last.unwrap().kind, "review");
        let it = classify("o/a", &i, words_of(&i, &[], &rc, &[], &p), &p, &opts());
        assert!(it.waiting, "a review comment of a person waits");
    }

    #[test]
    fn newcomers_are_marked() {
        assert!(
            item(
                &pr(5, "carol", "2026-12-20T10:00:00Z", "FIRST_TIME_CONTRIBUTOR"),
                &[]
            )
            .newcomer
        );
        assert!(item(&pr(5, "carol", "2026-12-20T10:00:00Z", "NONE"), &[]).newcomer);
        assert!(!item(&pr(5, "carol", "2026-12-20T10:00:00Z", "CONTRIBUTOR"), &[]).newcomer);
        let mut i = issue(6, "dave", "2026-12-20T10:00:00Z", 0);
        i["author_association"] = json!("NONE");
        assert!(!item(&i, &[]).newcomer, "NONE on an issue is anyone");
        i["author_association"] = json!("FIRST_TIMER");
        assert!(item(&i, &[]).newcomer);
    }

    #[test]
    fn a_promise_and_silence() {
        let i = issue(7, "erin", "2026-12-01T10:00:00Z", 2);
        let ask = comment("erin", "2026-12-01T11:00:00Z", "Could you add X?");
        let old = |body: &str| comment(ME, "2026-12-10T10:00:00Z", body);
        let it = item(
            &i,
            &[ask.clone(), old("Sure, I’ll add it after the release")],
        );
        assert!(it.promised && !it.waiting);
        assert_eq!(it.promise_word, "i'll");
        let it = item(&i, &[ask.clone(), old("Посмотрю на выходных")]);
        assert_eq!(it.promise_word, "посмотрю");
        // No promise: answered.
        let it = item(&i, &[ask.clone(), old("Added in 2.0.4.")]);
        assert!(!it.promised && it.is_rest());
        // A quoted promise of someone else is not ours.
        let it = item(&i, &[ask.clone(), old("> I will test it\nThanks, merged.")]);
        assert!(!it.promised);
        // Too recent to be silence.
        let fresh = comment(ME, "2026-12-23T10:00:00Z", "Will do soon");
        let it = item(&i, &[ask.clone(), fresh]);
        assert!(!it.promised && it.is_rest());
        // Our own opening is no promise.
        let mine = issue(8, ME, "2026-11-01T10:00:00Z", 0);
        let mut mine = mine;
        mine["body"] = json!("I will port this after 2.1");
        let it = item(&mine, &[]);
        assert!(!it.promised && it.by_us && it.is_rest());
    }

    #[test]
    fn help_is_red_ci_approval_or_conflict() {
        let checks = json!({"check_runs": [
            {"name": "test", "conclusion": "failure"},
            {"name": "fmt", "conclusion": "success"},
            {"name": "lint", "conclusion": "action_required"}]});
        let status =
            json!({"state": "failure", "statuses": [{"context": "ci/old", "state": "error"}]});
        let h = help_of(&json!({"mergeable": false}), &checks, &status);
        assert_eq!(
            h,
            [
                "CI red: ci/old, test",
                "CI waits for our approval to run",
                "conflict with the base"
            ]
        );
        let green = json!({"check_runs": [{"name": "test", "conclusion": "success"}]});
        assert!(help_of(
            &json!({"mergeable": true}),
            &green,
            &json!({"statuses": []})
        )
        .is_empty());
        // The combined state is red even when the failed context was not read;
        // pending counts only when there are statuses at all.
        let ok = json!({"mergeable": true});
        let s = json!({"state": "failure", "total_count": 40, "statuses": []});
        assert_eq!(
            help_of(&ok, &green, &s),
            ["CI red: the combined status (failure)"]
        );
        let s = json!({"state": "pending", "total_count": 1, "statuses": [{"context": "ci", "state": "pending"}]});
        assert_eq!(
            help_of(&ok, &green, &s),
            ["CI still running (status pending)"]
        );
        let s = json!({"state": "pending", "total_count": 0, "statuses": []});
        assert!(help_of(&ok, &green, &s).is_empty());
        // GitHub still computing mergeability is no clean bill.
        let unknown = ["merge state unknown (GitHub is still computing it): check"];
        assert_eq!(
            help_of(&json!({"mergeable": null}), &green, &json!({})),
            unknown
        );
        let state = json!({"mergeable": true, "mergeable_state": "unknown"});
        assert_eq!(help_of(&state, &green, &json!({})), unknown);
    }

    /// Codex on #59: `mergeable: null` is read again; a conflict GitHub
    /// computes meanwhile is reported, and a state still null stays unknown.
    #[test]
    fn a_null_merge_state_is_read_again() {
        let mut answers = vec![json!({"mergeable": null}), json!({"mergeable": false})].into_iter();
        let mut reads = 0;
        let pull = settled_pull(
            || {
                reads += 1;
                Ok(answers.next().unwrap())
            },
            3,
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(reads, 2);
        assert_eq!(pull["mergeable"], json!(false));
        let mut reads = 0;
        let pull = settled_pull(
            || {
                reads += 1;
                Ok(json!({"mergeable": null}))
            },
            3,
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(reads, 3);
        let green = json!({"check_runs": []});
        assert_eq!(
            help_of(&pull, &green, &json!({})),
            ["merge state unknown (GitHub is still computing it): check"]
        );
        // a settled answer is not read twice
        let mut reads = 0;
        settled_pull(
            || {
                reads += 1;
                Ok(json!({"mergeable": true}))
            },
            3,
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(reads, 1);
    }

    /// Codex on #59: Actions runs that are queued or in progress have no
    /// conclusion yet; they are CI still running, not a clean bill.
    #[test]
    fn queued_and_running_check_runs_wait() {
        let ok = json!({"mergeable": true});
        let checks = json!({"check_runs": [
            {"name": "test", "status": "in_progress", "conclusion": null},
            {"name": "fmt", "status": "completed", "conclusion": "success"},
            {"name": "clippy", "status": "queued", "conclusion": null}]});
        assert_eq!(
            help_of(&ok, &checks, &json!({"state": "success", "statuses": []})),
            ["CI still running (clippy, test)"]
        );
        let s = json!({"state": "pending", "total_count": 1, "statuses": [{"context": "ci", "state": "pending"}]});
        assert_eq!(
            help_of(&ok, &checks, &s),
            ["CI still running (clippy, test, status pending)"]
        );
        // a red run outweighs the ones still going
        let mixed = json!({"check_runs": [
            {"name": "test", "status": "in_progress"},
            {"name": "fmt", "status": "completed", "conclusion": "failure"}]});
        assert_eq!(help_of(&ok, &mixed, &json!({})), ["CI red: fmt"]);
    }

    // ------------------------------------------------ against a fake gh

    struct Fake {
        dir: PathBuf,
    }

    impl Fake {
        fn new(name: &str) -> Fake {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/inbox-tests")
                .join(format!("{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let gh = dir.join("gh");
            crate::test_support::write_script(
                &gh,
                &format!(
                    "#!/bin/sh\n[ \"$1\" = api ] || {{ echo \"fake gh: $*\" >&2; exit 1; }}\n\
                     f='{}/'\"$(printf %s \"$2\" | tr '/?&=' '____')\".json\n\
                     [ -f \"$f\" ] || {{ echo \"fake gh: nothing for $2\" >&2; exit 1; }}\ncat \"$f\"\n",
                    dir.display()
                ),
            );
            Fake { dir }
        }

        fn gh(&self) -> Gh {
            Gh {
                prog: self.dir.join("gh").to_string_lossy().into_owned(),
                timeout: Duration::from_secs(20),
                retry_delay: Duration::ZERO,
                attempts: 1,
            }
        }

        /// The answer to `gh api PATH`.
        fn put(&self, path: &str, v: &Value) {
            let name: String = path
                .chars()
                .map(|c| if "/?&=".contains(c) { '_' } else { c })
                .collect();
            std::fs::write(self.dir.join(format!("{name}.json")), v.to_string()).unwrap();
        }

        /// A list read in pages of 2 (`opts`): page 1, 2, … and an empty
        /// last page when the list fills its last page.
        fn list(&self, path: &str, all: &[Value]) {
            let sep = if path.contains('?') { '&' } else { '?' };
            let mut chunks: Vec<Vec<Value>> = all.chunks(2).map(|c| c.to_vec()).collect();
            if all.len() % 2 == 0 {
                chunks.push(Vec::new());
            }
            for (i, c) in chunks.iter().enumerate() {
                self.put(&format!("{path}{sep}per_page=2&page={}", i + 1), &json!(c));
            }
        }

        /// An object list in pages of 2 under `key`, with `total_count` as
        /// GitHub gives it; the unpaged path answers page 1, as GitHub does.
        fn paged(&self, path: &str, key: &str, items: &[Value]) {
            let mut chunks: Vec<&[Value]> = items.chunks(2).collect();
            if items.len() % 2 == 0 {
                chunks.push(&[]);
            }
            for (i, c) in chunks.iter().enumerate() {
                let page = json!({"total_count": items.len(), key: c});
                if i == 0 {
                    self.put(path, &page);
                    self.put(&format!("{path}?per_page=2"), &page);
                }
                self.put(&format!("{path}?per_page=2&page={}", i + 1), &page);
            }
        }

        /// A PR's own object, its check runs and an empty combined status.
        fn green_pr(&self, repo: &str, n: u64, mergeable: bool, runs: &[Value]) {
            self.pr_with(repo, n, mergeable, runs, &[]);
        }

        fn pr_with(&self, repo: &str, n: u64, mergeable: bool, runs: &[Value], statuses: &[Value]) {
            let sha = format!("sha{n}");
            self.put(
                &format!("repos/{repo}/pulls/{n}"),
                &json!({"mergeable": mergeable, "head": {"sha": sha}}),
            );
            self.paged(
                &format!("repos/{repo}/commits/{sha}/check-runs"),
                "check_runs",
                runs,
            );
            self.paged(
                &format!("repos/{repo}/commits/{sha}/status"),
                "statuses",
                statuses,
            );
        }
    }

    #[test]
    fn a_red_status_on_the_second_page_is_caught_and_a_cut_list_is_not_green() {
        let f = Fake::new("statuses");
        f.list(
            "repos/o/a/issues?state=open",
            &[pr(1, "bob", "2026-12-20T10:00:00Z", "CONTRIBUTOR")],
        );
        f.list("repos/o/a/pulls/1/comments", &[]);
        f.list("repos/o/a/pulls/1/reviews", &[]);
        let st = |c: &str, s: &str| json!({"context": c, "state": s});
        let statuses = [
            st("a", "success"),
            st("b", "success"),
            st("ci/old", "failure"),
        ];
        f.pr_with("o/a", 1, true, &ok_checks(), &statuses);
        let r = collect(&f.gh(), &["o/a".into()], &people(), &opts());
        assert!(r.complete, "{:?}", r.errors);
        assert_eq!(r.items[0].help, ["CI red: ci/old"]);

        std::fs::remove_file(
            f.dir
                .join("repos_o_a_commits_sha1_status_per_page_2_page_2.json"),
        )
        .unwrap();
        let r = collect(&f.gh(), &["o/a".into()], &people(), &opts());
        assert!(!r.complete);
        assert!(
            r.errors[0].starts_with("o/a: #1 status: "),
            "{:?}",
            r.errors
        );
        assert!(
            r.items.is_empty(),
            "no item reported from half its statuses"
        );
    }

    fn ok_checks() -> Vec<Value> {
        vec![json!({"name": "test", "conclusion": "success"})]
    }

    fn run(name: &str, conclusion: &str) -> Value {
        json!({"name": name, "conclusion": conclusion})
    }

    #[test]
    fn a_red_check_on_the_second_page_is_caught_and_a_cut_list_is_not_green() {
        let f = Fake::new("checks");
        f.list(
            "repos/o/a/issues?state=open",
            &[pr(1, "bob", "2026-12-20T10:00:00Z", "CONTRIBUTOR")],
        );
        f.list("repos/o/a/pulls/1/comments", &[]);
        f.list("repos/o/a/pulls/1/reviews", &[]);
        let runs = [
            run("fmt", "success"),
            run("build", "success"),
            run("test", "failure"),
        ];
        f.green_pr("o/a", 1, true, &runs);
        let r = collect(&f.gh(), &["o/a".into()], &people(), &opts());
        assert!(r.complete, "{:?}", r.errors);
        assert_eq!(r.items[0].help, ["CI red: test"]);

        // Page 2 does not answer: the repository is INCOMPLETE, not green.
        std::fs::remove_file(
            f.dir
                .join("repos_o_a_commits_sha1_check-runs_per_page_2_page_2.json"),
        )
        .unwrap();
        let r = collect(&f.gh(), &["o/a".into()], &people(), &opts());
        assert!(!r.complete);
        assert!(
            r.errors[0].starts_with("o/a: #1 checks: "),
            "{:?}",
            r.errors
        );
        assert!(r.items.is_empty(), "no item reported from half its checks");
    }

    #[test]
    fn every_group_from_a_fake_gh_with_pages_and_a_failed_repository() {
        let f = Fake::new("groups");
        let mut i30 = issue(30, "hourianto", "2026-12-10T10:00:00Z", 3);
        i30["html_url"] = json!("https://github.com/o/a/issues/30");
        let waiting = issue(31, "alice", "2026-12-01T10:00:00Z", 1);
        let promised = issue(32, "erin", "2026-12-01T10:00:00Z", 1);
        let newcomer = pr(
            33,
            "carol",
            "2026-12-24T10:00:00Z",
            "FIRST_TIME_CONTRIBUTOR",
        );
        let red = pr(34, "bob", "2026-12-20T10:00:00Z", "CONTRIBUTOR");
        let bot = pr(35, "dependabot[bot]", "2026-12-20T10:00:00Z", "NONE");
        let mine = issue(36, ME, "2026-12-20T10:00:00Z", 0);
        f.list(
            "repos/o/a/issues?state=open",
            &[i30, waiting, promised, newcomer, red, bot, mine],
        );
        // Three comments in two pages: the last word (ours) is on page 2.
        f.list(
            "repos/o/a/issues/30/comments",
            &[
                comment("hourianto", "2026-12-10T11:00:00Z", "How do I…?"),
                comment(ME, "2026-12-11T10:00:00Z", "Like this"),
                comment(ME, "2026-12-11T10:05:00Z", "Fixed in 2.0.3"),
            ],
        );
        f.list(
            "repos/o/a/issues/31/comments",
            &[comment("alice", "2026-12-15T10:00:00Z", "Still broken")],
        );
        f.list(
            "repos/o/a/issues/32/comments",
            &[comment(
                ME,
                "2026-12-05T10:00:00Z",
                "I'll look once 2.1 is out",
            )],
        );
        for n in [33, 34] {
            f.list(&format!("repos/o/a/pulls/{n}/comments"), &[]);
            f.list(&format!("repos/o/a/pulls/{n}/reviews"), &[]);
        }
        f.green_pr("o/a", 33, true, &ok_checks());
        f.green_pr("o/a", 34, false, &[run("clippy", "failure")]);
        // o/b fails as a whole: nothing for its issues.
        let g = f.gh();
        let repos = vec!["o/a".to_string(), "o/b".to_string()];
        let r = collect(&g, &repos, &people(), &opts());
        let by = |n: u64| r.items.iter().find(|i| i.number == n).unwrap();
        assert!(
            !by(30).waiting && by(30).is_rest(),
            "our answer on page 2 is the last word"
        );
        assert!(by(31).waiting);
        assert_eq!(by(31).days, 10);
        assert!(by(32).promised);
        assert!(by(33).newcomer && by(33).waiting && by(33).help.is_empty());
        assert_eq!(by(34).help, ["CI red: clippy", "conflict with the base"]);
        assert!(by(35).by_bot && by(35).is_rest());
        assert!(by(36).by_us && by(36).is_rest());
        assert!(!r.complete);
        assert_eq!(r.errors.len(), 1);
        assert!(r.errors[0].starts_with("o/b: "), "{:?}", r.errors);
        assert_eq!((r.checked.repos, r.checked.failed), (2, 1));
        assert_eq!((r.checked.issues, r.checked.prs), (4, 3));
        assert_eq!(r.checked.words, 5);

        let t = render_text(&r);
        let pos = |s: &str| t.find(s).unwrap_or_else(|| panic!("no {s:?} in\n{t}"));
        assert!(pos("Waiting for our answer (3)") < pos("New contributors (1)"));
        assert!(
            pos("We promised and went quiet — check (1)")
                < pos("People's pull requests that need help (1)")
        );
        assert!(t.contains("o/a#31 [issue] item 31 — alice\n      10 days; last: alice (comment): «Still broken»"), "{t}");
        assert!(t.contains("our last word 20 days ago, «i'll»"), "{t}");
        assert!(
            t.contains("The rest open: 3 (1 of people answered by us last, 1 ours, 1 of bots)"),
            "{t}"
        );
        assert!(
            !t.contains("dependabot"),
            "bots are counted, not shown:\n{t}"
        );
        assert!(!t.contains("#30 "), "{t}");
        assert!(t.contains("INCOMPLETE"));
        assert!(t.contains("  ! o/b: "));
        assert_eq!(
            t.lines().last().unwrap(),
            "checked: 2 repositories (1 failed), 4 open issues, 3 open PRs, 5 comments and reviews"
        );
    }

    #[test]
    fn a_cut_comment_list_fails_its_repository_not_the_report() {
        let f = Fake::new("cut");
        f.list(
            "repos/o/a/issues?state=open",
            &[issue(1, "alice", "2026-12-01T10:00:00Z", 3)],
        );
        // Page 1 is full, page 2 does not answer: the last word is unknown.
        f.put(
            "repos/o/a/issues/1/comments?per_page=2&page=1",
            &json!([
                comment(ME, "2026-12-02T10:00:00Z", "a"),
                comment(ME, "2026-12-03T10:00:00Z", "b")
            ]),
        );
        f.list(
            "repos/o/c/issues?state=open",
            &[issue(2, "bob", "2026-12-01T10:00:00Z", 0)],
        );
        let r = collect(&f.gh(), &["o/a".into(), "o/c".into()], &people(), &opts());
        assert!(!r.complete);
        assert!(
            r.errors[0].starts_with("o/a: #1 comments: "),
            "{:?}",
            r.errors
        );
        assert_eq!(
            r.items.len(),
            1,
            "o/a is not reported from half its comments"
        );
        assert!(r.items[0].waiting && r.items[0].repo == "o/c");
    }

    #[test]
    fn the_repositories_are_ours_without_forks_and_archives() {
        let f = Fake::new("repos");
        let repo = |name: &str, fork: bool, archived: bool| json!({"full_name": name, "fork": fork, "archived": archived});
        f.list(
            "user/repos?affiliation=owner",
            &[
                repo("me/rexon", false, false),
                repo("me/waywallen", true, false),
                repo("me/old", false, true),
                repo("me/brighella", false, false),
                repo("me/arlecchino", false, false),
            ],
        );
        let (r, err) = list_repos(&f.gh(), ME, ME, &opts());
        assert_eq!(r, ["me/arlecchino", "me/brighella", "me/rexon"]);
        assert!(err.is_none());
        let (r, err) = list_repos(&f.gh(), "someone", ME, &opts());
        assert!(r.is_empty());
        assert!(err.unwrap().starts_with("the repositories of someone: "));
    }

    #[test]
    fn the_config_reads() {
        let c: Config = toml::from_str(
            "owner = \"x\"\nrepos = [\"x/a\"]\nbots = [\"ci\"]\nus = [\"y\"]\nquiet_days = 3\n",
        )
        .unwrap();
        assert_eq!(c.quiet_days, Some(3));
        assert!(toml::from_str::<Config>("nope = 1").is_err());
    }
}
