//! Conflicts where both sides only added lines, resolved by keeping both.
//!
//! The text comes with diff3 conflict markers (`merge.conflictStyle=diff3`,
//! so every hunk shows its base). A hunk is resolvable only when its base is
//! empty — both sides inserted lines at the same place, neither changed an
//! existing one — and, per file, the added lines are of the kind that file
//! keeps as a list:
//!
//! - `CHANGELOG.md`, `docs/*.md`: any lines; the base branch's first, then
//!   the PR's;
//! - `src/lib.rs`: `pub mod NAME;` lines only; the run of `pub mod` lines
//!   the hunk lands in is then sorted by name, without repeats;
//! - `src/commands.rs`: rows of the subcommand table
//!   (`    Command { name: "…", … },`) only; the run of rows is then sorted
//!   by name, without repeats. Two different rows with one name stop.
//!
//! Anything else — another file, a hunk with a base, a line of another kind,
//! markers that do not parse — is an error: a conflict for a person.

use std::collections::BTreeMap;

/// How a file's added lines are united.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Any added lines, both sides kept (CHANGELOG.md, docs/*.md).
    Lines,
    /// `pub mod NAME;` lines of `src/lib.rs`.
    Mods,
    /// Rows of the subcommand table in `src/commands.rs`.
    Commands,
}

/// The kind of a path, if its conflicts may be resolved at all.
pub fn kind_of(path: &str) -> Option<Kind> {
    match path {
        super::CHANGELOG => Some(Kind::Lines),
        "src/lib.rs" => Some(Kind::Mods),
        "src/commands.rs" => Some(Kind::Commands),
        p if p.starts_with("docs/") && p.ends_with(".md") => Some(Kind::Lines),
        _ => None,
    }
}

/// The name a line is sorted by, if it is a line of the kind's list.
fn key(kind: Kind, line: &str) -> Option<String> {
    let l = line.trim_end_matches(['\n', '\r']);
    match kind {
        Kind::Lines => None,
        Kind::Mods => {
            let name = l.strip_prefix("pub mod ")?.strip_suffix(';')?;
            (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                .then(|| name.to_string())
        }
        Kind::Commands => {
            let rest = l.trim_start().strip_prefix("Command { name: \"")?;
            if !l.trim_end().ends_with("},") {
                return None;
            }
            let end = rest.find('"')?;
            Some(rest[..end].to_string())
        }
    }
}

fn with_newline(l: &str) -> String {
    if l.ends_with('\n') {
        l.to_string()
    } else {
        format!("{l}\n")
    }
}

/// Resolves every conflict hunk of `text` (the file `path`, with diff3
/// markers) by keeping both sides; `Err` tells why it may not.
pub fn resolve(path: &str, text: &str) -> Result<String, String> {
    let kind =
        kind_of(path).ok_or_else(|| "not a file whose added lines may be united".to_string())?;
    #[derive(PartialEq)]
    enum At {
        Out,
        Ours,
        Base,
        Theirs,
    }
    let mut at = At::Out;
    let (mut ours, mut base, mut theirs) = (Vec::new(), Vec::new(), Vec::new());
    let mut out: Vec<String> = Vec::new();
    // Indices in `out` of the lines that came from a hunk.
    let mut united: Vec<usize> = Vec::new();
    let mut hunks = 0;
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        match at {
            At::Out if bare.starts_with("<<<<<<<") => {
                at = At::Ours;
                ours.clear();
                base.clear();
                theirs.clear();
            }
            At::Out => out.push(line.to_string()),
            At::Ours if bare.starts_with("|||||||") => at = At::Base,
            At::Ours if bare == "=======" => {
                return Err("a conflict without its base (not diff3 markers)".into())
            }
            At::Ours => ours.push(line),
            At::Base if bare == "=======" => at = At::Theirs,
            At::Base => base.push(line),
            At::Theirs if bare.starts_with(">>>>>>>") => {
                hunks += 1;
                if !base.is_empty() {
                    return Err("both sides changed the same lines (not only added)".into());
                }
                for l in ours.iter().chain(theirs.iter()) {
                    if kind != Kind::Lines && !l.trim().is_empty() && key(kind, l).is_none() {
                        let what = match kind {
                            Kind::Mods => "a `pub mod NAME;` line",
                            _ => "a row of the subcommand table",
                        };
                        return Err(format!("an added line is not {what}: {}", l.trim()));
                    }
                }
                for l in ours.iter().chain(theirs.iter()) {
                    if kind != Kind::Lines && l.trim().is_empty() {
                        continue;
                    }
                    united.push(out.len());
                    out.push(with_newline(l));
                }
                at = At::Out;
            }
            At::Theirs if bare.starts_with("<<<<<<<") || bare.starts_with("|||||||") => {
                return Err("conflict markers do not parse".into())
            }
            At::Theirs => theirs.push(line),
        }
    }
    if at != At::Out {
        return Err("a conflict hunk does not end".into());
    }
    if hunks == 0 {
        return Err("no conflict markers in the file".into());
    }
    if kind == Kind::Lines {
        return Ok(out.concat());
    }
    sort_runs(kind, out, &united)
}

