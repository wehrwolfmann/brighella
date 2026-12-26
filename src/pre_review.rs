//! `brighella pre-review` — the mistakes Codex used to find in our pull
//! requests, looked for in a branch's changes before the pull request is
//! opened: only the added lines of Rust files (`git diff` against the
//! merge base with `--base`, origin/main by default), each with its file
//! around it. A finding names the file:line, the kind, why, and where Codex
//! found one like it. `// pre-review: allow KIND — reason` on the line or
//! right above it silences a kind there on purpose.
//!
//! `--replay PR…` holds the rules to Codex's past: for every Codex review
//! comment of those pull requests it runs the rules on the diff Codex saw
//! (the comment's commit against the PR's base) and tells which notes the
//! rules would have caught and what they found that Codex did not.
//!
//! Reading only (`--replay` fetches the commits it lacks).

pub mod lex;
pub mod more;
pub mod more2;
pub mod rules;

use crate::gh::{codex_title, Gh, CODEX};
use rules::{check_line, Finding, Source, KINDS};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

const USAGE: &str =
    "usage: brighella pre-review [--repo DIR] [--base REV] [--head REV] [--json]\n       \
brighella pre-review --replay [--repo DIR] [--gh-repo OWNER/REPO] [--gh PATH] [--json] PR|FROM-TO…";

/// Added lines per file (1-based), from `git diff -U0`. A file header that
/// cannot be read is an error, never a file skipped: a skipped file would
/// pass for a clean one.
pub fn added_lines(diff: &str) -> Result<BTreeMap<String, BTreeSet<usize>>, String> {
    let mut out: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut file: Option<String> = None;
    let mut next = 0usize;
    // lines still to come in the current hunk (old side, new side): while
    // either is above zero every line is content, whatever it looks like
    let (mut old_left, mut new_left) = (0usize, 0usize);
    let mut prev = "";
    for l in diff.lines() {
        if old_left > 0 || new_left > 0 {
            match l.as_bytes().first() {
                Some(b'+') if new_left > 0 => {
                    if let Some(f) = &file {
                        out.entry(f.clone()).or_default().insert(next);
                    }
                    next += 1;
                    new_left -= 1;
                }
                Some(b'-') if old_left > 0 => old_left -= 1,
                Some(b' ') if old_left > 0 && new_left > 0 => {
                    next += 1;
                    old_left -= 1;
                    new_left -= 1;
                }
                // `\ No newline at end of file`
                Some(b'\\') => {}
                _ => {
                    return Err(format!(
                        "git diff: a line that does not fit its hunk: {l:?}"
                    ))
                }
            }
            prev = l;
            continue;
        }
        if let Some(p) = l.strip_prefix("+++ ") {
            if !prev.starts_with("--- ") {
                return Err(format!("git diff: `+++` without `---` before it: {l:?}"));
            }
            file = if p == "/dev/null" {
                None
            } else {
                let name = if p.starts_with('"') {
                    unquote_c(p)
                        .ok_or_else(|| format!("git diff: cannot read the file name in {l:?}"))?
                } else {
                    p.to_string()
                };
                Some(
                    name.strip_prefix("b/")
                        .ok_or_else(|| format!("git diff: a file name without b/ in {l:?}"))?
                        .to_string(),
                )
            };
        } else if let Some(h) = l.strip_prefix("@@ ") {
            // @@ -a,b +c,d @@ (a count left out is 1)
            let range = |sign: char| -> Option<(usize, usize)> {
                let w = h.split_whitespace().find_map(|w| w.strip_prefix(sign))?;
                let mut it = w.split(',');
                let start = it.next()?.parse().ok()?;
                let count = match it.next() {
                    Some(c) => c.parse().ok()?,
                    None => 1,
                };
                Some((start, count))
            };
            let bad = || format!("git diff: cannot read the hunk header {l:?}");
            let (_, old) = range('-').ok_or_else(bad)?;
            let (start, new) = range('+').ok_or_else(bad)?;
            next = start;
            old_left = old;
            new_left = new;
        } else if l.starts_with('+') {
            return Err(format!("git diff: an added line outside a hunk: {l:?}"));
        }
        prev = l;
    }
    if old_left > 0 || new_left > 0 {
        return Err("git diff: the last hunk is cut short".into());
    }
    Ok(out)
}

