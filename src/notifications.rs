//! `brighella notifications` — what GitHub notified us about, read so that
//! nobody has to forward the mails: per notification the kind, repository,
//! number, title and reason, and what actually happened since we last looked
//! (from the thread's timeline, its review comments and `latest_comment_url`):
//! merged / closed / reopened, Codex findings (how many, P1/P2, file:line),
//! a person's answer, a bot asking for a rebase (deepin's TAG Bot), red CI.
//!
//! Noise is counted, not shown: Codex's "Review Summary: Running/Failed" and
//! usage-limit comments, the approval notifier, our own actions. A
//! notification with nothing left goes to the hidden count.
//!
//! Reading only: notifications are marked read with `--mark-read` alone.

use crate::gh::{self, author, codex_priority, gist, short, ts, Gh, CODEX};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// Notifications per page (GitHub's most) and at most how many pages.
const PER_PAGE: usize = 50;
const MAX_PAGES: usize = 20;
/// Timeline and review comments: per page and pages.
const ITEMS_PER_PAGE: usize = 100;
const ITEM_PAGES: usize = 30;
/// Threads read at once.
const WORKERS: usize = 6;
/// How much of a person's answer is shown.
const ANSWER_CHARS: usize = 150;

#[derive(Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Weight {
    /// Counted in the hidden line only.
    Noise,
    /// For information.
    Info,
    /// Needs us.
    Action,
}

#[derive(Serialize, Clone, Debug)]
pub struct Finding {
    pub weight: Weight,
    /// merged, closed, reopened, opened, codex, codex-clean, answer, review,
    /// review-requested, rebase, ci-failed, ci, release, discussion, bot,
    /// other — or, as noise, codex-summary, codex-limits, approvalnotifier, own.
    pub what: &'static str,
    pub text: String,
}

impl Finding {
    fn new(weight: Weight, what: &'static str, text: impl Into<String>) -> Finding {
        Finding {
            weight,
            what,
            text: text.into(),
        }
    }
    fn noise(what: &'static str) -> Finding {
        Finding::new(Weight::Noise, what, "")
    }
}

/// One notification thread, as GitHub lists it.
#[derive(Serialize, Clone, Debug, Default)]
pub struct Thread {
    pub id: String,
    pub unread: bool,
    pub reason: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_read_at: Option<String>,
    /// PR, Issue, CI, Release, Discussion or GitHub's own subject type.
    pub kind: String,
    pub repo: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    pub title: String,
    pub url: String,
    #[serde(skip)]
    pub subject_url: String,
    #[serde(skip)]
    pub latest_comment_url: String,
}

pub fn thread_of(n: &Value) -> Thread {
    let st = |p: &[&str]| -> String {
        let mut v = n;
        for k in p {
            v = &v[*k];
        }
        v.as_str().unwrap_or("").to_string()
    };
    let raw_kind = st(&["subject", "type"]);
    let kind = match raw_kind.as_str() {
        "PullRequest" => "PR",
        "CheckSuite" => "CI",
        other => other,
    }
    .to_string();
    let repo = st(&["repository", "full_name"]);
    let subject_url = st(&["subject", "url"]);
    let number = if kind == "PR" || kind == "Issue" {
        subject_url.rsplit('/').next().and_then(|s| s.parse().ok())
    } else {
        None
    };
    let url = match (kind.as_str(), number) {
        ("PR", Some(n)) => format!("https://github.com/{repo}/pull/{n}"),
        ("Issue", Some(n)) => format!("https://github.com/{repo}/issues/{n}"),
        _ => format!("https://github.com/{repo}"),
    };
    Thread {
        id: n["id"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| n["id"].to_string()),
        unread: n["unread"].as_bool().unwrap_or(false),
        reason: st(&["reason"]),
        updated_at: st(&["updated_at"]),
        last_read_at: n["last_read_at"].as_str().map(str::to_string),
        kind,
        repo,
        number,
        title: st(&["subject", "title"]),
        url,
        subject_url,
        latest_comment_url: st(&["subject", "latest_comment_url"]),
    }
}

/// What was read about a thread besides the notification itself.
#[derive(Default, Debug)]
pub struct Facts {
    /// `issues/N/timeline` of a PR or an issue.
    pub timeline: Vec<Value>,
    /// `pulls/N/comments` of a PR (always read: a reply in an old thread
    /// need not show in the timeline).
    pub review_comments: Vec<Value>,
    /// The object `latest_comment_url` points to (a release, a comment).
    pub latest: Option<Value>,
}

/// From when a thread's events are news: after we last read it (if it is
/// unread) and after `--since`, whichever is later.
pub fn window_start(t: &Thread, since: Option<&str>) -> Option<String> {
    let read = t.last_read_at.as_deref().filter(|_| t.unread);
    match (read, since) {
        (Some(a), Some(b)) => Some(if ts(a) > ts(b) { a } else { b }.to_string()),
        (a, b) => a.or(b).map(str::to_string),
    }
}

