//! `brighella upstream-dupes` — before an issue or a pull request is filed
//! in another project, look for the ones already there that say the same.
//!
//! Each `--where` names one tracker:
//!
//! * `github:OWNER/REPO` — issues and pull requests, open and closed
//!   (`gh api search/issues`, the search behind `gh search issues/prs`; it
//!   also tells merged pull requests and a partial answer apart);
//! * `gitlab:HOST/GROUP/PROJECT` — `GET /api/v4/projects/…/issues` and
//!   `…/merge_requests` with `?search=` (anonymous: public projects; with a
//!   token from `[gitlab.secret."HOST"]` of the upstream-status config);
//! * `bugzilla:URL[/PRODUCT]` — `GET /rest/bug?quicksearch=ALL …` (open and
//!   closed), with the API key of the matching `[[bugzilla]]` of the
//!   upstream-status config when there is one;
//! * `archflyspray` — the old Arch tracker (bugs.archlinux.org, `FS#`): it
//!   is a static archive now, with no search; told as not supported, with
//!   where to look instead.
//!
//! The trackers only read: nothing is created or commented anywhere.
//!
//! The query's significant words (stop words dropped) are searched all
//! together first; when that finds little, every set with one word left out
//! is searched too (a report says "update" where we say "upgrade"). Each
//! candidate is scored by the share of the query's words found in its title
//! (a full point) or only in its text (half a point), plus a bonus when the
//! whole query stands in it as a phrase; words are compared by a rough stem
//! (`modules` = `module`, `removed` = `remove`).
//!
//! A tracker that did not answer every search is `incomplete`, and so is the
//! whole result: then the absence of a candidate means nothing, and the
//! command says so (exit 3).

use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use crate::secret::{self, Lookup, Secret};
use crate::upstream_status::{
    bz_host, curl_quote, default_config, enc, load_config, query_enc, Bz, Config, Hand, Runner,
};

// ---------------------------------------------------------------- words

/// Words that tell nothing about which report is which.
const STOP_WORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "if", "of", "on", "in", "at", "to", "for", "from", "by",
    "with", "without", "into", "onto", "over", "under", "is", "are", "was", "were", "be", "been",
    "being", "it", "its", "this", "that", "these", "those", "as", "do", "does", "did", "doesn",
    "don", "didn", "not", "no", "can", "cannot", "could", "should", "would", "will", "won", "i",
    "we", "you", "they", "he", "she", "my", "our", "your", "their", "me", "us", "them", "there",
    "here", "what", "which", "who", "when", "where", "why", "how", "all", "any", "some", "such",
    "than", "then", "so", "too", "very", "just", "also", "only", "still", "after", "before",
    "during", "while", "again", "about", "up", "down", "out", "off", "get", "gets", "got",
    "please", "bug", "issue", "problem", "s", "t", "isn", "aren", "wasn", "has", "have", "had",
    "now",
];

/// Lower-case words of a text (letters and digits; anything else splits).
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

/// A rough stem: `modules`/`module` → `modul`, `removed`/`remove` →
/// `remov`, `running`/`run` → `run`. Short words stay as they are.
pub fn stem(word: &str) -> String {
    let mut w = word.to_lowercase();
    let strip = |w: &mut String, suf: &str, keep: usize| -> bool {
        if w.len() >= suf.len() + keep && w.ends_with(suf) {
            w.truncate(w.len() - suf.len());
            true
        } else {
            false
        }
    };
    if !w.ends_with("ss") {
        strip(&mut w, "s", 3);
    }
    let cut = strip(&mut w, "ing", 3) || strip(&mut w, "ed", 3);
    if cut {
        // running → runn → run
        let b = w.as_bytes();
        let n = b.len();
        if n >= 2 && b[n - 1] == b[n - 2] && !b"aeiouls".contains(&b[n - 1]) {
            w.pop();
        }
    } else {
        strip(&mut w, "e", 3);
    }
    w
}

/// The query's significant words, in order, each once (by stem).
pub fn significant(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    words(query)
        .into_iter()
        .filter(|w| !STOP_WORDS.contains(&w.as_str()))
        .filter(|w| seen.insert(stem(w)))
        .collect()
}

/// At most this many words go into one search; the scoring uses all.
pub const MAX_SEARCH_WORDS: usize = 6;
/// Fewer hits than this so far: search smaller word sets too.
pub const ENOUGH_HITS: usize = 10;

/// Word-set searches at most per tracker on GitHub (its search allows 30 a
/// minute) and elsewhere.
pub const GITHUB_ROUNDS: usize = 7;
pub const MAX_ROUNDS: usize = 16;

/// The word sets to search, at most `max`: all of them first, then each set
/// with one word left out, then with two…, down to half the words (and never
/// below two). Over [`MAX_SEARCH_WORDS`], the longest words are kept, in
/// their order.
pub fn rounds(terms: &[String], max: usize) -> Vec<Vec<String>> {
    let mut picked: Vec<String> = terms.to_vec();
    if picked.len() > MAX_SEARCH_WORDS {
        let mut by_len: Vec<usize> = (0..picked.len()).collect();
        by_len.sort_by_key(|&i| std::cmp::Reverse(picked[i].chars().count()));
        let keep: HashSet<usize> = by_len.into_iter().take(MAX_SEARCH_WORDS).collect();
        picked = picked
            .into_iter()
            .enumerate()
            .filter(|(i, _)| keep.contains(i))
            .map(|(_, w)| w)
            .collect();
    }
    let n = picked.len();
    let mut out = vec![picked.clone()];
    let smallest = n.div_ceil(2).max(2);
    for size in (smallest..n).rev() {
        // Every subset of this size, in the words' order.
        let mut idx: Vec<usize> = (0..size).collect();
        loop {
            if out.len() >= max {
                return out;
            }
            out.push(idx.iter().map(|&i| picked[i].clone()).collect());
            let Some(p) = (0..size).rev().find(|&p| idx[p] < n - size + p) else {
                break;
            };
            idx[p] += 1;
            for q in p + 1..size {
                idx[q] = idx[q - 1] + 1;
            }
        }
    }
    out.truncate(max.max(1));
    out
}

