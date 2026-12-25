//! `brighella codex-review` — Codex's review comments on our open pull
//! requests in our repositories: for each, its priority (the P1/P2 badge),
//! file:line, the gist (its first phrase), whether we answered in its thread
//! (a reply of ours with `in_reply_to_id`), and whether a commit newer than
//! the comment touches its file ("maybe fixed"). Sums up how many are still
//! without an answer.
//!
//! Reading only.

use crate::gh::{author, codex_priority, codex_title, short, ts, Gh, CODEX};
use crate::notifications::place;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;

const DEFAULT_REPOS: [&str; 3] = [
    "wehrwolfmann/brighella",
    "wehrwolfmann/rexon",
    "wehrwolfmann/arlecchino",
];
const PER_PAGE: usize = 100;
const MAX_PAGES: usize = 30;

/// Whether a newer commit touches the file of a finding.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Fixed {
    /// A commit newer than the comment changes its file.
    Maybe,
    /// No newer commit touches the file.
    No,
    /// Could not be told (the comparison failed).
    Unknown,
}

#[derive(Serialize, Clone, Debug)]
pub struct Note {
    pub repo: String,
    pub pr: u64,
    pub pr_title: String,
    pub id: u64,
    pub priority: Option<u8>,
    /// `path:line`.
    pub place: String,
    pub title: String,
    pub created_at: String,
    pub url: String,
    pub answered: bool,
    pub fixed: Fixed,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fixed_note: String,
}

/// The Codex findings of one PR from its review comments. `compare(base)`
/// answers GitHub's comparison of `base` with the PR's head (`commits`,
/// `files`); it is asked once per commit a finding was made on.
pub fn notes_of(
    repo: &str,
    pr: u64,
    pr_title: &str,
    head: &str,
    comments: &[Value],
    me: &str,
    compare: &mut dyn FnMut(&str) -> Result<Value, String>,
) -> Vec<Note> {
    let mut cache: HashMap<String, Result<Value, String>> = HashMap::new();
    let mut out = Vec::new();
    for c in comments
        .iter()
        .filter(|c| author(c).0 == CODEX && c["in_reply_to_id"].is_null())
    {
        let id = c["id"].as_u64().unwrap_or(0);
        let body = c["body"].as_str().unwrap_or("");
        let created = c["created_at"].as_str().unwrap_or("").to_string();
        let path = c["path"].as_str().unwrap_or("");
        let answered = comments
            .iter()
            .any(|r| r["in_reply_to_id"].as_u64() == Some(id) && author(r).0 == me);
        let commit = c["commit_id"].as_str().unwrap_or("");
        let (fixed, fixed_note) = if commit.is_empty() || commit == head {
            (Fixed::No, String::new())
        } else {
            let cmp = cache
                .entry(commit.to_string())
                .or_insert_with(|| compare(commit));
            match cmp {
                Ok(v) => newer_touches(v, path, &created),
                Err(e) => (Fixed::Unknown, short(e, 120)),
            }
        };
        out.push(Note {
            repo: repo.to_string(),
            pr,
            pr_title: pr_title.to_string(),
            id,
            priority: codex_priority(body),
            place: place(c),
            title: codex_title(body),
            created_at: created,
            url: c["html_url"].as_str().unwrap_or("").to_string(),
            answered,
            fixed,
            fixed_note,
        });
    }
    out
}

/// From a comparison: does a commit newer than `after` exist, and does the
/// comparison change `path`?
fn newer_touches(cmp: &Value, path: &str, after: &str) -> (Fixed, String) {
    let newer: Vec<&str> = cmp["commits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|k| {
            let d = k["commit"]["committer"]["date"].as_str().unwrap_or("");
            !d.is_empty() && ts(d) > ts(after)
        })
        .filter_map(|k| k["sha"].as_str())
        .collect();
    let touched = cmp["files"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|f| f["filename"].as_str() == Some(path));
    match (newer.last(), touched) {
        (Some(sha), true) => (
            Fixed::Maybe,
            format!("{} touches the file", sha.get(..7).unwrap_or(sha)),
        ),
        _ => (Fixed::No, String::new()),
    }
}

#[derive(Serialize, Debug, Default)]
pub struct Report {
    pub repos: Vec<String>,
    pub prs: usize,
    pub complete: bool,
    pub errors: Vec<String>,
    pub unanswered: usize,
    pub notes: Vec<Note>,
}