/// A name git wrote in C quotes (`"b/src/\303\274ber.rs"`): escapes and
/// octal bytes decoded, the bytes read as UTF-8.
pub fn unquote_c(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let b = inner.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let c = *b.get(i + 1)?;
        i += 2;
        out.push(match c {
            b'\\' => b'\\',
            b'"' => b'"',
            b'n' => b'\n',
            b't' => b'\t',
            b'r' => b'\r',
            b'a' => 7,
            b'b' => 8,
            b'f' => 12,
            b'v' => 11,
            b'0'..=b'3' => {
                let d = b.get(i - 1..i + 2)?;
                if !d.iter().all(|x| (b'0'..=b'7').contains(x)) {
                    return None;
                }
                i += 2;
                (d[0] - b'0') * 64 + (d[1] - b'0') * 8 + (d[2] - b'0')
            }
            _ => return None,
        });
    }
    String::from_utf8(out).ok()
}

/// The findings for the added lines of one file.
pub fn review_file(path: &str, text: &str, lines: &BTreeSet<usize>) -> Vec<Finding> {
    if !path.ends_with(".rs") {
        return Vec::new();
    }
    let src = Source::new(path, text);
    lines
        .iter()
        .filter(|&&l| l >= 1)
        .flat_map(|&l| check_line(&src, l - 1))
        .collect()
}