/// Added to the score when the whole query stands in the title or the text.
pub const PHRASE_BONUS: f64 = 0.25;

/// How much a candidate looks like the query: the share of the query's
/// significant words in its title (1) or only in its text (½), plus
/// [`PHRASE_BONUS`] for the whole query as a phrase.
pub fn score(query: &str, title: &str, body: &str) -> f64 {
    let terms = significant(query);
    if terms.is_empty() {
        return 0.0;
    }
    let tw: HashSet<String> = words(title).iter().map(|w| stem(w)).collect();
    let bw: HashSet<String> = words(body).iter().map(|w| stem(w)).collect();
    let mut sum = 0.0;
    for t in &terms {
        let s = stem(t);
        if tw.contains(&s) {
            sum += 1.0;
        } else if bw.contains(&s) {
            sum += 0.5;
        }
    }
    let mut v = sum / terms.len() as f64;
    let phrase = words(query).join(" ");
    if !phrase.is_empty()
        && (words(title).join(" ").contains(&phrase) || words(body).join(" ").contains(&phrase))
    {
        v += PHRASE_BONUS;
    }
    (v * 100.0).round() / 100.0
}

// ---------------------------------------------------------------- results

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Issue,
    Pr,
    Mr,
    Bug,
}

impl Kind {
    fn word(&self) -> &'static str {
        match self {
            Kind::Issue => "issue",
            Kind::Pr => "PR",
            Kind::Mr => "MR",
            Kind::Bug => "bug",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    /// The `--where` it was found by.
    pub tracker: String,
    pub kind: Kind,
    /// `#12` (issue, PR), `!34` (merge request), `56` (bug).
    pub id: String,
    pub title: String,
    /// `open`, `closed` or `merged`.
    pub state: String,
    /// The resolution or reason of a closed one (`DUPLICATE`, `not_planned`),
    /// or where it came from (`was FS#79441`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// When it was filed (`YYYY-MM-DD`).
    pub date: String,
    pub url: String,
    pub score: f64,
    #[serde(skip)]
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Every search answered in full.
    Complete,
    /// Some searches failed or the tracker said its answer was partial.
    Incomplete,
    /// Nothing answered.
    Failed,
    /// The tracker cannot be searched by a machine.
    Unsupported,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrackerResult {
    pub tracker: String,
    pub status: Status,
    /// Searches asked, and answered.
    pub searches: usize,
    pub answered: usize,
    pub found: usize,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
}

impl TrackerResult {
    fn new(tracker: &str) -> Self {
        TrackerResult {
            tracker: tracker.to_string(),
            status: Status::Complete,
            searches: 0,
            answered: 0,
            found: 0,
            errors: Vec::new(),
            notes: Vec::new(),
        }
    }
}

/// One answer of a tracker to one search: the candidates, whether the
/// tracker itself said the answer is partial, how many more matches it has.
#[derive(Debug, Default)]
pub struct Page {
    pub hits: Vec<Candidate>,
    pub partial: bool,
    pub more: u64,
}

fn text(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}

fn day(v: &Value, k: &str) -> String {
    text(v, k).chars().take(10).collect()
}

/// Results asked per search.
pub const PER_PAGE: usize = 50;

/// `GET search/issues` of GitHub (issues and pull requests at once).
pub fn github_page(tracker: &str, v: &Value) -> Result<Page, String> {
    let items = v["items"]
        .as_array()
        .ok_or_else(|| format!("not a search answer: {}", short(&v.to_string(), 120)))?;
    let mut page = Page {
        partial: v["incomplete_results"].as_bool().unwrap_or(false),
        ..Page::default()
    };
    for it in items {
        let Some(n) = it["number"].as_u64() else {
            continue;
        };
        let pr = it.get("pull_request").filter(|p| !p.is_null());
        let merged = pr.is_some_and(|p| !p["merged_at"].is_null());
        let state = if merged {
            "merged".to_string()
        } else {
            text(it, "state")
        };
        let detail = it["state_reason"]
            .as_str()
            .filter(|r| !r.is_empty() && *r != "reopened" && state == "closed")
            .map(String::from);
        page.hits.push(Candidate {
            tracker: tracker.to_string(),
            kind: if pr.is_some() { Kind::Pr } else { Kind::Issue },
            id: format!("#{n}"),
            title: text(it, "title"),
            state,
            detail,
            date: day(it, "created_at"),
            url: text(it, "html_url"),
            score: 0.0,
            body: text(it, "body"),
        });
    }
    if let Some(total) = v["total_count"].as_u64() {
        page.more = total.saturating_sub(items.len() as u64);
    }
    Ok(page)
}

/// `was FS#79441`: an Arch GitLab issue moved from the old tracker (its text
/// starts with a "Task Info (Flyspray)" table holding the task's link).
pub fn flyspray_origin(description: &str) -> Option<String> {
    let rest = &description[description.find("Task Info (Flyspray)")?..];
    let tail = &rest[rest.find("bugs.archlinux.org/task/")? + "bugs.archlinux.org/task/".len()..];
    let n: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    (!n.is_empty()).then(|| format!("was FS#{n}"))
}

/// A list of GitLab issues or merge requests.
pub fn gitlab_page(tracker: &str, kind: Kind, v: &Value) -> Result<Page, String> {
    let items = v
        .as_array()
        .ok_or_else(|| format!("not a list: {}", short(&v.to_string(), 120)))?;
    let mut page = Page::default();
    for it in items {
        let Some(n) = it["iid"].as_u64() else {
            continue;
        };
        let state = match it["state"].as_str().unwrap_or("") {
            "opened" => "open",
            "merged" => "merged",
            "locked" | "closed" => "closed",
            other => other,
        }
        .to_string();
        page.hits.push(Candidate {
            tracker: tracker.to_string(),
            kind: kind.clone(),
            id: format!("{}{n}", if kind == Kind::Mr { "!" } else { "#" }),
            title: text(it, "title"),
            state,
            detail: flyspray_origin(it["description"].as_str().unwrap_or("")),
            date: day(it, "created_at"),
            url: text(it, "web_url"),
            score: 0.0,
            body: text(it, "description"),
        });
    }
    // A full page: there may be more than were read.
    if items.len() >= PER_PAGE {
        page.more = 1;
    }
    Ok(page)
}

/// `GET /rest/bug` of a Bugzilla.
pub fn bugzilla_page(tracker: &str, base: &str, v: &Value) -> Result<Page, String> {
    let bugs = v["bugs"]
        .as_array()
        .ok_or_else(|| format!("not a bug list: {}", short(&v.to_string(), 120)))?;
    let mut page = Page::default();
    for b in bugs {
        let Some(n) = b["id"].as_u64() else {
            continue;
        };
        let resolution = text(b, "resolution");
        let (state, detail) = if resolution.is_empty() {
            ("open".to_string(), None)
        } else {
            ("closed".to_string(), Some(resolution))
        };
        page.hits.push(Candidate {
            tracker: tracker.to_string(),
            kind: Kind::Bug,
            id: n.to_string(),
            title: text(b, "summary"),
            state,
            detail,
            date: day(b, "creation_time"),
            url: format!("{}/show_bug.cgi?id={n}", base.trim_end_matches('/')),
            score: 0.0,
            body: String::new(),
        });
    }
    if bugs.len() >= PER_PAGE {
        page.more = 1;
    }
    Ok(page)
}

fn short(t: &str, n: usize) -> String {
    let mut s: String = t.chars().take(n).collect();
    if t.chars().count() > n {
        s.push('…');
    }
    s
}

/// One search of one tracker: the words to look for → its answer.
pub type Search<'a> = dyn Fn(&[String]) -> Result<Page, String> + 'a;

/// Runs the rounds of searches through `kinds` (issues, merge requests…: a
/// search each) and collects distinct candidates. A failed search makes the
/// tracker incomplete; all failed, failed.
pub fn search_tracker(
    tracker: &str,
    rounds: &[Vec<String>],
    kinds: &[&Search],
) -> (TrackerResult, Vec<Candidate>) {
    let mut res = TrackerResult::new(tracker);
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    let mut partial = false;
    let mut truncated = false;
    for (i, words) in rounds.iter().enumerate() {
        if i > 0 && found.len() >= ENOUGH_HITS {
            break;
        }
        if words.is_empty() {
            continue;
        }
        for search in kinds {
            res.searches += 1;
            match search(words) {
                Ok(p) => {
                    res.answered += 1;
                    partial |= p.partial;
                    truncated |= p.more > 0;
                    for c in p.hits {
                        if seen.insert(c.url.clone()) {
                            found.push(c);
                        }
                    }
                }
                Err(e) => {
                    if !res.errors.contains(&e) {
                        res.errors.push(e);
                    }
                }
            }
        }
    }
    if partial {
        res.notes
            .push("the tracker said its answer was partial (a search timeout on its side)".into());
    }
    if truncated {
        res.notes.push(format!(
            "some searches matched more than the {PER_PAGE} read (the best by the tracker's own order were kept)"
        ));
    }
    res.status = if res.answered == 0 {
        Status::Failed
    } else if res.answered < res.searches || partial {
        Status::Incomplete
    } else {
        Status::Complete
    };
    res.found = found.len();
    (res, found)
}

/// Scores and sorts: best first; on a tie open before closed, newer first.
pub fn rank(query: &str, mut c: Vec<Candidate>) -> Vec<Candidate> {
    for x in &mut c {
        x.score = score(query, &x.title, &x.body);
    }
    c.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| (a.state != "open").cmp(&(b.state != "open")))
            .then_with(|| b.date.cmp(&a.date))
    });
    c
}

