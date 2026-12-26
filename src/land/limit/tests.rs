//! `--rerequest-reviews` and the limit state on recorded gh answers:
//! wehrwolfmann/brighella as gh gave it on 26.12.2026, when Codex was out
//! of quota (#65 and #79 failed on the limit, #67 reviewed, #73 reviewed an
//! older head).

use super::super::{plan, render_plan};
use super::*;
use crate::test_support::write_script;
use std::path::PathBuf;

const REPO: &str = "wehrwolfmann/brighella";

fn fixture(name: &str) -> String {
    std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/codex-limit")
            .join(name),
    )
    .unwrap()
}

/// A fake `gh` answering from files under `answers/` (an `OFFLINE` file: no
/// network); `pr comment N` is logged and, when `after-ask-N.json` exists,
/// becomes the PR's comments from then on.
struct Fake {
    dir: PathBuf,
}

const GH: &str = r#"#!/bin/sh
d="$(dirname "$0")/answers"
echo "$*" >> "$d/../gh.log"
[ -f "$d/OFFLINE" ] && { echo 'error connecting to api.github.com' >&2; exit 1; }
case "$1 $2" in
  "api user") echo wehrwolfmann ;;
  "api graphql") echo '{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[],"pageInfo":{"hasNextPage":false}}},"pullRequests":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}' ;;
  "pr list") cat "$d/pr-list.json" ;;
  "pr view") cat "$d/pr-$3.json" ;;
  "pr comment")
    [ -f "$d/after-ask-$3.json" ] && mv "$d/after-ask-$3.json" "$d/comments-$3.json"
    echo "https://github.com/x/pull/$3#issuecomment-1" ;;
  "api repos/"*)
    n=$(echo "$2" | sed 's|.*/issues/\([0-9]*\)/comments.*|\1|')
    if [ -f "$d/comments-$n.json" ]; then cat "$d/comments-$n.json"; else echo '[]'; fi ;;
  *) echo "fake gh: $*" >&2; exit 1 ;;
esac
"#;