fn when(e: &Value) -> &str {
    e["created_at"]
        .as_str()
        .or_else(|| e["submitted_at"].as_str())
        .or_else(|| e["committer"]["date"].as_str())
        .unwrap_or("")
}

fn in_window(e: &Value, start: Option<&str>) -> bool {
    let w = when(e);
    !w.is_empty() && start.is_none_or(|s| ts(w) > ts(s))
}

/// What a comment by `login` says, as a finding.
fn comment_finding(login: &str, bot: bool, body: &str, me: &str) -> Finding {
    if body.contains("synchronizing this PR through rebase") {
        return Finding::new(
            Weight::Action,
            "rebase",
            format!("{login} asks for a rebase: {}", gist(body, 100)),
        );
    }
    if login == me {
        return Finding::noise("own");
    }
    if body.contains("[APPROVALNOTIFIER]") {
        return Finding::noise("approvalnotifier");
    }
    if login == CODEX {
        if body.contains("codex-pull-request-review-summary")
            || body.contains("Codex Review Summary")
        {
            return Finding::noise("codex-summary");
        }
        if body.contains("usage limits") {
            return Finding::noise("codex-limits");
        }
        if body.contains("Didn't find any major issues") {
            return Finding::new(Weight::Info, "codex-clean", "Codex: no findings");
        }
    }
    if bot {
        return Finding::new(Weight::Info, "bot", format!("{login}: {}", gist(body, 100)));
    }
    Finding::new(
        Weight::Action,
        "answer",
        format!("{login}: {}", gist(body, ANSWER_CHARS)),
    )
}

/// Codex review comments in the window: how many, their priorities and
/// places, and how many we answered already.
fn codex_finding(comments: &[Value], start: Option<&str>, me: &str) -> Option<Finding> {
    let notes: Vec<&Value> = comments
        .iter()
        .filter(|c| author(c).0 == CODEX && c["in_reply_to_id"].is_null() && in_window(c, start))
        .collect();
    if notes.is_empty() {
        return None;
    }
    let mut prio: BTreeMap<String, usize> = BTreeMap::new();
    let mut places = Vec::new();
    let mut answered = 0;
    for c in &notes {
        let body = c["body"].as_str().unwrap_or("");
        let p = codex_priority(body)
            .map(|d| format!("P{d}"))
            .unwrap_or_else(|| "P?".into());
        *prio.entry(p).or_default() += 1;
        places.push(place(c));
        let id = c["id"].as_u64();
        if comments
            .iter()
            .any(|r| r["in_reply_to_id"].as_u64() == id && id.is_some() && author(r).0 == me)
        {
            answered += 1;
        }
    }
    let prio: Vec<String> = prio.iter().map(|(p, n)| format!("{p}×{n}")).collect();
    let n = notes.len();
    let mut text = format!(
        "Codex: {n} finding{} ({}) — {}",
        if n == 1 { "" } else { "s" },
        prio.join(", "),
        places.join(", ")
    );
    if answered > 0 {
        text.push_str(&format!("; answered {answered}/{n}"));
    }
    let weight = if answered == n {
        Weight::Info
    } else {
        Weight::Action
    };
    Some(Finding::new(weight, "codex", text))
}

/// `path:line` of a review comment (the line on the commit it was made on
/// when the current diff no longer has it).
pub fn place(c: &Value) -> String {
    let path = c["path"].as_str().unwrap_or("?");
    match c["line"].as_u64().or_else(|| c["original_line"].as_u64()) {
        Some(l) => format!("{path}:{l}"),
        None => path.to_string(),
    }
}

