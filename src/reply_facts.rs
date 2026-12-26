//! `brighella reply-facts OWNER/REPO#N` — the facts and numbers for an
//! answer to a person, gathered by the robot, so that whoever writes the
//! answer writes words around a finished summary and takes no number from
//! memory.
//!
//! What it gathers (reading only — nothing is posted anywhere):
//!
//! 1. **The thread** (through `gh`): who asked last (the last comment of a
//!    person who is not us), the questions (sentences ending in `?`) and the
//!    lines quoted (`> …`); every earlier answer of ours with the promises in
//!    it (`I'll …`, `we will …`, `we're switching …`, `научим …`), each
//!    matched against our commits since that answer: done (pushed or only
//!    local), or open.
//! 2. **What the question names** — code spans, flags, file names,
//!    identifiers, exit codes, versions, proper names, and the `terms` of the
//!    config — and where each is in our checkout (`git grep`, `path:line`).
//! 3. **What we did since our last answer**: commits on every branch, local
//!    branches touched, pull requests updated, and how far the main branch
//!    is ahead of its remote (done but not pushed).
//! 4. **Numbers**, only from files: each `[[run]]` of the config names a
//!    summary (`j2me-check --suite`'s `summary.md`, whose `engine-order.md`
//!    tables are followed, or any JSON with numbers) and optionally the
//!    command that makes it (run first, through `heavy-run` when `heavy`).
//!    A table puts the runs side by side with the change from the first to
//!    the last; every row names its source files. A run whose summary is not
//!    there yet is named as not ready, never filled in.
//! 5. **The draft** (`--draft FILE`): every number in it must be in a source
//!    (a run, the thread, a `facts` file); a number found only in a run that
//!    a later run replaced is stale; a promise must not be already kept (then
//!    say it is done) nor point at nothing; a path, branch or flag it names
//!    must exist (a branch only local is invisible to people).
//!
//! Exit codes: 0 the summary is complete; 3 the draft disagrees with it;
//! 1 something could not be read (no network is an error, never an empty
//! summary); 2 bad arguments or config.

use crate::gh::{gist, is_bot_login, short, ts, Gh};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

const PER_PAGE: usize = 100;
const MAX_PAGES: usize = 10;
/// Hits of one name shown (all are counted).
const HITS_SHOWN: usize = 6;
/// Commits and pull requests listed since our last answer.
const LIST_MAX: usize = 30;

// ---------------------------------------------------------------- config

/// The config (`--config FILE`), every key optional.
#[derive(Deserialize, Default, Debug)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Our checkout of the repository (default: `--repo`, else none: no
    /// grep, no commits).
    #[serde(default)]
    pub repo: Option<String>,
    /// More logins that are us besides the `gh` user.
    #[serde(default)]
    pub us: Vec<String>,
    /// More names to look up in the checkout besides those the question names.
    #[serde(default)]
    pub terms: Vec<String>,
    /// Files whose numbers count as sourced in the draft check (logs, notes
    /// of a measurement).
    #[serde(default)]
    pub facts: Vec<String>,
    /// What to measure, in order: the first is "before", the last ready one
    /// "after".
    #[serde(default, rename = "run")]
    pub runs: Vec<RunConfig>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct RunConfig {
    /// A short name (a column of the table).
    pub name: String,
    /// The file it leaves: `summary.md` of `j2me-check --suite`, or JSON.
    pub summary: String,
    /// The command that makes it (skipped with `--no-run`).
    #[serde(default)]
    pub command: Vec<String>,
    /// Run the command through `heavy-run`.
    #[serde(default)]
    pub heavy: bool,
    /// Seconds before the command is killed (default 4 h).
    #[serde(default)]
    pub timeout_s: Option<u64>,
    /// The folder the command runs in.
    #[serde(default)]
    pub cwd: Option<String>,
}

/// `~/x` → `$HOME/x`.
pub fn expand(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(h) = std::env::var_os("HOME") {
            return PathBuf::from(h).join(rest);
        }
    }
    PathBuf::from(p)
}

// ---------------------------------------------------------------- target

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl Target {
    pub fn name(&self) -> String {
        format!("{}/{}#{}", self.owner, self.repo, self.number)
    }
}

/// `OWNER/REPO#N` or a GitHub link to an issue or pull request.
pub fn parse_target(s: &str) -> Option<Target> {
    let s = s.trim().trim_end_matches('/');
    let (owner, repo, n) = if let Some(rest) = s
        .strip_prefix("https://github.com/")
        .or_else(|| s.strip_prefix("github.com/"))
    {
        let p: Vec<&str> = rest.split('/').collect();
        if p.len() < 4 || !(p[2] == "issues" || p[2] == "pull") {
            return None;
        }
        let n = p[3].split(['#', '?']).next().unwrap_or("");
        (p[0], p[1], n)
    } else {
        let (path, n) = s.split_once('#')?;
        let (o, r) = path.split_once('/')?;
        (o, r, n)
    };
    let number = n.parse::<u64>().ok()?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return None;
    }
    Some(Target {
        owner: owner.to_string(),
        repo: repo.to_string(),
        number,
    })
}

// ---------------------------------------------------------------- report

#[derive(Serialize, Debug, Default)]
pub struct Report {
    pub target: String,
    pub title: String,
    pub url: String,
    pub kind: String,
    pub state: String,
    pub asked: Option<Asked>,
    pub our_replies: Vec<Reply>,
    pub mentioned: Vec<Mention>,
    /// Our last answer (UTC), the start of "since".
    pub since: Option<String>,
    pub commits: Vec<CommitRef>,
    /// Commits since our last answer that the list leaves out.
    pub commits_omitted: usize,
    pub branches: Vec<String>,
    pub pulls: Vec<String>,
    /// `main is N ahead of origin/main` and the like.
    pub unpushed: Option<String>,
    pub runs: Vec<RunReport>,
    pub table: Vec<Row>,
    /// Footnotes of the table: `[n]` → file.
    pub sources: Vec<String>,
    pub draft: Option<DraftCheck>,
    pub errors: Vec<String>,
}

#[derive(Serialize, Debug, Default, Clone)]
pub struct Asked {
    pub author: String,
    pub at: String,
    pub url: String,
    pub questions: Vec<String>,
    pub quotes: Vec<String>,
    /// We have not answered after it.
    pub open: bool,
}

#[derive(Serialize, Debug, Default, Clone)]
pub struct Reply {
    pub author: String,
    pub at: String,
    pub url: String,
    pub gist: String,
    pub promises: Vec<Promise>,
}

#[derive(Serialize, Debug, Default, Clone, PartialEq)]
pub struct Promise {
    pub text: String,
    /// `done` (a pushed commit), `done-local` (only unpushed commits),
    /// `open` (no commit found), `unknown` (no checkout to look in, or git
    /// failed: then `error`).
    pub status: String,
    /// `hash subject` of the commits that keep it.
    pub commits: Vec<String>,
    /// Why the commits could not be read (status `unknown`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Serialize, Debug, Default, Clone)]
pub struct Mention {
    pub term: String,
    pub kind: String,
    pub total: usize,
    pub hits: Vec<String>,
}

#[derive(Serialize, Debug, Default, Clone)]
pub struct CommitRef {
    pub hash: String,
    pub date: String,
    pub subject: String,
    pub pushed: bool,
    /// Names something the question names.
    pub related: bool,
}

#[derive(Serialize, Debug, Default, Clone)]
pub struct RunReport {
    pub name: String,
    pub summary: String,
    /// `read`, `ran`, `not-ready`, `failed`.
    pub status: String,
    pub note: String,
    /// key → (value, source file).
    pub values: BTreeMap<String, (String, String)>,
}

#[derive(Serialize, Debug, Default, Clone)]
pub struct Row {
    pub key: String,
    /// One per ready run, in order (`""` when the run has no such key).
    pub values: Vec<String>,
    /// From the first ready run to the last.
    pub delta: String,
    /// Footnote numbers of the files the values come from.
    pub sources: Vec<usize>,
}

#[derive(Serialize, Debug, Default, Clone)]
pub struct DraftCheck {
    pub path: String,
    pub numbers_checked: usize,
    pub warnings: Vec<Warning>,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Warning {
    /// `number`, `stale`, `promise-open`, `promise-done`, `promise-unknown`, `path`, `branch`, `flag`.
    pub kind: String,
    pub line: usize,
    pub text: String,
    pub detail: String,
}

// ---------------------------------------------------------------- text

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("a valid pattern"))
}

/// The body without HTML comments and fenced code blocks; quoted lines
/// apart.
fn split_quotes(body: &str) -> (Vec<String>, Vec<String>) {
    let mut t = String::new();
    let mut rest = body;
    while let Some(i) = rest.find("<!--") {
        t.push_str(&rest[..i]);
        rest = match rest[i..].find("-->") {
            Some(j) => &rest[i + j + 3..],
            None => "",
        };
    }
    t.push_str(rest);
    let (mut lines, mut quotes) = (Vec::new(), Vec::new());
    let mut fence = false;
    for l in t.lines() {
        let s = l.trim();
        if s.starts_with("```") {
            fence = !fence;
            continue;
        }
        if fence {
            continue;
        }
        if let Some(q) = s.strip_prefix('>') {
            let q = q.trim();
            if !q.is_empty() {
                quotes.push(q.to_string());
            }
            continue;
        }
        lines.push(l.to_string());
    }
    (lines, quotes)
}

/// The sentences of some lines: each line on its own (bullets and `#`
/// marks dropped), cut after `.`, `!`, `?` followed by a space.
pub fn sentences(lines: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for l in lines {
        let l = l
            .trim()
            .trim_start_matches(['-', '*', '#', ' '])
            .replace("**", "");
        let mut cur = String::new();
        let mut chars = l.chars().peekable();
        while let Some(c) = chars.next() {
            cur.push(c);
            if matches!(c, '.' | '!' | '?') && chars.peek().is_none_or(|n| n.is_whitespace()) {
                let s = cur.trim().to_string();
                if !s.is_empty() {
                    out.push(s);
                }
                cur.clear();
            }
        }
        let s = cur.trim().to_string();
        if !s.is_empty() {
            out.push(s);
        }
    }
    out
}

/// The questions of a comment: its sentences ending in `?`.
pub fn questions(body: &str) -> (Vec<String>, Vec<String>) {
    let (lines, quotes) = split_quotes(body);
    let q = sentences(&lines)
        .into_iter()
        .filter(|s| s.ends_with('?'))
        .collect();
    (q, quotes)
}

/// Whether a sentence promises something to come.
pub fn is_promise(sentence: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = re(
        &R,
        r"\b(i'll|i will|we'll|we will|i'm going to|we're going to|we are going to|i am going to|we're switching|we are switching|i'm switching|will be fixed|will follow|next release|научим|сделаем|добавим|исправим|переделаем|сделаю|исправлю|добавлю|научу|пришлю|выложу)\b",
    );
    r.is_match(&sentence.to_lowercase().replace('’', "'"))
}