// ---------------------------------------------------------------- trackers

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spec {
    GitHub {
        repo: String,
    },
    GitLab {
        host: String,
        project: String,
    },
    Bugzilla {
        base: String,
        product: Option<String>,
    },
    ArchFlyspray,
}

pub fn parse_spec(s: &str) -> Result<Spec, String> {
    let bad = |why: &str| format!("--where {s}: {why}");
    if s == "archflyspray" {
        return Ok(Spec::ArchFlyspray);
    }
    if let Some(r) = s.strip_prefix("github:") {
        let r = r.trim_matches('/');
        let parts: Vec<&str> = r.split('/').collect();
        if parts.len() != 2 || parts.iter().any(|p| p.is_empty()) {
            return Err(bad("expected github:OWNER/REPO"));
        }
        return Ok(Spec::GitHub {
            repo: r.to_string(),
        });
    }
    if let Some(r) = s.strip_prefix("gitlab:") {
        let r = r
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_matches('/');
        return match r.split_once('/') {
            Some((h, p)) if !h.is_empty() && p.contains('/') => Ok(Spec::GitLab {
                host: h.to_string(),
                project: p.to_string(),
            }),
            _ => Err(bad("expected gitlab:HOST/GROUP/PROJECT")),
        };
    }
    if let Some(r) = s.strip_prefix("bugzilla:") {
        let (scheme, rest) = if let Some(x) = r.strip_prefix("http://") {
            ("http://", x)
        } else {
            ("https://", r.strip_prefix("https://").unwrap_or(r))
        };
        let rest = rest.trim_end_matches('/');
        let (host, product) = match rest.split_once('/') {
            Some((h, p)) => (h, Some(p.replace("%20", " ").replace('+', " "))),
            None => (rest, None),
        };
        if host.is_empty() {
            return Err(bad("expected bugzilla:URL[/PRODUCT]"));
        }
        return Ok(Spec::Bugzilla {
            base: format!("{scheme}{host}"),
            product: product.filter(|p| !p.is_empty()),
        });
    }
    Err(bad(
        "expected github:OWNER/REPO, gitlab:HOST/GROUP/PROJECT, bugzilla:URL[/PRODUCT] or archflyspray",
    ))
}

