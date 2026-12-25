//! `brighella merge-sanity` — after merges, the traces of a conflict that
//! was resolved badly, in the tracked files of a repository:
//!
//! * conflict markers left behind (`<<<<<<<`, `|||||||`, `>>>>>>>`, and a
//!   `=======` line after an opening marker), in any tracked text file;
//! * a line repeated in a paragraph, or a paragraph or list item repeated in
//!   the file, in `CHANGELOG.md`, `README.md`, `CONTRIBUTING.md` and
//!   `docs/**/*.md` (outside code: fences and indented code blocks, as in CommonMark);
//! * a line or a paragraph repeated in the `//!` header of a Rust file — the
//!   case of 25.12.2026, when a union of both sides left the line about
//!   [`upstream_status`](crate::upstream_status) («requests and bugs in
//!   other projects …, and») a second time in the header of `src/lib.rs`;
//! * a repeated name or a broken alphabet in the `mod` list of `src/lib.rs`
//!   and in the table of `src/commands.rs`.
//!
//! Lines are compared without case, the spaces between words, a list marker
//! and trailing punctuation or a trailing `and`/`or`; short lines (under 20
//! characters) and short paragraphs (under 40) are not compared, so `}` or
//! `---` never count. `--since REV` looks only at the files changed since
//! REV (the working tree against REV). Reading only; exit 1 on a finding.

use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const LINE_MIN: usize = 20;
const PARAGRAPH_MIN: usize = 40;

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub path: String,
    pub line: usize,
    /// conflict-marker, repeated-line, repeated-paragraph, mod-order,
    /// mod-repeat, command-order, command-repeat.
    pub kind: &'static str,
    pub text: String,
}

fn finding(path: &str, line: usize, kind: &'static str, text: String) -> Finding {
    Finding {
        path: path.to_string(),
        line,
        kind,
        text,
    }
}

fn is_doc_markdown(path: &str) -> bool {
    matches!(path, "CHANGELOG.md" | "README.md" | "CONTRIBUTING.md")
        || (path.starts_with("docs/") && path.ends_with(".md"))
}

/// A line as it is compared.
fn norm_line(s: &str) -> String {
    let mut t = s.trim();
    for m in ["- ", "* ", "+ "] {
        if let Some(r) = t.strip_prefix(m) {
            t = r;
        }
    }
    let mut t = t
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    loop {
        let before = t.len();
        t = t.trim_end_matches([',', '.', ';', ':', ' ']).to_string();
        for w in [" and", " or"] {
            if let Some(r) = t.strip_suffix(w) {
                t = r.to_string();
            }
        }
        if t.len() == before {
            return t;
        }
    }
}