/// The promises of a comment or draft: the sentences that promise.
pub fn promises_in(body: &str) -> Vec<String> {
    let (lines, _) = split_quotes(body);
    sentences(&lines)
        .into_iter()
        .filter(|s| is_promise(s))
        .collect()
}

const STOP: &[&str] = &[
    "about",
    "their",
    "there",
    "which",
    "would",
    "could",
    "should",
    "these",
    "those",
    "other",
    "first",
    "being",
    "after",
    "before",
    "going",
    "still",
    "where",
    "while",
    "thanks",
    "really",
    "think",
    "right",
    "maybe",
    "every",
    "again",
    "because",
    "ything",
    "something",
    "people",
    "always",
    "never",
    "though",
    "through",
    "teach",
];

/// The words a promise is recognised by in a commit: code spans and
/// identifier-like words (`$`, `_`, `::`, `/`) are strong, other words of five
/// letters or more are weak.
pub fn keywords(text: &str) -> (Vec<String>, Vec<String>) {
    let mut strong = BTreeSet::new();
    let mut weak = BTreeSet::new();
    let mut plain = String::new();
    for (i, p) in text.split('`').enumerate() {
        if i % 2 == 1 && !p.trim().is_empty() {
            strong.insert(p.trim().to_lowercase());
        } else {
            plain.push_str(p);
            plain.push(' ');
        }
    }
    for w in plain.split(|c: char| !(c.is_alphanumeric() || "$_:/.-".contains(c))) {
        let w = w.trim_matches(['.', ':', '-', '/']).to_lowercase();
        if w.is_empty() {
            continue;
        }
        if w.contains('$') || w.contains('_') || w.contains("::") || w.contains('/') {
            strong.insert(w);
        } else if w.chars().count() >= 5 && !STOP.contains(&w.as_str()) {
            weak.insert(w);
        }
    }
    (strong.into_iter().collect(), weak.into_iter().collect())
}

/// Whether a commit message keeps a promise: a strong word in it, or two
/// weak ones.
pub fn keeps(message: &str, strong: &[String], weak: &[String]) -> bool {
    let m = message.to_lowercase();
    strong.iter().any(|k| m.contains(k.as_str()))
        || weak.iter().filter(|k| m.contains(k.as_str())).count() >= 2
}

/// The names a question gives: (term, kind).
pub fn mentions(body: &str) -> Vec<(String, String)> {
    static CODE: OnceLock<Regex> = OnceLock::new();
    static FLAG: OnceLock<Regex> = OnceLock::new();
    static FILE: OnceLock<Regex> = OnceLock::new();
    static EXIT: OnceLock<Regex> = OnceLock::new();
    static IDENT: OnceLock<Regex> = OnceLock::new();
    static VER: OnceLock<Regex> = OnceLock::new();
    let (lines, quotes) = split_quotes(body);
    let mut text = lines.join("\n");
    for q in &quotes {
        text.push('\n');
        text.push_str(q);
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |t: &str, k: &str| {
        let t = t.trim().to_string();
        if !t.is_empty() && !out.iter().any(|(x, _)| x.eq_ignore_ascii_case(&t)) {
            out.push((t, k.to_string()));
        }
    };
    for c in re(&CODE, r"`([^`\n]+)`").captures_iter(&text) {
        add(&c[1], "code");
    }
    let lower = text.to_lowercase();
    for c in re(
        &EXIT,
        r"\b(?:exits?|exited|exiting|exit code|return code|status)\s+(?:with\s+)?(?:code\s+|status\s+)?(\d{1,3})\b",
    )
    .captures_iter(&lower)
    {
        add(&format!("exit code {}", &c[1]), "exit-code");
    }
    for m in re(&FLAG, r"(?:^|\s)(--[a-z][a-z0-9-]+)").captures_iter(&text) {
        add(&m[1], "flag");
    }
    for m in re(
        &FILE,
        r"[\w./-]+\.(?:rs|java|toml|md|kt|c|h|cpp|sh|json|jar|class|txt)\b",
    )
    .find_iter(&text)
    {
        add(m.as_str(), "file");
    }
    for m in re(
        &IDENT,
        r"\b(?:[A-Za-z][A-Za-z0-9]*_[A-Za-z0-9_]+|[a-z]+[A-Z][A-Za-z0-9]*|[A-Z][a-z]+[A-Z][A-Za-z0-9]*|\w+\(\))",
    )
    .find_iter(&text)
    {
        add(m.as_str().trim_end_matches("()"), "name");
    }
    for m in re(&VER, r"\b\d+\.\d+(?:\.\d+)+\b").find_iter(&text) {
        add(m.as_str(), "version");
    }
    // Proper names: a capitalised word inside a sentence, said more than
    // just once at its start.
    const COMMON: &[&str] = &[
        "I",
        "I'm",
        "I've",
        "The",
        "This",
        "That",
        "Thanks",
        "Could",
        "Would",
        "Should",
        "Source",
        "Also",
        "Honestly",
        "Currently",
        "Rust",
        "Java",
        "GitHub",
    ];
    for s in sentences(&lines) {
        for (i, w) in s.split_whitespace().enumerate() {
            let w = w.trim_matches(|c: char| !c.is_alphanumeric());
            let mut ch = w.chars();
            let cap = ch.next().is_some_and(|c| c.is_uppercase());
            if i > 0
                && cap
                && w.chars().count() >= 4
                && ch.all(|c| c.is_lowercase())
                && !COMMON.contains(&w)
            {
                add(w, "name");
            }
        }
    }
    out
}

// ---------------------------------------------------------------- numbers in text

/// The chains `a/b/…` of numbers in a line (spaces around `/` allowed), as
/// (start, end, normalised).
fn chains(line: &str) -> Vec<(usize, usize, String)> {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"\d+(?:\s*/\s*\d+)+")
        .find_iter(line)
        .filter(|m| {
            let before = line[..m.start()].chars().next_back();
            let after = line[m.end()..].chars().next();
            !before.is_some_and(|c| c.is_alphanumeric() || "_$/".contains(c))
                && !after.is_some_and(|c| c.is_alphanumeric() || "_$/".contains(c))
        })
        .map(|m| {
            let s: String = m.as_str().chars().filter(|c| !c.is_whitespace()).collect();
            (m.start(), m.end(), s)
        })
        .collect()
}

/// The quadruples `a/b/c/d` of a line.
pub fn quads_in(line: &str) -> Vec<String> {
    chains(line)
        .into_iter()
        .filter(|(_, _, s)| s.split('/').count() == 4)
        .map(|(_, _, s)| s)
        .collect()
}

/// The free-standing numbers of a line: not inside a quadruple, a word
/// (`N9`, `240x320`, `$sf$rethrow0`) or a link; `2026.12.11` is one number.
pub fn numbers_in(line: &str) -> Vec<String> {
    static URL: OnceLock<Regex> = OnceLock::new();
    static NUM: OnceLock<Regex> = OnceLock::new();
    let mut l = line.replace("**", "");
    for (a, b, s) in chains(&l).into_iter().rev() {
        if s.split('/').count() == 4 {
            l.replace_range(a..b, &" ".repeat(b - a));
        }
    }
    let l = re(&URL, r"https?://\S+").replace_all(&l, " ").into_owned();
    let mut out = Vec::new();
    for m in re(&NUM, r"\d+(?:[.,]\d+)*").find_iter(&l) {
        let before = l[..m.start()].chars().next_back();
        let after = l[m.end()..].chars().next();
        let joined = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || "_$".contains(c));
        // `#30` is a reference, not a number.
        if joined(before) || joined(after) || before == Some('#') {
            continue;
        }
        if is_day_month(m.as_str()) {
            continue;
        }
        out.push(m.as_str().to_string());
    }
    out
}

/// A bare file name of source or data (`semdiff.rs`, `corpus.toml`), told
/// by its extension; with a `/` it is a path and checked as one. Java and
/// text files are left out: a draft about a decompiled game names the
/// game's files (`Tools.java`), which are not ours.
fn is_file_name(s: &str) -> bool {
    const EXT: &[&str] = &["rs", "toml", "md", "sh", "json", "yml", "yaml"];
    !s.contains('/')
        && s.rsplit_once('.').is_some_and(|(stem, ext)| {
            !stem.is_empty()
                && EXT.contains(&ext)
                && stem
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_-.".contains(c))
        })
}

/// A date written `24.12` or `24.12.2026`: not a measured number.
fn is_day_month(t: &str) -> bool {
    let p: Vec<&str> = t.split('.').collect();
    if !(p.len() == 2 || (p.len() == 3 && (p[2].len() == 2 || p[2].len() == 4))) {
        return false;
    }
    let (Ok(d), Ok(m)) = (p[0].parse::<u32>(), p[1].parse::<u32>()) else {
        return false;
    };
    p[0].len() <= 2 && p[1].len() == 2 && (1..=31).contains(&d) && (1..=12).contains(&m)
}

// ---------------------------------------------------------------- summaries