/// Why `archflyspray` is not searched, and where to look instead.
pub const FLYSPRAY_NOTE: &str = "not supported: bugs.archlinux.org is a static read-only copy since the move to GitLab (2023) and has no search; \
tasks still open then were moved to gitlab.archlinux.org and show there as \"was FS#N\" (search there:gitlab:gitlab.archlinux.org/archlinux/packaging/packages/PKG), \
closed FS# tasks only by a web search: site:bugs.archlinux.org WORDS";

/// A failed call worth another try: not a "no such thing".
fn worth_retry(e: &str) -> bool {
    !(e.contains("404") || e.contains("Not Found") || e.contains("HTTP 422"))
}

/// Up to `tries` calls with a growing pause between them (the network to
/// GitHub drops at times). The runner itself retries once more inside.
fn patient<T>(
    tries: usize,
    pause: Duration,
    f: impl Fn() -> Result<T, String>,
) -> Result<T, String> {
    let mut last = String::new();
    for i in 0..tries.max(1) {
        if i > 0 {
            std::thread::sleep(pause * i as u32);
        }
        match f() {
            Ok(v) => return Ok(v),
            Err(e) => {
                let again = worth_retry(&e);
                last = e;
                if !again {
                    break;
                }
            }
        }
    }
    Err(last)
}

const TRIES: usize = 3;

