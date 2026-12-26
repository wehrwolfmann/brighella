//! Where Codex's review of a PR stands, from its PR comments.
//!
//! Codex keeps one summary comment per PR and edits it as it goes; it holds
//! `<!-- codex-review-state:v1 {…} -->` with `code_review.status`
//! (`running`, `completed`, `failed`…), the commit, `has_any_findings` and
//! `has_unresolved_findings`. When it is out of quota it says so in a comment
//! of its own ("You have reached your Codex usage limits…").

use serde_json::Value;

const MARK: &str = "<!-- codex-review-state:v1 ";
const LIMIT: &str = "usage limits";
/// Codex's receipt of a finished review.
const RECEIPT: &str = "<!-- codex-review-receipt:v1";

/// What Codex's review says.
#[derive(Debug, Clone, PartialEq)]
pub enum Review {
    /// No state comment and no limit notice: Codex did not review this PR.
    None,
    /// Still under way (`running`, `queued`… — anything not finished).
    Running { commit: String },
    /// Finished. `unresolved`: Codex itself still counts open findings.
    Done {
        commit: String,
        findings: bool,
        unresolved: bool,
    },
    /// Out of quota: no review was made. `since`: when Codex first said so
    /// after its last finished review (UTC); `commit`: the commit of its
    /// failed state comment, empty when there is none.
    Limit { since: String, commit: String },
    /// Finished without a review, for another reason.
    Failed { commit: String },
}

impl Review {
    pub fn word(&self) -> String {
        self.word_with(None)
    }

    /// [`Review::word`], with where the findings stand by the review threads
    /// when they were read: Codex's own "unresolved" stays so after a fix.
    pub fn word_with(&self, threads: Option<&super::findings::Findings>) -> String {
        let c = |s: &str| s.chars().take(7).collect::<String>();
        match self {
            Review::None => "no review on this PR".into(),
            Review::Running { commit } => format!("review running ({})", c(commit)),
            Review::Done {
                commit,
                findings: false,
                ..
            } => format!("reviewed {}, no findings", c(commit)),
            Review::Done {
                commit, unresolved, ..
            } => match threads {
                Some(f) => format!("reviewed {}, {}", c(commit), f.word()),
                None => format!(
                    "reviewed {}, findings (Codex's summary says {}; threads not read)",
                    c(commit),
                    if *unresolved {
                        "unresolved"
                    } else {
                        "resolved"
                    }
                ),
            },
            Review::Limit { since, .. } => format!(
                "Codex on its limit (usage limits, since {}), waiting",
                local_hm(since)
            ),
            Review::Failed { commit } => format!("review failed ({})", c(commit)),
        }
    }
}

fn is_codex(c: &Value) -> bool {
    c.pointer("/user/login")
        .and_then(Value::as_str)
        .is_some_and(|l| l.starts_with(super::CODEX))
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Whether Codex said "usage limits" in a comment made after `since`
/// (UTC, ISO 8601): the answer to a review asked for at `since`.
pub fn limit_since(comments: &[Value], since: &str) -> bool {
    comments.iter().any(|c| {
        is_codex(c)
            && s(c, "body").contains(LIMIT)
            && state_of(s(c, "body")).is_none()
            && s(c, "created_at") > since
    })
}

/// The JSON of the state marker in a comment body.
pub fn state_of(body: &str) -> Option<Value> {
    let start = body.find(MARK)? + MARK.len();
    let end = body[start..].find("-->")? + start;
    serde_json::from_str(body[start..end].trim()).ok()
}

/// When Codex hit its limit on this PR: its first limit notice after the
/// last review it finished ([`last_done`]); the newest notice when none is
/// after it. Empty when there is no notice.
fn limit_start(comments: &[Value], limits: &[&&Value]) -> String {
    let done = last_done(comments).unwrap_or_default();
    let at: Vec<&str> = limits.iter().map(|c| s(c, "created_at")).collect();
    at.iter()
        .filter(|t| **t > done.as_str())
        .min()
        .or_else(|| at.iter().max())
        .copied()
        .unwrap_or("")
        .to_string()
}

/// The newest limit notice of Codex in these comments (UTC), if any.
pub fn last_limit(comments: &[Value]) -> Option<String> {
    comments
        .iter()
        .filter(|c| is_codex(c) && s(c, "body").contains(LIMIT) && state_of(s(c, "body")).is_none())
        .map(|c| s(c, "created_at").to_string())
        .max()
}

/// When Codex last finished a review here (UTC): a receipt or a completed
/// state comment. Its limit is over when this is newer than the limit.
pub fn last_done(comments: &[Value]) -> Option<String> {
    comments
        .iter()
        .filter(|c| is_codex(c))
        .filter_map(|c| {
            let body = s(c, "body");
            if state_of(body).is_some_and(|st| {
                st.pointer("/code_review/status").and_then(Value::as_str) == Some("completed")
            }) {
                Some(s(c, "updated_at").to_string())
            } else if body.contains(RECEIPT) {
                Some(s(c, "created_at").to_string())
            } else {
                None
            }
        })
        .max()
}

/// Local `HH:MM` of a UTC time stamp; `??:??` when it cannot be read.
pub fn local_hm(utc: &str) -> String {
    let Some(t) = crate::inbox::secs_of(utc).and_then(|t| libc::time_t::try_from(t).ok()) else {
        return "??:??".into();
    };
    // SAFETY: localtime_r into a zeroed struct of our own.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return "??:??".into();
        }
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
}

