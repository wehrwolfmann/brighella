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
    /// Out of quota: no review was made.
    Limit,
    /// Finished without a review, for another reason.
    Failed { commit: String },
}

impl Review {
    pub fn word(&self) -> String {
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
            } => format!(
                "reviewed {}, findings{}",
                c(commit),
                if *unresolved {
                    " (unresolved)"
                } else {
                    " (resolved)"
                }
            ),
            Review::Limit => "no review: Codex usage limits reached".into(),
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
    let Some(st) = state else {
        return if limit_now {
            Review::Limit
        } else {
            Review::None
        };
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
        Some("failed") if limit_now || !limits.is_empty() => Review::Limit,
        Some("failed") => Review::Failed { commit },
        Some(_) => Review::Running { commit },
        None if limit_now => Review::Limit,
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
        assert_eq!(r, Review::Limit);
        // The limit notice alone, after the last commit.
        assert_eq!(
            review_of(&[comment(BOT, at, LIMIT_TEXT)], cut),
            Review::Limit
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
        assert_eq!(r, Review::Limit);
    }
}