fn live_tracker(
    cfg: &Config,
    r: &Runner,
    query: &str,
    spec_text: &str,
) -> (TrackerResult, Vec<Candidate>) {
    let spec = match parse_spec(spec_text) {
        Ok(s) => s,
        Err(e) => {
            let mut t = TrackerResult::new(spec_text);
            t.status = Status::Failed;
            t.errors.push(e);
            return (t, Vec::new());
        }
    };
    let terms = significant(query);
    let pause = Duration::from_secs(cfg.retry_delay_s.max(1) * 2);
    match spec {
        Spec::ArchFlyspray => {
            let mut t = TrackerResult::new(spec_text);
            t.status = Status::Unsupported;
            t.notes.push(FLYSPRAY_NOTE.into());
            (t, Vec::new())
        }
        Spec::GitHub { repo } => {
            let search = |w: &[String]| -> Result<Page, String> {
                let q = format!("repo:{repo} {}", w.join(" "));
                let args: Vec<String> = vec![
                    "api".into(),
                    "-X".into(),
                    "GET".into(),
                    "search/issues".into(),
                    "-f".into(),
                    format!("q={q}"),
                    "-f".into(),
                    format!("per_page={PER_PAGE}"),
                ];
                let v = patient(TRIES, pause, || {
                    r.json_with(&cfg.tools.gh, &args, &Hand::default())
                })?;
                github_page(spec_text, &v)
            };
            // GitHub stems words itself: the words go as they are.
            search_tracker(spec_text, &rounds(&terms, GITHUB_ROUNDS), &[&search])
        }
        Spec::GitLab { host, project } => {
            let mut token: Option<Secret> = None;
            let mut pre = TrackerResult::new(spec_text);
            if let Some(attrs) = cfg.gitlab.secret.get(&host) {
                let timeout = Duration::from_secs(cfg.timeout_s.clamp(1, 30));
                match secret::lookup(&cfg.tools.secret_tool, attrs, timeout) {
                    Lookup::Found(t) => token = Some(t),
                    Lookup::Missing => pre.notes.push(format!(
                        "no token in the keyring ({}), reading anonymously",
                        secret::describe(attrs)
                    )),
                    Lookup::Unavailable(why) => pre
                        .notes
                        .push(format!("no token ({why}), reading anonymously")),
                }
            }
            let get = |kind: Kind, path: &str, w: &[String]| -> Result<Page, String> {
                let url = format!(
                    "https://{host}/api/v4/projects/{}/{path}?search={}&per_page={PER_PAGE}&order_by=updated_at",
                    enc(&project),
                    query_enc(&w.join(" "))
                );
                let mut args: Vec<String> = vec![
                    "-sS".into(),
                    "-f".into(),
                    "--max-time".into(),
                    cfg.timeout_s.to_string(),
                ];
                let mut hand = Hand::default();
                if let Some(t) = &token {
                    hand.input = Some(format!(
                        "header = {}\n",
                        curl_quote(&format!("PRIVATE-TOKEN: {}", t.expose()))
                    ));
                    hand.hide.push(t);
                    args.extend(["--config".into(), "-".into()]);
                }
                args.push(url);
                let v = patient(TRIES, pause, || r.json_with(&cfg.tools.curl, &args, &hand))?;
                gitlab_page(spec_text, kind, &v)
            };
            let issues = |w: &[String]| get(Kind::Issue, "issues", w);
            let mrs = |w: &[String]| get(Kind::Mr, "merge_requests", w);
            // GitLab matches each word as a substring: stems catch more forms.
            let stems: Vec<String> = terms.iter().map(|t| stem(t)).collect();
            let (mut t, c) =
                search_tracker(spec_text, &rounds(&stems, MAX_ROUNDS), &[&issues, &mrs]);
            pre.notes.append(&mut t.notes);
            t.notes = pre.notes;
            (t, c)
        }
        Spec::Bugzilla { base, product } => {
            let host = bz_host(&base);
            let mut api = Bz {
                cfg,
                r,
                base: base.clone(),
                key: None,
                login: None,
            };
            let mut notes = Vec::new();
            if let Some(bz) = cfg.bugzilla.iter().find(|b| bz_host(&b.url) == host) {
                if let Some(attrs) = &bz.secret {
                    let timeout = Duration::from_secs(cfg.timeout_s.clamp(1, 30));
                    match secret::lookup(&cfg.tools.secret_tool, attrs, timeout) {
                        Lookup::Found(k) => api.key = Some(k),
                        Lookup::Missing => notes.push(format!(
                            "no key in the keyring ({}), reading anonymously",
                            secret::describe(attrs)
                        )),
                        Lookup::Unavailable(why) => {
                            notes.push(format!("no key ({why}), reading anonymously"))
                        }
                    }
                }
            }
            let search = |w: &[String]| -> Result<Page, String> {
                // ALL: closed bugs too (quicksearch shows only open ones by default).
                let mut q = String::from("ALL");
                if let Some(p) = &product {
                    q.push_str(&format!(" product:\"{p}\""));
                }
                for x in w {
                    q.push(' ');
                    q.push_str(x);
                }
                let path = format!(
                    "rest/bug?quicksearch={}&include_fields=id,summary,status,resolution,creation_time&limit={PER_PAGE}",
                    query_enc(&q)
                );
                let v = patient(TRIES, pause, || api.get(&path, &[]))?;
                bugzilla_page(spec_text, &base, &v)
            };
            let stems: Vec<String> = terms.iter().map(|t| stem(t)).collect();
            let (mut t, c) = search_tracker(spec_text, &rounds(&stems, MAX_ROUNDS), &[&search]);
            notes.append(&mut t.notes);
            t.notes = notes;
            (t, c)
        }
    }
}

// ---------------------------------------------------------------- report

#[derive(Debug, Serialize)]
pub struct Report {
    pub query: String,
    pub words: Vec<String>,
    /// Every tracker answered every search in full.
    pub complete: bool,
    pub trackers: Vec<TrackerResult>,
    pub candidates: Vec<Candidate>,
}

pub fn build_report(query: &str, parts: Vec<(TrackerResult, Vec<Candidate>)>) -> Report {
    let mut trackers = Vec::new();
    let mut all = Vec::new();
    for (t, c) in parts {
        trackers.push(t);
        all.extend(c);
    }
    let complete = !trackers.is_empty() && trackers.iter().all(|t| t.status == Status::Complete);
    Report {
        query: query.to_string(),
        words: significant(query),
        complete,
        trackers,
        candidates: rank(query, all),
    }
}

fn status_word(s: Status) -> &'static str {
    match s {
        Status::Complete => "complete",
        Status::Incomplete => "INCOMPLETE",
        Status::Failed => "FAILED",
        Status::Unsupported => "not supported",
    }
}