/// What happened in a thread since `start`, one finding per event worth a
/// word (noise included, to be counted).
pub fn classify(t: &Thread, f: &Facts, me: &str, start: Option<&str>) -> Vec<Finding> {
    let mut out = Vec::new();
    if t.reason == "review_requested" {
        out.push(Finding::new(
            Weight::Action,
            "review-requested",
            "our review is requested",
        ));
    }
    match t.kind.as_str() {
        "PR" | "Issue" => {}
        "CI" => {
            let low = t.title.to_ascii_lowercase();
            out.push(if low.contains("failed") || low.contains("timed out") {
                Finding::new(Weight::Action, "ci-failed", t.title.clone())
            } else {
                Finding::new(Weight::Info, "ci", t.title.clone())
            });
            return out;
        }
        "Release" => {
            let (who, tag) = match &f.latest {
                Some(r) => (
                    author(r).0,
                    r["tag_name"].as_str().unwrap_or("").to_string(),
                ),
                None => (String::new(), String::new()),
            };
            out.push(if !who.is_empty() && who == me {
                Finding::noise("own")
            } else {
                let tag = if tag.is_empty() { t.title.clone() } else { tag };
                Finding::new(Weight::Info, "release", format!("release {tag}"))
            });
            return out;
        }
        "Discussion" => {
            out.push(Finding::new(
                Weight::Info,
                "discussion",
                format!("discussion: {}", t.title),
            ));
            return out;
        }
        other => {
            out.push(Finding::new(
                Weight::Info,
                "other",
                format!("{other}: {}", t.title),
            ));
            return out;
        }
    }
    let ours = t.reason == "author";
    let merged = f.timeline.iter().any(|e| e["event"] == "merged");
    for e in f.timeline.iter().filter(|e| in_window(e, start)) {
        let (login, bot) = author(e);
        let event = e["event"].as_str().unwrap_or("");
        let body = e["body"].as_str().unwrap_or("");
        let by = |w: &str| {
            if login.is_empty() {
                w.to_string()
            } else {
                format!("{w} by {login}")
            }
        };
        let fnd = match event {
            "commented" => comment_finding(&login, bot, body, me),
            _ if login == me => Finding::noise("own"),
            "merged" => Finding::new(Weight::Info, "merged", by("merged")),
            "closed" if merged => continue,
            "closed" if ours && t.kind == "PR" => {
                Finding::new(Weight::Action, "closed", by("closed without merging"))
            }
            "closed" => Finding::new(Weight::Info, "closed", by("closed")),
            "reopened" => Finding::new(Weight::Info, "reopened", by("reopened")),
            "ready_for_review" => Finding::new(Weight::Info, "opened", by("ready for review")),
            "reviewed" => {
                let state = e["state"].as_str().unwrap_or("").to_ascii_lowercase();
                if login == CODEX {
                    // Its findings are the review comments (below); a review
                    // without any says so in its body.
                    if body.contains("Didn't find any major issues") {
                        Finding::new(Weight::Info, "codex-clean", "Codex: no findings")
                    } else {
                        continue;
                    }
                } else if bot {
                    Finding::new(
                        Weight::Info,
                        "bot",
                        format!("{login} reviewed: {}", gist(body, 100)),
                    )
                } else if state == "approved" {
                    Finding::new(Weight::Info, "review", format!("approved by {login}"))
                } else if body.trim().is_empty() {
                    // Replies in review threads: the review comments say it.
                    continue;
                } else {
                    let w = if state == "changes_requested" {
                        "changes requested by"
                    } else {
                        "review by"
                    };
                    Finding::new(
                        Weight::Action,
                        "review",
                        format!("{w} {login}: {}", gist(body, ANSWER_CHARS)),
                    )
                }
            }
            _ => continue,
        };
        out.push(fnd);
    }
    if let Some(c) = codex_finding(&f.review_comments, start, me) {
        out.push(c);
    }
    // People's words in review threads (not Codex, not ours).
    for c in f.review_comments.iter().filter(|c| in_window(c, start)) {
        let (login, bot) = author(c);
        if login == CODEX || login == me || bot {
            continue;
        }
        out.push(Finding::new(
            Weight::Action,
            "answer",
            format!(
                "{login} on {}: {}",
                place(c),
                gist(c["body"].as_str().unwrap_or(""), ANSWER_CHARS)
            ),
        ));
    }
    // Nothing on the timeline: the comment the notification points to.
    if out.iter().all(|x| x.what == "review-requested") {
        if let Some(c) = &f.latest {
            if c["body"].is_string() && in_window(c, start) {
                let (login, bot) = author(c);
                out.push(comment_finding(
                    &login,
                    bot,
                    c["body"].as_str().unwrap_or(""),
                    me,
                ));
            }
        }
    }
    out
}

#[derive(Serialize, Debug)]
pub struct Entry {
    #[serde(flatten)]
    pub thread: Thread,
    /// action, info, or noise (hidden).
    pub group: Weight,
    pub findings: Vec<Finding>,
    /// What could not be read: the findings may be short.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incomplete: Option<String>,
}

/// The group of a thread: its heaviest finding; a thread that could not be
/// read in full needs a look.
pub fn group_of(findings: &[Finding], incomplete: bool) -> Weight {
    let g = findings
        .iter()
        .map(|f| f.weight)
        .max()
        .unwrap_or(Weight::Noise);
    if incomplete {
        Weight::Action
    } else {
        g
    }
}

#[derive(Serialize, Debug, Default)]
pub struct Report {
    pub since: Option<String>,
    /// False when the list or a thread could not be read in full.
    pub complete: bool,
    pub errors: Vec<String>,
    pub action: usize,
    pub info: usize,
    pub hidden: usize,
    /// Noise counted by kind (in shown threads too), and hidden threads
    /// with no event at all as `nothing-new`.
    pub noise: BTreeMap<String, usize>,
    pub entries: Vec<Entry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marked_read: Option<usize>,
}

