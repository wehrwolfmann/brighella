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
//! - `README.md`, `README.*.md`: paragraphs or list items. Two runs of list
//!   items (or table rows) become one list; other blocks stay paragraphs, one
//!   blank line apart. Only blocks added whole at a block boundary; when that
//!   is not sure, it stops rather than spoil the text.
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
    /// Paragraphs or list items of a README (`README.md`, `README.ru.md`).
    Paragraphs,
}

/// The kind of a path, if its conflicts may be resolved at all.
pub fn kind_of(path: &str) -> Option<Kind> {
    match path {
        super::CHANGELOG => Some(Kind::Lines),
        "src/lib.rs" => Some(Kind::Mods),
        "src/commands.rs" => Some(Kind::Commands),
        p if p.starts_with("README") && p.ends_with(".md") && !p.contains('/') => {
            Some(Kind::Paragraphs)
        }
        p if p.starts_with("docs/") && p.ends_with(".md") => Some(Kind::Lines),
        _ => None,
    }
}

/// The name a line is sorted by, if it is a line of the kind's list.
fn key(kind: Kind, line: &str) -> Option<String> {
    let l = line.trim_end_matches(['\n', '\r']);
    match kind {
        Kind::Lines | Kind::Paragraphs => None,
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

/// A conflict delimiter: `size` times `ch`, then the end of the line or a
/// space and a label (`=` has no label). `Some(label)` when `line` is one.
fn delimiter(line: &str, ch: char, size: usize) -> Option<&str> {
    let run = line.chars().take_while(|c| *c == ch).count();
    if run != size {
        return None;
    }
    let rest = &line[size..];
    if ch == '=' {
        return rest.is_empty().then_some("");
    }
    if rest.is_empty() {
        Some("")
    } else {
        rest.strip_prefix(' ')
    }
}

/// A line that looks like a delimiter of a conflict with markers of `size`.
fn marker_like(line: &str, size: usize) -> bool {
    ['<', '|', '>']
        .iter()
        .any(|c| line.starts_with(&c.to_string().repeat(size)))
        || line == "=".repeat(size)
}

/// Resolves every conflict hunk of `text` (the file `path`, with diff3
/// markers) by keeping both sides; `Err` tells why it may not.
///
/// A hunk ends only at the real delimiter: the marker length the hunk
/// opened with (git's 7, or a `conflict-marker-size`) and, as every hunk
/// of one file has, one label for each side. A line inside a hunk that
/// looks like a delimiter — a doc showing a conflict, say — leaves the end
/// of the hunk unclear: that is "ambiguous conflict", never a guess that
/// could lose a line.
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
    let ambiguous = |why: &str| Err(format!("ambiguous conflict: {why}"));
    let mut at = At::Out;
    let (mut ours, mut base, mut theirs) = (Vec::new(), Vec::new(), Vec::new());
    let mut out: Vec<String> = Vec::new();
    // Indices in `out` of the lines that came from a hunk.
    let mut united: Vec<usize> = Vec::new();
    let mut hunks = 0;
    let mut size = 7;
    // The labels of the two sides, the same in every hunk of a file.
    let (mut ours_label, mut theirs_label): (Option<String>, Option<String>) = (None, None);
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        match at {
            // pre-review: allow guessed-parse — the prefix only opens the check: `delimiter` matches the whole line
            At::Out if bare.starts_with("<<<<<<<") => {
                let n = bare.chars().take_while(|c| *c == '<').count();
                let Some(label) = delimiter(bare, '<', n) else {
                    return ambiguous("a line of `<` that is not a delimiter");
                };
                if hunks > 0 && n != size {
                    return ambiguous("hunks with markers of different lengths");
                }
                match &ours_label {
                    Some(l) if l != label => {
                        return ambiguous("a `<<<<<<<` line with another label than the others")
                    }
                    _ => ours_label = Some(label.to_string()),
                }
                size = n;
                at = At::Ours;
                ours.clear();
                base.clear();
                theirs.clear();
            }
            // pre-review: allow guessed-parse — outside a hunk any such line is ambiguous: a stop, no guess
            At::Out if bare.starts_with(">>>>>>>") || bare.starts_with("|||||||") => {
                return ambiguous("a delimiter outside a hunk (a hunk ended early)")
            }
            At::Out => out.push(line.to_string()),
            At::Ours if delimiter(bare, '|', size).is_some() => at = At::Base,
            At::Ours if delimiter(bare, '=', size).is_some() => {
                return Err("a conflict without its base (not diff3 markers)".into())
            }
            At::Ours if marker_like(bare, size) => {
                return ambiguous("a line like a delimiter among the base branch's lines")
            }
            At::Ours => ours.push(line),
            At::Base if delimiter(bare, '=', size).is_some() => at = At::Theirs,
            At::Base if marker_like(bare, size) => {
                return ambiguous("a line like a delimiter in the base")
            }
            At::Base => base.push(line),
            At::Theirs if delimiter(bare, '>', size).is_some() => {
                let label = delimiter(bare, '>', size).unwrap_or("");
                match &theirs_label {
                    Some(l) if l != label => {
                        return ambiguous("a `>>>>>>>` line with another label than the others")
                    }
                    _ => theirs_label = Some(label.to_string()),
                }
                hunks += 1;
                if !base.is_empty() {
                    return Err("both sides changed the same lines (not only added)".into());
                }
                for l in ours.iter().chain(theirs.iter()) {
                    if matches!(kind, Kind::Mods | Kind::Commands)
                        && !l.trim().is_empty()
                        && key(kind, l).is_none()
                    {
                        let what = match kind {
                            Kind::Mods => "a `pub mod NAME;` line",
                            _ => "a row of the subcommand table",
                        };
                        return Err(format!("an added line is not {what}: {}", l.trim()));
                    }
                }
                if kind == Kind::Paragraphs {
                    for l in paragraphs(&ours, &theirs)? {
                        united.push(out.len());
                        out.push(l);
                    }
                    at = At::Out;
                    continue;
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
            At::Theirs if marker_like(bare, size) => {
                return ambiguous("a line like a delimiter among the PR's lines")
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
    if matches!(kind, Kind::Lines | Kind::Paragraphs) {
        return Ok(out.concat());
    }
    sort_runs(kind, out, &united)
}

fn blank(l: &str) -> bool {
    l.trim().is_empty()
}

/// A list item or a table row: lines that stay together without a blank.
fn item_line(l: &str) -> bool {
    let t = l.trim_start();
    if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("+ ") || t.starts_with('|') {
        return true;
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && (t[digits..].starts_with(". ") || t[digits..].starts_with(") "))
}

/// Both sides of a README hunk kept, the base branch's first, so that each
/// stays its own block: two runs of list items (or table rows) are one list;
/// otherwise the blocks are paragraphs, put apart by one blank line. Only
/// when that is sure: both added whole blocks at a block boundary (the same
/// blank lines before and after them on both sides, at least one), no code
/// fence left open. Anything else is an error — a person decides, the README
/// is not guessed at. The same block added on both sides is kept once.
fn paragraphs(ours: &[&str], theirs: &[&str]) -> Result<Vec<String>, String> {
    let unsure = |why: &str| Err(format!("README hunk not united: {why}"));
    let edges = |side: &[&str]| -> (usize, usize) {
        let lead = side.iter().take_while(|l| blank(l)).count();
        let trail = side[lead..].iter().rev().take_while(|l| blank(l)).count();
        (lead, trail)
    };
    let (ol, ot) = edges(ours);
    let (tl, tt) = edges(theirs);
    let o_core = &ours[ol..ours.len() - ot];
    let t_core = &theirs[tl..theirs.len() - tt];
    if o_core.is_empty() || t_core.is_empty() {
        return unsure("one side added only blank lines");
    }
    let fenced = |core: &[&str]| {
        core.iter()
            .filter(|l| {
                let t = l.trim_start();
                t.starts_with("```") || t.starts_with("~~~")
            })
            .count()
            % 2
            == 1
    };
    if fenced(o_core) || fenced(t_core) {
        return unsure("a code fence opened and not closed");
    }
    let lines = |v: &[&str]| v.iter().map(|l| with_newline(l)).collect::<Vec<_>>();
    if o_core == t_core {
        return Ok(lines(ours));
    }
    let items = |core: &[&str]| core.iter().all(|l| item_line(l));
    if items(o_core) && items(t_core) && ol == tl && ot == tt {
        // one list (or table): no blank between the two runs
        let mut v = lines(&ours[..ol]);
        v.extend(lines(o_core));
        v.extend(lines(t_core));
        v.extend(lines(&theirs[theirs.len() - tt..]));
        return Ok(v);
    }
    if ol != tl || ot != tt {
        return unsure("the two sides put other blank lines around what they added");
    }
    if ol == 0 && ot == 0 {
        return unsure("lines added inside a paragraph, not as paragraphs of their own");
    }
    let mut v = lines(&ours[..ol]);
    v.extend(lines(o_core));
    v.push("\n".into());
    v.extend(lines(t_core));
    v.extend(lines(&theirs[theirs.len() - tt..]));
    Ok(v)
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
        assert_eq!(kind_of("README.md"), Some(Kind::Paragraphs));
        assert_eq!(kind_of("README.ru.md"), Some(Kind::Paragraphs));
        assert_eq!(kind_of("docs/README.md"), Some(Kind::Lines));
        assert_eq!(kind_of("README.txt"), None);
        assert_eq!(kind_of("src/land.rs"), None);
        assert_eq!(kind_of("docs/x.toml"), None);
    }

    /// Both sides added a paragraph at the same place of the README: both
    /// kept, each its own paragraph (a blank line between, not glued into
    /// one).
    #[test]
    fn readme_paragraphs_both_kept_apart() {
        let t = format!(
            "# R\n\nIntro.\n\n{}## Next\n",
            hunk(
                "Main's new paragraph,\non two lines.\n\n",
                "",
                "The PR's paragraph.\n\n"
            )
        );
        assert_eq!(
            resolve("README.md", &t).unwrap(),
            "# R\n\nIntro.\n\nMain's new paragraph,\non two lines.\n\nThe PR's paragraph.\n\n## Next\n"
        );
        // blank lines before instead of after: the same
        let t = format!("Intro.\n{}\nEnd.\n", hunk("\nA.\n", "", "\nB.\n"));
        assert_eq!(
            resolve("README.ru.md", &t).unwrap(),
            "Intro.\n\nA.\n\nB.\n\nEnd.\n"
        );
        // the same paragraph on both sides: once
        let t = format!("Intro.\n\n{}End.\n", hunk("Same.\n\n", "", "Same.\n\n"));
        assert_eq!(
            resolve("README.md", &t).unwrap(),
            "Intro.\n\nSame.\n\nEnd.\n"
        );
    }

    #[test]
    fn readme_list_items_stay_one_list() {
        let t = format!(
            "Tools:\n\n- a\n{}- z\n",
            hunk("- main tool\n", "", "- pr tool\n  more of it\n")
        );
        // a continuation line of an item is no item: not one list, refused
        assert!(resolve("README.md", &t).is_err());
        let t = format!(
            "Tools:\n\n- a\n{}- z\n",
            hunk("- main tool\n", "", "- pr tool\n")
        );
        assert_eq!(
            resolve("README.md", &t).unwrap(),
            "Tools:\n\n- a\n- main tool\n- pr tool\n- z\n"
        );
        let t = format!("| a | b |\n{}", hunk("| 1 | 2 |\n", "", "| 3 | 4 |\n"));
        assert_eq!(
            resolve("README.md", &t).unwrap(),
            "| a | b |\n| 1 | 2 |\n| 3 | 4 |\n"
        );
    }

    #[test]
    fn what_is_a_list_item() {
        for yes in ["- a", "* a", "+ a", "| x |", "1. a", "12) a", "  - nested"] {
            assert!(item_line(yes), "{yes}");
        }
        for no in [
            "plain", "-dash", "*bold*", "12", "1.5 kg", ") note", ". x", "",
        ] {
            assert!(!item_line(no), "{no}");
        }
    }

    /// Not sure where the blocks end: stop, never spoil the README.
    #[test]
    fn readme_hunks_that_are_not_sure_stop() {
        // lines added inside a paragraph
        let t = format!(
            "Start of a\n{}sentence.\n",
            hunk("main words\n", "", "pr words\n")
        );
        let e = resolve("README.md", &t).unwrap_err();
        assert!(e.contains("inside a paragraph"), "{e}");
        // other blank lines on the two sides
        let t = format!("Intro.\n\n{}End.\n", hunk("A.\n\n", "", "B.\n"));
        assert!(resolve("README.md", &t)
            .unwrap_err()
            .contains("other blank lines"));
        // a code fence left open
        let t = format!("Intro.\n\n{}End.\n", hunk("```sh\nmake\n\n", "", "B.\n\n"));
        assert!(resolve("README.md", &t).unwrap_err().contains("fence"));
        // only blank lines on one side
        let t = format!("Intro.\n{}End.\n", hunk("\n", "", "B.\n\n"));
        assert!(resolve("README.md", &t).is_err());
        // a changed line, as everywhere
        let t = hunk("A.\n", "old\n", "B.\n");
        assert!(resolve("README.md", &t).is_err());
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
    fn a_line_like_a_delimiter_inside_a_hunk_is_ambiguous_not_lost() {
        // The PR adds a doc line showing a conflict marker: taken for the
        // end of the hunk, "- c" would be lost and the union called a success.
        let t = format!(
            "## Unreleased\n\n{}- old\n",
            hunk("- a\n", "", "- b\n>>>>>>> example\n- c\n")
        );
        let e = resolve("CHANGELOG.md", &t).unwrap_err();
        assert!(e.contains("ambiguous conflict"), "{e}");
        // The same as the last added line.
        let t = hunk("- a\n", "", "- b\n>>>>>>> example\n");
        assert!(resolve("CHANGELOG.md", &t)
            .unwrap_err()
            .contains("ambiguous"));
        // Among the base branch's lines, and in the base.
        let t = hunk("<<<<<<< shown\n", "", "- b\n");
        assert!(resolve("docs/x.md", &t).unwrap_err().contains("ambiguous"));
        let t = hunk("- a\n", "|||||||\n", "- b\n");
        assert!(resolve("docs/x.md", &t).unwrap_err().contains("ambiguous"));
        // Another label on a later closer.
        let t = format!(
            "{}x\n{}",
            hunk("a\n", "", "b\n"),
            hunk("c\n", "", "d\n").replace("abc (pr)", "zzz")
        );
        assert!(resolve("docs/x.md", &t)
            .unwrap_err()
            .contains("another label"));
        // With longer markers (conflict-marker-size=9) the line is plain text
        // and both sides are kept whole.
        let long = "<<<<<<<<< HEAD\n- a\n||||||||| base\n=========\n- b\n>>>>>>> example\n- c\n>>>>>>>>> abc (pr)\n";
        assert_eq!(
            resolve("CHANGELOG.md", long).unwrap(),
            "- a\n- b\n>>>>>>> example\n- c\n"
        );
        // A setext heading underline outside a hunk is no delimiter.
        let t = format!("Title\n=======\n{}", hunk("a\n", "", "b\n"));
        assert_eq!(resolve("docs/x.md", &t).unwrap(), "Title\n=======\na\nb\n");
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