pub fn render_text(r: &Report, limit: usize) -> String {
    let mut o = String::new();
    o.push_str(&format!("upstream-dupes: \"{}\"\n", r.query));
    o.push_str(&format!("  words: {}\n\n", r.words.join(" ")));
    o.push_str("trackers:\n");
    for t in &r.trackers {
        o.push_str(&format!(
            "  {} — {}: {} found, {}/{} searches answered\n",
            t.tracker,
            status_word(t.status),
            t.found,
            t.answered,
            t.searches
        ));
        for e in &t.errors {
            o.push_str(&format!("      error: {e}\n"));
        }
        for n in &t.notes {
            o.push_str(&format!("      note: {n}\n"));
        }
    }
    o.push('\n');
    if r.candidates.is_empty() {
        o.push_str("no candidates.\n");
    } else {
        o.push_str("candidates (most alike first):\n");
        for c in r.candidates.iter().take(limit) {
            let state = match &c.detail {
                Some(d) => format!("{} {d}", c.state),
                None => c.state.clone(),
            };
            o.push_str(&format!(
                "  {:.2}  {} {} [{state}, {}]  {}\n        {}\n        {}\n",
                c.score,
                c.kind.word(),
                c.id,
                c.date,
                c.tracker,
                short(&c.title, 110),
                c.url
            ));
        }
        if r.candidates.len() > limit {
            o.push_str(&format!(
                "  … {} more (--limit N, or --json for all)\n",
                r.candidates.len() - limit
            ));
        }
    }
    o.push('\n');
    if r.complete {
        o.push_str("verdict: complete — every tracker answered every search.\n");
    } else {
        o.push_str(
            "verdict: INCOMPLETE — not every tracker was searched in full: no candidate there does NOT mean no duplicate.\n",
        );
    }
    o
}

// ---------------------------------------------------------------- command line

const USAGE: &str = "usage: brighella upstream-dupes (--where SPEC)… [--from-config NAME] [--config FILE] [--json] [--limit N] \"QUERY\"\n  SPEC: github:OWNER/REPO | gitlab:HOST/GROUP/PROJECT | bugzilla:URL[/PRODUCT] | archflyspray";