impl Fake {
    fn new(name: &str) -> Fake {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/codex-limit-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("answers")).unwrap();
        write_script(&dir.join("gh"), GH);
        for f in [
            "pr-list.json",
            "pr-65.json",
            "pr-67.json",
            "pr-73.json",
            "pr-79.json",
            "comments-65.json",
            "comments-67.json",
            "comments-73.json",
            "comments-79.json",
        ] {
            std::fs::write(dir.join("answers").join(f), fixture(f)).unwrap();
        }
        Fake { dir }
    }

    fn opts(&self) -> Opts {
        Opts {
            gh: self.dir.join("gh").to_string_lossy().into_owned(),
            repo: Some(REPO.into()),
            // No git at all: the plan must not fetch into any checkout.
            git: "false".into(),
            checkout: self.dir.clone(),
            work_dir: self.dir.join("wt"),
            poll: Duration::from_millis(10),
            limit_state: Some(self.state_path()),
            ..Opts::default()
        }
    }

    fn state_path(&self) -> PathBuf {
        self.dir.join("cache/brighella/codex-limit.json")
    }

    fn put(&self, name: &str, body: &str) {
        std::fs::write(self.dir.join("answers").join(name), body).unwrap();
    }

    fn asks(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("gh.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("pr comment"))
            .map(str::to_string)
            .collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The PR's recorded comments with one more comment of Codex's.
fn with_codex(base: &str, at: &str, body: &str) -> String {
    let mut v: Vec<Value> = serde_json::from_str(base).unwrap();
    v.push(
        serde_json::json!({"user": {"login": "chatgpt-codex-connector[bot]"},
        "created_at": at, "updated_at": at, "body": body}),
    );
    serde_json::to_string(&v).unwrap()
}

const LIMIT_TEXT: &str = "You have reached your Codex usage limits for code reviews. You can see your limits in the [Codex usage dashboard](https://chatgpt.com/codex/cloud/settings/usage).";

fn running_state(commit: &str) -> String {
    format!(
        "<!-- codex-pull-request-review-summary -->\n<!-- codex-review-state:v1 {} -->",
        serde_json::json!({"code_review": {"commit_sha": commit, "status": "running",
            "has_any_findings": false, "has_unresolved_findings": false}})
    )
}

const HEAD_65: &str = "90c9399b6841c43ed391ba7684b926ad79c55d91";

#[test]
fn plan_says_codex_is_on_its_limit_and_remembers_since_when() {
    let f = Fake::new("plan");
    let p = plan(&f.opts(), &[65, 67, 73, 79]).unwrap();
    let text = render_plan(&p);
    assert!(
        text.contains("Codex on its limit (usage limits, since "),
        "{text}"
    );
    assert!(!text.contains("no review on this PR"), "{text}");
    assert!(text.contains("--rerequest-reviews"), "{text}");
    // #73 reviewed an older head before the limit: not "on the limit".
    let r73 = p.rows.iter().find(|r| r.pr.number == 73).unwrap();
    assert!(
        matches!(r73.review, Review::Done { .. }),
        "{:?}",
        r73.review
    );
    let st = load(&f.state_path()).unwrap();
    // #65's first limit notice, 04:11:10 UTC, after the last finished review
    // anywhere (#73's at 03:57).
    assert_eq!(st.since.as_deref(), Some("2026-12-26T04:11:10Z"));
}

#[test]
fn dry_run_lists_the_prs_that_failed_on_the_limit_and_asks_nothing() {
    let f = Fake::new("dry");
    let r = rerequest(&f.opts(), &[], true, Duration::ZERO).unwrap();
    let asks: Vec<u64> = r
        .rows
        .iter()
        .filter(|r| matches!(r.ask, Ask::Ask { .. }))
        .map(|r| r.number)
        .collect();
    assert_eq!(asks, [65, 79]);
    let text = render(&r);
    assert!(
        text.contains("#67 skip: not on the limit: reviewed f7f89a9"),
        "{text}"
    );
    assert!(text.contains("#73 skip: not on the limit"), "{text}");
    assert!(text.contains("Dry run"), "{text}");
    assert!(f.asks().is_empty());
    assert_eq!(code(&r), 0);
}

#[test]
fn after_the_reset_each_head_is_asked_once() {
    let f = Fake::new("once");
    // Codex takes the first ask: its state comment for the head, later.
    f.put(
        "after-ask-65.json",
        &with_codex(
            &fixture("comments-65.json"),
            "2099-01-01T00:00:00Z",
            &running_state(HEAD_65),
        ),
    );
    let r = rerequest(&f.opts(), &[], false, Duration::from_secs(2)).unwrap();
    assert_eq!(r.end, End::Asked(vec![65, 79]), "{}", render(&r));
    assert_eq!(
        f.asks(),
        [
            "pr comment 65 --repo wehrwolfmann/brighella --body @codex review",
            "pr comment 79 --repo wehrwolfmann/brighella --body @codex review"
        ]
    );
    let st = load(&f.state_path()).unwrap();
    assert_eq!(
        st.asked
            .get("wehrwolfmann/brighella#65")
            .map(String::as_str),
        Some(HEAD_65)
    );
    assert_eq!(st.since, None, "Codex took a review: the limit is over");

    // A second run asks nothing: #79's head is recorded; #65 is reviewing.
    let r = rerequest(&f.opts(), &[], false, Duration::from_secs(2)).unwrap();
    assert_eq!(r.end, End::Nothing, "{}", render(&r));
    assert!(
        render(&r).contains("#79 skip: asked for cb56e74d77 already"),
        "{}",
        render(&r)
    );
    assert_eq!(f.asks().len(), 2);
}

#[test]
fn an_ask_of_ours_newer_than_the_limit_counts_as_asked() {
    let f = Fake::new("ours");
    // The state file is lost, but our ask after the last limit notice is there.
    let mut v: Vec<Value> = serde_json::from_str(&fixture("comments-79.json")).unwrap();
    v.push(serde_json::json!({"user": {"login": "wehrwolfmann"},
        "created_at": "2026-12-26T06:00:00Z", "updated_at": "2026-12-26T06:00:00Z",
        "body": "@codex review"}));
    f.put("comments-79.json", &serde_json::to_string(&v).unwrap());
    let r = rerequest(&f.opts(), &[79], true, Duration::ZERO).unwrap();
    assert!(
        matches!(&r.rows[0].ask, Ask::Skip(w) if w.contains("asked already")),
        "{:?}",
        r.rows[0].ask
    );
}

#[test]
fn still_on_the_limit_the_first_ask_stops_the_rest() {
    let f = Fake::new("still");
    f.put(
        "after-ask-65.json",
        &with_codex(
            &fixture("comments-65.json"),
            "2099-01-01T00:00:00Z",
            LIMIT_TEXT,
        ),
    );
    let r = rerequest(&f.opts(), &[], false, Duration::from_secs(2)).unwrap();
    assert!(
        matches!(r.end, End::StillLimit { pr: 65, .. }),
        "{:?}",
        r.end
    );
    assert_eq!(code(&r), 3);
    assert_eq!(f.asks().len(), 1, "only the first PR is asked");
    assert!(render(&r).contains("still on its limit"), "{}", render(&r));
    // That head was not reviewed: a later run may ask it again.
    let st = load(&f.state_path()).unwrap();
    assert!(!st.asked.contains_key("wehrwolfmann/brighella#65"));
    assert!(st.since.is_some());
}

#[test]
fn no_answer_to_the_first_ask_stops_and_keeps_the_head_asked() {
    let f = Fake::new("silent");
    let r = rerequest(&f.opts(), &[], false, Duration::from_millis(50)).unwrap();
    assert_eq!(r.end, End::NoAnswer { pr: 65 });
    assert_eq!(code(&r), 3);
    assert_eq!(f.asks().len(), 1);
    let st = load(&f.state_path()).unwrap();
    assert_eq!(
        st.asked
            .get("wehrwolfmann/brighella#65")
            .map(String::as_str),
        Some(HEAD_65)
    );
}

#[test]
fn without_the_network_it_is_an_error_and_nothing_is_written() {
    let f = Fake::new("offline");
    f.put("OFFLINE", "");
    let e = rerequest(&f.opts(), &[], false, Duration::ZERO).unwrap_err();
    assert!(e.contains("error connecting"), "{e}");
    assert!(f.asks().is_empty());
    assert!(!f.state_path().exists());
}

#[test]
fn a_broken_state_file_stops_before_any_ask() {
    let f = Fake::new("broken");
    std::fs::create_dir_all(f.state_path().parent().unwrap()).unwrap();
    std::fs::write(f.state_path(), "{not json").unwrap();
    let e = rerequest(&f.opts(), &[], false, Duration::ZERO).unwrap_err();
    assert!(e.contains("codex-limit.json"), "{e}");
    assert!(f.asks().is_empty());
}

#[test]
fn the_limit_is_over_once_a_review_is_finished_after_it() {
    let mut st = LimitState {
        since: Some("2026-12-26T04:01:08Z".into()),
        ..LimitState::default()
    };
    // Still on: newer notices, no newer review; the earlier start stays.
    st.observe(&Seen {
        limits: vec!["2026-12-26T05:11:51Z".into()],
        last_limit: Some("2026-12-26T05:47:39Z".into()),
        last_done: Some("2026-12-26T03:57:29Z".into()),
    });
    assert_eq!(st.since.as_deref(), Some("2026-12-26T04:01:08Z"));
    assert!(st
        .word()
        .unwrap()
        .starts_with("Codex on its limit (usage limits, since "));
    // A review finished after the last notice: over.
    st.observe(&Seen {
        limits: vec![],
        last_limit: Some("2026-12-26T05:47:39Z".into()),
        last_done: Some("2026-12-26T09:00:00Z".into()),
    });
    assert_eq!(st.since, None);
    assert_eq!(st.word(), None);
    // On again later: the remembered start before the review does not count.
    st.since = Some("2026-12-26T04:01:08Z".into());
    st.observe(&Seen {
        limits: vec!["2026-12-26T10:00:00Z".into()],
        last_limit: Some("2026-12-26T10:00:00Z".into()),
        last_done: Some("2026-12-26T09:00:00Z".into()),
    });
    assert_eq!(st.since.as_deref(), Some("2026-12-26T10:00:00Z"));
}
