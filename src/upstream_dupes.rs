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
//! is searched too, and then sets with a synonym swapped in (a report says
//! "update" where we say "upgrade"). Each candidate is scored by the share of
//! the query's words (or their synonyms) found in its title (a full point) or
//! only in its text (half a point), each word weighed by how rare it is among
//! the candidates, plus a bonus when the whole query stands in it as a
//! phrase; words are compared by a rough stem (`modules` = `module`).
//!
//! A tracker that did not answer every search is `incomplete`, and so is the
//! whole result: then the absence of a candidate means nothing, and the
//! command says so (exit 3).

use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use crate::gh::Hand;
use crate::secret::{self, Lookup, Secret};
use crate::upstream_status::{
    bz_host, curl_quote, default_config, enc, load_config, query_enc, Bz, Config, Runner,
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
/// Searches with a synonym swapped in, at most, after the plain ones.
pub const GITHUB_SYNONYM_ROUNDS: usize = 3;
pub const SYNONYM_ROUNDS: usize = 8;

/// Every search of a tracker: the plain rounds, then the synonym ones; for a
/// tracker that matches substrings (`stemmed`), each word as its stem.
pub fn plan(
    terms: &[String],
    syn: &Synonyms,
    max: usize,
    syn_max: usize,
    stemmed: bool,
) -> Vec<Vec<String>> {
    let plain = rounds(terms, max);
    let mut all = synonym_rounds(&plain, syn, syn_max);
    all.splice(0..0, plain);
    if !stemmed {
        return all;
    }
    let mut out: Vec<Vec<String>> = Vec::new();
    for r in all {
        let s: Vec<String> = r.iter().map(|w| stem(w)).collect();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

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

/// Words that say the same in a report, compared by stem. More come from
/// `[dupes] synonyms` of the config.
pub const BUILTIN_SYNONYMS: &[&[&str]] = &[
    &["upgrade", "update"],
    &["remove", "delete", "missing", "gone", "erase", "wipe"],
    &["crash", "segfault", "sigsegv", "segmentation", "coredump"],
    &[
        "translation",
        "translatable",
        "translate",
        "i18n",
        "l10n",
        "localization",
        "localisation",
    ],
    &["icon", "pixmap"],
    &["startup", "autostart"],
    &["hang", "freeze", "unresponsive"],
    &["install", "installer", "installation"],
];

/// Groups of words that count as one (each word stemmed).
#[derive(Debug, Clone)]
pub struct Synonyms {
    groups: Vec<Vec<String>>,
}

impl Synonyms {
    pub fn builtin() -> Self {
        Self::with(&[])
    }

    /// The built-in groups and `extra` ones (`[dupes] synonyms`).
    pub fn with(extra: &[Vec<String>]) -> Self {
        let mut groups: Vec<Vec<String>> = BUILTIN_SYNONYMS
            .iter()
            .map(|g| g.iter().map(|w| w.to_string()).collect())
            .collect();
        groups.extend(extra.iter().filter(|g| g.len() > 1).cloned());
        Synonyms { groups }
    }

    /// The stems that count as `word`: its own first, then its synonyms'.
    pub fn alts(&self, word: &str) -> Vec<String> {
        let mut out = vec![stem(word)];
        for o in self.others(word) {
            let s = stem(&o);
            if !out.contains(&s) {
                out.push(s);
            }
        }
        out
    }

    /// The other words of every group `word` is in, as written there.
    pub fn others(&self, word: &str) -> Vec<String> {
        let s = stem(word);
        let mut out: Vec<String> = Vec::new();
        for g in &self.groups {
            if g.iter().any(|w| stem(w) == s) {
                for w in g {
                    if stem(w) != s && !out.contains(w) {
                        out.push(w.clone());
                    }
                }
            }
        }
        out
    }
}

/// Searches with one word swapped for a synonym, at most `max`, added after
/// the plain rounds: the smallest word sets first (they find the most), and
/// among them the words with the fewest synonyms first (the closest ones).
pub fn synonym_rounds(plain: &[Vec<String>], syn: &Synonyms, max: usize) -> Vec<Vec<String>> {
    let full = plain.first().map_or(0, |r| r.len());
    let mut extra: Vec<(usize, usize, Vec<String>)> = Vec::new();
    for r in plain {
        // the whole set only when it is small: its smaller sets come anyway
        if r.len() == full && full >= 3 {
            continue;
        }
        for (i, w) in r.iter().enumerate() {
            let others = syn.others(w);
            for o in &others {
                let mut v = r.clone();
                v[i] = o.clone();
                extra.push((r.len(), others.len(), v));
            }
        }
    }
    extra.sort_by_key(|(len, n, _)| (*len, *n));
    let mut out: Vec<Vec<String>> = Vec::new();
    for (_, _, v) in extra {
        if out.len() >= max {
            break;
        }
        if !plain.contains(&v) && !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

/// How much one candidate alone looks like the query (with one candidate
/// every word weighs the same): see [`rank`].
pub fn score(query: &str, title: &str, body: &str) -> f64 {
    let c = Candidate {
        tracker: String::new(),
        kind: Kind::Issue,
        id: String::new(),
        title: title.to_string(),
        state: String::new(),
        detail: None,
        date: String::new(),
        url: String::new(),
        score: 0.0,
        body: body.to_string(),
        evidence: Vec::new(),
    };
    rank(query, vec![c], &Synonyms::builtin())[0].score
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
    /// The words of every search that found it.
    #[serde(skip)]
    pub evidence: Vec<String>,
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
            evidence: Vec::new(),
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
            evidence: Vec::new(),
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
            evidence: Vec::new(),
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

/// A candidate counts towards [`ENOUGH_HITS`] when a search with more than
/// this share of the first round's words found it.
pub const GOOD_SHARE: f64 = 0.6;

/// Runs the rounds of searches through `kinds` (issues, merge requests…: a
/// search each) and collects distinct candidates, each with the words of
/// every search that found it (the tracker saw them in it, maybe in a
/// comment we do not read). Stops when [`ENOUGH_HITS`] good candidates are
/// found. A failed search makes the tracker incomplete; all failed, failed.
pub fn search_tracker(
    tracker: &str,
    rounds: &[Vec<String>],
    kinds: &[&Search],
) -> (TrackerResult, Vec<Candidate>) {
    let mut res = TrackerResult::new(tracker);
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut found: Vec<Candidate> = Vec::new();
    let mut good: HashSet<String> = HashSet::new();
    let full = rounds.first().map_or(0, |r| r.len()).max(1) as f64;
    let mut partial = false;
    let mut truncated = false;
    for (i, words) in rounds.iter().enumerate() {
        if i > 0 && good.len() >= ENOUGH_HITS {
            break;
        }
        if words.is_empty() {
            continue;
        }
        let is_good = words.len() as f64 / full > GOOD_SHARE;
        for search in kinds {
            res.searches += 1;
            match search(words) {
                Ok(p) => {
                    res.answered += 1;
                    partial |= p.partial;
                    truncated |= p.more > 0;
                    for mut c in p.hits {
                        if is_good {
                            good.insert(c.url.clone());
                        }
                        match seen.get(&c.url) {
                            Some(&k) => found[k].evidence.extend(words.iter().cloned()),
                            None => {
                                c.evidence.extend(words.iter().cloned());
                                seen.insert(c.url.clone(), found.len());
                                found.push(c);
                            }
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
            "some searches matched more than the {PER_PAGE} read: a duplicate may be among the unread ones"
        ));
    }
    res.status = if res.answered == 0 {
        Status::Failed
    } else if res.answered < res.searches || partial || truncated {
        // Only the first page of a search was read: a duplicate may be on
        // the next one, so "no candidate" proves nothing.
        Status::Incomplete
    } else {
        Status::Complete
    };
    res.found = found.len();
    (res, found)
}

/// A synonym in place of the word counts this much of the word itself.
pub const SYNONYM_FACTOR: f64 = 0.8;

/// The least weight of a query word, however common among the candidates.
pub const MIN_WEIGHT: f64 = 0.1;

/// Scores and sorts: best first; on a tie open before closed, newer first.
///
/// A query word in the title counts 1, only in the text ½ (with no text, as a
/// Bugzilla summary has none: in a search that found the candidate); a synonym of it counts [`SYNONYM_FACTOR`] of that. Each word weighs by how
/// rare it is among these candidates — `ln((N+1)/(df+1))`, at least
/// [`MIN_WEIGHT`] — so a word few of them have (`msagent`) outweighs one most
/// have (`characters`). The score is the weighted share, plus
/// [`PHRASE_BONUS`] for the whole query as a phrase.
pub fn rank(query: &str, mut c: Vec<Candidate>, syn: &Synonyms) -> Vec<Candidate> {
    let terms = significant(query);
    let alts: Vec<Vec<String>> = terms.iter().map(|t| syn.alts(t)).collect();
    let phrase = words(query).join(" ");
    // m[i][t]: how word t stands in candidate i.
    let m: Vec<Vec<f64>> = c
        .iter()
        .map(|x| {
            let tw: HashSet<String> = words(&x.title).iter().map(|w| stem(w)).collect();
            let mut ow: HashSet<String> = words(&x.body).iter().map(|w| stem(w)).collect();
            // What the searches matched speaks only when there is no text to go
            // by (a Bugzilla summary): elsewhere a substring match ("run" in
            // "runtime") would only add noise.
            if x.body.trim().is_empty() {
                ow.extend(x.evidence.iter().flat_map(|e| words(e)).map(|w| stem(&w)));
            }
            alts.iter()
                .map(|a| {
                    // the word itself, else a synonym (worth a little less)
                    let place = |s: &String| {
                        if tw.contains(s) {
                            1.0
                        } else if ow.contains(s) {
                            0.5
                        } else {
                            0.0
                        }
                    };
                    let own = place(&a[0]);
                    let other = a[1..].iter().map(place).fold(0.0, f64::max) * SYNONYM_FACTOR;
                    own.max(other)
                })
                .collect()
        })
        .collect();
    let n = c.len() as f64;
    let weights: Vec<f64> = (0..terms.len())
        .map(|t| {
            let df = m.iter().filter(|row| row[t] > 0.0).count() as f64;
            ((n + 1.0) / (df + 1.0)).ln().max(MIN_WEIGHT)
        })
        .collect();
    let total: f64 = weights.iter().sum();
    for (x, row) in c.iter_mut().zip(&m) {
        let mut v = if total > 0.0 {
            row.iter().zip(&weights).map(|(p, w)| p * w).sum::<f64>() / total
        } else {
            0.0
        };
        if !phrase.is_empty()
            && (words(&x.title).join(" ").contains(&phrase)
                || words(&x.body).join(" ").contains(&phrase))
        {
            v += PHRASE_BONUS;
        }
        x.score = (v * 100.0).round() / 100.0;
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
    syn: &Synonyms,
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
            search_tracker(
                spec_text,
                &plan(&terms, syn, GITHUB_ROUNDS, GITHUB_SYNONYM_ROUNDS, false),
                &[&search],
            )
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
            let (mut t, c) = search_tracker(
                spec_text,
                &plan(&terms, syn, MAX_ROUNDS, SYNONYM_ROUNDS, true),
                &[&issues, &mrs],
            );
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
            let (mut t, c) = search_tracker(
                spec_text,
                &plan(&terms, syn, MAX_ROUNDS, SYNONYM_ROUNDS, true),
                &[&search],
            );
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

pub fn build_report(
    query: &str,
    parts: Vec<(TrackerResult, Vec<Candidate>)>,
    syn: &Synonyms,
) -> Report {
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
        candidates: rank(query, all, syn),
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
        match cfg.dupes.projects.get(name) {
            Some(list) => wheres.extend(list.iter().cloned()),
            None => {
                let known: Vec<&String> = cfg.dupes.projects.keys().collect();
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
    let syn = Synonyms::with(&cfg.dupes.synonyms);
    let (cfg, r, q, syn) = (&cfg, &r, query.as_str(), &syn);
    let parts: Vec<(TrackerResult, Vec<Candidate>)> = std::thread::scope(|sc| {
        let hs: Vec<_> = wheres
            .iter()
            .map(|(_, w)| sc.spawn(move || live_tracker(cfg, syn, r, q, w)))
            .collect();
        hs.into_iter()
            .map(|h| h.join().expect("a tracker thread"))
            .collect()
    });
    let report = build_report(&query, parts, syn);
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
                 "html_url": "https://github.com/o/r/issues/7", "body": "kernel modules upgrade"},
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
                &[&fake(
                    github_page("github:o/r", &gh_answer()).unwrap().hits,
                    &[],
                )],
            )],
            &Synonyms::builtin(),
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
        let r = build_report(
            Q,
            vec![(TrackerResult::new("bugzilla:b"), p.hits)],
            &Synonyms::builtin(),
        );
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
        let r = build_report(Q, vec![(t, c)], &Synonyms::builtin());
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

        // more matches than the one page read: incomplete, not complete
        let mut a = gh_answer();
        a["total_count"] = json!(120);
        let (t, _) = search_tracker(
            "github:o/r",
            &[w(&["x"])],
            &[&|_: &[String]| github_page("g", &a)],
        );
        assert_eq!(t.status, Status::Incomplete);
        assert!(
            t.notes.iter().any(|n| n.contains("unread")),
            "{:?}",
            t.notes
        );
        let r = build_report(Q, vec![(t, vec![])], &Synonyms::builtin());
        assert!(!r.complete);

        // a tracker that cannot be searched makes the whole result incomplete
        let mut fs = TrackerResult::new("archflyspray");
        fs.status = Status::Unsupported;
        let r = build_report(Q, vec![(fs, vec![])], &Synonyms::builtin());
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
                    evidence: Vec::new(),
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
        assert_eq!(
            c.dupes.projects["linux"],
            w(&["archflyspray", "github:o/r"])
        );
    }

    /// A tracker on canned candidates: a search finds those that hold every
    /// word (as a stem substring, the way GitLab and Bugzilla match) in the
    /// title, the text or `hidden` (comments the command never reads).
    fn fake<'a>(
        all: Vec<Candidate>,
        hidden: &'a [(&'a str, &'a str)],
    ) -> impl Fn(&[String]) -> Result<Page, String> + 'a {
        move |ws: &[String]| {
            let hits = all
                .iter()
                .filter(|c| {
                    let extra = hidden
                        .iter()
                        .filter(|(id, _)| *id == c.id)
                        .map(|(_, t)| *t)
                        .collect::<Vec<_>>()
                        .join(" ");
                    let hay = format!("{} {} {extra}", c.title, c.body).to_lowercase();
                    ws.iter().all(|w| hay.contains(&stem(w)))
                })
                .cloned()
                .collect();
            Ok(Page {
                hits,
                ..Page::default()
            })
        }
    }

    fn cand(id: &str, title: &str, body: &str, state: &str, date: &str) -> Candidate {
        Candidate {
            tracker: "t".into(),
            kind: Kind::Issue,
            id: id.into(),
            title: title.into(),
            state: state.into(),
            detail: None,
            date: date.into(),
            url: format!("u{id}"),
            score: 0.0,
            body: body.into(),
            evidence: Vec::new(),
        }
    }

    #[test]
    fn synonyms_count_as_the_word() {
        let s = Synonyms::builtin();
        assert!(s.alts("upgrading").contains(&stem("update")));
        assert!(s.alts("removed").contains(&stem("missing")));
        assert!(s.alts("crashes").contains(&stem("SIGSEGV")));
        assert_eq!(s.alts("kernel"), w(&["kernel"]));
        let mine = Synonyms::with(&[w(&["hidpi", "scaling"])]);
        assert!(mine.alts("HiDPI").contains(&"scal".to_string()));
        let syn_only = score(Q, "Modules of the running kernel deleted on update", "");
        assert!(syn_only > 0.9 && syn_only < 1.0, "{syn_only}");
        // the synonym rounds: smaller sets first, the closest synonyms first
        let plain = rounds(&w(&["kernel", "modules", "upgrade"]), MAX_ROUNDS);
        let extra = synonym_rounds(&plain, &s, 8);
        assert_eq!(extra[0], w(&["kernel", "update"]));
        assert!(extra.iter().all(|r| r.len() == 2));
        let c: Config = toml::from_str(
            "[dupes]\nsynonyms = [[\"hidpi\", \"scaling\"]]\nlinux = [\"archflyspray\"]\n",
        )
        .unwrap();
        assert_eq!(c.dupes.synonyms, vec![w(&["hidpi", "scaling"])]);
        assert_eq!(c.dupes.projects["linux"], w(&["archflyspray"]));
    }

    /// FS#79441, moved to linux#13: its title says "kernel-modules-hook", its
    /// text "after an update" — not "running", "removed" or "upgrade".
    #[test]
    fn a_report_in_other_words_still_comes_up() {
        let mut all =
            vec![
            cand(
                "#13",
                "Add \"kernel-modules-hook\" as optional dependency or integrate",
                "The package kernel-modules-hook allows to keep the kernel and module loading functional after kernel updates by using hooks that copy modules.",
                "open",
                "2023-08-21",
            ),
            cand("#55", "Kernel upgrade breaks yarn", "", "open", "2024-05-21"),
            cand("#10", "Versioned Kernel installs", "modules", "open", "2009-10-16"),
        ];
        for i in 0..6 {
            all.push(cand(
                &format!("#{}", 100 + i),
                "Kernel panic on boot",
                "the kernel crashed",
                "closed",
                "2025-01-01",
            ));
        }
        let syn = Synonyms::builtin();
        let terms = significant(Q);
        let (t, c) = search_tracker(
            "gitlab:a/b",
            &plan(&terms, &syn, MAX_ROUNDS, SYNONYM_ROUNDS, true),
            &[&fake(all, &[])],
        );
        assert_eq!(t.status, Status::Complete);
        assert!(c.iter().any(|x| x.id == "#13"), "linux#13 not found at all");
        let r = build_report(Q, vec![(t, c)], &syn);
        assert_eq!(r.candidates[0].id, "#13", "{:#?}", r.candidates);
    }

    /// Bug 60177: "Microsoft Agent 2.0: Characters.Load fails…" — "msagent"
    /// only in its comments, which the search sees and we do not read.
    #[test]
    fn a_rare_word_outweighs_common_ones() {
        let q = "msagent character not shown";
        let all = vec![
            cand(
                "60177",
                "Microsoft Agent 2.0: Characters.Load fails with 0x80042001",
                "",
                "open",
                "2026-08-16",
            ),
            cand(
                "5336",
                "Special characters are not shown in message log",
                "",
                "closed",
                "2006-06-02",
            ),
            cand(
                "7379",
                "Special characters dont shown in Finale",
                "",
                "closed",
                "2007-02-08",
            ),
            cand(
                "10505",
                "characters of each line are shown over each other",
                "",
                "closed",
                "2007-11-19",
            ),
            cand(
                "9892",
                "Inventory view instead of character portrait",
                "",
                "closed",
                "2007-10-04",
            ),
            cand(
                "8000",
                "Unicode characters missing in dialogs",
                "",
                "closed",
                "2008-01-01",
            ),
        ];
        let hidden = [("60177", "comment: the msagent sample shows nothing")];
        let syn = Synonyms::builtin();
        let (t, c) = search_tracker(
            "bugzilla:b",
            &plan(&significant(q), &syn, MAX_ROUNDS, SYNONYM_ROUNDS, true),
            &[&fake(all, &hidden)],
        );
        let r = build_report(q, vec![(t, c)], &syn);
        assert_eq!(r.candidates[0].id, "60177", "{:#?}", r.candidates);
    }
}
