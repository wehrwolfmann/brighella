//! Where Codex's findings stand, from the PR's review threads.
//!
//! Codex's own summary says `has_unresolved_findings` and keeps saying it
//! after the code was fixed; it does not tell "nobody did anything" from
//! "fixed, only the threads are not closed". The review threads do: each
//! Codex note is a thread (GraphQL `reviewThreads`) with `isResolved`,
//! `isOutdated` and the commit its first comment was made on
//! (`originalCommit`). A thread not resolved whose commit is still the head
//! was not addressed at all; one made on an older commit has commits after
//! it (likely a fix) and only waits for an answer or for being resolved.

use serde_json::Value;

/// Codex's notes of one PR, counted by where they stand.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Findings {
    /// Threads Codex started that are resolved.
    pub resolved: usize,
    /// Open threads with no commit in the branch after them.
    pub not_addressed: usize,
    /// Open threads with commits after them (answer or resolve them).
    pub open_since: usize,
}

fn s<'a>(v: &'a Value, p: &str) -> &'a str {
    v.pointer(p).and_then(Value::as_str).unwrap_or("")
}

impl Findings {
    /// Counts the threads Codex started. `head` is the PR's head commit,
    /// `last_commit_at` the date of its last commit: a thread whose first
    /// comment carries no commit is "since" when it is older than that.
    pub fn of(threads: &[Value], head: &str, last_commit_at: &str) -> Findings {
        let mut f = Findings::default();
        for t in threads {
            let Some(first) = t.pointer("/comments/nodes/0") else {
                continue;
            };
            if !s(first, "/author/login").starts_with(super::CODEX) {
                continue;
            }
            if t.get("isResolved").and_then(Value::as_bool) == Some(true) {
                f.resolved += 1;
                continue;
            }
            let commit = Some(s(first, "/originalCommit/oid"))
                .filter(|c| !c.is_empty())
                .unwrap_or(s(first, "/commit/oid"));
            let outdated = t.get("isOutdated").and_then(Value::as_bool) == Some(true);
            let since = if outdated {
                true
            } else if !commit.is_empty() && !head.is_empty() {
                commit != head
            } else {
                let at = s(first, "/createdAt");
                !at.is_empty() && !last_commit_at.is_empty() && at < last_commit_at
            };
            if since {
                f.open_since += 1;
            } else {
                f.not_addressed += 1;
            }
        }
        f
    }

    pub fn total(&self) -> usize {
        self.resolved + self.not_addressed + self.open_since
    }

    /// Whether every thread of Codex's is resolved (none at all counts too).
    pub fn all_resolved(&self) -> bool {
        self.not_addressed == 0 && self.open_since == 0
    }

    /// "findings resolved", "findings open, commits since (answer/resolve
    /// the threads)", "findings not addressed" — with the counts.
    pub fn word(&self) -> String {
        let th = |n: usize| format!("{n} thread{}", if n == 1 { "" } else { "s" });
        if self.total() == 0 {
            return "findings, but no review threads of Codex's (see its review)".into();
        }
        if self.not_addressed > 0 {
            let mut w = format!(
                "findings not addressed: {} open, no commits since",
                th(self.not_addressed)
            );
            if self.open_since > 0 {
                w += &format!("; {} open with commits since", th(self.open_since));
            }
            return w;
        }
        if self.open_since > 0 {
            return format!(
                "findings open, commits since (answer/resolve the threads): {} open",
                th(self.open_since)
            );
        }
        format!("findings resolved ({})", th(self.resolved))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HEAD: &str = "798e68c1a5b1a94163277c0612bded87e608d336";
    const OLD: &str = "6be99761aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const CODEX: &str = "chatgpt-codex-connector";

    fn thread(resolved: bool, outdated: bool, who: &str, orig: &str) -> Value {
        json!({"isResolved": resolved, "isOutdated": outdated, "path": "a.rs",
            "comments": {"nodes": [{"author": {"login": who},
                "createdAt": "2026-12-26T03:10:46Z", "body": "**P2** x",
                "commit": {"oid": HEAD}, "originalCommit": {"oid": orig}}]}})
    }

    #[test]
    fn resolved_open_since_and_not_addressed() {
        // All closed (as #72 after the answers of 26.12).
        let f = Findings::of(
            &[
                thread(true, true, CODEX, OLD),
                thread(true, false, CODEX, HEAD),
            ],
            HEAD,
            "",
        );
        assert_eq!(f.word(), "findings resolved (2 threads)");
        assert!(f.all_resolved());
        // Open, made on an older commit: fixed perhaps, threads not closed.
        // `commit` moves along to the head; `originalCommit` does not.
        let f = Findings::of(&[thread(false, false, CODEX, OLD)], HEAD, "");
        assert_eq!(f.open_since, 1);
        assert_eq!(
            f.word(),
            "findings open, commits since (answer/resolve the threads): 1 thread open"
        );
        // Outdated counts as "since" even with the head as its commit.
        let f = Findings::of(&[thread(false, true, CODEX, HEAD)], HEAD, "");
        assert_eq!(f.open_since, 1);
        // Open on the head itself: nothing done.
        let f = Findings::of(
            &[
                thread(false, false, CODEX, HEAD),
                thread(false, false, CODEX, OLD),
            ],
            HEAD,
            "",
        );
        assert_eq!(
            f.word(),
            "findings not addressed: 1 thread open, no commits since; 1 thread open with commits since"
        );
        assert!(!f.all_resolved());
        // A person's thread is no finding of Codex's.
        let f = Findings::of(&[thread(false, false, "someone", HEAD)], HEAD, "");
        assert_eq!(f.total(), 0);
        assert!(f.word().contains("no review threads"));
    }

    #[test]
    fn without_a_commit_the_dates_decide() {
        let mut t = thread(false, false, CODEX, "");
        t["comments"]["nodes"][0]["commit"] = Value::Null;
        let f = Findings::of(std::slice::from_ref(&t), HEAD, "2026-12-26T05:00:00Z");
        assert_eq!(f.open_since, 1, "a commit came after the note");
        let f = Findings::of(&[t], HEAD, "2026-12-26T01:00:00Z");
        assert_eq!(f.not_addressed, 1, "the note is newer than the last commit");
    }
}