pub fn render_text(r: &Report) -> String {
    let mut o = format!(
        "codex-review ({}): {} open PRs of ours, {} Codex findings, {} without an answer\n",
        r.repos.join(", "),
        r.prs,
        r.notes.len(),
        r.unanswered
    );
    if !r.complete {
        o.push_str("INCOMPLETE — not everything could be read (what is missing is not «none»):\n");
        for e in &r.errors {
            o.push_str(&format!("  ! {e}\n"));
        }
    }
    for (answered, title) in [(false, "Without an answer"), (true, "Answered")] {
        let ns: Vec<&Note> = r.notes.iter().filter(|n| n.answered == answered).collect();
        if ns.is_empty() {
            continue;
        }
        o.push_str(&format!("{title} ({}):\n", ns.len()));
        let mut last = (String::new(), 0);
        for n in ns {
            if (n.repo.clone(), n.pr) != last {
                o.push_str(&format!(
                    "  {}#{} {}\n",
                    n.repo,
                    n.pr,
                    short(&n.pr_title, 70)
                ));
                last = (n.repo.clone(), n.pr);
            }
            let p = n
                .priority
                .map(|d| format!("P{d}"))
                .unwrap_or_else(|| "P?".into());
            let fixed = match n.fixed {
                Fixed::Maybe => format!(" [maybe fixed: {}]", n.fixed_note),
                Fixed::Unknown => format!(" [fixed? unknown: {}]", n.fixed_note),
                Fixed::No => String::new(),
            };
            o.push_str(&format!(
                "    {p} {} — {}{fixed}\n",
                n.place,
                short(&n.title, 100)
            ));
            o.push_str(&format!("      {}\n", n.url));
        }
    }
    o
}

/// Reads the open PRs of `me` in `repos` and their Codex findings.
pub fn collect(g: &Gh, me: &str, repos: &[String]) -> Report {
    let mut r = Report {
        repos: repos.to_vec(),
        ..Report::default()
    };
    for repo in repos {
        let prs = match g.api_pages(
            &format!("repos/{repo}/pulls?state=open"),
            PER_PAGE,
            MAX_PAGES,
        ) {
            Ok(v) => v,
            Err(c) => {
                r.errors.push(format!("{repo}: open PRs: {}", c.error));
                c.got
            }
        };
        for p in prs.iter().filter(|p| author(p).0 == me) {
            let n = p["number"].as_u64().unwrap_or(0);
            let title = p["title"].as_str().unwrap_or("");
            let head = p["head"]["sha"].as_str().unwrap_or("");
            r.prs += 1;
            let comments = match g.api_pages(
                &format!("repos/{repo}/pulls/{n}/comments"),
                PER_PAGE,
                MAX_PAGES,
            ) {
                Ok(v) => v,
                Err(c) => {
                    r.errors
                        .push(format!("{repo}#{n}: review comments: {}", c.error));
                    c.got
                }
            };
            let mut compare = |base: &str| g.api(&format!("repos/{repo}/compare/{base}...{head}"));
            r.notes
                .extend(notes_of(repo, n, title, head, &comments, me, &mut compare));
        }
    }
    r.unanswered = r.notes.iter().filter(|n| !n.answered).count();
    r.complete = r.errors.is_empty();
    r
}

const USAGE: &str = "usage: brighella codex-review [--repo OWNER/REPO]… [--json] [--gh PATH]";

