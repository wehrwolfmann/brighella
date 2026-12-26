use super::*;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

fn fixture(name: &str) -> String {
    std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/codex-learn")
            .join(name),
    )
    .unwrap()
}

/// A folder of its own under `target/` with a fake `gh` that answers
/// `gh api PATH` from files (an `OFFLINE` file: no network).
struct Fake {
    dir: PathBuf,
}

impl Fake {
    fn new(name: &str) -> Fake {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/codex-learn-tests")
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

    /// wehrwolfmann/brighella as gh gave it on 26.12.2026: Codex's 98
    /// notes on #34–#75 and a few of our replies, two pages of comments.
    fn brighella(&self) {
        let r = "repos/wehrwolfmann/brighella";
        self.put(
            &format!("{r}/pulls/comments?per_page=100&page=1"),
            &fixture("comments-1.json"),
        );
        self.put(
            &format!("{r}/pulls/comments?per_page=100&page=2"),
            &fixture("comments-2.json"),
        );
        self.put(
            &format!("{r}/pulls?state=all&per_page=100&page=1"),
            &fixture("pulls-1.json"),
        );
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn row<'a>(l: &'a Learn, kind: &str) -> &'a KindRow {
    l.kinds
        .iter()
        .find(|k| k.kind == kind)
        .unwrap_or_else(|| panic!("no row for {kind}"))
}

#[test]
fn the_notes_of_one_night_fall_into_their_kinds() {
    let cases = [
        (
            "Drain command output while the process is running",
            "pipe-wait",
        ),
        (
            "Defer push checks until after truncation",
            "process-per-item",
        ),
        (
            "Reject descendant symlinks in read-only targets",
            "symlink-walk",
        ),
        (
            "Check horizontal clipping within the scroll area",
            "one-axis",
        ),
        ("Check all remotes when resolving a branch", "origin-only"),
        ("Match the complete remote prefix", "origin-only"),
        (
            "Reject a successful run that leaves the summary untouched",
            "stale-output",
        ),
        ("Report when the commit list was capped", "silent-cap"),
        (
            "Fail closed when snapshot traversal cannot read a directory",
            "swallowed-failure",
        ),
        ("Paginate the check-run list", "first-page"),
        ("Surface log write failures", "swallowed-error"),
    ];
    for (title, kind) in cases {
        assert_eq!(kind_of(title, ""), Some(kind), "{title}");
    }
    assert_eq!(
        kind_of(
            "Keep the --tag value out of positional confidence parsing",
            ""
        ),
        None
    );
}

#[test]
fn a_recorded_repository_gives_the_table() {
    let f = Fake::new("table");
    f.brighella();
    let l = run(&f.gh(), &["wehrwolfmann/brighella".to_string()]);
    assert!(l.errors.is_empty(), "{:?}", l.errors);
    // both pages read: 98 notes, our replies left out
    assert_eq!(l.notes, 98);
    assert_eq!(l.sorted + l.unsorted.len(), 98);
    let fp = row(&l, "first-page");
    assert!(fp.notes >= 8, "{fp:?}");
    // #44, #58, #59 paged again after #37 was merged
    assert!(fp.repeats_after_merge >= 3, "{fp:?}");
    assert!(
        fp.repeats.iter().any(|r| r.starts_with("brighella#59 ")),
        "{fp:?}"
    );
    assert_eq!(row(&l, "symlink-walk").notes, 2);
    assert_eq!(row(&l, "origin-only").notes, 2);
    assert_eq!(row(&l, "one-axis").notes, 2);
    // the new kinds are new: no misses counted against them
    assert_eq!(row(&l, "pipe-wait").missed_by_pre_review, 0);
    assert!(row(&l, "pipe-wait").known_since.is_none());
    // the unsorted ones are listed, newest first
    assert!(!l.unsorted.is_empty());
    assert!(l
        .unsorted
        .windows(2)
        .all(|w| w[0].created_at >= w[1].created_at));
    let text = render(&l, 5);
    assert!(
        text.contains("codex-learn: 98 Codex notes in wehrwolfmann/brighella"),
        "{text}"
    );
    assert!(text.contains("Came back after a merge"), "{text}");
    assert!(text.contains("candidates for new kinds (5 of "), "{text}");
}

#[test]
fn a_note_after_pre_review_knew_its_kind_is_a_miss() {
    let note = |pr: u64, at: &str| Note {
        repo: "o/r".into(),
        pr,
        place: "src/a.rs:1".into(),
        title: "Paginate the list".into(),
        created_at: at.into(),
        kind: Some("first-page"),
    };
    let mut prs = BTreeMap::new();
    prs.insert(
        ("o/r".to_string(), 1),
        Pr {
            created_at: "2026-12-01T00:00:00Z".into(),
            merged_at: Some("2026-12-02T00:00:00Z".into()),
        },
    );
    prs.insert(
        ("o/r".to_string(), 2),
        Pr {
            created_at: "2026-12-27T00:00:00Z".into(),
            merged_at: None,
        },
    );
    let l = learn(
        vec![
            note(1, "2026-12-01T10:00:00Z"),
            note(2, "2026-12-27T10:00:00Z"),
        ],
        &prs,
    );
    let k = row(&l, "first-page");
    assert_eq!(k.notes, 2);
    assert_eq!(k.repeats_after_merge, 1);
    assert_eq!(k.repeats, vec!["r#2 (after #1)".to_string()]);
    assert_eq!(k.missed_by_pre_review, 1);
}

#[test]
fn no_network_is_an_error_not_an_empty_report() {
    let f = Fake::new("offline");
    f.brighella();
    f.put("OFFLINE", "");
    std::fs::rename(
        f.dir.join("answers/OFFLINE.json"),
        f.dir.join("answers/OFFLINE"),
    )
    .unwrap();
    let l = run(&f.gh(), &["wehrwolfmann/brighella".to_string()]);
    assert!(!l.errors.is_empty());
    assert!(l.errors[0].contains("error connecting"), "{:?}", l.errors);
}

#[test]
fn a_page_that_fails_half_way_is_an_error() {
    let f = Fake::new("cut");
    let r = "repos/o/r";
    let full: Vec<Value> = (0..100)
        .map(|i| {
            json!({"id": i, "user": {"login": CODEX}, "in_reply_to_id": null,
            "pull_request_url": "https://api.github.com/repos/o/r/pulls/1",
            "path": "src/a.rs", "line": 1, "created_at": "2026-12-01T00:00:00Z",
            "body": "**Paginate the list**"})
        })
        .collect();
    f.put(
        &format!("{r}/pulls/comments?per_page=100&page=1"),
        &Value::from(full).to_string(),
    );
    // page 2 is missing: the fake gh fails on it
    f.put(&format!("{r}/pulls?state=all&per_page=100&page=1"), "[]");
    let l = run(&f.gh(), &["o/r".to_string()]);
    assert_eq!(l.errors.len(), 1, "{:?}", l.errors);
    assert!(l.errors[0].contains("cut after 100"), "{:?}", l.errors);
}

#[test]
fn arguments() {
    let a = |v: &[&str]| main(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(a(&["--repo"]), 2);
    assert_eq!(a(&["--repo", "nobody"]), 2);
    assert_eq!(a(&["--examples", "many"]), 2);
    assert_eq!(a(&["--what"]), 2);
    assert_eq!(a(&["--help"]), 0);
}

#[test]
fn the_notes_codex_learn_proposed_have_kinds_now() {
    assert_eq!(
        kind_of("Unwrap library labels before checking vendor sends", ""),
        Some("wrapped-label")
    );
    assert_eq!(
        kind_of("Match wrapped location APIs when deriving permissions", ""),
        Some("wrapped-label")
    );
    assert_eq!(
        kind_of("Forward the caller's environment to systemd-run", ""),
        Some("systemd-service")
    );
    assert_eq!(
        kind_of("Stop the systemd unit when timing out", ""),
        Some("systemd-service")
    );
    assert_eq!(
        kind_of("Reject out-of-range timeout values", ""),
        Some("non-finite")
    );
    assert_eq!(
        kind_of(
            "Read timings from the target directory Cargo actually used",
            ""
        ),
        Some("cargo-guess")
    );
    assert_eq!(
        kind_of("Count only active default-feature users", ""),
        Some("cargo-guess")
    );
}