/// Sorts by name, without repeats, each run of list lines that holds a
/// united line. Two different lines with one name are an error.
fn sort_runs(kind: Kind, lines: Vec<String>, united: &[usize]) -> Result<String, String> {
    let mut result: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if key(kind, &lines[i]).is_none() {
            result.push(lines[i].clone());
            i += 1;
            continue;
        }
        let start = i;
        while i < lines.len() && key(kind, &lines[i]).is_some() {
            i += 1;
        }
        let run = &lines[start..i];
        if !united.iter().any(|u| (start..i).contains(u)) {
            result.extend(run.iter().cloned());
            continue;
        }
        let mut by_name: BTreeMap<String, String> = BTreeMap::new();
        for l in run {
            let k = key(kind, l).unwrap_or_default();
            if let Some(prev) = by_name.get(&k) {
                if prev != l {
                    return Err(format!("two different lines for `{k}`"));
                }
                continue;
            }
            by_name.insert(k, l.clone());
        }
        result.extend(by_name.into_values());
    }
    Ok(result.concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hunk(ours: &str, base: &str, theirs: &str) -> String {
        format!("<<<<<<< HEAD\n{ours}||||||| base\n{base}=======\n{theirs}>>>>>>> abc (pr)\n")
    }

    #[test]
    fn kinds_by_path() {
        assert_eq!(kind_of("CHANGELOG.md"), Some(Kind::Lines));
        assert_eq!(kind_of("docs/robot.md"), Some(Kind::Lines));
        assert_eq!(kind_of("docs/sub/x.md"), Some(Kind::Lines));
        assert_eq!(kind_of("src/lib.rs"), Some(Kind::Mods));
        assert_eq!(kind_of("src/commands.rs"), Some(Kind::Commands));
        assert_eq!(kind_of("README.md"), None);
        assert_eq!(kind_of("src/land.rs"), None);
        assert_eq!(kind_of("docs/x.toml"), None);
    }

    #[test]
    fn changelog_keeps_both_sides_base_first() {
        let t = format!(
            "# Changelog\n\n## Unreleased\n\n{}- old\n",
            hunk("- main line\n", "", "- pr line\n")
        );
        assert_eq!(
            resolve("CHANGELOG.md", &t).unwrap(),
            "# Changelog\n\n## Unreleased\n\n- main line\n- pr line\n- old\n"
        );
    }

    #[test]
    fn docs_keep_both_sides_in_every_hunk() {
        let t = format!(
            "# A\n{}text\n{}end\n",
            hunk("one\n", "", "two\n"),
            hunk("three\n", "", "four\n")
        );
        assert_eq!(
            resolve("docs/robot.md", &t).unwrap(),
            "# A\none\ntwo\ntext\nthree\nfour\nend\n"
        );
    }

    #[test]
    fn lib_rs_mods_sorted_without_repeats() {
        let t = format!(
            "//! x\npub mod agents;\n{}pub mod zed;\nmod robot;\npub mod b;\npub mod a;\n",
            hunk(
                "pub mod land;\npub mod gh;\n",
                "",
                "pub mod jar;\npub mod land;\n"
            )
        );
        // The run the hunk lands in is sorted; another run is left as it is.
        assert_eq!(
            resolve("src/lib.rs", &t).unwrap(),
            "//! x\npub mod agents;\npub mod gh;\npub mod jar;\npub mod land;\npub mod zed;\nmod robot;\npub mod b;\npub mod a;\n"
        );
    }

    #[test]
    fn commands_rows_sorted_without_repeats() {
        let row = |n: &str| {
            format!("    Command {{ name: \"{n}\", reach: Brighella, run: crate::x::main, usage: \"{n}\" }},\n")
        };
        let t = format!(
            "pub const COMMANDS: &[Command] = &[\n{}{}{}];\n",
            row("agents"),
            hunk(&row("land"), "", &(row("grade") + &row("agents"))),
            row("weblate-watch")
        );
        assert_eq!(
            resolve("src/commands.rs", &t).unwrap(),
            format!(
                "pub const COMMANDS: &[Command] = &[\n{}{}{}{}];\n",
                row("agents"),
                row("grade"),
                row("land"),
                row("weblate-watch")
            )
        );
        // One name, two different rows: a person decides.
        let other = row("land").replace("crate::x", "crate::y");
        let t = format!("[\n{}];\n", hunk(&row("land"), "", &other));
        assert!(resolve("src/commands.rs", &t)
            .unwrap_err()
            .contains("two different lines for `land`"));
    }

    #[test]
    fn what_is_not_only_added_stops() {
        // a base: both changed one line
        let t = hunk("- a\n", "- old\n", "- b\n");
        assert!(resolve("CHANGELOG.md", &t)
            .unwrap_err()
            .contains("changed the same lines"));
        // code in lib.rs
        let t = hunk("pub mod a;\n", "", "fn x() {}\n");
        assert!(resolve("src/lib.rs", &t).unwrap_err().contains("pub mod"));
        // code in commands.rs
        let t = hunk("    let x = 1;\n", "", "");
        assert!(resolve("src/commands.rs", &t).is_err());
        // markers without a base
        let t = "<<<<<<< HEAD\na\n=======\nb\n>>>>>>> x\n";
        assert!(resolve("CHANGELOG.md", t).unwrap_err().contains("diff3"));
        // an open hunk, no hunk at all, another file
        assert!(resolve("CHANGELOG.md", "<<<<<<< HEAD\na\n").is_err());
        assert!(resolve("CHANGELOG.md", "plain\n").is_err());
        assert!(resolve("src/land.rs", &hunk("a\n", "", "b\n")).is_err());
    }
}