/// Reads the PR's issue comments (REST, `user.login`, `created_at`,
/// `updated_at`, `body`). `cutoff` is the date of the PR's last commit: a
/// limit notice older than it speaks of an earlier review.
pub fn review_of(comments: &[Value], cutoff: &str) -> Review {
    let codex: Vec<&Value> = comments.iter().filter(|c| is_codex(c)).collect();
    // The state comment edited last; its newest state wins.
    let state = codex
        .iter()
        .filter_map(|c| state_of(s(c, "body")).map(|st| (s(c, "updated_at"), st)))
        .max_by(|a, b| a.0.cmp(b.0))
        .map(|(_, st)| st);
    let limits: Vec<&&Value> = codex
        .iter()
        .filter(|c| s(c, "body").contains(LIMIT) && state_of(s(c, "body")).is_none())
        .collect();
    let limit_now = limits
        .iter()
        .any(|c| !cutoff.is_empty() && s(c, "created_at") > cutoff);
    let since = limit_start(comments, &limits);
    let limit = |commit: &str| Review::Limit {
        since: since.clone(),
        commit: commit.to_string(),
    };
    let Some(st) = state else {
        return if limit_now { limit("") } else { Review::None };
    };
    let cr = st.get("code_review").cloned().unwrap_or(Value::Null);
    let commit = s(&cr, "commit_sha").to_string();
    let flag = |k: &str| cr.get(k).and_then(Value::as_bool).unwrap_or(false);
    match cr.get("status").and_then(Value::as_str) {
        // pre-review: allow stale-state — the commit goes along in Done; land compares it with the head
        Some("completed") => Review::Done {
            commit,
            findings: flag("has_any_findings"),
            unresolved: flag("has_unresolved_findings"),
        },
        Some("failed") if limit_now || !limits.is_empty() => limit(&commit),
        Some("failed") => Review::Failed { commit },
        Some(_) => Review::Running { commit },
        None if limit_now => limit(""),
        None => Review::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state(status: &str, any: bool, unresolved: bool) -> String {
        format!(
            "<!-- codex-pull-request-review-summary -->\n{MARK}{} -->\n\n<details>…",
            json!({"code_review": {"commit_sha": "c5125b9ce88e", "status": status,
                "has_any_findings": any, "has_unresolved_findings": unresolved},
                "security_review": {"commit_sha": null, "status": null}})
        )
    }

    fn comment(who: &str, at: &str, body: &str) -> Value {
        json!({"user": {"login": who}, "created_at": at, "updated_at": at, "body": body})
    }

    const BOT: &str = "chatgpt-codex-connector[bot]";
    const LIMIT_TEXT: &str = "You have reached your Codex usage limits for code reviews. You can see your limits in the [Codex usage dashboard](https://chatgpt.com/codex/cloud/settings/usage).";

    #[test]
    fn states() {
        let cut = "2026-12-20T00:00:00Z";
        let at = "2026-12-25T10:00:00Z";
        assert_eq!(review_of(&[], cut), Review::None);
        let r = review_of(&[comment(BOT, at, &state("running", false, false))], cut);
        assert_eq!(
            r,
            Review::Running {
                commit: "c5125b9ce88e".into()
            }
        );
        let r = review_of(&[comment(BOT, at, &state("completed", false, false))], cut);
        assert_eq!(r.word(), "reviewed c5125b9, no findings");
        let r = review_of(&[comment(BOT, at, &state("completed", true, true))], cut);
        assert!(matches!(
            r,
            Review::Done {
                unresolved: true,
                ..
            }
        ));
        // A failed review with the limit notice (as on brighella#33).
        let r = review_of(
            &[
                comment(BOT, at, &state("failed", true, true)),
                comment(BOT, "2026-12-25T10:00:02Z", LIMIT_TEXT),
            ],
            cut,
        );
        assert_eq!(
            r,
            Review::Limit {
                since: "2026-12-25T10:00:02Z".into(),
                commit: "c5125b9ce88e".into()
            }
        );
        assert!(
            r.word()
                .starts_with("Codex on its limit (usage limits, since "),
            "{}",
            r.word()
        );
        // The limit notice alone, after the last commit.
        assert_eq!(
            review_of(&[comment(BOT, at, LIMIT_TEXT)], cut),
            Review::Limit {
                since: at.into(),
                commit: String::new()
            }
        );
        // An old limit notice and a later completed review: the review stands.
        let r = review_of(
            &[
                comment(BOT, "2026-12-01T00:00:00Z", LIMIT_TEXT),
                comment(BOT, at, &state("completed", false, false)),
            ],
            cut,
        );
        assert!(matches!(
            r,
            Review::Done {
                findings: false,
                ..
            }
        ));
        // Failed for another reason.
        let r = review_of(&[comment(BOT, at, &state("failed", false, false))], cut);
        assert!(matches!(r, Review::Failed { .. }));
        // A person quoting the marker is not Codex.
        assert_eq!(
            review_of(&[comment("me", at, &state("completed", false, false))], cut),
            Review::None
        );
    }

    #[test]
    fn the_state_edited_last_wins() {
        let mut a = comment(BOT, "2026-12-25T10:00:00Z", &state("running", false, false));
        a["updated_at"] = json!("2026-12-25T10:00:00Z");
        let mut b = comment(
            BOT,
            "2026-12-24T10:00:00Z",
            &state("completed", false, false),
        );
        b["updated_at"] = json!("2026-12-25T10:05:00Z");
        assert!(matches!(
            review_of(&[a, b], "2026-12-20T00:00:00Z"),
            Review::Done { .. }
        ));
    }

    /// Mutant `&&` → `||` in `limit_since` survived: only Codex's own limit
    /// notice after `since` counts — not any comment of Codex's, not a state
    /// comment, not someone else's.
    #[test]
    fn only_codex_s_limit_notice_after_the_ask_counts() {
        let since = "2026-12-25T10:00:00Z";
        let later = "2026-12-25T10:01:00Z";
        assert!(limit_since(&[comment(BOT, later, LIMIT_TEXT)], since));
        assert!(!limit_since(
            &[comment(BOT, later, "Looks fine to me.")],
            since
        ));
        assert!(!limit_since(&[comment("me", later, LIMIT_TEXT)], since));
        assert!(!limit_since(
            &[comment("me", later, "@codex review")],
            since
        ));
        assert!(!limit_since(
            &[comment(BOT, later, &state("failed", false, false))],
            since
        ));
        assert!(!limit_since(
            &[comment(BOT, "2026-12-25T09:59:00Z", LIMIT_TEXT)],
            since
        ));
    }

    /// Mutant `||` → `&&` in `review_of` survived: a failed review with a
    /// limit notice older than the last commit is still usage limits.
    #[test]
    fn a_failed_review_with_an_older_limit_notice_is_the_limit() {
        let r = review_of(
            &[
                comment(BOT, "2026-12-19T10:00:00Z", LIMIT_TEXT),
                comment(BOT, "2026-12-25T10:00:00Z", &state("failed", false, false)),
            ],
            "2026-12-20T00:00:00Z",
        );
        assert!(matches!(r, Review::Limit { .. }), "{r:?}");
    }

    /// The limit began at the first notice after the last finished review
    /// (a receipt), not at an older notice before it nor at a later repeat.
    #[test]
    fn the_limit_starts_after_the_last_finished_review() {
        let receipt =
            "<!-- codex-review-receipt:v1 -->\n\nCodex Review: Didn't find any major issues.";
        let comments = [
            comment(BOT, "2026-12-24T08:00:00Z", LIMIT_TEXT),
            comment(BOT, "2026-12-25T09:00:00Z", receipt),
            comment(BOT, "2026-12-26T04:01:08Z", LIMIT_TEXT),
            comment(BOT, "2026-12-26T05:47:39Z", LIMIT_TEXT),
            comment(BOT, "2026-12-26T05:47:37Z", &state("failed", true, true)),
        ];
        match review_of(&comments, "2026-12-26T00:00:00Z") {
            Review::Limit { since, .. } => assert_eq!(since, "2026-12-26T04:01:08Z"),
            r => panic!("{r:?}"),
        }
        assert_eq!(
            last_done(&comments).as_deref(),
            Some("2026-12-25T09:00:00Z")
        );
        assert_eq!(
            last_limit(&comments).as_deref(),
            Some("2026-12-26T05:47:39Z")
        );
        assert_eq!(local_hm("not a time"), "??:??");
        assert_eq!(local_hm("2026-12-26T04:01:08Z").len(), 5);
    }
}