/// The numbers of a `j2me-check --suite` summary and the `engine-order.md`
/// tables it points to: key → (value, file).
pub fn read_suite_summary(path: &Path) -> Result<BTreeMap<String, (String, String)>, String> {
    static DETAIL: OnceLock<Regex> = OnceLock::new();
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let src = path.display().to_string();
    let mut rows: Vec<(String, String, String)> = Vec::new();
    let mut tables = BTreeSet::new();
    for l in text.lines() {
        let cells: Vec<&str> = l
            .trim()
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect();
        if cells.len() < 4 || cells[0] == "suite" || cells[0].starts_with("---") {
            continue;
        }
        let (suite, what, detail) = (cells[0], cells[1], cells[3]);
        let key = if let Some(v) = what.strip_prefix("variant ") {
            v.split(':').next().unwrap_or(v).trim().to_string()
        } else if what.starts_with("can-fail") {
            "control".to_string()
        } else {
            what.to_string()
        };
        if let Some(c) = re(
            &DETAIL,
            r"^(?:caught — )?(?:equal|better|worse|mixed|same)\s+(\d+(?:/\d+)+)\s+vs",
        )
        .captures(detail)
        {
            rows.push((
                suite.to_string(),
                format!("{key} · total"),
                c[1].to_string(),
            ));
        }
        // The table link is the last `; `-separated part of the detail; it may
        // be relative (to the summary's folder) or contain spaces.
        for part in detail.split("; ") {
            let part = part.trim().trim_end_matches([';', ',']);
            if part.ends_with("engine-order.md") {
                tables.insert(part.to_string());
            }
        }
    }
    if rows.is_empty() {
        return Err(format!(
            "{}: no rows of a j2me-check --suite summary",
            path.display()
        ));
    }
    let suites: BTreeSet<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    let many = suites.len() > 1;
    let mut out = BTreeMap::new();
    for (suite, key, v) in &rows {
        let k = if many {
            format!("{suite}: {key}")
        } else {
            key.clone()
        };
        // pre-review: allow overwrite-key — a variant is one row of its suite, and the suite is in the key when there are several
        out.insert(k, (v.clone(), src.clone()));
    }
    let base = path.parent().unwrap_or(Path::new("."));
    for t in tables {
        // A relative link is written relative to the working folder of the
        // run that made it, which may be the summary's folder or any folder
        // above it (`--out out` gives `out/suite/engine-order.md` in
        // `out/summary.md`): the first ancestor that has it wins.
        let tp = if Path::new(&t).is_absolute() {
            PathBuf::from(&t)
        } else {
            base.ancestors()
                .map(|a| a.join(&t))
                .find(|p| p.is_file())
                .unwrap_or_else(|| base.join(&t))
        };
        let md = std::fs::read_to_string(&tp).map_err(|e| {
            format!(
                "{}: the table it links, {}, can't be read: {e}",
                path.display(),
                tp.display()
            )
        })?;
        let suite = md
            .lines()
            .next()
            .and_then(|l| l.split(": ").nth(1))
            .unwrap_or("")
            .trim()
            .to_string();
        let mut header: Vec<String> = Vec::new();
        for l in md.lines() {
            let l = l.trim();
            if !l.starts_with('|') {
                continue;
            }
            let cells: Vec<String> = l
                .trim_matches('|')
                .split('|')
                .map(|c| c.trim().replace("**", ""))
                .collect();
            if cells.first().is_some_and(|c| c == "jar") {
                header = cells;
                continue;
            }
            if header.is_empty() || cells[0].starts_with("---") || cells[0].starts_with("total") {
                continue;
            }
            for (i, c) in cells.iter().enumerate().skip(1) {
                let Some(var) = header.get(i) else { continue };
                let v = c.split_whitespace().next().unwrap_or("");
                if v.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
                    let k = if many {
                        format!("{suite}: {var} · {}", cells[0])
                    } else {
                        format!("{var} · {}", cells[0])
                    };
                    // pre-review: allow overwrite-key — one cell per variant and jar of a suite
                    out.insert(k, (v.to_string(), t.clone()));
                }
            }
        }
    }
    Ok(out)
}

/// Every number of a JSON file, by its path (`a.b.0.c`).
pub fn read_json_numbers(path: &Path) -> Result<BTreeMap<String, (String, String)>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: not JSON: {e}", path.display()))?;
    let mut out = BTreeMap::new();
    fn walk(v: &Value, key: &str, src: &str, out: &mut BTreeMap<String, (String, String)>) {
        match v {
            Value::Number(n) => {
                out.insert(key.to_string(), (n.to_string(), src.to_string()));
            }
            Value::Object(m) => {
                for (k, x) in m {
                    let kk = if key.is_empty() {
                        k.clone()
                    } else {
                        format!("{key}.{k}")
                    };
                    walk(x, &kk, src, out);
                }
            }
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    walk(x, &format!("{key}.{i}"), src, out);
                }
            }
            _ => {}
        }
    }
    walk(&v, "", &path.display().to_string(), &mut out);
    Ok(out)
}

/// The change from `a` to `b`: per part of `x/y/z`, signed; `""` when they
/// do not compare.
pub fn delta(a: &str, b: &str) -> String {
    let pa: Vec<&str> = a.split('/').collect();
    let pb: Vec<&str> = b.split('/').collect();
    if a.is_empty() || b.is_empty() || pa.len() != pb.len() {
        return String::new();
    }
    let mut out = Vec::new();
    for (x, y) in pa.iter().zip(&pb) {
        let (Ok(x), Ok(y)) = (x.parse::<f64>(), y.parse::<f64>()) else {
            return String::new();
        };
        let d = y - x;
        out.push(if d == 0.0 {
            "0".to_string()
        } else if d.fract() == 0.0 {
            format!("{:+}", d as i64)
        } else {
            format!("{d:+.3}")
        });
    }
    out.join("/")
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// One `[[run]]`: its command (unless `no_run`), then its summary.
pub fn do_run(rc: &RunConfig, no_run: bool, heavy_run: &str) -> RunReport {
    let cwd = rc.cwd.as_deref().map(expand);
    // A relative summary is in the folder the command runs in.
    let path = match &cwd {
        Some(d) if expand(&rc.summary).is_relative() => d.join(expand(&rc.summary)),
        _ => expand(&rc.summary),
    };
    let mut r = RunReport {
        name: rc.name.clone(),
        summary: path.display().to_string(),
        ..RunReport::default()
    };
    let mut ran_note = None;
    if !rc.command.is_empty() && !no_run {
        let before = mtime(&path);
        let mut argv: Vec<String> = Vec::new();
        if rc.heavy {
            argv.push(heavy_run.to_string());
        }
        // pre-review: allow relative-cwd — the arguments of a run are meant relative to its `cwd`, as in a shell there
        argv.extend(rc.command.iter().map(|a| expand(a).display().to_string()));
        let timeout = Duration::from_secs(rc.timeout_s.unwrap_or(4 * 3600));
        let res = run_in(&argv, cwd.as_deref(), timeout);
        let fresh = mtime(&path).is_some_and(|m| before != Some(m));
        match res {
            Ok(()) if fresh || before.is_none() && path.exists() => {
                ran_note = Some("ran".to_string())
            }
            Ok(()) => {
                // A command that "succeeds" but leaves the old summary as it
                // was (skipped, or wrote to another folder): its numbers are
                // not this run's.
                r.status = "failed".into();
                r.note = format!(
                    "{}: exited 0 but did not renew {}",
                    argv.join(" "),
                    path.display()
                );
                return r;
            }
            Err(e) if fresh => ran_note = Some(format!("ran, {e}")),
            Err(e) => {
                r.status = "failed".into();
                r.note = format!("{}: {e}; the summary was not renewed", argv.join(" "));
                return r;
            }
        }
    }
    if !path.exists() {
        r.status = "not-ready".into();
        r.note = "no summary yet".into();
        return r;
    }
    let read = if path.extension().is_some_and(|e| e == "json") {
        read_json_numbers(&path)
    } else {
        read_suite_summary(&path)
    };
    match read {
        Ok(v) => {
            r.values = v;
            r.status = if ran_note.is_some() { "ran" } else { "read" }.into();
            r.note = ran_note.unwrap_or_default();
        }
        Err(e) => {
            r.status = "failed".into();
            r.note = e;
        }
    }
    r
}

/// Runs `argv` with a time limit; output goes to the terminal's stderr.
fn run_in(argv: &[String], cwd: Option<&Path>, timeout: Duration) -> Result<(), String> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", argv[0]))?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(s)) => return Err(format!("exit {}", s.code().unwrap_or(-1))),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("killed after {} s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// The table of the ready runs, totals first, then the rows whose values
/// differ between runs; and its footnotes.
pub fn build_table(runs: &[RunReport]) -> (Vec<Row>, Vec<String>) {
    let ready: Vec<&RunReport> = runs.iter().filter(|r| !r.values.is_empty()).collect();
    let mut sources: Vec<String> = Vec::new();
    let mut note = |s: &str| -> usize {
        if let Some(i) = sources.iter().position(|x| x == s) {
            i + 1
        } else {
            sources.push(s.to_string());
            sources.len()
        }
    };
    let keys: BTreeSet<&String> = ready.iter().flat_map(|r| r.values.keys()).collect();
    let mut totals = Vec::new();
    let mut rest = Vec::new();
    for k in keys {
        let vals: Vec<String> = ready
            .iter()
            .map(|r| r.values.get(k).map(|v| v.0.clone()).unwrap_or_default())
            .collect();
        let total = k.ends_with("· total") || k == "control";
        let all_same = vals.windows(2).all(|w| w[0] == w[1]);
        if !total && all_same && ready.len() > 1 {
            continue;
        }
        let srcs: Vec<usize> = ready
            .iter()
            .filter_map(|r| r.values.get(k).map(|v| note(&v.1)))
            .collect();
        let d = delta(
            vals.first().map(String::as_str).unwrap_or(""),
            vals.last().map(String::as_str).unwrap_or(""),
        );
        let row = Row {
            key: k.clone(),
            values: vals,
            delta: d,
            sources: srcs,
        };
        if total {
            totals.push(row);
        } else {
            rest.push(row);
        }
    }
    totals.extend(rest);
    (totals, sources)
}

// ---------------------------------------------------------------- git

pub struct Git {
    pub dir: PathBuf,
}

impl Git {
    fn run(&self, args: &[&str]) -> Result<String, String> {
        let o = Command::new("git")
            .arg("-C")
            .arg(&self.dir)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if !o.status.success() && o.status.code() != Some(1) {
            let e = String::from_utf8_lossy(&o.stderr);
            return Err(format!(
                "git {}: {}",
                args.first().unwrap_or(&""),
                e.lines().next().unwrap_or("").trim()
            ));
        }
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    }

    /// Where a name is: `path:line: text`, files under `src/` first, and
    /// how many hits in all.
    pub fn grep(&self, term: &str, kind: &str) -> (usize, Vec<String>) {
        let out = if kind == "exit-code" {
            let n = term.rsplit(' ').next().unwrap_or("");
            let pat = format!(
                r"(exits?( with)?( code)? {n}([^0-9]|$)|exit code \{{|\.code\(\) *[!=]= *Some\({n}\)|exit\({n}\)|ExitCode::from\({n}\))"
            );
            self.run(&["grep", "-n", "-I", "-i", "-E", "-e", &pat])
        } else {
            self.run(&["grep", "-n", "-I", "-F", "-i", "-e", term])
        };
        let mut hits: Vec<String> = out
            .unwrap_or_default()
            .lines()
            .map(|l| {
                let mut p = l.splitn(3, ':');
                let (f, n, t) = (
                    p.next().unwrap_or(""),
                    p.next().unwrap_or(""),
                    p.next().unwrap_or(""),
                );
                format!("{f}:{n}: {}", short(t.trim(), 100))
            })
            .collect();
        hits.sort_by_key(|h| {
            let f = h.split(':').next().unwrap_or("");
            (
                !f.starts_with("src/"),
                f.contains("test") || f.starts_with("tests/"),
                f.ends_with(".md"),
            )
        });
        let total = hits.len();
        hits.truncate(HITS_SHOWN);
        (total, hits)
    }

    /// Commits on every branch since `since`: (hash, date, subject, body).
    /// Err — git failed: that is not "no commits".
    pub fn log_since(&self, since: &str) -> Result<Vec<(String, String, String, String)>, String> {
        let out = self.run(&[
            "log",
            "--all",
            &format!("--since={since}"),
            "--format=%h%x1f%cI%x1f%s%x1f%b%x1e",
        ])?;
        Ok(out
            .split('\x1e')
            .filter_map(|rec| {
                let f: Vec<&str> = rec.trim_start_matches('\n').split('\x1f').collect();
                (f.len() >= 4 && !f[0].is_empty()).then(|| {
                    (
                        f[0].to_string(),
                        f[1].to_string(),
                        f[2].to_string(),
                        f[3].trim().to_string(),
                    )
                })
            })
            .collect())
    }

    /// Whether a commit is on any remote branch.
    pub fn pushed(&self, hash: &str) -> bool {
        self.run(&["branch", "-r", "--contains", hash])
            .map(|o| !o.trim().is_empty())
            .unwrap_or(false)
    }

    /// Local branches with commits since `since`, with how they stand
    /// against their upstream. Err — git failed: that is not "no branches".
    pub fn branches_since(&self, since: &str) -> Result<Vec<String>, String> {
        let out = self
            .run(&[
                "for-each-ref",
                "refs/heads",
                "--sort=-committerdate",
                "--format=%(refname:short)\x1f%(committerdate:iso-strict)\x1f%(upstream:short)\x1f%(upstream:track)\x1f%(subject)",
            ])?;
        Ok(out
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\x1f').collect();
                if f.len() < 5 || iso_utc(f[1]).as_str() < ts(since) {
                    return None;
                }
                let up = if f[2].is_empty() {
                    "no upstream (not pushed)".to_string()
                } else if f[3].is_empty() {
                    format!("= {}", f[2])
                } else {
                    format!("{} {}", f[2], f[3])
                };
                Some(format!("{} ({up}): {}", f[0], short(f[4], 80)))
            })
            .collect())
    }

    /// `main is N ahead of origin/main` when the checked-out branch has
    /// unpushed commits.
    pub fn unpushed(&self) -> Option<String> {
        let b = self.run(&["rev-parse", "--abbrev-ref", "HEAD"]).ok()?;
        let b = b.trim();
        let up = self
            .run(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"])
            .ok()?;
        let up = up.trim();
        if up.is_empty() {
            return None;
        }
        let n = self
            .run(&["rev-list", "--count", &format!("{up}..HEAD")])
            .ok()?;
        let n: u64 = n.trim().parse().ok()?;
        (n > 0).then(|| format!("{b} is {n} commits ahead of {up} (not pushed)"))
    }

    /// Whether a branch exists: `local`, `remote`, or not at all.
    pub fn branch(&self, name: &str) -> Option<&'static str> {
        let has = |r: &str| {
            self.run(&["rev-parse", "--verify", "--quiet", r])
                .map(|o| !o.trim().is_empty())
                .unwrap_or(false)
        };
        // Any remote: a branch pushed to a fork is published too. The
        // remotes are asked by name, as a remote name may hold a `/`.
        let on_remote = self
            .run(&["remote"])
            .map(|o| {
                o.lines()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .any(|r| has(&format!("refs/remotes/{r}/{name}")))
            })
            .unwrap_or(false);
        if on_remote {
            Some("remote")
        } else if has(&format!("refs/heads/{name}")) {
            Some("local")
        } else {
            None
        }
    }

    pub fn tracked(&self, path: &str) -> bool {
        self.dir.join(path).exists()
    }

    /// Whether a tracked file anywhere in the checkout has this name.
    pub fn has_file_named(&self, name: &str) -> bool {
        self.run(&["ls-files", "--", &format!(":(glob)**/{name}")])
            .map(|o| !o.trim().is_empty())
            .unwrap_or(false)
    }
}