pub fn summarize(since: Option<String>, entries: Vec<Entry>, list_error: Option<String>) -> Report {
    let mut r = Report {
        since,
        ..Report::default()
    };
    if let Some(e) = list_error {
        r.errors.push(e);
    }
    for e in &entries {
        if let Some(i) = &e.incomplete {
            r.errors
                .push(format!("{} {}: {i}", e.thread.repo, num(&e.thread)));
        }
        match e.group {
            Weight::Action => r.action += 1,
            Weight::Info => r.info += 1,
            Weight::Noise => {
                r.hidden += 1;
                if e.findings.is_empty() {
                    *r.noise.entry("nothing-new".into()).or_default() += 1;
                }
            }
        }
        for f in e.findings.iter().filter(|f| f.weight == Weight::Noise) {
            *r.noise.entry(f.what.to_string()).or_default() += 1;
        }
    }
    r.complete = r.errors.is_empty();
    r.entries = entries;
    r
}

fn num(t: &Thread) -> String {
    t.number.map(|n| format!("#{n}")).unwrap_or_default()
}

pub fn render_text(r: &Report) -> String {
    let mut o = format!(
        "notifications{}: {} to act on, {} for information, {} hidden\n",
        r.since
            .as_deref()
            .map(|s| format!(" since {s}"))
            .unwrap_or_default(),
        r.action,
        r.info,
        r.hidden
    );
    if !r.complete {
        o.push_str(
            "INCOMPLETE — not everything could be read (what is missing is not «nothing»):\n",
        );
        for e in &r.errors {
            o.push_str(&format!("  ! {e}\n"));
        }
    }
    for (g, title) in [
        (Weight::Action, "To act on"),
        (Weight::Info, "For information"),
    ] {
        let es: Vec<&Entry> = r.entries.iter().filter(|e| e.group == g).collect();
        if es.is_empty() {
            continue;
        }
        o.push_str(&format!("{title} ({}):\n", es.len()));
        for e in es {
            let t = &e.thread;
            o.push_str(&format!(
                "  {}{} {} {} [{}{}]\n",
                t.repo,
                num(t),
                t.kind,
                short(&t.title, 70),
                t.reason,
                if t.unread { "" } else { ", read" }
            ));
            for f in e.findings.iter().filter(|f| f.weight != Weight::Noise) {
                o.push_str(&format!("    - {}\n", f.text));
            }
            if let Some(i) = &e.incomplete {
                o.push_str(&format!("    ! incomplete: {i}\n"));
            }
            o.push_str(&format!("    {}\n", t.url));
        }
    }
    let words: Vec<String> = r
        .noise
        .iter()
        .map(|(k, n)| {
            let w = match k.as_str() {
                "codex-summary" => "Codex review summary",
                "codex-limits" => "Codex usage limits",
                "approvalnotifier" => "approval notifier",
                "own" => "our own actions",
                "nothing-new" => "nothing new",
                other => other,
            };
            format!("{w} ×{n}")
        })
        .collect();
    o.push_str(&format!(
        "Hidden {}{}\n",
        r.hidden,
        if words.is_empty() {
            String::new()
        } else {
            format!(" (noise filtered: {})", words.join(", "))
        }
    ));
    if let Some(n) = r.marked_read {
        o.push_str(&format!("Marked read: {n}\n"));
    }
    o
}

// ---------------------------------------------------------------- fetching

fn api_path(url: &str) -> &str {
    url.strip_prefix("https://api.github.com/").unwrap_or(url)
}

/// Reads what a thread needs; an error leaves the facts read so far.
pub fn fetch_facts(g: &Gh, t: &Thread, start: Option<&str>) -> (Facts, Option<String>) {
    let mut f = Facts::default();
    let mut errs = Vec::new();
    match (t.kind.as_str(), t.number) {
        ("PR" | "Issue", Some(n)) => {
            match g.api_pages(
                &format!("repos/{}/issues/{n}/timeline", t.repo),
                ITEMS_PER_PAGE,
                ITEM_PAGES,
            ) {
                Ok(v) => f.timeline = v,
                Err(c) => {
                    f.timeline = c.got;
                    errs.push(format!("timeline: {}", c.error));
                }
            }
            // Always, for a PR: a reply in an old review thread may leave no
            // "reviewed" event of its own in the window, and other timeline
            // activity would then hide it (and --mark-read clear it).
            if t.kind == "PR" {
                match g.api_pages(
                    &format!("repos/{}/pulls/{n}/comments", t.repo),
                    ITEMS_PER_PAGE,
                    ITEM_PAGES,
                ) {
                    Ok(v) => f.review_comments = v,
                    Err(c) => {
                        f.review_comments = c.got;
                        errs.push(format!("review comments: {}", c.error));
                    }
                }
            }
            let nothing = !f.timeline.iter().any(|e| in_window(e, start));
            if nothing && t.latest_comment_url.contains("/comments/") {
                match g.api(api_path(&t.latest_comment_url)) {
                    Ok(v) => f.latest = Some(v),
                    Err(e) => errs.push(format!("latest comment: {e}")),
                }
            }
        }
        ("Release", _) => {
            let u = if t.latest_comment_url.is_empty() {
                &t.subject_url
            } else {
                &t.latest_comment_url
            };
            if !u.is_empty() {
                match g.api(api_path(u)) {
                    Ok(v) => f.latest = Some(v),
                    Err(e) => errs.push(format!("release: {e}")),
                }
            }
        }
        _ => {}
    }
    (f, (!errs.is_empty()).then(|| errs.join("; ")))
}

