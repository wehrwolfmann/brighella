//! `brighella codex-learn` — what Codex keeps finding in our pull requests,
//! sorted into the kinds of `pre-review`, so the robot can be taught what it
//! still misses.
//!
//! It reads every review comment of the Codex reviewer
//! (`chatgpt-codex-connector[bot]`, the first comment of each thread) in the
//! repositories asked (`repos/R/pulls/comments`, page by page) and every pull
//! request (`repos/R/pulls?state=all`, for when each was opened and merged),
//! and sorts each note into a kind by simple rules over its title, its text
//! and its file — words, no model. Then, per kind:
//!
//! * how many notes it has, and in which pull requests;
//! * how many came **again after a merge**: Codex found the kind in a pull
//!   request opened after an earlier pull request with the same kind had
//!   been merged — the lesson was on main, and still the mistake came back;
//! * how many came after `pre-review` knew the kind (`known since` below):
//!   those are the ones `pre-review` should have caught and did not.
//!
//! Notes no kind takes are listed with examples: candidates for new kinds.
//!
//! A list that could not be read whole (no network, a page that failed) is an
//! error, exit 1 — never an empty or short report. Reading only.

use crate::gh::{codex_title, short, Gh, CODEX};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::LazyLock;

const USAGE: &str =
    "usage: brighella codex-learn [--repo OWNER/REPO]… [--examples N] [--gh PATH] [--json]";
const DEFAULT_REPO: &str = "wehrwolfmann/brighella";
const PER_PAGE: usize = 100;
const MAX_PAGES: usize = 50;
/// `pre-review` and its first fourteen kinds were merged with #63.
const PRE_REVIEW_63: &str = "2026-12-26T00:13:23Z";

/// How a note is told to be of a kind: a pattern over its title and text
/// (lower case), and since when `pre-review` looks for the kind.
struct Rule {
    kind: &'static str,
    words: &'static str,
    known_since: Option<&'static str>,
}

/// In order: the first rule whose words are in a note takes it. The more
/// particular kinds come first (a process per item before a capped list,
/// a capped list before paging).
const RULES: &[Rule] = &[
    Rule {
        kind: "pipe-wait",
        words: r"drain\w* (the |command )?(output|pipe|stdout|stderr)|pipe draining|fill(s)? the pipe",
        known_since: None,
    },
    Rule {
        kind: "process-per-item",
        words: r"(git|separate|one) process(es)? (for|per) |launches a separate|processes even though|until after truncation|for every commit before",
        known_since: None,
    },
    Rule {
        kind: "symlink-walk",
        words: r"symlink",
        known_since: None,
    },
    Rule {
        kind: "one-axis",
        words: r"horizontal(ly)? (clipping|overflow|bounds|hidden)|vertical position|left or right edge|only (its|the) vertical",
        known_since: None,
    },
    Rule {
        kind: "wrapped-label",
        words: r"unwrap (the )?library labels?|wrapped (location )?apis?|library label|wraps? (a |an )?(location|send|vendor)",
        known_since: None,
    },
    Rule {
        kind: "systemd-service",
        words: r"systemd-run|systemd unit|transient (unit|service)",
        known_since: None,
    },
    Rule {
        kind: "non-finite",
        words: r"out-of-range (timeout|values?)|non-finite|`inf`|= inf\b|\bnan\b",
        known_since: None,
    },
    Rule {
        kind: "cargo-guess",
        words: r"target directory cargo|cargo actually used|active default-feature|activate that optional|optional dependency",
        known_since: None,
    },
    Rule {
        kind: "origin-only",
        words: r"all remotes|remote other than .origin|remote prefix|slash-containing remote|remote name|other than `origin`",
        known_since: None,
    },
    Rule {
        kind: "stale-output",
        words: r"stale (results|report|measurements|summary)|leaves the summary untouched|without renewing|freshness|may read a stale",
        known_since: None,
    },
    Rule {
        kind: "silent-cap",
        words: r"was capped|list was capped|truncates the (history|list)|beyond the first \d+ entries|no indication that entries were omitted|entries were omitted",
        known_since: None,
    },
    Rule {
        kind: "swallowed-failure",
        words: r"fail closed|silently omits?|failed .{0,40}reads? as an error|converts the failure to empty|treat(s|ing)? unreadable data as unchanged|cannot be enumerated|propagate the (command )?failure|surface the traversal failure|missing linked tables as errors",
        known_since: None,
    },
    Rule {
        kind: "first-page",
        words: r"paginat|per_page|search beyond|past the fixed cutoff|first \d+ (merged )?(prs|pull requests|results)|enough comment history|beyond the first page",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "incomplete-as-complete",
        words: r"truncated .{0,40}(as )?incomplete|cut .{0,30}as (whole|complete)",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "unknown-as-zero",
        words: r"unknown .{0,20}as zero|as unmeasured|treat(ed|ing)? .{0,30} as 0\b",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "swallowed-error",
        words: r"write failures?|surface .{0,20}(log|write)|discard(s|ed)? the (write )?error",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "stale-state",
        words: r"reset .{0,30}state|match the current head|bind .{0,30}to the current|persist the .{0,30}state",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "look-alike",
        words: r"identity|integer precision|normalize .{0,30}names|case-insensitive|whitespace-preserving",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "relative-cwd",
        words: r"before changing (its )?(cwd|working directory)|relative (local )?(remotes|paths?) (before|from)|resolve .{0,40}paths? (before|from the run)",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "path-by-slash",
        words: r"bare filename|as a direct path",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "name-collision",
        words: r"same-named|distinct result keys|same simple name|neutral basename",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "non-atomic-replace",
        words: r"restore the destination|atomic|written in place",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "env-vs-config",
        words: r"configured target directory|from a config file|\.cargo/config",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "overwrite-key",
        words: r"in each test key|overwrites? (one|the other|an earlier)|key overwrites",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "shell-quote",
        words: r"shell quot|inside existing shell quotes|quoting placeholders",
        known_since: Some(PRE_REVIEW_63),
    },
    Rule {
        kind: "guessed-parse",
        words: r"conflict delimiter|actual conflict",
        known_since: Some(PRE_REVIEW_63),
    },
];