/// A git ISO date (`2026-12-26T02:30:23+01:00`) as UTC `YYYY-MM-DDTHH:MM:SS`.
pub fn iso_utc(s: &str) -> String {
    let s = s.trim();
    if s.len() < 19 {
        return s.to_string();
    }
    let (base, off) = s.split_at(19);
    let off = off.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let sign = match off.chars().next() {
        Some('+') => -1i64,
        Some('-') => 1,
        _ => return base.to_string(),
    };
    let h: i64 = off.get(1..3).and_then(|x| x.parse().ok()).unwrap_or(0);
    let m: i64 = off.get(4..6).and_then(|x| x.parse().ok()).unwrap_or(0);
    let Some(secs) = civil_secs(base) else {
        return base.to_string();
    };
    let t = secs + sign * (h * 3600 + m * 60);
    crate::gh::utc(t.max(0) as u64)[..19].to_string()
}

/// `YYYY-MM-DDTHH:MM:SS` → seconds since 1970 (Hinnant's days from civil).
fn civil_secs(s: &str) -> Option<i64> {
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let mo: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    let hh: i64 = s.get(11..13)?.parse().ok()?;
    let mi: i64 = s.get(14..16)?.parse().ok()?;
    let ss: i64 = s.get(17..19)?.parse().ok()?;
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mi * 60 + ss)
}

/// An answer often promises what is already committed but not yet pushed:
/// the commits that keep a promise of ours are looked for from this many
/// days before the answer.
const PROMISE_LEAD_DAYS: i64 = 7;

/// A UTC stamp `n` days earlier.
pub fn days_before(stamp: &str, n: i64) -> String {
    match civil_secs(ts(stamp)) {
        Some(s) => crate::gh::utc((s - n * 86_400).max(0) as u64),
        None => stamp.to_string(),
    }
}

/// Promises matched against commits since `since`.
pub fn judge_promise(text: &str, git: Option<&Git>, since: &str) -> Promise {
    let unknown = |error: Option<String>| Promise {
        text: text.to_string(),
        status: "unknown".into(),
        commits: vec![],
        error,
    };
    let Some(g) = git else {
        return unknown(None);
    };
    // A git that fails tells nothing: the promise is unknown, not open.
    let log = match g.log_since(since) {
        Ok(log) => log,
        Err(e) => return unknown(Some(e)),
    };
    let (strong, weak) = keywords(text);
    let mut commits = Vec::new();
    let mut any_pushed = false;
    for (h, _, s, b) in log {
        if keeps(&format!("{s}\n{b}"), &strong, &weak) {
            let p = g.pushed(&h);
            any_pushed |= p;
            commits.push(format!("{h} {s}{}", if p { "" } else { " (not pushed)" }));
            if commits.len() >= 3 {
                break;
            }
        }
    }
    let status = if commits.is_empty() {
        "open"
    } else if any_pushed {
        "done"
    } else {
        "done-local"
    };
    Promise {
        text: text.to_string(),
        status: status.into(),
        commits,
        error: None,
    }
}

// ---------------------------------------------------------------- thread

/// One word in the thread.
#[derive(Debug, Clone)]
pub struct Said {
    pub author: String,
    pub bot: bool,
    pub at: String,
    pub url: String,
    pub body: String,
}

fn said_of(v: &Value) -> Said {
    let login = v["user"]["login"].as_str().unwrap_or("").to_string();
    let bot = v["user"]["type"].as_str() == Some("Bot") || is_bot_login(&login);
    Said {
        author: login,
        bot,
        at: v["created_at"]
            .as_str()
            .or(v["submitted_at"].as_str())
            .unwrap_or("")
            .to_string(),
        url: v["html_url"].as_str().unwrap_or("").to_string(),
        body: v["body"].as_str().unwrap_or("").to_string(),
    }
}

/// The opening and every comment (and for a pull request its reviews and
/// review comments), oldest first. A page that cannot be read is an error.
pub fn fetch_thread(g: &Gh, t: &Target) -> Result<(Value, Vec<Said>), String> {
    let base = format!("repos/{}/{}", t.owner, t.repo);
    let issue = g.api(&format!("{base}/issues/{}", t.number))?;
    if issue["number"].as_u64() != Some(t.number) {
        return Err(format!("{}: not an issue or pull request", t.name()));
    }
    let mut all = vec![said_of(&issue)];
    let pages = |p: String| g.api_pages(&p, PER_PAGE, MAX_PAGES).map_err(|c| c.error);
    for c in pages(format!("{base}/issues/{}/comments", t.number))? {
        all.push(said_of(&c));
    }
    if issue["pull_request"].is_object() {
        for c in pages(format!("{base}/pulls/{}/reviews", t.number))? {
            let s = said_of(&c);
            if !s.body.trim().is_empty() {
                all.push(s);
            }
        }
        for c in pages(format!("{base}/pulls/{}/comments", t.number))? {
            all.push(said_of(&c));
        }
    }
    all.sort_by(|a, b| ts(&a.at).cmp(ts(&b.at)));
    Ok((issue, all))
}

/// The pull requests of the repository updated since `since`.
pub fn fetch_pulls(g: &Gh, t: &Target, since: &str) -> Result<Vec<String>, String> {
    let v = g.api(&format!(
        "repos/{}/{}/pulls?state=all&sort=updated&direction=desc&per_page={LIST_MAX}",
        t.owner, t.repo
    ))?;
    let list = v.as_array().ok_or("pull list: not a list")?;
    let mut out: Vec<String> = list
        .iter()
        .filter(|p| ts(p["updated_at"].as_str().unwrap_or("")) >= ts(since))
        .filter(|p| p["number"].as_u64() != Some(t.number))
        .map(|p| {
            let state = if p["merged_at"].is_string() {
                "merged"
            } else {
                p["state"].as_str().unwrap_or("?")
            };
            format!(
                "#{} {} ({state}, {})",
                p["number"],
                short(p["title"].as_str().unwrap_or(""), 80),
                p["head"]["ref"].as_str().unwrap_or("")
            )
        })
        .collect();
    // Only the latest page is read: when every pull request on it is new
    // enough, older ones may be new enough too — say so.
    if list.len() >= LIST_MAX
        && list
            .iter()
            .all(|p| ts(p["updated_at"].as_str().unwrap_or("")) >= ts(since))
    {
        out.push(format!(
            "… only the {LIST_MAX} latest read: there may be more"
        ));
    }
    Ok(out)
}

// ---------------------------------------------------------------- the whole

pub struct Inputs<'a> {
    pub target: &'a Target,
    pub config: &'a Config,
    pub git: Option<&'a Git>,
    pub draft: Option<(&'a Path, String)>,
    pub no_run: bool,
    pub heavy_run: &'a str,
}