pub fn main(args: &[String]) -> i32 {
    let mut repos = Vec::new();
    let mut json = false;
    let mut gh_prog = "gh".to_string();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repo" | "--gh" => {
                let Some(v) = it.next() else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                if a == "--repo" {
                    if !v.contains('/') {
                        eprintln!("brighella codex-review: --repo {v}: not OWNER/REPO");
                        return 2;
                    }
                    repos.push(v.clone());
                } else {
                    gh_prog = v.clone();
                }
            }
            "--json" => json = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("brighella codex-review: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    if repos.is_empty() {
        repos = DEFAULT_REPOS.iter().map(|s| s.to_string()).collect();
    }
    let g = Gh::new(&gh_prog);
    let me = match g.login() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("brighella codex-review: who are we? {e}");
            return 1;
        }
    };
    let r = collect(&g, &me, &repos);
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
    use serde_json::json;

    const ME: &str = "wehrwolfmann";

    fn note(id: u64, path: &str, commit: &str, at: &str) -> Value {
        json!({"id": id, "user": {"login": CODEX, "type": "Bot"}, "path": path, "line": null,
               "original_line": 10, "in_reply_to_id": null, "created_at": at, "commit_id": commit,
               "html_url": format!("https://github.com/o/r/pull/1#discussion_r{id}"),
               "body": "**<sub><sub>![P2 Badge](https://img.shields.io/badge/P2-yellow?style=flat)</sub></sub>  Normalize names**\n\nFor a valid jar…"})
    }

    fn reply(to: u64, who: &str) -> Value {
        json!({"id": to + 100, "user": {"login": who, "type": "User"}, "path": "src/a.rs",
               "in_reply_to_id": to, "created_at": "2026-12-25T02:00:00Z", "body": "Fixed."})
    }

    fn cmp(date: &str, files: &[&str]) -> Value {
        json!({"commits": [{"sha": "5aedaf3000", "commit": {"committer": {"date": date}}}],
               "files": files.iter().map(|f| json!({"filename": f})).collect::<Vec<_>>()})
    }

    #[test]
    fn answered_and_not_and_maybe_fixed() {
        let comments = vec![
            note(1, "src/a.rs", "old", "2026-12-25T01:49:04Z"),
            note(2, "src/b.rs", "old", "2026-12-25T01:49:04Z"),
            reply(1, ME),
            // Someone else's reply is not ours.
            reply(2, "stranger"),
        ];
        let mut calls = 0;
        let mut compare = |base: &str| {
            calls += 1;
            assert_eq!(base, "old");
            Ok(cmp("2026-12-25T01:57:00Z", &["src/a.rs"]))
        };
        let ns = notes_of("o/r", 1, "t", "head", &comments, ME, &mut compare);
        assert_eq!(calls, 1, "one comparison per commit");
        assert_eq!(ns.len(), 2);
        assert!(ns[0].answered);
        assert!(!ns[1].answered);
        assert_eq!(ns[0].fixed, Fixed::Maybe);
        assert_eq!(ns[0].fixed_note, "5aedaf3 touches the file");
        assert_eq!(
            ns[1].fixed,
            Fixed::No,
            "the newer commit does not touch b.rs"
        );
        assert_eq!(ns[0].priority, Some(2));
        assert_eq!(ns[0].place, "src/a.rs:10");
        assert_eq!(ns[0].title, "Normalize names");
    }

    #[test]
    fn an_older_commit_is_no_fix_and_a_failed_comparison_is_unknown() {
        let comments = vec![note(1, "src/a.rs", "old", "2026-12-25T01:49:04Z")];
        let mut older = |_: &str| Ok(cmp("2026-12-25T01:00:00Z", &["src/a.rs"]));
        let ns = notes_of("o/r", 1, "t", "head", &comments, ME, &mut older);
        assert_eq!(ns[0].fixed, Fixed::No);
        let mut broken = |_: &str| Err("gh api: no answer within 60 s".to_string());
        let ns = notes_of("o/r", 1, "t", "head", &comments, ME, &mut broken);
        assert_eq!(ns[0].fixed, Fixed::Unknown);
        // On the head commit itself: nothing newer, no call.
        let comments = vec![note(1, "src/a.rs", "head", "2026-12-25T01:49:04Z")];
        let mut never = |_: &str| -> Result<Value, String> { panic!("no comparison needed") };
        let ns = notes_of("o/r", 1, "t", "head", &comments, ME, &mut never);
        assert_eq!(ns[0].fixed, Fixed::No);
    }

    #[test]
    fn the_text_sums_up_without_an_answer() {
        let comments = vec![
            note(1, "src/a.rs", "head", "2026-12-25T01:49:04Z"),
            note(2, "src/b.rs", "head", "2026-12-25T01:49:04Z"),
            reply(1, ME),
        ];
        let mut never = |_: &str| -> Result<Value, String> { unreachable!() };
        let notes = notes_of("o/r", 40, "jar-info", "head", &comments, ME, &mut never);
        let r = Report {
            repos: vec!["o/r".into()],
            prs: 1,
            complete: true,
            errors: vec![],
            unanswered: notes.iter().filter(|n| !n.answered).count(),
            notes,
        };
        let t = render_text(&r);
        assert!(t.contains("2 Codex findings, 1 without an answer"), "{t}");
        let w = t.find("Without an answer (1)").unwrap();
        let a = t.find("Answered (1)").unwrap();
        assert!(w < a);
        assert!(t.contains("P2 src/b.rs:10 — Normalize names"), "{t}");
    }
}