fn norm_unit(lines: &[(usize, &str)]) -> String {
    let joined: Vec<&str> = lines.iter().map(|(_, l)| *l).collect();
    joined
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Conflict markers: `<<<<<<<`, `|||||||`, `>>>>>>>` (alone or before a
/// space), and `=======` once an opening marker was seen (alone it is a
/// Markdown heading underline).
pub fn markers(path: &str, text: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut open = false;
    for (i, l) in text.lines().enumerate() {
        let is = |m: &str| {
            l.strip_prefix(m)
                .is_some_and(|r| r.is_empty() || r.starts_with(' '))
        };
        let m = if is("<<<<<<<") {
            open = true;
            true
        } else {
            let close = is(">>>>>>>");
            if close {
                open = false; // a `=======` further down is a heading underline again
            }
            close || is("|||||||") || (open && l.trim_end() == "=======")
        };
        if m {
            out.push(finding(
                path,
                i + 1,
                "conflict-marker",
                l.trim_end().to_string(),
            ));
        }
    }
    out
}

/// Repeats in one block of prose (`lines`: numbers and text): a paragraph or
/// list item repeated anywhere in the block, then a line repeated in its
/// paragraph (`whole_block`: in the whole block, as in a `//!` header).
fn prose(path: &str, lines: &[(usize, &str)], whole_block: bool) -> Vec<Finding> {
    // Paragraphs split on blank lines; list items split further.
    let mut paragraphs: Vec<Vec<(usize, &str)>> = vec![Vec::new()];
    for &(n, l) in lines {
        if l.trim().is_empty() {
            paragraphs.push(Vec::new());
        } else {
            paragraphs.last_mut().unwrap().push((n, l));
        }
    }
    paragraphs.retain(|p| !p.is_empty());
    let mut units: Vec<Vec<(usize, &str)>> = Vec::new();
    for p in &paragraphs {
        let mut cur: Vec<(usize, &str)> = Vec::new();
        for &(n, l) in p {
            let t = l.trim_start();
            let item = t.starts_with("- ") || t.starts_with("* ") || t.starts_with("+ ");
            if item && !cur.is_empty() {
                units.push(std::mem::take(&mut cur));
            }
            cur.push((n, l));
        }
        units.push(cur);
    }
    let mut out = Vec::new();
    let mut reported: Vec<usize> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for u in &units {
        let key = norm_unit(u);
        if key.chars().count() < PARAGRAPH_MIN {
            continue;
        }
        match seen.get(&key) {
            Some(&first) => {
                out.push(finding(
                    path,
                    u[0].0,
                    "repeated-paragraph",
                    format!(
                        "repeats the one at line {first}: {}",
                        crate::gh::short(u[0].1.trim(), 80)
                    ),
                ));
                reported.extend(u.iter().map(|(n, _)| *n));
            }
            None => {
                seen.insert(key, u[0].0);
            }
        }
    }
    let groups: Vec<&[(usize, &str)]> = if whole_block {
        vec![lines]
    } else {
        paragraphs.iter().map(|p| p.as_slice()).collect()
    };
    for g in groups {
        let mut seen: HashMap<String, usize> = HashMap::new();
        for &(n, l) in g {
            let key = norm_line(l);
            if key.chars().count() < LINE_MIN {
                continue;
            }
            match seen.get(&key) {
                Some(&first) if !reported.contains(&n) => out.push(finding(
                    path,
                    n,
                    "repeated-line",
                    format!("repeats line {first}: {}", l.trim()),
                )),
                Some(_) => {}
                None => {
                    seen.insert(key, n);
                }
            }
        }
    }
    out.sort_by_key(|f| f.line);
    out
}

/// The indentation of a line in columns (a tab to the next multiple of 4).
fn indent(l: &str) -> usize {
    let mut col = 0;
    for c in l.chars() {
        match c {
            ' ' => col += 1,
            '\t' => col += 4 - col % 4,
            _ => break,
        }
    }
    col
}

/// A code fence line: its character (`` ` `` or `~`) and length (3 or more).
/// Outside a list it is indented 3 columns at most (CommonMark: 4 make it
/// indented code); in a list it follows the item's own indentation.
fn fence_of(l: &str, in_list: bool) -> Option<(char, usize)> {
    if !in_list && indent(l) > 3 {
        return None;
    }
    let t = l.trim_start();
    let c = t.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let n = t.chars().take_while(|x| *x == c).count();
    (n >= 3).then_some((c, n))
}

/// A list item's start: `- `, `* `, `+ `, `1. `, `1) `.
fn is_list_item(t: &str) -> bool {
    if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("+ ") {
        return true;
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && (t[digits..].starts_with(". ") || t[digits..].starts_with(") "))
}

/// The prose of a Markdown file outside its code: fences (``` and ~~~,
/// closed by their own character at least as long, with nothing after it)
/// and indented code blocks (4 columns or more after a blank line, outside
/// a list).
pub fn markdown(path: &str, text: &str) -> Vec<Finding> {
    let mut lines = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let (mut in_list, mut prev_blank, mut in_code) = (false, true, false);
    for (i, l) in text.lines().enumerate() {
        let blank = l.trim().is_empty();
        if let Some((open, len)) = fence {
            if let Some((c, n)) = fence_of(l, in_list) {
                if c == open && n >= len && l.trim()[n..].is_empty() {
                    fence = None;
                }
            }
            lines.push((i + 1, ""));
            continue;
        }
        if let Some(f) = fence_of(l, in_list) {
            fence = Some(f);
            (prev_blank, in_code) = (false, false);
            lines.push((i + 1, ""));
            continue;
        }
        if !blank && !in_list && indent(l) >= 4 && (prev_blank || in_code) {
            (prev_blank, in_code) = (false, true);
            lines.push((i + 1, ""));
            continue;
        }
        if !blank {
            in_code = false;
            if indent(l) <= 3 && is_list_item(l.trim_start()) {
                in_list = true;
            } else if indent(l) == 0 {
                in_list = false;
            }
        }
        prev_blank = blank;
        // A heading is a separator: two sections may have the same one.
        let heading = l.trim_start().starts_with('#');
        lines.push((i + 1, if blank || heading { "" } else { l }));
    }
    prose(path, &lines, false)
}

/// Every `//!` block of a Rust file, each as one block of prose.
pub fn rust_headers(path: &str, text: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut block: Vec<(usize, &str)> = Vec::new();
    let all: Vec<&str> = text.lines().collect();
    for (i, l) in all.iter().enumerate() {
        let doc = l.trim_start().strip_prefix("//!");
        if let Some(d) = doc {
            block.push((i + 1, d));
        }
        if (doc.is_none() || i + 1 == all.len()) && !block.is_empty() {
            out.extend(prose(path, &block, true));
            block.clear();
        }
    }
    out
}

/// Names in order, each with its line and its group: repeats anywhere, and
/// breaks of the alphabet within a group.
fn sorted_names(
    path: &str,
    names: &[(usize, usize, String)],
    repeat: &'static str,
    order: &'static str,
) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for (i, (n, group, name)) in names.iter().enumerate() {
        if let Some(first) = seen.get(name.as_str()) {
            out.push(finding(
                path,
                *n,
                repeat,
                format!("{name} again (first at line {first})"),
            ));
            continue;
        }
        seen.insert(name, *n);
        if let Some((_, g, prev)) = i.checked_sub(1).map(|j| &names[j]) {
            if g == group && prev > name {
                out.push(finding(path, *n, order, format!("{name} after {prev}")));
            }
        }
    }
    out
}

/// The `mod` list of `src/lib.rs` (top-level `mod NAME;` lines). A blank
/// line or a comment starts a new group (a list of its own, such as the
/// modules behind a feature); attributes such as `#[cfg(test)]` do not.
pub fn mod_list(path: &str, text: &str) -> Vec<Finding> {
    let mut names = Vec::new();
    let mut group = 0;
    for (i, l) in text.lines().enumerate() {
        let t = l.trim();
        if t.is_empty() || t.starts_with("//") {
            group += 1;
            continue;
        }
        let Some(r) = l
            .strip_prefix("pub mod ")
            .or_else(|| l.strip_prefix("pub(crate) mod "))
            .or_else(|| l.strip_prefix("mod "))
        else {
            continue;
        };
        if let Some(name) = r.strip_suffix(';') {
            if name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                names.push((i + 1, group, name.to_string()));
            }
        }
    }
    sorted_names(path, &names, "mod-repeat", "mod-order")
}

/// The names of the table in `src/commands.rs` (`Command { name: "…"`).
pub fn command_table(path: &str, text: &str) -> Vec<Finding> {
    let names: Vec<(usize, usize, String)> = text
        .lines()
        .enumerate()
        .filter_map(|(i, l)| {
            let r = l.trim_start().strip_prefix("Command { name: \"")?;
            Some((i + 1, 0, r[..r.find('"')?].to_string()))
        })
        .collect();
    sorted_names(path, &names, "command-repeat", "command-order")
}

/// Every check that applies to one file (`path` relative to the repository).
pub fn check_file(path: &str, text: &str) -> Vec<Finding> {
    let mut out = markers(path, text);
    if is_doc_markdown(path) {
        out.extend(markdown(path, text));
    }
    if path.ends_with(".rs") {
        out.extend(rust_headers(path, text));
    }
    match path {
        "src/lib.rs" => out.extend(mod_list(path, text)),
        "src/commands.rs" => out.extend(command_table(path, text)),
        _ => {}
    }
    out
}

// ---------------------------------------------------------------- the repository

fn git(dir: &Path, args: &[&str]) -> Result<Vec<String>, String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if !o.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

#[derive(Serialize, Debug, Default)]
pub struct Report {
    pub repo: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    pub files: usize,
    pub findings: Vec<Finding>,
}

/// The tracked files of `dir` (only those changed since `since`, if given),
/// checked one by one; binary files are skipped.
pub fn run(dir: &Path, since: Option<&str>) -> Result<Report, String> {
    let mut files = git(dir, &["ls-files"])?;
    if let Some(rev) = since {
        let changed = git(dir, &["diff", "--name-only", rev, "--"])?;
        files.retain(|f| changed.contains(f));
    }
    let mut r = Report {
        repo: dir.display().to_string(),
        since: since.map(str::to_string),
        ..Report::default()
    };
    for f in &files {
        let Ok(bytes) = std::fs::read(dir.join(f)) else {
            continue; // deleted in the working tree
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        if text.contains('\0') {
            continue;
        }
        r.files += 1;
        r.findings.extend(check_file(f, &text));
    }
    Ok(r)
}

pub fn render_text(r: &Report) -> String {
    let mut o = String::new();
    for f in &r.findings {
        o.push_str(&format!("{}:{}: {}: {}\n", f.path, f.line, f.kind, f.text));
    }
    let since = r
        .since
        .as_ref()
        .map(|s| format!(" changed since {s}"))
        .unwrap_or_default();
    o.push_str(&format!(
        "merge-sanity: {} files{since} checked, {} findings\n",
        r.files,
        r.findings.len()
    ));
    o
}

const USAGE: &str = "usage: brighella merge-sanity [--repo DIR] [--since REV] [--json]";

pub fn main(args: &[String]) -> i32 {
    let mut dir = PathBuf::from(".");
    let mut since = None;
    let mut json = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repo" | "--since" => {
                let Some(v) = it.next() else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                if a == "--repo" {
                    dir = PathBuf::from(v);
                } else {
                    since = Some(v.clone());
                }
            }
            "--json" => json = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("brighella merge-sanity: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    let r = match run(&dir, since.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("brighella merge-sanity: {e}");
            return 2;
        }
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
    } else {
        print!("{}", render_text(&r));
    }
    i32::from(!r.findings.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(f: &[Finding]) -> Vec<(usize, &'static str)> {
        f.iter().map(|f| (f.line, f.kind)).collect()
    }

    /// The header of `src/lib.rs` as the merge of 25.12.2026 left it.
    fn header_of_25_12(spoiled: bool) -> String {
        let mut l = vec![
            "//! Besides the accessibility tree, the robot records and replays",
            "//! playthroughs of games (`<robot> playthrough …`, [`playthrough`]).",
            "//! Apart from all that, `<robot> upstream-status` sums up our pull",
            "//! requests and bugs in other projects ([`upstream_status`]).",
            "//! `<robot> jar-info` finds and identifies our J2ME jars ([`jar_info`]).",
            "//! `brighella land` readies and merges a stack of our own pull requests",
            "//! ([`land`]).",
        ];
        if spoiled {
            l.push("//! requests and bugs in other projects ([`upstream_status`]), and");
        }
        l.extend([
            "//! `<robot> upstream-dupes` looks for look-alikes of an issue or a pull",
            "//! request we are about to file there ([`upstream_dupes`]).",
            "",
            "pub mod agents;",
        ]);
        l.join("\n") + "\n"
    }

    #[test]
    fn the_merge_of_25_12_is_caught() {
        assert!(check_file("src/lib.rs", &header_of_25_12(false)).is_empty());
        let f = check_file("src/lib.rs", &header_of_25_12(true));
        assert_eq!(kinds(&f), [(8, "repeated-line")]);
        assert!(f[0].text.starts_with("repeats line 4: "), "{:?}", f[0]);
    }

    #[test]
    fn our_own_lib_and_table_are_clean_and_spoiled_they_are_not() {
        let lib = include_str!("lib.rs");
        assert_eq!(check_file("src/lib.rs", lib), [], "src/lib.rs");
        let table = include_str!("commands.rs");
        assert_eq!(check_file("src/commands.rs", table), [], "src/commands.rs");

        // A doc line of the header again, three lines further down.
        let lines: Vec<&str> = lib.lines().collect();
        let i = lines
            .iter()
            .position(|l| l.starts_with("//! The crate is"))
            .unwrap();
        let mut spoiled = lines.clone();
        spoiled.insert(i + 3, lines[i]);
        let f = check_file("src/lib.rs", &spoiled.join("\n"));
        assert_eq!(kinds(&f), [(i + 4, "repeated-line")]);

        // Two mods swapped, one repeated.
        let a = lines.iter().position(|l| *l == "pub mod agents;").unwrap();
        let mut swapped = lines.clone();
        swapped.swap(a, a + 1);
        let f = check_file("src/lib.rs", &swapped.join("\n"));
        assert_eq!(kinds(&f), [(a + 2, "mod-order")]);
        let mut twice = lines.clone();
        twice.insert(a + 1, "pub mod agents;");
        let f = check_file("src/lib.rs", &twice.join("\n"));
        assert_eq!(kinds(&f), [(a + 2, "mod-repeat")]);

        // A command line twice, as a union of both sides leaves it.
        let t: Vec<&str> = table.lines().collect();
        let c = t
            .iter()
            .position(|l| l.contains("Command { name: \"agents\""))
            .unwrap();
        let mut twice = t.clone();
        twice.insert(c + 1, t[c]);
        let f = check_file("src/commands.rs", &twice.join("\n"));
        assert_eq!(kinds(&f), [(c + 2, "command-repeat")]);
    }

    #[test]
    fn conflict_markers_anywhere() {
        let (o, m, c) = ("<".repeat(7), "=".repeat(7), ">".repeat(7));
        let text = format!("a\n{o} HEAD\nours\n{m}\ntheirs\n{c} topic\nb\n");
        let f = check_file("src/x.c", &text);
        assert_eq!(
            kinds(&f),
            [
                (2, "conflict-marker"),
                (4, "conflict-marker"),
                (6, "conflict-marker")
            ]
        );
        // A heading underline is no marker; a marker word inside a line is not either.
        let ok = format!("Title\n{m}\n\nsee `{o}` in docs\n");
        assert!(check_file("docs/a.md", &ok).is_empty());
        let diff3 = format!("{}\n", "|".repeat(7));
        assert_eq!(kinds(&check_file("x", &diff3)), [(1, "conflict-marker")]);
    }

    #[test]
    fn a_heading_after_a_closed_conflict_is_no_marker() {
        let (o, m, c) = ("<".repeat(7), "=".repeat(7), ">".repeat(7));
        let text = format!("{o} HEAD\na\n{c} topic\n\nTitle\n{m}\n");
        assert_eq!(
            kinds(&check_file("docs/a.md", &text)),
            [(1, "conflict-marker"), (3, "conflict-marker")]
        );
    }
    #[test]
    fn markdown_repeats_lines_paragraphs_and_items() {
        let line = "Codex review notes on the stack are answered before merging";
        let text = format!("# Changelog\n\n{line}\n{line}\n\nshort\nshort\n");
        let f = check_file("CHANGELOG.md", &text);
        assert_eq!(kinds(&f), [(4, "repeated-line")]);

        let item = "- `inbox`: what people wait for from us in our repositories,\n  over all time.";
        let text = format!(
            "## Unreleased\n\n{item}\n- `land`: a stack of our own pull requests.\n{item}\n"
        );
        let f = check_file("CHANGELOG.md", &text);
        assert_eq!(kinds(&f), [(6, "repeated-paragraph")]);
        assert!(
            f[0].text.starts_with("repeats the one at line 3"),
            "{:?}",
            f[0]
        );

        let para = "The robot reads every open issue and pull request page by page.";
        let text = format!("{para}\n\nMiddle.\n\n{para}\n");
        assert_eq!(
            kinds(&check_file("docs/inbox.md", &text)),
            [(5, "repeated-paragraph")]
        );
        // The same file under another name is not ours to judge.
        assert!(check_file("notes.md", &text).is_empty());
        // Code fences are left alone.
        let fenced = format!("```\n{line}\n{line}\n```\n");
        assert!(check_file("docs/a.md", &fenced).is_empty());
        // Tilde fences too, and a fence closes only with its own kind, as long.
        let tilde = format!("~~~ sh\n{line}\n{line}\n~~~\n");
        assert!(check_file("docs/a.md", &tilde).is_empty());
        let mixed = format!("````\n{line}\n```\n~~~\n{line}\n````\n\n{line}\n{line}\n");
        assert_eq!(
            kinds(&check_file("docs/a.md", &mixed)),
            [(9, "repeated-line")]
        );
        // CommonMark: a fence indented 4 spaces or more (outside a list) is
        // indented code, not a fence, so the lines between are prose.
        let deep = format!("Intro.\n\n    ```\n\n{line}\n{line}\n\n    ```\n");
        assert_eq!(
            kinds(&check_file("docs/a.md", &deep)),
            [(6, "repeated-line")]
        );
        // An indented code block (after a blank line, outside a list) is code.
        let code = format!("Intro.\n\n    {line}\n    {line}\n\nAfter.\n");
        assert!(check_file("docs/a.md", &code).is_empty());
        let tab = format!("Intro.\n\n\t{line}\n\t{line}\n");
        assert!(check_file("docs/a.md", &tab).is_empty());
        // In a list, an indented paragraph is the item's text, and a fence
        // nested under it still is a fence.
        let item = format!("- item\n\n    {line}\n    {line}\n");
        assert_eq!(
            kinds(&check_file("docs/a.md", &item)),
            [(4, "repeated-line")]
        );
        let nested = format!("- a\n  - b\n\n      ```\n      {line}\n      {line}\n      ```\n");
        assert!(check_file("docs/a.md", &nested).is_empty());
        // Two sections with the same heading (notes of two days) are no repeat.
        let h = "### Checked (2026-06-11, the daemon 0.1.8 alive, Razer Vortex renders)";
        let text = format!("{h}\n\n- one\n\n{h}\n\n- two\n");
        assert!(check_file("docs/notes.md", &text).is_empty());
    }

    #[test]
    fn mod_groups_keep_their_own_alphabet() {
        // Arlecchino: the GUI modules after a comment are a list of their own.
        let lib = "pub mod twin;\npub mod util;\n\n// GUI frontend.\n#[cfg(feature = \"gui\")]\npub mod gui;\npub mod launcher;\n";
        assert!(check_file("src/lib.rs", lib).is_empty());
        // Within a group, an attribute does not break it; a repeat counts anywhere.
        let bad = "pub mod b;\n#[cfg(test)]\nmod a;\n\npub mod b;\n";
        assert_eq!(
            kinds(&check_file("src/lib.rs", bad)),
            [(3, "mod-order"), (5, "mod-repeat")]
        );
    }

    #[test]
    fn lines_compare_without_case_spaces_and_trailing_words() {
        assert_eq!(
            norm_line("//! Requests and bugs  in other projects ([`x`]), and"),
            norm_line("//! requests and bugs in other projects ([`x`]).")
        );
        assert_eq!(norm_line("- An item."), "an item");
    }

    #[test]
    fn a_repository_whole_and_since_a_revision() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/merge-sanity-tests")
            .join(format!("repo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let sh = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        sh(&["init", "-q"]);
        let marker = format!("{} theirs\n", ">".repeat(7));
        std::fs::write(dir.join("old.txt"), &marker).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub mod a;\npub mod b;\n").unwrap();
        std::fs::write(dir.join("untracked.txt"), &marker).unwrap();
        sh(&["add", "old.txt", "src/lib.rs"]);
        sh(&["commit", "-q", "-m", "one"]);
        std::fs::write(dir.join("src/lib.rs"), "pub mod b;\npub mod a;\n").unwrap();
        sh(&["commit", "-q", "-am", "two"]);

        let r = run(&dir, None).unwrap();
        assert_eq!(r.files, 2, "untracked files are not looked at");
        let k: Vec<(&str, &str)> = r
            .findings
            .iter()
            .map(|f| (f.path.as_str(), f.kind))
            .collect();
        assert_eq!(
            k,
            [("old.txt", "conflict-marker"), ("src/lib.rs", "mod-order")]
        );

        let r = run(&dir, Some("HEAD~1")).unwrap();
        assert_eq!(r.files, 1);
        assert_eq!(r.findings.len(), 1);
        assert_eq!(r.findings[0].path, "src/lib.rs");
        let t = render_text(&r);
        assert!(
            t.ends_with("merge-sanity: 1 files changed since HEAD~1 checked, 1 findings\n"),
            "{t}"
        );
        assert!(run(&dir, Some("no-such-rev")).is_err());
    }
}