/// Gathers the summary. Only a thread that cannot be read is an `Err`;
/// lesser failures go to `errors`.
pub fn collect(g: &Gh, inp: &Inputs) -> Result<Report, String> {
    let me = g.login()?;
    let (issue, thread) = fetch_thread(g, inp.target)?;
    let mut us: BTreeSet<String> = inp.config.us.iter().map(|s| s.to_lowercase()).collect();
    us.insert(me.to_lowercase());
    let ours = |s: &Said| us.contains(&s.author.to_lowercase());
    let mut r = Report {
        target: inp.target.name(),
        title: issue["title"].as_str().unwrap_or("").to_string(),
        url: issue["html_url"].as_str().unwrap_or("").to_string(),
        kind: if issue["pull_request"].is_object() {
            "pull request"
        } else {
            "issue"
        }
        .into(),
        state: issue["state"].as_str().unwrap_or("").to_string(),
        ..Report::default()
    };
    // Who asked last.
    let asked_i = thread.iter().rposition(|s| !s.bot && !ours(s));
    if let Some(i) = asked_i {
        let s = &thread[i];
        let (q, quotes) = questions(&s.body);
        r.asked = Some(Asked {
            author: s.author.clone(),
            at: s.at.clone(),
            url: s.url.clone(),
            questions: q,
            quotes,
            open: !thread[i + 1..].iter().any(&ours),
        });
    }
    // What we said.
    for s in thread.iter().filter(|s| ours(s)) {
        let promises: Vec<Promise> = promises_in(&s.body)
            .into_iter()
            .map(|p| judge_promise(&p, inp.git, &days_before(&s.at, PROMISE_LEAD_DAYS)))
            .collect();
        for p in &promises {
            if let Some(e) = &p.error {
                r.errors
                    .push(format!("promise \"{}\": {e}", short(&p.text, 60)));
            }
        }
        r.our_replies.push(Reply {
            author: s.author.clone(),
            at: s.at.clone(),
            url: s.url.clone(),
            gist: gist(&s.body, 300),
            promises,
        });
    }
    r.since = r.our_replies.last().map(|x| x.at.clone());
    // What the question names.
    let mut names = asked_i
        .map(|i| mentions(&thread[i].body))
        .unwrap_or_default();
    for t in &inp.config.terms {
        if !names.iter().any(|(x, _)| x.eq_ignore_ascii_case(t)) {
            names.push((t.clone(), "term".into()));
        }
    }
    for (term, kind) in names {
        let (total, hits) = inp.git.map(|g| g.grep(&term, &kind)).unwrap_or((0, vec![]));
        r.mentioned.push(Mention {
            term,
            kind,
            total,
            hits,
        });
    }
    // Since our last answer (or the question, if we never answered).
    let since = r
        .since
        .clone()
        .or_else(|| r.asked.as_ref().map(|a| a.at.clone()))
        .unwrap_or_default();
    if let Some(gi) = inp.git {
        let terms: Vec<String> = r
            .mentioned
            .iter()
            .filter(|m| m.kind != "exit-code")
            .map(|m| m.term.to_lowercase())
            .collect();
        let log = gi.log_since(&since).unwrap_or_else(|e| {
            r.errors.push(format!("commits: {e}"));
            Vec::new()
        });
        for (h, d, s, b) in log {
            let msg = format!("{s}\n{b}").to_lowercase();
            r.commits.push(CommitRef {
                // Filled in below, for the shown commits only: one git
                // process per commit.
                pushed: false,
                related: terms.iter().any(|t| msg.contains(t.as_str())),
                hash: h,
                date: iso_utc(&d),
                subject: s,
            });
        }
        // Related ones first, then cut: an old commit about the question
        // stays, and the report says how many were left out.
        r.commits.sort_by_key(|c| !c.related);
        r.commits_omitted = r.commits.len().saturating_sub(LIST_MAX);
        r.commits.truncate(LIST_MAX);
        for c in &mut r.commits {
            c.pushed = gi.pushed(&c.hash);
        }
        match gi.branches_since(&since) {
            Ok(b) => r.branches = b,
            Err(e) => r.errors.push(format!("branches: {e}")),
        }
        r.unpushed = gi.unpushed();
    }
    match fetch_pulls(g, inp.target, &since) {
        Ok(p) => r.pulls = p,
        Err(e) => r.errors.push(format!("pull requests: {e}")),
    }
    // Numbers.
    for rc in &inp.config.runs {
        let rr = do_run(rc, inp.no_run, inp.heavy_run);
        if rr.status == "failed" {
            r.errors.push(format!("run {}: {}", rr.name, rr.note));
        }
        r.runs.push(rr);
    }
    let (table, sources) = build_table(&r.runs);
    r.table = table;
    r.sources = sources;
    // The draft.
    if let Some((path, text)) = &inp.draft {
        let mut facts: Vec<(String, String)> = Vec::new();
        for f in &inp.config.facts {
            let p = expand(f);
            match std::fs::read_to_string(&p) {
                Ok(t) => facts.push((p.display().to_string(), t)),
                Err(e) => r.errors.push(format!("facts {}: {e}", p.display())),
            }
        }
        let thread_text: String = thread
            .iter()
            .map(|s| s.body.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let promise_since = r
            .asked
            .as_ref()
            .map(|a| a.at.clone())
            .unwrap_or(since.clone());
        r.draft = Some(check_draft(
            path,
            text,
            &r.runs,
            &thread_text,
            &facts,
            inp.git,
            &promise_since,
        ));
    }
    Ok(r)
}

/// Where a number or quadruple was seen.
#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Run(usize),
    Thread,
    Facts(String),
}

/// The draft against the sources.
pub fn check_draft(
    path: &Path,
    text: &str,
    runs: &[RunReport],
    thread: &str,
    facts: &[(String, String)],
    git: Option<&Git>,
    promise_since: &str,
) -> DraftCheck {
    let ready: Vec<usize> = (0..runs.len())
        .filter(|&i| !runs[i].values.is_empty())
        .collect();
    let first = ready.first().copied();
    let last = ready.last().copied();
    let mut quads: BTreeMap<String, Vec<(Seen, String)>> = BTreeMap::new();
    let mut nums: BTreeMap<String, Vec<Seen>> = BTreeMap::new();
    for &i in &ready {
        for (k, (v, _)) in &runs[i].values {
            if v.split('/').count() == 4 {
                quads
                    .entry(v.clone())
                    .or_default()
                    .push((Seen::Run(i), k.clone()));
            }
            for part in v.split('/') {
                nums.entry(part.to_string()).or_default().push(Seen::Run(i));
            }
        }
    }
    let mut learn = |t: &str, s: Seen| {
        for l in t.lines() {
            for q in quads_in(l) {
                for part in q.split('/') {
                    nums.entry(part.to_string()).or_default().push(s.clone());
                }
                quads.entry(q).or_default().push((s.clone(), String::new()));
            }
            for n in numbers_in(l) {
                nums.entry(n).or_default().push(s.clone());
            }
        }
    };
    learn(thread, Seen::Thread);
    for (p, t) in facts {
        learn(t, Seen::Facts(p.clone()));
    }
    let current = |s: &Seen| match s {
        Seen::Run(i) => Some(*i) == first || Some(*i) == last,
        _ => true,
    };
    let mut warnings = Vec::new();
    let mut checked = 0;
    let mut warned: BTreeSet<(String, String)> = BTreeSet::new();
    let mut warn = |kind: &str, line: usize, text: &str, detail: String| {
        if warned.insert((kind.to_string(), text.to_string())) {
            warnings.push(Warning {
                kind: kind.into(),
                line,
                text: text.to_string(),
                detail,
            });
        }
    };
    for (ln, line) in text.lines().enumerate() {
        let ln = ln + 1;
        let clean = line.replace("**", "");
        for q in quads_in(&clean) {
            checked += 1;
            match quads.get(&q) {
                None => warn(
                    "number",
                    ln,
                    &q,
                    "in no source (no run, the thread or a facts file)".into(),
                ),
                Some(seen) if !seen.iter().any(|(s, _)| current(s)) => {
                    let (s, key) = &seen[0];
                    let from = match s {
                        Seen::Run(i) => runs[*i].name.clone(),
                        _ => String::new(),
                    };
                    let now = last
                        .and_then(|l| runs[l].values.get(key).map(|v| (l, v.0.clone())))
                        .map(|(l, v)| format!("; {} has {v} for {key}", runs[l].name))
                        .unwrap_or_default();
                    warn(
                        "stale",
                        ln,
                        &q,
                        format!("only in run {from} ({key}), replaced by a later run{now}"),
                    );
                }
                Some(_) => {}
            }
        }
        for n in numbers_in(&clean) {
            checked += 1;
            match nums.get(&n) {
                None => warn("number", ln, &n, "in no source".into()),
                Some(seen) if !seen.iter().any(current) => {
                    let names: BTreeSet<String> = seen
                        .iter()
                        .filter_map(|s| match s {
                            Seen::Run(i) => Some(runs[*i].name.clone()),
                            _ => None,
                        })
                        .collect();
                    warn(
                        "stale",
                        ln,
                        &n,
                        format!(
                            "only in run {}, replaced by a later run",
                            names.into_iter().collect::<Vec<_>>().join(", ")
                        ),
                    );
                }
                Some(_) => {}
            }
        }
    }
    // Promises.
    let line_of = |needle: &str| {
        let head: String = needle.chars().take(30).collect();
        text.lines()
            .position(|l| l.replace("**", "").contains(&head))
            .map(|i| i + 1)
            .unwrap_or(0)
    };
    for p in promises_in(text) {
        let ln = line_of(&p);
        let j = judge_promise(&p, git, promise_since);
        match j.status.as_str() {
            "open" => warn(
                "promise-open",
                ln,
                &short(&p, 160),
                "no commit since the question keeps it".into(),
            ),
            "done" | "done-local" => warn(
                "promise-done",
                ln,
                &short(&p, 160),
                format!("already kept: {} — say it is done", j.commits.join("; ")),
            ),
            _ => {
                if let Some(e) = &j.error {
                    warn(
                        "promise-unknown",
                        ln,
                        &short(&p, 160),
                        format!("the commits could not be read ({e}): kept or not is unknown"),
                    );
                }
            }
        }
    }
    // Paths, branches, flags in code spans.
    static SPAN: OnceLock<Regex> = OnceLock::new();
    for (ln, line) in text.lines().enumerate() {
        let ln = ln + 1;
        for c in re(&SPAN, r"`([^`\n]+)`").captures_iter(line) {
            let s = c[1].trim();
            if s.contains(char::is_whitespace) || s.starts_with("http") {
                continue;
            }
            let branchy = ["fix/", "feat/", "feature/", "steps/", "wip/", "docs/"]
                .iter()
                .any(|p| s.starts_with(p));
            if branchy {
                if let Some(g) = git {
                    match g.branch(s) {
                        None => warn("branch", ln, s, "no such branch here or on origin".into()),
                        Some("local") => {
                            warn("branch", ln, s, "only local: people cannot see it".into())
                        }
                        _ => {}
                    }
                }
            } else if s.starts_with("--")
                && s[2..]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
            {
                if let Some(g) = git {
                    if g.grep(s, "flag").0 == 0 {
                        warn("flag", ln, s, "not found in the checkout".into());
                    }
                }
                // pre-review: allow path-by-slash — bare file names are looked up in the checkout by is_file_name below
            } else if s.starts_with("~/") || s.starts_with('/') {
                if !expand(s).exists() {
                    warn("path", ln, s, "no such file".into());
                }
            } else if s.contains('/') && s.rsplit('/').next().is_some_and(|f| f.contains('.')) {
                if let Some(g) = git {
                    if !g.tracked(s) {
                        warn("path", ln, s, "no such file in the checkout".into());
                    }
                }
            } else if is_file_name(s) {
                if let Some(g) = git {
                    if !g.has_file_named(s) {
                        warn("path", ln, s, "no file of that name in the checkout".into());
                    }
                }
            }
        }
    }
    DraftCheck {
        path: path.display().to_string(),
        numbers_checked: checked,
        warnings,
    }
}