static COMPILED: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    RULES
        .iter()
        .map(|r| Regex::new(r.words).expect("a valid pattern"))
        .collect()
});

/// The kind of a note, if a rule takes it: by its title first (what Codex
/// asks to change), by its text only when no rule takes the title — the
/// text tells the consequences, and they look alike across kinds.
pub fn kind_of(title: &str, body: &str) -> Option<&'static str> {
    let find = |t: &str| {
        let t = t.to_lowercase();
        RULES
            .iter()
            .zip(COMPILED.iter())
            .find(|(_, re)| re.is_match(&t))
            .map(|(r, _)| r.kind)
    };
    find(title).or_else(|| find(body))
}

/// One Codex note.
#[derive(Serialize, Clone, Debug)]
pub struct Note {
    pub repo: String,
    pub pr: u64,
    pub place: String,
    pub title: String,
    pub created_at: String,
    pub kind: Option<&'static str>,
}

/// A pull request: when it was opened and merged.
#[derive(Clone, Debug, Default)]
pub struct Pr {
    pub created_at: String,
    pub merged_at: Option<String>,
}

#[derive(Serialize, Debug, Clone)]
pub struct KindRow {
    pub kind: &'static str,
    pub notes: usize,
    /// Each note: `repo#PR place — title`.
    pub items: Vec<String>,
    pub prs: Vec<String>,
    /// Notes in a PR opened after an earlier PR with this kind was merged.
    pub repeats_after_merge: usize,
    pub repeats: Vec<String>,
    /// Notes made after `pre-review` looked for this kind (missed by it).
    pub missed_by_pre_review: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_since: Option<&'static str>,
}

#[derive(Serialize, Debug, Default)]
pub struct Learn {
    pub repos: Vec<String>,
    pub notes: usize,
    pub sorted: usize,
    pub kinds: Vec<KindRow>,
    /// Notes no kind takes: candidates for new kinds.
    pub unsorted: Vec<Note>,
    pub errors: Vec<String>,
}