/// Where the files come from: the working tree, or a commit.
pub enum Tree<'a> {
    Work(&'a Path),
    Commit(&'a Path, &'a str),
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

fn read(tree: &Tree, path: &str) -> Result<String, String> {
    match tree {
        Tree::Work(repo) => {
            std::fs::read_to_string(repo.join(path)).map_err(|e| format!("{path}: {e}"))
        }
        Tree::Commit(repo, rev) => git(repo, &["show", &format!("{rev}:{path}")]),
    }
}

#[derive(Serialize, Debug, Default)]
pub struct Report {
    pub base: String,
    pub head: String,
    pub files: usize,
    pub findings: Vec<Finding>,
    pub errors: Vec<String>,
}

/// The findings of the changes from `base` (its merge base with the head)
/// to `head` (a commit), or to the working tree with untracked files.
pub fn review(repo: &Path, base: &str, head: Option<&str>) -> Report {
    let mut r = Report {
        base: base.to_string(),
        head: head.unwrap_or("working tree").to_string(),
        ..Report::default()
    };
    let mb = match git(repo, &["merge-base", base, head.unwrap_or("HEAD")]) {
        Ok(s) => s.trim().to_string(),
        Err(e) => {
            r.errors.push(e);
            return r;
        }
    };
    let mut args = vec![
        "-c",
        "core.quotePath=false",
        "diff",
        "-U0",
        "--no-color",
        "--no-ext-diff",
        mb.as_str(),
    ];
    if let Some(h) = head {
        args.push(h);
    }
    let diff = match git(repo, &args) {
        Ok(d) => d,
        Err(e) => {
            r.errors.push(e);
            return r;
        }
    };
    let mut files = match added_lines(&diff) {
        Ok(f) => f,
        Err(e) => {
            r.errors.push(e);
            return r;
        }
    };
    if head.is_none() {
        match git(repo, &["ls-files", "-z", "--others", "--exclude-standard"]) {
            Ok(list) => {
                for p in list.split('\0').filter(|p| p.ends_with(".rs")) {
                    match std::fs::read_to_string(repo.join(p)) {
                        Ok(t) => {
                            files.insert(p.to_string(), (1..=t.lines().count()).collect());
                        }
                        Err(e) => r.errors.push(format!("{p}: {e}")),
                    }
                }
            }
            Err(e) => r.errors.push(e),
        }
    }
    let tree = match head {
        Some(h) => Tree::Commit(repo, h),
        None => Tree::Work(repo),
    };
    for (path, lines) in &files {
        if !path.ends_with(".rs") {
            continue;
        }
        r.files += 1;
        match read(&tree, path) {
            Ok(text) => r.findings.extend(review_file(path, &text, lines)),
            Err(e) => r.errors.push(e),
        }
    }
    r
}

pub fn render(r: &Report) -> String {
    let mut o = format!(
        "pre-review ({} … {}): {} Rust files changed, {} findings\n",
        r.base,
        r.head,
        r.files,
        r.findings.len()
    );
    for e in &r.errors {
        o.push_str(&format!("  ! {e}\n"));
    }
    for f in &r.findings {
        o.push_str(&format!(
            "{}:{}  [{}] {}\n    {}\n    before: {}\n",
            f.file, f.line, f.kind, f.why, f.text, f.example
        ));
    }
    if !r.findings.is_empty() {
        o.push_str(
            "Fix it, or silence one on purpose: `// pre-review: allow KIND — reason` on the line or above it.\n",
        );
    }
    o
}

/// One Codex note of a past pull request and what the rules said near it.
#[derive(Serialize, Debug, Clone)]
pub struct Past {
    pub pr: u64,
    pub commit: String,
    pub file: String,
    pub line: usize,
    pub start: usize,
    pub title: String,
    /// The kinds of the findings that caught it (none: missed).
    pub caught_by: Vec<String>,
}

#[derive(Serialize, Debug, Default)]
pub struct Replay {
    pub notes: Vec<Past>,
    pub caught: usize,
    /// Findings with no Codex note near them, one per (PR, file, kind, text).
    pub unmatched: Vec<(u64, Finding)>,
    pub errors: Vec<String>,
}

/// Whether a finding is "at" a note: the same file, and its line within 5
/// of the note's lines or in the same function.
pub fn near(src: Option<&Source>, f: &Finding, file: &str, start: usize, line: usize) -> bool {
    if f.file != file {
        return false;
    }
    if f.line + 5 >= start && f.line <= line + 5 {
        return true;
    }
    let Some(s) = src else { return false };
    // a real function, even one that is the whole file; no function: no match
    let Some(span) = s.fn_span(line.saturating_sub(1)) else {
        return false;
    };
    s.fn_span(f.line.saturating_sub(1)) == Some(span)
}

fn ensure_commit(repo: &Path, sha: &str) -> Result<(), String> {
    if git(repo, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_ok() {
        return Ok(());
    }
    git(repo, &["fetch", "-q", "origin", sha]).map(|_| ())
}

/// Replays Codex's notes on `prs` of `gh_repo` against the rules.
pub fn replay(g: &Gh, repo: &Path, gh_repo: &str, prs: &[u64]) -> Replay {
    let mut out = Replay::default();
    let mut seen_fp = BTreeSet::new();
    for &n in prs {
        let pr = match g.api(&format!("repos/{gh_repo}/pulls/{n}")) {
            Ok(v) => v,
            Err(e) => {
                out.errors.push(format!("#{n}: {e}"));
                continue;
            }
        };
        let base_sha = pr["base"]["sha"].as_str().unwrap_or("").to_string();
        let comments = match g.api_pages(&format!("repos/{gh_repo}/pulls/{n}/comments"), 100, 30) {
            Ok(c) => c,
            Err(cut) => {
                out.errors
                    .push(format!("#{n} comments INCOMPLETE: {}", cut.error));
                cut.got
            }
        };
        let notes: Vec<Past> = comments
            .iter()
            .filter(|c| c["user"]["login"].as_str() == Some(CODEX) && c["in_reply_to_id"].is_null())
            .map(|c| {
                let line = c["original_line"]
                    .as_u64()
                    .or_else(|| c["line"].as_u64())
                    .unwrap_or(0) as usize;
                Past {
                    pr: n,
                    commit: c["original_commit_id"].as_str().unwrap_or("").to_string(),
                    file: c["path"].as_str().unwrap_or("").to_string(),
                    line,
                    start: c["original_start_line"]
                        .as_u64()
                        .map(|x| x as usize)
                        .unwrap_or(line),
                    title: codex_title(c["body"].as_str().unwrap_or("")),
                    caught_by: Vec::new(),
                }
            })
            .collect();
        let commits: BTreeSet<String> = notes.iter().map(|p| p.commit.clone()).collect();
        let mut done: Vec<Past> = Vec::new();
        for c in &commits {
            if let Err(e) = ensure_commit(repo, c).and_then(|_| ensure_commit(repo, &base_sha)) {
                out.errors.push(format!("#{n} {c}: {e}"));
                done.extend(notes.iter().filter(|p| &p.commit == c).cloned());
                continue;
            }
            let r = review(repo, &base_sha, Some(c));
            out.errors
                .extend(r.errors.iter().map(|e| format!("#{n}: {e}")));
            let mut srcs: BTreeMap<String, Source> = BTreeMap::new();
            for p in notes.iter().filter(|p| &p.commit == c) {
                if !srcs.contains_key(&p.file) {
                    if let Ok(t) = read(&Tree::Commit(repo, c), &p.file) {
                        srcs.insert(p.file.clone(), Source::new(&p.file, &t));
                    }
                }
            }
            for p in notes.iter().filter(|p| &p.commit == c) {
                let mut p = p.clone();
                let s = srcs.get(&p.file);
                let mut ks: Vec<String> = r
                    .findings
                    .iter()
                    .filter(|f| near(s, f, &p.file, p.start, p.line))
                    .map(|f| f.kind.to_string())
                    .collect();
                ks.dedup();
                p.caught_by = ks;
                done.push(p);
            }
            for f in &r.findings {
                let hit = notes
                    .iter()
                    .filter(|p| &p.commit == c)
                    .any(|p| near(srcs.get(&p.file), f, &p.file, p.start, p.line));
                if !hit && seen_fp.insert((n, f.file.clone(), f.kind, f.text.clone())) {
                    out.unmatched.push((n, f.clone()));
                }
            }
        }
        out.notes.extend(done);
    }
    out.caught = out.notes.iter().filter(|p| !p.caught_by.is_empty()).count();
    out
}

pub fn render_replay(r: &Replay) -> String {
    let mut o = format!(
        "pre-review --replay: would have caught {} of {} Codex notes; {} findings with no Codex note near them\n",
        r.caught,
        r.notes.len(),
        r.unmatched.len()
    );
    for e in &r.errors {
        o.push_str(&format!("  ! {e}\n"));
    }
    o.push_str("Codex notes:\n");
    for p in &r.notes {
        let by = if p.caught_by.is_empty() {
            "missed".to_string()
        } else {
            format!("caught [{}]", p.caught_by.join(", "))
        };
        o.push_str(&format!(
            "  #{} {}:{}  {by} — {}\n",
            p.pr, p.file, p.line, p.title
        ));
    }
    let mut per: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, f) in &r.unmatched {
        *per.entry(f.kind).or_default() += 1;
    }
    o.push_str("Findings without a Codex note, by kind:");
    for k in KINDS {
        if let Some(c) = per.get(k.id) {
            o.push_str(&format!(" {}={c}", k.id));
        }
    }
    o.push('\n');
    for (n, f) in &r.unmatched {
        o.push_str(&format!(
            "  #{n} {}:{} [{}] {}\n",
            f.file,
            f.line,
            f.kind,
            crate::gh::short(&f.text, 90)
        ));
    }
    o
}

fn parse_prs(v: &str) -> Option<Vec<u64>> {
    match v.split_once('-') {
        Some((a, b)) => {
            let (a, b): (u64, u64) = (a.parse().ok()?, b.parse().ok()?);
            (a <= b).then(|| (a..=b).collect())
        }
        None => v.parse().ok().map(|n| vec![n]),
    }
}

pub fn main(args: &[String]) -> i32 {
    let mut repo = PathBuf::from(".");
    let mut base = "origin/main".to_string();
    let mut head: Option<String> = None;
    let mut json = false;
    let mut replay_mode = false;
    let mut gh_repo = "wehrwolfmann/brighella".to_string();
    let mut gh_prog = "gh".to_string();
    let mut prs = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repo" | "--base" | "--head" | "--gh-repo" | "--gh" => {
                let Some(v) = it.next() else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                match a.as_str() {
                    "--repo" => repo = PathBuf::from(v),
                    "--base" => base = v.clone(),
                    "--head" => head = Some(v.clone()),
                    "--gh-repo" => gh_repo = v.clone(),
                    _ => gh_prog = v.clone(),
                }
            }
            "--json" => json = true,
            "--replay" => replay_mode = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other if replay_mode => match parse_prs(other) {
                Some(v) => prs.extend(v),
                None => {
                    eprintln!("brighella pre-review: {other}: not a PR number or FROM-TO\n{USAGE}");
                    return 2;
                }
            },
            other => {
                eprintln!("brighella pre-review: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    let repo = std::path::absolute(&repo).unwrap_or(repo);
    if replay_mode {
        if prs.is_empty() {
            eprintln!("{USAGE}");
            return 2;
        }
        let r = replay(&Gh::new(&gh_prog), &repo, &gh_repo, &prs);
        if json {
            println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
        } else {
            print!("{}", render_replay(&r));
        }
        return if r.errors.is_empty() { 0 } else { 1 };
    }
    let r = review(&repo, &base, head.as_deref());
    if json {
        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
    } else {
        print!("{}", render(&r));
    }
    if !r.errors.is_empty() {
        2
    } else if r.findings.is_empty() {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests;