// ---------------------------------------------------------------- rendering

fn esc(s: &str) -> String {
    s.replace('|', "\\|")
}

pub fn render(r: &Report) -> String {
    let mut o = String::new();
    o.push_str(&format!("# reply-facts: {} — {}\n\n", r.target, r.title));
    o.push_str(&format!("{} · {} · {}\n\n", r.url, r.kind, r.state));
    o.push_str("## Asked\n\n");
    match &r.asked {
        None => o.push_str("nobody but us in the thread\n\n"),
        Some(a) => {
            o.push_str(&format!(
                "{} at {} — {}\n{}\n\n",
                a.author,
                ts(&a.at),
                if a.open {
                    "not answered yet"
                } else {
                    "we answered after it"
                },
                a.url
            ));
            if a.questions.is_empty() {
                o.push_str("no sentence ending in `?`\n");
            }
            for q in &a.questions {
                o.push_str(&format!("- {q}\n"));
            }
            for q in &a.quotes {
                o.push_str(&format!("- quoted: > {q}\n"));
            }
            o.push('\n');
        }
    }
    o.push_str("## What we said before\n\n");
    if r.our_replies.is_empty() {
        o.push_str("nothing yet\n\n");
    }
    for x in &r.our_replies {
        o.push_str(&format!(
            "- {} {} ({}): {}\n",
            ts(&x.at),
            x.author,
            x.url,
            x.gist
        ));
        for p in &x.promises {
            let how = match p.status.as_str() {
                "done" => format!("done: {}", p.commits.join("; ")),
                "done-local" => format!("done locally, NOT pushed: {}", p.commits.join("; ")),
                "open" => "OPEN: no commit found since".to_string(),
                _ => "not checked (no checkout)".to_string(),
            };
            o.push_str(&format!("  - promise: «{}» — {how}\n", p.text));
        }
    }
    o.push('\n');
    o.push_str("## Named in the question, and where it is\n\n");
    if r.mentioned.is_empty() {
        o.push_str("nothing named\n");
    }
    for m in &r.mentioned {
        o.push_str(&format!("- `{}` ({}): {} hits\n", m.term, m.kind, m.total));
        for h in &m.hits {
            o.push_str(&format!("  - {h}\n"));
        }
    }
    o.push('\n');
    o.push_str(&format!(
        "## Ours since our last answer ({})\n\n",
        r.since.as_deref().map(ts).unwrap_or("never answered")
    ));
    if let Some(u) = &r.unpushed {
        o.push_str(&format!("- ⚠ {u}\n"));
    }
    for c in &r.commits {
        o.push_str(&format!(
            "- {}{} {} {}{}\n",
            if c.related { "★ " } else { "" },
            c.hash,
            c.date.get(..10).unwrap_or(&c.date),
            c.subject,
            if c.pushed { "" } else { " (not pushed)" }
        ));
    }
    if r.commits_omitted > 0 {
        o.push_str(&format!(
            "- … {} more commits since then not shown (related ones are listed first)\n",
            r.commits_omitted
        ));
    }
    for b in &r.branches {
        o.push_str(&format!("- branch {b}\n"));
    }
    for p in &r.pulls {
        o.push_str(&format!("- PR {p}\n"));
    }
    if r.commits.is_empty() && r.branches.is_empty() && r.pulls.is_empty() {
        o.push_str("nothing\n");
    }
    o.push('\n');
    if !r.runs.is_empty() {
        o.push_str("## Numbers\n\n");
        for x in &r.runs {
            o.push_str(&format!(
                "- {}: {}{} — {}\n",
                x.name,
                x.status,
                if x.note.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", x.note)
                },
                x.summary
            ));
        }
        let ready: Vec<&RunReport> = r.runs.iter().filter(|x| !x.values.is_empty()).collect();
        if !r.table.is_empty() {
            o.push('\n');
            o.push_str("| key |");
            for x in &ready {
                o.push_str(&format!(" {} |", esc(&x.name)));
            }
            o.push_str(&format!(
                " Δ {}→{} | source |\n|---|",
                ready.first().map(|x| x.name.as_str()).unwrap_or(""),
                ready.last().map(|x| x.name.as_str()).unwrap_or("")
            ));
            for _ in &ready {
                o.push_str("---:|");
            }
            o.push_str("---:|---|\n");
            for row in &r.table {
                o.push_str(&format!("| {} |", esc(&row.key)));
                for v in &row.values {
                    o.push_str(&format!(" {v} |"));
                }
                let s: Vec<String> = row.sources.iter().map(|n| format!("[{n}]")).collect();
                o.push_str(&format!(" {} | {} |\n", row.delta, s.join(" ")));
            }
            o.push('\n');
            for (i, s) in r.sources.iter().enumerate() {
                o.push_str(&format!("[{}] {s}\n", i + 1));
            }
        }
        o.push('\n');
    }
    if let Some(d) = &r.draft {
        o.push_str(&format!("## Draft check: {}\n\n", d.path));
        o.push_str(&format!(
            "{} numbers checked, {} warnings\n\n",
            d.numbers_checked,
            d.warnings.len()
        ));
        for w in &d.warnings {
            o.push_str(&format!(
                "- line {}: {} `{}` — {}\n",
                w.line, w.kind, w.text, w.detail
            ));
        }
        o.push('\n');
    }
    if !r.errors.is_empty() {
        o.push_str("## Errors (the summary is INCOMPLETE)\n\n");
        for e in &r.errors {
            o.push_str(&format!("- {e}\n"));
        }
    }
    o
}

/// 1 on errors, 3 on draft warnings, else 0.
pub fn exit_code(r: &Report) -> i32 {
    if !r.errors.is_empty() {
        1
    } else if r.draft.as_ref().is_some_and(|d| !d.warnings.is_empty()) {
        3
    } else {
        0
    }
}

// ---------------------------------------------------------------- main

const USAGE: &str = "usage: brighella reply-facts OWNER/REPO#N [--config FILE] [--repo DIR] [--draft FILE] [--no-run] [--json] [--gh PATH]";