fn pr_number(c: &Value) -> Option<u64> {
    c["pull_request_url"]
        .as_str()?
        .rsplit('/')
        .next()?
        .parse()
        .ok()
}

/// The Codex notes of one repository's review comments.
pub fn notes_of(repo: &str, comments: &[Value]) -> Vec<Note> {
    comments
        .iter()
        .filter(|c| c["user"]["login"].as_str() == Some(CODEX) && c["in_reply_to_id"].is_null())
        .filter_map(|c| {
            let pr = pr_number(c)?;
            let body = c["body"].as_str().unwrap_or("");
            let title = codex_title(body);
            let line = c["original_line"]
                .as_u64()
                .or_else(|| c["line"].as_u64())
                .map(|l| format!(":{l}"))
                .unwrap_or_default();
            Some(Note {
                repo: repo.to_string(),
                pr,
                place: format!("{}{line}", c["path"].as_str().unwrap_or("")),
                kind: kind_of(&title, body),
                title,
                created_at: c["created_at"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect()
}

/// The pull requests of a repository by number.
pub fn prs_of(list: &[Value]) -> BTreeMap<u64, Pr> {
    list.iter()
        .filter_map(|p| {
            Some((
                p["number"].as_u64()?,
                Pr {
                    created_at: p["created_at"].as_str().unwrap_or("").to_string(),
                    merged_at: p["merged_at"].as_str().map(str::to_string),
                },
            ))
        })
        .collect()
}

/// The table: notes per kind, repeats after a merge, misses of pre-review.
pub fn learn(notes: Vec<Note>, prs: &BTreeMap<(String, u64), Pr>) -> Learn {
    let mut out = Learn {
        notes: notes.len(),
        sorted: notes.iter().filter(|n| n.kind.is_some()).count(),
        ..Learn::default()
    };
    let key = |n: &Note| format!("{}#{}", short_repo(&n.repo), n.pr);
    for r in RULES {
        let of: Vec<&Note> = notes.iter().filter(|n| n.kind == Some(r.kind)).collect();
        if of.is_empty() {
            continue;
        }
        let mut pr_list: Vec<String> = of.iter().map(|n| key(n)).collect();
        pr_list.sort();
        pr_list.dedup();
        let mut repeats = Vec::new();
        let mut again = 0;
        for n in &of {
            let opened = prs
                .get(&(n.repo.clone(), n.pr))
                .map(|p| p.created_at.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(n.created_at.as_str());
            // an earlier PR of the same repository with this kind, merged
            // before this PR was opened
            let lesson = of.iter().find(|m| {
                m.repo == n.repo
                    && m.pr != n.pr
                    && prs
                        .get(&(m.repo.clone(), m.pr))
                        .and_then(|p| p.merged_at.as_deref())
                        .is_some_and(|merged| merged < opened)
            });
            if let Some(m) = lesson {
                again += 1;
                repeats.push(format!("{} (after #{})", key(n), m.pr));
            }
        }
        repeats.sort();
        repeats.dedup();
        let missed = r
            .known_since
            .map(|since| of.iter().filter(|n| n.created_at.as_str() > since).count())
            .unwrap_or(0);
        out.kinds.push(KindRow {
            kind: r.kind,
            notes: of.len(),
            prs: pr_list,
            items: of
                .iter()
                .map(|n| format!("{} {} — {}", key(n), n.place, n.title))
                .collect(),
            repeats_after_merge: again,
            repeats,
            missed_by_pre_review: missed,
            known_since: r.known_since,
        });
    }
    out.kinds
        .sort_by(|a, b| b.notes.cmp(&a.notes).then(a.kind.cmp(b.kind)));
    let mut unsorted: Vec<Note> = notes.into_iter().filter(|n| n.kind.is_none()).collect();
    unsorted.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    out.unsorted = unsorted;
    out
}

fn short_repo(r: &str) -> &str {
    r.rsplit('/').next().unwrap_or(r)
}

/// Reads the notes and pull requests of `repos` and sorts them.
pub fn run(g: &Gh, repos: &[String]) -> Learn {
    let mut notes = Vec::new();
    let mut prs = BTreeMap::new();
    let mut errors = Vec::new();
    for r in repos {
        match g.api_pages(&format!("repos/{r}/pulls/comments"), PER_PAGE, MAX_PAGES) {
            Ok(c) => notes.extend(notes_of(r, &c)),
            Err(cut) => errors.push(format!(
                "{r}: review comments cut after {} ({}): no report from a part",
                cut.got.len(),
                cut.error
            )),
        }
        match g.api_pages(&format!("repos/{r}/pulls?state=all"), PER_PAGE, MAX_PAGES) {
            Ok(list) => {
                for (n, p) in prs_of(&list) {
                    prs.insert((r.clone(), n), p);
                }
            }
            Err(cut) => errors.push(format!(
                "{r}: pull requests cut after {} ({})",
                cut.got.len(),
                cut.error
            )),
        }
    }
    let mut l = learn(notes, &prs);
    l.repos = repos.to_vec();
    l.errors = errors;
    l
}

pub fn render(l: &Learn, examples: usize) -> String {
    let mut o = format!(
        "codex-learn: {} Codex notes in {}; {} sorted into kinds, {} in none\n",
        l.notes,
        l.repos.join(", "),
        l.sorted,
        l.notes - l.sorted
    );
    for e in &l.errors {
        o.push_str(&format!("  ! {e}\n"));
    }
    if !l.kinds.is_empty() {
        o.push_str(&format!(
            "{:<24} {:>5} {:>14} {:>13}  {}\n",
            "kind", "notes", "again-after", "missed-by", "pull requests"
        ));
        o.push_str(&format!(
            "{:<24} {:>5} {:>14} {:>13}\n",
            "", "", "a merge", "pre-review"
        ));
    }
    for k in &l.kinds {
        let missed = if k.known_since.is_some() {
            k.missed_by_pre_review.to_string()
        } else {
            "new".to_string()
        };
        o.push_str(&format!(
            "{:<24} {:>5} {:>14} {:>13}  {}\n",
            k.kind,
            k.notes,
            k.repeats_after_merge,
            missed,
            k.prs.join(" ")
        ));
    }
    let again: Vec<&KindRow> = l
        .kinds
        .iter()
        .filter(|k| k.repeats_after_merge > 0)
        .collect();
    if !again.is_empty() {
        o.push_str("Came back after a merge (pre-review did not stop them):\n");
        for k in again {
            o.push_str(&format!("  {}: {}\n", k.kind, k.repeats.join(", ")));
        }
    }
    if !l.unsorted.is_empty() {
        let n = examples.min(l.unsorted.len());
        o.push_str(&format!(
            "In no kind — candidates for new kinds ({n} of {}, newest first):\n",
            l.unsorted.len()
        ));
        for u in l.unsorted.iter().take(n) {
            o.push_str(&format!(
                "  {}#{} {}  {}\n",
                short_repo(&u.repo),
                u.pr,
                u.place,
                short(&u.title, 100)
            ));
        }
    }
    o
}

pub fn main(args: &[String]) -> i32 {
    let mut repos = Vec::new();
    let mut json = false;
    let mut gh_prog = "gh".to_string();
    let mut examples = 15usize;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repo" | "--gh" | "--examples" => {
                let Some(v) = it.next() else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                match a.as_str() {
                    "--repo" => {
                        if v.split('/').filter(|p| !p.is_empty()).count() != 2 {
                            eprintln!("brighella codex-learn: --repo {v}: not OWNER/REPO");
                            return 2;
                        }
                        repos.push(v.clone());
                    }
                    "--examples" => match v.parse() {
                        Ok(n) => examples = n,
                        Err(_) => {
                            eprintln!("brighella codex-learn: --examples {v}: not a number");
                            return 2;
                        }
                    },
                    _ => gh_prog = v.clone(),
                }
            }
            "--json" => json = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("brighella codex-learn: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    if repos.is_empty() {
        repos.push(DEFAULT_REPO.to_string());
    }
    let l = run(&Gh::new(&gh_prog), &repos);
    if json {
        match serde_json::to_string_pretty(&l) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("brighella codex-learn: {e}");
                return 1;
            }
        }
    } else {
        print!("{}", render(&l, examples));
    }
    if l.errors.is_empty() {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests;