pub struct Options {
    pub since: Option<String>,
    pub all: bool,
}

/// Lists the notifications and reads every thread (several at once).
pub fn collect(g: &Gh, me: &str, o: &Options) -> Report {
    let mut path = String::from("notifications");
    let mut q = Vec::new();
    if o.all {
        q.push("all=true".to_string());
    }
    if let Some(s) = &o.since {
        q.push(format!("since={s}"));
    }
    if !q.is_empty() {
        path.push('?');
        path.push_str(&q.join("&"));
    }
    let (list, list_error) = match g.api_pages(&path, PER_PAGE, MAX_PAGES) {
        Ok(v) => (v, None),
        Err(c) => (c.got, Some(format!("the notification list: {}", c.error))),
    };
    let threads: Vec<Thread> = list.iter().map(thread_of).collect();
    let slots: Mutex<Vec<Option<Entry>>> = Mutex::new((0..threads.len()).map(|_| None).collect());
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..WORKERS.min(threads.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(t) = threads.get(i) else { break };
                let start = window_start(t, o.since.as_deref());
                let (facts, incomplete) = fetch_facts(g, t, start.as_deref());
                let findings = classify(t, &facts, me, start.as_deref());
                let group = group_of(&findings, incomplete.is_some());
                let e = Entry {
                    thread: t.clone(),
                    group,
                    findings,
                    incomplete,
                };
                slots.lock().unwrap()[i] = Some(e);
            });
        }
    });
    let entries = slots.into_inner().unwrap().into_iter().flatten().collect();
    summarize(o.since.clone(), entries, list_error)
}

/// Marks the threads that were read in full as read; how many succeeded.
fn mark_read(g: &Gh, r: &mut Report) -> usize {
    let mut n = 0;
    for e in r
        .entries
        .iter()
        .filter(|e| e.thread.unread && e.incomplete.is_none())
    {
        let args: Vec<String> = ["api", "-X", "PATCH"]
            .iter()
            .map(|s| s.to_string())
            .chain([format!("notifications/threads/{}", e.thread.id)])
            .collect();
        match g.run(&args) {
            Ok(_) => n += 1,
            Err(err) => r.errors.push(format!("mark read {}: {err}", e.thread.id)),
        }
    }
    r.complete = r.errors.is_empty();
    n
}

const USAGE: &str = "usage: brighella notifications [--since 12h|3d|DATE|all] [--all] [--json] [--mark-read] [--gh PATH]";