pub fn main(args: &[String]) -> i32 {
    let mut target = None;
    let mut config_path = None;
    let mut repo = None;
    let mut draft = None;
    let mut json = false;
    let mut no_run = false;
    let mut gh_prog = "gh".to_string();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--config" | "--repo" | "--draft" | "--gh" => {
                let Some(v) = it.next() else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                match a.as_str() {
                    "--config" => config_path = Some(expand(v)),
                    "--repo" => repo = Some(v.clone()),
                    "--draft" => draft = Some(expand(v)),
                    _ => gh_prog = v.clone(),
                }
            }
            "--json" => json = true,
            "--no-run" => no_run = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            s if !s.starts_with('-') && target.is_none() => match parse_target(s) {
                Some(t) => target = Some(t),
                None => {
                    eprintln!("brighella reply-facts: {s}: not OWNER/REPO#N or a GitHub link");
                    return 2;
                }
            },
            other => {
                eprintln!("brighella reply-facts: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    let Some(target) = target else {
        eprintln!("{USAGE}");
        return 2;
    };
    let config: Config = match &config_path {
        None => Config::default(),
        Some(p) => match std::fs::read_to_string(p) {
            Ok(t) => match toml::from_str(&t) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("brighella reply-facts: {}: {e}", p.display());
                    return 2;
                }
            },
            Err(e) => {
                eprintln!("brighella reply-facts: {}: {e}", p.display());
                return 2;
            }
        },
    };
    let draft = match draft {
        None => None,
        Some(p) => match std::fs::read_to_string(&p) {
            Ok(t) => Some((p, t)),
            Err(e) => {
                eprintln!("brighella reply-facts: --draft {}: {e}", p.display());
                return 2;
            }
        },
    };
    let repo_dir = repo.or(config.repo.clone()).map(|r| expand(&r));
    if let Some(d) = &repo_dir {
        if !d.join(".git").exists() {
            eprintln!("brighella reply-facts: {}: not a git checkout", d.display());
            return 2;
        }
    }
    let git = repo_dir.map(|dir| Git { dir });
    let inp = Inputs {
        target: &target,
        config: &config,
        git: git.as_ref(),
        draft: draft.as_ref().map(|(p, t)| (p.as_path(), t.clone())),
        no_run,
        heavy_run: "heavy-run",
    };
    let r = match collect(&Gh::new(&gh_prog), &inp) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("brighella reply-facts: {}: {e}", target.name());
            eprintln!("brighella reply-facts: no summary: the thread could not be read");
            return 1;
        }
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
    } else {
        print!("{}", render(&r));
    }
    exit_code(&r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/reply-facts")
                .join(name),
        )
        .unwrap()
    }

    /// A folder of its own under `target/`, a fake `gh` answering `gh api
    /// PATH` from files, and a git checkout with one commit.
    struct Fake {
        dir: PathBuf,
    }

    impl Fake {
        fn new(name: &str) -> Fake {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/reply-facts-tests")
                .join(format!("{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("answers")).unwrap();
            crate::test_support::write_script(
                &dir.join("gh"),
                "#!/bin/sh\n[ \"$1\" = api ] || { echo \"fake gh: $*\" >&2; exit 1; }\n\
                 d=\"$(dirname \"$0\")/answers\"\n\
                 f=\"$d/$(printf %s \"$2\" | tr '/?&=' '____').json\"\n\
                 [ -f \"$d/OFFLINE\" ] && { echo 'error connecting to api.github.com' >&2; exit 1; }\n\
                 [ -f \"$f\" ] || { echo \"fake gh: nothing for $2\" >&2; exit 1; }\ncat \"$f\"\n",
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

        fn put(&self, path: &str, body: &str) {
            let name: String = path
                .chars()
                .map(|c| if "/?&=".contains(c) { '_' } else { c })
                .collect();
            std::fs::write(self.dir.join("answers").join(format!("{name}.json")), body).unwrap();
        }

        /// The thread of arlecchino#30 as gh gave it on 26.12.2026.
        fn thread_30(&self) {
            self.put("user", &json!({"login": "wehrwolfmann"}).to_string());
            self.put(
                "repos/wehrwolfmann/arlecchino/issues/30",
                &fixture("issue-30.json"),
            );
            self.put(
                "repos/wehrwolfmann/arlecchino/issues/30/comments?per_page=100&page=1",
                &fixture("comments-30.json"),
            );
            self.put(
                &format!(
                    "repos/wehrwolfmann/arlecchino/pulls?state=all&sort=updated&direction=desc&per_page={LIST_MAX}"
                ),
                &json!([
                    {"number": 31, "title": "semdiff: read every header", "state": "closed",
                     "merged_at": "2026-12-25T20:00:00Z", "updated_at": "2026-12-25T20:00:00Z",
                     "head": {"ref": "fix/semdiff-headers"}},
                    {"number": 12, "title": "old", "state": "closed", "merged_at": null,
                     "updated_at": "2026-11-01T00:00:00Z", "head": {"ref": "old"}}
                ])
                .to_string(),
            );
        }

        /// A checkout with the code the question is about and the commit
        /// that keeps the `$sf$` promise (not pushed: no remote).
        fn repo(&self) -> Git {
            let r = self.dir.join("repo");
            std::fs::create_dir_all(r.join("src")).unwrap();
            std::fs::write(
                r.join("src/core.rs"),
                "fn giving_up_stubs(out: &str) -> usize { 0 }\n\
                 fn engine(status: std::process::ExitStatus) {\n    if status.code() == Some(2) { log(); }\n}\n// Sporeflower is first in ties\n",
            )
            .unwrap();
            std::fs::write(r.join("src/semdiff.rs"), "fn semdiff() {}\n").unwrap();
            let git = |args: &[&str]| {
                let ok = Command::new("git")
                    .arg("-C")
                    .arg(&r)
                    .args(args)
                    .env("GIT_AUTHOR_DATE", "2026-12-26T02:30:23+01:00")
                    .env("GIT_COMMITTER_DATE", "2026-12-26T02:30:23+01:00")
                    .env("GIT_AUTHOR_NAME", "t")
                    .env("GIT_AUTHOR_EMAIL", "t@t")
                    .env("GIT_COMMITTER_NAME", "t")
                    .env("GIT_COMMITTER_EMAIL", "t@t")
                    .status()
                    .unwrap()
                    .success();
                assert!(ok, "git {args:?}");
            };
            git(&["init", "-q", "-b", "main"]);
            git(&["add", "."]);
            git(&[
                "commit",
                "-q",
                "-m",
                "semdiff: Sporeflower's $sf$ helpers are not drift (N9)",
            ]);
            Git { dir: r }
        }
    }

    fn run_with(name: &str, values: &[(&str, &str)]) -> RunReport {
        RunReport {
            name: name.into(),
            summary: format!("/runs/{name}/summary.md"),
            status: "read".into(),
            note: String::new(),
            values: values
                .iter()
                .map(|(k, v)| {
                    (
                        k.to_string(),
                        (v.to_string(), format!("/runs/{name}/summary.md")),
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn targets_from_names_and_links() {
        let t = Target {
            owner: "wehrwolfmann".into(),
            repo: "arlecchino".into(),
            number: 30,
        };
        assert_eq!(parse_target("wehrwolfmann/arlecchino#30"), Some(t.clone()));
        assert_eq!(
            parse_target("https://github.com/wehrwolfmann/arlecchino/issues/30#issuecomment-1"),
            Some(t.clone())
        );
        assert_eq!(
            parse_target("https://github.com/wehrwolfmann/arlecchino/pull/30"),
            Some(t)
        );
        assert_eq!(parse_target("arlecchino#30"), None);
        assert_eq!(parse_target("a/b#x"), None);
    }

    #[test]
    fn questions_quotes_and_names_of_a_comment() {
        let body = "> how did you measure?\n@wehrwolfmann can you explain how you measured semantic drift? Sporeflower in my testing gives the least drift. Could it be that you're not detecting when Sporeflower fails (when it exits with code 2), and replaces the body? See `giving_up_stubs` in src/core.rs and --semdiff.";
        let (q, quotes) = questions(body);
        assert_eq!(q.len(), 2, "{q:?}");
        assert!(q[0].ends_with("semantic drift?"));
        assert!(q[1].starts_with("Could it be"));
        assert_eq!(quotes, ["how did you measure?"]);
        let m = mentions(body);
        let has = |t: &str, k: &str| m.iter().any(|(x, y)| x == t && y == k);
        assert!(has("giving_up_stubs", "code"), "{m:?}");
        assert!(has("exit code 2", "exit-code"), "{m:?}");
        assert!(has("--semdiff", "flag"), "{m:?}");
        assert!(has("src/core.rs", "file"), "{m:?}");
        assert!(has("Sporeflower", "name"), "{m:?}");
    }

    #[test]
    fn a_failing_git_is_not_no_commits() {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("reply-facts-broken-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        // a `.git` that points nowhere: every git command fails
        std::fs::write(d.join(".git"), "gitdir: ../no-such-dir\n").unwrap();
        let g = Git { dir: d.clone() };
        assert!(g.log_since("2026-12-01T00:00:00Z").is_err());
        assert!(g.branches_since("2026-12-01T00:00:00Z").is_err());
        let p = judge_promise(
            "I will fix the semdiff headers",
            Some(&g),
            "2026-12-01T00:00:00Z",
        );
        assert_eq!(p.status, "unknown", "{p:?}");
        assert!(p.error.is_some(), "{p:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn promises_are_sentences_that_promise() {
        let body = "So Sporeflower goes first. I'll teach semdiff about the `$sf$` helpers. Научим semdiff понимать служебные методы.\n> we will quote\nThe exit code is logged now.";
        let p = promises_in(body);
        assert_eq!(
            p,
            [
                "I'll teach semdiff about the `$sf$` helpers.",
                "Научим semdiff понимать служебные методы."
            ]
        );
        let (strong, weak) = keywords(&p[0]);
        assert_eq!(strong, ["$sf$"]);
        assert!(weak.contains(&"semdiff".to_string()));
        assert!(keeps(
            "semdiff: Sporeflower's $sf$ helpers are not drift",
            &strong,
            &weak
        ));
        assert!(!keeps("docs: typo", &strong, &weak));
        // Two weak words are enough, one is not.
        assert!(keeps(
            "bump sporeflower pin and switching",
            &[],
            &["sporeflower".into(), "switching".into()]
        ));
        assert!(!keeps(
            "sporeflower docs",
            &[],
            &["sporeflower".into(), "switching".into()]
        ));
    }

    #[test]
    fn numbers_and_quadruples_of_a_line() {
        let l = "- Sporeflower 2026.12.11 alone: 12/0/3/**70** → 12 / 0 / 3 / 21 on 11 jars (N9, 240x320, `$sf$rethrow0`, https://x.org/1/2), 31 classes.";
        let clean = l.replace("**", "");
        assert_eq!(quads_in(&clean), ["12/0/3/70", "12/0/3/21"]);
        assert_eq!(numbers_in(l), ["2026.12.11", "11", "31"]);
        assert_eq!(delta("12/4/3/56", "12/4/3/7"), "0/0/0/-49");
        assert_eq!(delta("5", "8"), "+3");
        assert_eq!(delta("1/2", "1/2/3"), "");
        assert_eq!(iso_utc("2026-12-26T02:30:23+01:00"), "2026-12-26T01:30:23");
        assert!(numbers_in("arlecchino#30, as on 24.12 and 24.12.2026").is_empty());
        assert_eq!(numbers_in("version 2.0 of 1.25"), ["2.0", "1.25"]);
        assert_eq!(
            days_before("2026-12-24T23:25:57Z", 7),
            "2026-12-17T23:25:57Z"
        );
    }

    #[test]
    fn a_suite_summary_and_its_engine_order_table() {
        let f = Fake::new("suite");
        let d = f.dir.join("check");
        std::fs::create_dir_all(&d).unwrap();
        let eo = d.join("engine-order.md");
        std::fs::write(
            &eo,
            "# engine-order: sf\n\n| jar | a-current | c-sf-only |\n|---|---:|---:|\n| Allods | 0/0/0/9 | 0/0/0/16 |\n| Silent | 0/0/0/0 | 0/0/0/0 |\n| **total vs reference** | **12/4/3/56** (equal) | **12/0/3/70** (mixed) |\n",
        )
        .unwrap();
        let s = d.join("summary.md");
        std::fs::write(
            &s,
            format!(
                "# j2me-check --suite\n\n| suite | what | verdict | detail |\n|---|---|---|---|\n\
                 | sf | variant a-current | OK | equal 12/4/3/56 vs 12/4/3/56 (a-current); differs: none; {0} |\n\
                 | sf | variant c-sf-only: not-worse than a-current | FAIL | mixed 12/0/3/70 vs 12/4/3/56 (a-current); differs: Allods 0/0/0/9→0/0/0/16; {0} |\n\
                 | sf | can-fail: the reference cut down to its first engine | OK | caught — mixed 373/297/24/35 vs 12/4/3/56 |\n",
                eo.display()
            ),
        )
        .unwrap();
        let v = read_suite_summary(&s).unwrap();
        assert_eq!(v["a-current · total"].0, "12/4/3/56");
        assert_eq!(v["c-sf-only · total"].0, "12/0/3/70");
        assert_eq!(v["control · total"].0, "373/297/24/35");
        assert_eq!(
            v["c-sf-only · Allods"],
            ("0/0/0/16".to_string(), eo.display().to_string())
        );
        assert!(!v.contains_key("a-current · total vs reference"));

        // A relative link with a space in its folder is read against the
        // summary's folder; a link to a table that is gone is an error, not
        // a quietly shorter report.
        let sub = d.join("out dir");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::copy(&eo, sub.join("engine-order.md")).unwrap();
        let rel = d.join("summary-rel.md");
        std::fs::write(
            &rel,
            "| suite | what | verdict | detail |\n|---|---|---|---|\n\
             | sf | variant c-sf-only | OK | mixed 12/0/3/70 vs 12/4/3/56 (a-current); differs: none; out dir/engine-order.md |\n",
        )
        .unwrap();
        let v = read_suite_summary(&rel).unwrap();
        assert_eq!(v["c-sf-only · Allods"].0, "0/0/0/16");
        let gone = d.join("summary-gone.md");
        std::fs::write(
            &gone,
            "| suite | what | verdict | detail |\n|---|---|---|---|\n\
             | sf | variant c-sf-only | OK | mixed 12/0/3/70 vs 12/4/3/56 (a-current); differs: none; nowhere/engine-order.md |\n",
        )
        .unwrap();
        let e = read_suite_summary(&gone).unwrap_err();
        assert!(e.contains("can't be read"), "{e}");
        // `--out out`: the summary sits in `out/`, its link names
        // `out/…` relative to the run's folder, one level up.
        let out = d.join("out");
        std::fs::create_dir_all(out.join("sf")).unwrap();
        std::fs::copy(&eo, out.join("sf/engine-order.md")).unwrap();
        let up = out.join("summary.md");
        std::fs::write(
            &up,
            "| suite | what | verdict | detail |\n|---|---|---|---|\n\
             | sf | variant c-sf-only | OK | mixed 12/0/3/70 vs 12/4/3/56 (a-current); differs: none; out/sf/engine-order.md |\n",
        )
        .unwrap();
        let v = read_suite_summary(&up).unwrap();
        assert_eq!(v["c-sf-only · Allods"].0, "0/0/0/16");
        // A run whose summary is not there yet is named, not filled in.
        let missing = do_run(
            &RunConfig {
                name: "n9".into(),
                summary: d.join("nope.md").display().to_string(),
                command: vec![],
                heavy: false,
                timeout_s: None,
                cwd: None,
            },
            false,
            "heavy-run",
        );
        assert_eq!(missing.status, "not-ready");
        assert!(missing.values.is_empty());
        // A command that exits 0 but leaves the old summary as it was: its
        // old numbers are not passed off as this run's.
        let stale = do_run(
            &RunConfig {
                name: "n9".into(),
                summary: s.display().to_string(),
                command: vec!["true".into()],
                heavy: false,
                timeout_s: None,
                cwd: None,
            },
            false,
            "heavy-run",
        );
        assert_eq!(stale.status, "failed", "{}", stale.note);
        assert!(stale.note.contains("did not renew"), "{}", stale.note);
        assert!(stale.values.is_empty());
        // The same command that does write it is a run.
        let fresh = do_run(
            &RunConfig {
                name: "n9".into(),
                summary: s.display().to_string(),
                command: vec!["touch".into(), s.display().to_string()],
                heavy: false,
                timeout_s: None,
                cwd: None,
            },
            false,
            "heavy-run",
        );
        assert_eq!(fresh.status, "ran", "{}", fresh.note);
        assert!(read_suite_summary(&eo).is_err());
    }

    #[test]
    fn the_table_shows_totals_and_what_changed_with_sources() {
        let runs = vec![
            run_with(
                "main",
                &[
                    ("a · total", "12/4/3/56"),
                    ("a · X", "0/0/0/9"),
                    ("a · Y", "0/0/0/0"),
                ],
            ),
            RunReport {
                status: "not-ready".into(),
                ..run_with("mid", &[])
            },
            run_with(
                "fix",
                &[
                    ("a · total", "12/4/3/7"),
                    ("a · X", "0/0/0/1"),
                    ("a · Y", "0/0/0/0"),
                ],
            ),
        ];
        let (t, src) = build_table(&runs);
        assert_eq!(t.len(), 2, "the unchanged row Y is left out: {t:?}");
        assert_eq!(t[0].key, "a · total");
        assert_eq!(t[0].values, ["12/4/3/56", "12/4/3/7"]);
        assert_eq!(t[0].delta, "0/0/0/-49");
        assert_eq!(t[0].sources, [1, 2]);
        assert_eq!(src, ["/runs/main/summary.md", "/runs/fix/summary.md"]);
    }

    #[test]
    fn draft_numbers_not_in_the_summary_are_warned() {
        let runs = vec![
            run_with("main", &[("a · total", "12/4/3/56")]),
            run_with("fix", &[("a · total", "12/4/3/7")]),
            run_with("n9", &[("a · total", "12/4/3/5")]),
        ];
        let draft = "current order: 12/4/3/**56** → 12/4/3/**7**\nnow 12/4/3/5, and 99/1/1/1 too.\n31 classes in 11 jars, 83 methods.\n";
        let facts = vec![("/notes.txt".to_string(), "31 classes\n".to_string())];
        let d = check_draft(
            Path::new("draft.md"),
            draft,
            &runs,
            "we measured 11 jars",
            &facts,
            None,
            "",
        );
        let w =
            |kind: &str, text: &str| d.warnings.iter().find(|w| w.kind == kind && w.text == text);
        let stale = w("stale", "12/4/3/7").expect("12/4/3/7 is only in fix, n9 replaced it");
        assert_eq!(stale.line, 1);
        assert!(stale.detail.contains("n9 has 12/4/3/5"), "{}", stale.detail);
        assert!(w("number", "99/1/1/1").is_some());
        assert_eq!(w("number", "83").map(|w| w.line), Some(3));
        assert!(w("number", "31").is_none(), "31 is in a facts file");
        assert!(w("number", "11").is_none(), "11 is in the thread");
        assert!(w("number", "12/4/3/56").is_none() && w("stale", "12/4/3/56").is_none());
        assert!(w("number", "12/4/3/5").is_none());
        assert_eq!(d.warnings.len(), 3, "{:?}", d.warnings);
    }

    #[test]
    fn a_capped_commit_list_says_so() {
        let r = Report {
            commits_omitted: 5,
            ..Report::default()
        };
        assert!(render(&r).contains("5 more commits since then not shown"));
        assert!(!render(&Report::default()).contains("more commits"));
    }

    #[test]
    fn a_branch_on_any_remote_is_published() {
        let f = Fake::new("remotes");
        let git = f.repo();
        let g = |args: &[&str]| {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&git.dir)
                .args(args)
                .status()
                .unwrap()
                .success());
        };
        g(&["remote", "add", "fork", "https://example.invalid/fork.git"]);
        g(&[
            "remote",
            "add",
            "team/fork",
            "https://example.invalid/team.git",
        ]);
        g(&["update-ref", "refs/remotes/fork/fix/on-fork", "HEAD"]);
        g(&["update-ref", "refs/remotes/team/fork/fix/on-team", "HEAD"]);
        g(&["update-ref", "refs/heads/only-here", "HEAD"]);
        assert_eq!(git.branch("fix/on-fork"), Some("remote"));
        assert_eq!(
            git.branch("fix/on-team"),
            Some("remote"),
            "a remote name with a slash"
        );
        assert_eq!(git.branch("only-here"), Some("local"));
        assert_eq!(git.branch("on-fork"), None, "a suffix is not the name");
        assert_eq!(git.branch("nowhere"), None);
    }

    #[test]
    fn the_thread_of_30_from_recorded_answers() {
        let f = Fake::new("thread");
        f.thread_30();
        let git = f.repo();
        let target = parse_target("wehrwolfmann/arlecchino#30").unwrap();
        let config = Config {
            terms: vec!["giving_up_stubs".into()],
            ..Config::default()
        };
        let draft = "Fixed in branch `fix/sporeflower-stubs`, file `src/core.rs` and `src/nowhere.rs`. See `semdiff.rs`, `gone.rs` and the game's `Tools.java`. I'll teach semdiff about the `$sf$` helpers. We will add a test for `throws` headers.\n";
        let inp = Inputs {
            target: &target,
            config: &config,
            git: Some(&git),
            draft: Some((Path::new("draft.md"), draft.to_string())),
            no_run: true,
            heavy_run: "heavy-run",
        };
        let r = collect(&f.gh(), &inp).unwrap();
        assert_eq!(r.kind, "issue");
        assert_eq!(
            r.title,
            "Suggestion: test Sporeflower and promote it to put it first in ties"
        );
        let a = r.asked.as_ref().unwrap();
        assert_eq!(a.author, "hourianto");
        assert!(a.open, "we have not answered after the question");
        assert_eq!(a.questions.len(), 2, "{:?}", a.questions);
        assert!(a.questions[1].contains("exits with code 2"));
        assert_eq!(r.our_replies.len(), 1);
        assert_eq!(r.since.as_deref(), Some("2026-12-24T23:25:57Z"));
        let p = &r.our_replies[0].promises;
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].text.contains("we're switching to it"));
        assert_eq!(p[0].status, "open");
        let m = |t: &str| r.mentioned.iter().find(|m| m.term == t).unwrap();
        assert_eq!(m("exit code 2").hits.len(), 1);
        assert!(
            m("exit code 2").hits[0].starts_with("src/core.rs:3:"),
            "{:?}",
            m("exit code 2").hits
        );
        assert!(m("giving_up_stubs").hits[0].starts_with("src/core.rs:1:"));
        assert!(m("Sporeflower").total >= 1);
        assert_eq!(r.commits.len(), 1);
        assert!(r.commits[0].related && !r.commits[0].pushed);
        assert_eq!(r.pulls.len(), 1, "{:?}", r.pulls);
        assert!(r.pulls[0].starts_with("#31 ") && r.pulls[0].contains("merged"));
        let d = r.draft.as_ref().unwrap();
        let w = |kind: &str| {
            d.warnings
                .iter()
                .filter(|w| w.kind == kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(w("promise-done").len(), 1, "{:?}", d.warnings);
        assert!(w("promise-done")[0].detail.contains("(not pushed)"));
        assert_eq!(w("promise-open").len(), 1, "{:?}", d.warnings);
        assert_eq!(w("branch")[0].text, "fix/sporeflower-stubs");
        let paths: Vec<&str> = w("path").iter().map(|w| w.text.as_str()).collect();
        assert_eq!(
            paths,
            ["src/nowhere.rs", "gone.rs"],
            "src/core.rs and semdiff.rs exist"
        );
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(exit_code(&r), 3);
        let md = render(&r);
        assert!(md.contains("## Draft check: draft.md"));
        assert!(md.contains("hourianto at 2026-12-25T15:39:51 — not answered yet"));
        // Without the draft the summary is clean.
        let inp = Inputs { draft: None, ..inp };
        assert_eq!(exit_code(&collect(&f.gh(), &inp).unwrap()), 0);
    }

    #[test]
    fn no_network_is_an_error_not_an_empty_summary() {
        let f = Fake::new("offline");
        f.thread_30();
        std::fs::write(f.dir.join("answers/OFFLINE"), "").unwrap();
        let target = parse_target("wehrwolfmann/arlecchino#30").unwrap();
        let config = Config::default();
        let inp = Inputs {
            target: &target,
            config: &config,
            git: None,
            draft: None,
            no_run: true,
            heavy_run: "heavy-run",
        };
        let e = collect(&f.gh(), &inp).unwrap_err();
        assert!(e.contains("error connecting"), "{e}");
        // A pull list cut off after the thread was read: incomplete, exit 1.
        std::fs::remove_file(f.dir.join("answers/OFFLINE")).unwrap();
        std::fs::remove_file(f.dir.join(format!(
            "answers/repos_wehrwolfmann_arlecchino_pulls_state_all_sort_updated_direction_desc_per_page_{LIST_MAX}.json"
        )))
        .unwrap();
        let r = collect(&f.gh(), &inp).unwrap();
        assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
        assert_eq!(exit_code(&r), 1);
        assert!(render(&r).contains("INCOMPLETE"));
    }

    #[test]
    fn arguments() {
        let a = |v: &[&str]| main(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(a(&[]), 2);
        assert_eq!(a(&["nonsense"]), 2);
        assert_eq!(a(&["o/r#1", "--bogus"]), 2);
        assert_eq!(
            a(&["o/r#1", "--config", "/nonexistent/reply-facts.toml"]),
            2
        );
        assert_eq!(a(&["--help"]), 0);
    }
}