pub fn main(args: &[String]) -> i32 {
    let mut wheres: Vec<String> = Vec::new();
    let mut from: Vec<String> = Vec::new();
    let mut config: Option<PathBuf> = None;
    let mut json = false;
    let mut limit = 20usize;
    let mut query: Vec<String> = Vec::new();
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
            "--where" | "--from-config" | "--config" | "--limit" => {
                let Some(v) = value() else {
                    eprintln!("upstream-dupes: {flag} needs a value\n{USAGE}");
                    return 2;
                };
                match flag {
                    "--where" => wheres.push(v),
                    "--from-config" => from.push(v),
                    "--config" => config = Some(PathBuf::from(v)),
                    _ => match v.parse() {
                        Ok(n) => limit = n,
                        Err(_) => {
                            eprintln!("upstream-dupes: --limit {v}: not a number");
                            return 2;
                        }
                    },
                }
            }
            "--json" => json = true,
            "-h" | "--help" => {
                eprintln!("{USAGE}\n(see docs/robot.md, \"Look-alikes before filing\")");
                return 0;
            }
            _ if a.starts_with("--") => {
                eprintln!("upstream-dupes: unknown argument {a}\n{USAGE}");
                return 2;
            }
            _ => query.push(a.to_string()),
        }
        i += 1;
    }
    let query = query.join(" ");
    let path = config.clone().unwrap_or_else(default_config);
    let cfg = if config.is_some() || path.exists() {
        match load_config(&path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("upstream-dupes: {e}");
                return 2;
            }
        }
    } else {
        Config::default()
    };
    for name in &from {
        match cfg.dupes.get(name) {
            Some(list) => wheres.extend(list.iter().cloned()),
            None => {
                let known: Vec<&String> = cfg.dupes.keys().collect();
                eprintln!(
                    "upstream-dupes: no [dupes] {name} in {} (known: {known:?})",
                    path.display()
                );
                return 2;
            }
        }
    }
    if wheres.is_empty() || significant(&query).is_empty() {
        eprintln!("upstream-dupes: needs at least one --where and a query with words that mean something\n{USAGE}");
        return 2;
    }
    let mut uniq = BTreeMap::new();
    for (n, w) in wheres.iter().enumerate() {
        uniq.entry(w.clone()).or_insert(n);
    }
    let mut wheres: Vec<(usize, String)> = uniq.into_iter().map(|(w, n)| (n, w)).collect();
    wheres.sort();
    let r = Runner {
        timeout: Duration::from_secs(cfg.timeout_s.max(1)),
        retry_delay: Duration::from_secs(cfg.retry_delay_s),
    };
    let (cfg, r, q) = (&cfg, &r, query.as_str());
    let parts: Vec<(TrackerResult, Vec<Candidate>)> = std::thread::scope(|sc| {
        let hs: Vec<_> = wheres
            .iter()
            .map(|(_, w)| sc.spawn(move || live_tracker(cfg, r, q, w)))
            .collect();
        hs.into_iter()
            .map(|h| h.join().expect("a tracker thread"))
            .collect()
    });
    let report = build_report(&query, parts);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        print!("{}", render_text(&report, limit));
    }
    if report.trackers.iter().all(|t| t.status == Status::Failed) {
        1
    } else if report.complete {
        0
    } else {
        3
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn w(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn stop_words_are_dropped_and_forms_meet() {
        assert_eq!(
            significant("Running kernel modules are removed on the upgrade"),
            w(&["running", "kernel", "modules", "removed", "upgrade"])
        );
        assert_eq!(significant("the of and is"), Vec::<String>::new());
        // the same word twice, in two forms, counts once
        assert_eq!(significant("module modules"), w(&["module"]));
        for (a, b) in [
            ("modules", "module"),
            ("removed", "remove"),
            ("running", "run"),
            ("upgrades", "upgrade"),
            ("upgrading", "upgrade"),
        ] {
            assert_eq!(stem(a), stem(b), "{a} / {b}");
        }
        assert_ne!(stem("kernel"), stem("kern"));
        assert_eq!(stem("class"), "class");
    }

    #[test]
    fn rounds_search_all_words_then_smaller_sets() {
        let r = rounds(&w(&["a1", "b2", "c3"]), MAX_ROUNDS);
        assert_eq!(r[0], w(&["a1", "b2", "c3"]));
        assert_eq!(r.len(), 4);
        assert!(r.contains(&w(&["a1", "c3"])));
        assert_eq!(rounds(&w(&["a1", "b2"]), MAX_ROUNDS).len(), 1);
        // five words: all, the five sets of four, the ten sets of three
        let five = rounds(&w(&["a", "b", "c", "d", "e"]), 99);
        assert_eq!(five.len(), 16);
        assert_eq!(five[1].len(), 4);
        assert_eq!(five[15], w(&["c", "d", "e"]));
        assert_eq!(five.iter().collect::<HashSet<_>>().len(), 16);
        assert_eq!(
            rounds(&w(&["a", "b", "c", "d", "e"]), GITHUB_ROUNDS).len(),
            GITHUB_ROUNDS
        );
        let many = w(&[
            "aa", "bbbbbb", "cc", "dddddd", "eeeeee", "ffffff", "gggggg", "hhhhhh",
        ]);
        assert_eq!(rounds(&many, MAX_ROUNDS)[0].len(), MAX_SEARCH_WORDS);
        assert!(!rounds(&many, MAX_ROUNDS)[0].contains(&"aa".to_string()));
    }

    const Q: &str = "running kernel modules removed on upgrade";

    #[test]
    fn title_counts_more_than_text_and_the_phrase_adds() {
        let all_title = score(
            Q,
            "Modules of the running kernel are removed on upgrade",
            "",
        );
        let half = score(Q, "Kernel modules", "running removed upgrade");
        let none = score(Q, "Firefox crashes", "on start");
        assert_eq!(all_title, 1.0);
        assert!(half > 0.0 && half < all_title, "{half}");
        assert_eq!(none, 0.0);
        let phrase = score(
            Q,
            "x",
            "it says running kernel modules removed on upgrade, again",
        );
        assert_eq!(phrase, 0.5 + PHRASE_BONUS);
        // stop words do not count: a title of them alone scores nothing
        assert_eq!(score(Q, "on the of", ""), 0.0);
    }

    fn gh_answer() -> Value {
        json!({
            "total_count": 3, "incomplete_results": false,
            "items": [
                {"number": 7, "title": "Docs typo", "state": "open", "created_at": "2025-01-02T00:00:00Z",
                 "html_url": "https://github.com/o/r/issues/7", "body": "kernel"},
                {"number": 9, "title": "Keep modules of the running kernel on upgrade", "state": "closed",
                 "created_at": "2024-05-06T00:00:00Z", "html_url": "https://github.com/o/r/pull/9", "body": null,
                 "pull_request": {"merged_at": "2024-05-07T00:00:00Z"}},
                {"number": 8, "title": "Kernel modules removed after upgrade", "state": "closed", "state_reason": "not_planned",
                 "created_at": "2023-03-04T00:00:00Z", "html_url": "https://github.com/o/r/issues/8", "body": "running kernel"}
            ]
        })
    }

    #[test]
    fn github_answers_are_ranked_by_likeness() {
        let p = github_page("github:o/r", &gh_answer()).unwrap();
        assert!(!p.partial);
        let r = build_report(
            Q,
            vec![search_tracker(
                "github:o/r",
                &rounds(&significant(Q), MAX_ROUNDS),
                &[&|_: &[String]| github_page("github:o/r", &gh_answer())],
            )],
        );
        let ids: Vec<&str> = r.candidates.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["#8", "#9", "#7"]);
        assert_eq!(r.candidates[0].state, "closed");
        assert_eq!(r.candidates[0].detail.as_deref(), Some("not_planned"));
        assert_eq!(r.candidates[1].state, "merged");
        assert_eq!(r.candidates[1].kind, Kind::Pr);
        assert!(r.candidates[0].score > r.candidates[1].score);
        assert!(r.complete);
        assert!(render_text(&r, 20).contains("verdict: complete"));
    }

    #[test]
    fn gitlab_and_bugzilla_answers_are_read() {
        let mrs = json!([{"iid": 12, "title": "linux: keep running kernel modules", "state": "merged",
                          "created_at": "2024-01-01T10:00:00Z", "web_url": "https://gl/x/-/merge_requests/12",
                          "description": "removed on upgrade"}]);
        let p = gitlab_page("gitlab:h/x", Kind::Mr, &mrs).unwrap();
        assert_eq!(p.hits[0].id, "!12");
        assert_eq!(p.hits[0].state, "merged");
        assert_eq!(p.hits[0].date, "2024-01-01");
        assert_eq!(p.hits[0].detail, None);
        let moved = "| Task Info (Flyspray) |\n|--|--|\n| Task ID | [79441](https://bugs.archlinux.org/task/79441) |";
        assert_eq!(flyspray_origin(moved).as_deref(), Some("was FS#79441"));
        assert_eq!(
            flyspray_origin("see https://bugs.archlinux.org/task/5"),
            None
        );
        let issues = json!([{"iid": 3, "title": "t", "state": "opened", "created_at": "2024", "web_url": "u"}]);
        assert_eq!(
            gitlab_page("g", Kind::Issue, &issues).unwrap().hits[0].state,
            "open"
        );
        assert!(gitlab_page(
            "g",
            Kind::Issue,
            &json!({"message": "404 Project Not Found"})
        )
        .is_err());

        let bugs = json!({"bugs": [
            {"id": 50881, "summary": "Running kernel modules removed on upgrade", "status": "RESOLVED",
             "resolution": "DUPLICATE", "creation_time": "2016-09-23T08:00:00Z"},
            {"id": 2, "summary": "kernel panic", "status": "NEW", "resolution": "", "creation_time": "2020-01-01T00:00:00Z"}
        ]});
        let p = bugzilla_page("bugzilla:b", "https://b/", &bugs).unwrap();
        assert_eq!(p.hits[0].url, "https://b/show_bug.cgi?id=50881");
        assert_eq!(
            (p.hits[0].state.as_str(), p.hits[0].detail.as_deref()),
            ("closed", Some("DUPLICATE"))
        );
        assert_eq!(p.hits[1].state, "open");
        let r = build_report(Q, vec![(TrackerResult::new("bugzilla:b"), p.hits)]);
        assert_eq!(r.candidates[0].id, "50881");
        assert!(r.candidates[0].score >= 1.0);
    }

    #[test]
    fn a_partial_answer_is_incomplete_not_nothing_found() {
        // one of the searches fails (the network dropped): incomplete
        let n = std::cell::Cell::new(0);
        let flaky = |_: &[String]| -> Result<Page, String> {
            n.set(n.get() + 1);
            if n.get() == 2 {
                Err("gh api: exit 1: connection reset".into())
            } else {
                Ok(Page::default())
            }
        };
        let (t, c) = search_tracker(
            "github:o/r",
            &rounds(&significant(Q), MAX_ROUNDS),
            &[&flaky],
        );
        assert!(c.is_empty());
        assert_eq!(t.status, Status::Incomplete);
        assert!(t.answered < t.searches);
        let r = build_report(Q, vec![(t, c)]);
        assert!(!r.complete);
        let text = render_text(&r, 20);
        assert!(text.contains("INCOMPLETE"), "{text}");
        assert!(!text.contains("verdict: complete"));

        // the tracker itself says its answer is partial
        let mut a = gh_answer();
        a["incomplete_results"] = json!(true);
        let (t, _) = search_tracker(
            "github:o/r",
            &[w(&["x"])],
            &[&|_: &[String]| github_page("g", &a)],
        );
        assert_eq!(t.status, Status::Incomplete);

        // nothing answers: failed
        let (t, _) = search_tracker(
            "g",
            &[w(&["x"])],
            &[&|_: &[String]| Err::<Page, String>("down".into())],
        );
        assert_eq!(t.status, Status::Failed);

        // a tracker that cannot be searched makes the whole result incomplete
        let mut fs = TrackerResult::new("archflyspray");
        fs.status = Status::Unsupported;
        let r = build_report(Q, vec![(fs, vec![])]);
        assert!(!r.complete);
    }

    #[test]
    fn enough_hits_stop_the_extra_rounds() {
        let many = |_: &[String]| -> Result<Page, String> {
            let hits = (0..ENOUGH_HITS)
                .map(|i| Candidate {
                    tracker: "t".into(),
                    kind: Kind::Issue,
                    id: format!("#{i}"),
                    title: String::new(),
                    state: "open".into(),
                    detail: None,
                    date: String::new(),
                    url: format!("u{i}"),
                    score: 0.0,
                    body: String::new(),
                })
                .collect();
            Ok(Page {
                hits,
                ..Page::default()
            })
        };
        let (t, c) = search_tracker("t", &rounds(&significant(Q), MAX_ROUNDS), &[&many]);
        assert_eq!(t.searches, 1);
        assert_eq!(c.len(), ENOUGH_HITS);
    }

    #[test]
    fn specs_are_parsed() {
        assert_eq!(
            parse_spec("github:CachyOS/New-Cli-Installer").unwrap(),
            Spec::GitHub {
                repo: "CachyOS/New-Cli-Installer".into()
            }
        );
        assert_eq!(
            parse_spec("gitlab:gitlab.archlinux.org/archlinux/packaging/packages/linux").unwrap(),
            Spec::GitLab {
                host: "gitlab.archlinux.org".into(),
                project: "archlinux/packaging/packages/linux".into()
            }
        );
        assert_eq!(
            parse_spec("bugzilla:https://bugs.winehq.org/Wine").unwrap(),
            Spec::Bugzilla {
                base: "https://bugs.winehq.org".into(),
                product: Some("Wine".into())
            }
        );
        assert_eq!(
            parse_spec("bugzilla:bugs.kde.org").unwrap(),
            Spec::Bugzilla {
                base: "https://bugs.kde.org".into(),
                product: None
            }
        );
        assert_eq!(parse_spec("archflyspray").unwrap(), Spec::ArchFlyspray);
        assert!(parse_spec("github:onlyowner").is_err());
        assert!(parse_spec("gitlab:host").is_err());
        assert!(parse_spec("jira:x").is_err());
    }

    #[test]
    fn the_config_names_trackers_per_project() {
        let c: Config =
            toml::from_str("[dupes]\nlinux = [\"archflyspray\", \"github:o/r\"]\n").unwrap();
        assert_eq!(c.dupes["linux"], w(&["archflyspray", "github:o/r"]));
    }
}