pub fn main(args: &[String]) -> i32 {
    let mut since = "24h".to_string();
    let mut all = false;
    let mut json = false;
    let mut mark = false;
    let mut gh_prog = "gh".to_string();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--since" => match it.next() {
                Some(v) => since = v.clone(),
                None => {
                    eprintln!("{USAGE}");
                    return 2;
                }
            },
            "--all" => all = true,
            "--json" => json = true,
            "--mark-read" => mark = true,
            "--gh" => match it.next() {
                Some(v) => gh_prog = v.clone(),
                None => {
                    eprintln!("{USAGE}");
                    return 2;
                }
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("brighella notifications: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    let since = match gh::parse_since(&since, gh::now_secs()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("brighella notifications: {e}");
            return 2;
        }
    };
    let g = Gh::new(&gh_prog);
    let me = match g.login() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("brighella notifications: who are we? {e}");
            return 1;
        }
    };
    let mut r = collect(&g, &me, &Options { since, all });
    if mark {
        r.marked_read = Some(mark_read(&g, &mut r));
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

/// The kinds of the findings (`what`), as a set.
pub fn kinds(findings: &[Finding]) -> BTreeSet<&'static str> {
    findings.iter().map(|f| f.what).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    const ME: &str = "wehrwolfmann";

    fn pr(reason: &str) -> Thread {
        thread_of(&json!({
            "id": "1", "unread": true, "reason": reason, "updated_at": "2026-12-25T02:00:00Z",
            "last_read_at": null,
            "subject": {"title": "jar-info", "type": "PullRequest",
                        "url": "https://api.github.com/repos/o/r/pulls/40", "latest_comment_url": null},
            "repository": {"full_name": "o/r"}
        }))
    }

    fn comment(who: &str, kind: &str, at: &str, body: &str) -> Value {
        json!({"event": "commented", "user": {"login": who, "type": kind}, "actor": {"login": who},
               "created_at": at, "body": body})
    }

    fn ev(event: &str, who: &str, at: &str) -> Value {
        json!({"event": event, "actor": {"login": who, "type": "User"}, "created_at": at})
    }

    fn codex_note(id: u64, p: u8, path: &str, line: u64, at: &str) -> Value {
        json!({"id": id, "user": {"login": CODEX, "type": "Bot"}, "path": path, "line": null,
               "original_line": line, "in_reply_to_id": null, "created_at": at, "commit_id": "aaa",
               "body": format!("**<sub><sub>![P{p} Badge](https://img.shields.io/badge/P{p}-yellow?style=flat)</sub></sub>  Fix it**\n\nBecause.")})
    }

    fn reply(id: u64, to: u64, who: &str, at: &str) -> Value {
        json!({"id": id, "user": {"login": who, "type": "User"}, "path": "src/a.rs", "line": 3,
               "in_reply_to_id": to, "created_at": at, "body": "Fixed in abc."})
    }

    const START: Option<&str> = Some("2026-12-24T00:00:00Z");

    #[test]
    fn merged_is_for_information_and_closing_with_it_is_not_repeated() {
        let f = Facts {
            timeline: vec![
                ev("merged", "hypengw", "2026-12-24T10:00:00Z"),
                ev("closed", "hypengw", "2026-12-24T10:00:00Z"),
            ],
            ..Facts::default()
        };
        let x = classify(&pr("author"), &f, ME, START);
        assert_eq!(kinds(&x), BTreeSet::from(["merged"]));
        assert_eq!(x[0].text, "merged by hypengw");
        assert_eq!(group_of(&x, false), Weight::Info);
    }

    #[test]
    fn our_pr_closed_without_merging_needs_us() {
        let f = Facts {
            timeline: vec![ev("closed", "maint", "2026-12-24T10:00:00Z")],
            ..Facts::default()
        };
        let x = classify(&pr("author"), &f, ME, START);
        assert_eq!(group_of(&x, false), Weight::Action);
        assert_eq!(x[0].what, "closed");
        // Our issue closed: usually done; for information.
        let mut issue = pr("author");
        issue.kind = "Issue".into();
        let x = classify(&issue, &f, ME, START);
        assert_eq!(group_of(&x, false), Weight::Info);
        assert_eq!(x[0].text, "closed by maint");
    }

    #[test]
    fn codex_findings_are_counted_with_priority_and_place() {
        let f = Facts {
            timeline: vec![
                json!({"event": "reviewed", "user": {"login": CODEX, "type": "Bot"},
                                  "submitted_at": "2026-12-25T01:49:04Z", "state": "commented",
                                  "body": "### 💡 Codex Review\n\nHere are some automated review suggestions"}),
            ],
            review_comments: vec![
                codex_note(1, 2, "src/jar_info.rs", 1157, "2026-12-25T01:49:04Z"),
                codex_note(2, 1, "src/jar_info.rs", 747, "2026-12-25T01:49:04Z"),
                // An old one, before the window: not news.
                codex_note(3, 2, "src/old.rs", 1, "2026-12-20T01:00:00Z"),
            ],
            ..Facts::default()
        };
        let x = classify(&pr("author"), &f, ME, START);
        assert_eq!(x.len(), 1, "{x:?}");
        assert_eq!(x[0].what, "codex");
        assert_eq!(x[0].weight, Weight::Action);
        assert_eq!(
            x[0].text,
            "Codex: 2 findings (P1×1, P2×1) — src/jar_info.rs:1157, src/jar_info.rs:747"
        );
    }

    #[test]
    fn codex_findings_we_answered_are_for_information() {
        let f = Facts {
            review_comments: vec![
                codex_note(1, 2, "src/a.rs", 3, "2026-12-25T01:49:04Z"),
                reply(9, 1, ME, "2026-12-25T01:57:00Z"),
            ],
            ..Facts::default()
        };
        let x = classify(&pr("author"), &f, ME, START);
        assert_eq!(x[0].weight, Weight::Info);
        assert!(x[0].text.ends_with("answered 1/1"), "{}", x[0].text);
    }

    #[test]
    fn a_persons_answer_is_shown_with_who_and_the_start() {
        let long = format!("Thanks! One question: {}", "why ".repeat(60));
        let f = Facts {
            timeline: vec![comment("hypengw", "User", "2026-12-24T12:00:00Z", &long)],
            ..Facts::default()
        };
        let x = classify(&pr("author"), &f, ME, START);
        assert_eq!(x[0].what, "answer");
        assert_eq!(x[0].weight, Weight::Action);
        assert!(x[0].text.starts_with("hypengw: Thanks! One question: why"));
        assert!(x[0].text.chars().count() <= "hypengw: ".len() + ANSWER_CHARS + 1);
        // A person in a review thread too.
        let f = Facts {
            review_comments: vec![reply(5, 1, "maint", "2026-12-24T12:00:00Z")],
            ..Facts::default()
        };
        let x = classify(&pr("author"), &f, ME, START);
        assert_eq!(x[0].text, "maint on src/a.rs:3: Fixed in abc.");
    }

    #[test]
    fn the_tag_bot_asks_for_a_rebase() {
        let body = "**TAG Bot**\n\nNew tag: 6.1.1\nDISTRIBUTION: unstable\nSuggest: synchronizing this PR through rebase #500";
        let f = Facts {
            timeline: vec![comment(
                "deepin-bot[bot]",
                "Bot",
                "2026-12-24T11:48:52Z",
                body,
            )],
            ..Facts::default()
        };
        let x = classify(&pr("mention"), &f, ME, START);
        assert_eq!(x[0].what, "rebase");
        assert_eq!(group_of(&x, false), Weight::Action);
    }

    #[test]
    fn a_failed_check_suite_needs_us() {
        let t = thread_of(&json!({
            "id": "2", "unread": true, "reason": "ci_activity", "updated_at": "2026-12-24T13:27:02Z",
            "subject": {"title": "CI Build workflow run failed for desktop/transparent branch",
                        "type": "CheckSuite", "url": null, "latest_comment_url": null},
            "repository": {"full_name": "mate-desktop/caja"}
        }));
        let x = classify(&t, &Facts::default(), ME, START);
        assert_eq!(x[0].what, "ci-failed");
        assert_eq!(group_of(&x, false), Weight::Action);
        assert_eq!(t.kind, "CI");
    }

    #[test]
    fn noise_is_hidden_and_counted() {
        let f = Facts {
            timeline: vec![
                comment(CODEX, "Bot", "2026-12-25T01:46:07Z",
                        "<!-- codex-pull-request-review-summary -->\n<details><summary><strong>Codex Review Summary</strong>: 🔄 Running</summary>"),
                comment(CODEX, "Bot", "2026-12-25T01:46:08Z",
                        "You have reached your Codex usage limits for code reviews."),
                comment("deepin-ci-robot", "User", "2026-12-25T01:46:09Z",
                        "[APPROVALNOTIFIER] This PR is **NOT APPROVED**"),
                comment(ME, "User", "2026-12-25T01:50:00Z", "Fixed in abc"),
                ev("head_ref_force_pushed", ME, "2026-12-25T01:51:00Z"),
                ev("labeled", "deepin-ci-robot", "2026-12-25T01:46:10Z"),
            ],
            ..Facts::default()
        };
        let x = classify(&pr("author"), &f, ME, START);
        assert!(x.iter().all(|f| f.weight == Weight::Noise), "{x:?}");
        assert_eq!(
            kinds(&x),
            BTreeSet::from(["codex-summary", "codex-limits", "approvalnotifier", "own"])
        );
        let entry = Entry {
            thread: pr("author"),
            group: group_of(&x, false),
            findings: x,
            incomplete: None,
        };
        let r = summarize(START.map(str::to_string), vec![entry], None);
        assert_eq!((r.action, r.info, r.hidden), (0, 0, 1));
        let text = render_text(&r);
        assert!(text.contains("Hidden 1 (noise filtered:"), "{text}");
        assert!(!text.contains("To act on"), "{text}");
    }

    #[test]
    fn events_before_the_window_are_not_news() {
        let f = Facts {
            timeline: vec![comment(
                "hypengw",
                "User",
                "2026-12-20T12:00:00Z",
                "old words",
            )],
            ..Facts::default()
        };
        assert!(classify(&pr("author"), &f, ME, START).is_empty());
        // Unread since we last read it: the later of the two marks counts.
        let mut t = pr("author");
        t.last_read_at = Some("2026-12-24T05:00:00Z".into());
        assert_eq!(
            window_start(&t, START).as_deref(),
            Some("2026-12-24T05:00:00Z")
        );
    }

    #[test]
    fn groups_in_the_text() {
        let mk = |reason: &str, f: Facts| {
            let t = pr(reason);
            let x = classify(&t, &f, ME, START);
            Entry {
                group: group_of(&x, false),
                thread: t,
                findings: x,
                incomplete: None,
            }
        };
        let merged = mk(
            "author",
            Facts {
                timeline: vec![ev("merged", "maint", "2026-12-24T10:00:00Z")],
                ..Facts::default()
            },
        );
        let answer = mk(
            "mention",
            Facts {
                timeline: vec![comment(
                    "maint",
                    "User",
                    "2026-12-24T10:00:00Z",
                    "please rebase",
                )],
                ..Facts::default()
            },
        );
        let quiet = mk("author", Facts::default());
        let cut = Entry {
            incomplete: Some("timeline: no answer within 60 s".into()),
            group: group_of(&[], true),
            thread: pr("author"),
            findings: vec![],
        };
        let r = summarize(None, vec![merged, answer, quiet, cut], None);
        assert_eq!((r.action, r.info, r.hidden), (2, 1, 1));
        assert!(!r.complete);
        let text = render_text(&r);
        let act = text.find("To act on (2)").unwrap();
        let info = text.find("For information (1)").unwrap();
        assert!(act < info);
        assert!(text.contains("INCOMPLETE"));
        assert!(text.contains("nothing new ×1"));
    }

    // ------------------------------------------------ through a fake gh

    struct Fake {
        dir: PathBuf,
    }

    impl Fake {
        fn new(name: &str) -> Fake {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/notifications-tests")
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
        /// A `gh` answering by the API path: `(pattern, file)` in order.
        fn gh(&self, routes: &[(&str, &str)]) -> Gh {
            let mut case = String::from("case \"$*\" in\n");
            for (pat, body) in routes {
                let f = self.file(&format!("r{}.json", case.len()), body);
                case.push_str(&format!("  {pat}) cat '{f}' ;;\n"));
            }
            case.push_str("  *) echo \"fake gh: $*\" >&2; exit 1 ;;\nesac\n");
            let p = self.file("gh", &format!("#!/bin/sh\n{case}"));
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            let mut g = Gh::new(&p);
            g.retry_delay = std::time::Duration::ZERO;
            g.timeout = std::time::Duration::from_secs(10);
            g
        }
    }

    #[test]
    fn through_a_fake_gh_a_broken_thread_is_incomplete_not_empty() {
        let f = Fake::new("broken");
        let list = r#"[
          {"id":"10","unread":true,"reason":"author","updated_at":"2026-12-25T02:00:00Z","last_read_at":null,
           "subject":{"title":"jar-info","type":"PullRequest","url":"https://api.github.com/repos/o/r/pulls/40","latest_comment_url":null},
           "repository":{"full_name":"o/r"}},
          {"id":"11","unread":true,"reason":"author","updated_at":"2026-12-25T02:00:00Z","last_read_at":null,
           "subject":{"title":"broken","type":"PullRequest","url":"https://api.github.com/repos/o/r/pulls/41","latest_comment_url":null},
           "repository":{"full_name":"o/r"}}
        ]"#;
        let timeline =
            r#"[{"event":"merged","actor":{"login":"maint"},"created_at":"2026-12-25T01:00:00Z"}]"#;
        let g = f.gh(&[
            ("*notifications*page=1*", list),
            ("*issues/40/timeline*page=1*", timeline),
            ("*pulls/40/comments*page=1*", "[]"),
        ]);
        let r = collect(
            &g,
            ME,
            &Options {
                since: Some("2026-12-24T00:00:00Z".into()),
                all: false,
            },
        );
        assert_eq!(r.entries.len(), 2);
        assert_eq!(r.entries[0].findings[0].what, "merged");
        assert!(r.entries[1].incomplete.is_some());
        assert_eq!(r.entries[1].group, Weight::Action);
        assert!(!r.complete);
    }

    /// A reply in an old review thread leaves no "reviewed" event in the
    /// window; other activity there (a label) must not hide it.
    #[test]
    fn through_a_fake_gh_a_reply_in_an_old_review_thread_is_seen() {
        let f = Fake::new("reply");
        let list = r#"[
          {"id":"12","unread":true,"reason":"author","updated_at":"2026-12-25T02:00:00Z","last_read_at":null,
           "subject":{"title":"land","type":"PullRequest","url":"https://api.github.com/repos/o/r/pulls/44","latest_comment_url":null},
           "repository":{"full_name":"o/r"}}
        ]"#;
        let timeline = r#"[
          {"event":"reviewed","user":{"login":"maint","type":"User"},"submitted_at":"2026-12-20T01:00:00Z","state":"commented","body":""},
          {"event":"labeled","actor":{"login":"maint"},"created_at":"2026-12-25T01:00:00Z","label":{"name":"later"}}
        ]"#;
        let comments = r#"[
          {"id":1,"user":{"login":"maint","type":"User"},"path":"src/a.rs","line":3,"in_reply_to_id":null,"created_at":"2026-12-20T01:00:00Z","body":"Why this?"},
          {"id":2,"user":{"login":"maint","type":"User"},"path":"src/a.rs","line":3,"in_reply_to_id":1,"created_at":"2026-12-25T01:30:00Z","body":"Still wrong here."}
        ]"#;
        let g = f.gh(&[
            ("*notifications*page=1*", list),
            ("*issues/44/timeline*page=1*", timeline),
            ("*pulls/44/comments*page=1*", comments),
        ]);
        let r = collect(
            &g,
            ME,
            &Options {
                since: Some("2026-12-24T00:00:00Z".into()),
                all: false,
            },
        );
        let e = &r.entries[0];
        assert!(e.incomplete.is_none(), "{:?}", e.incomplete);
        assert!(
            e.findings
                .iter()
                .any(|x| x.what == "answer" && x.text.contains("Still wrong here.")),
            "{:?}",
            e.findings
        );
        assert_eq!(e.group, Weight::Action);
    }
}
