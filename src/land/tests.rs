//! `land` on a fake `gh` and real git: a bare `origin` in target/, a clone
//! of it as the checkout, and a `gh` that answers from files and from the
//! bare repository (heads, files of a PR) and merges by squashing into it.

use super::*;
use std::os::unix::fs::PermissionsExt;

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

const FAKE_GH: &str = r#"#!/bin/sh
G="git --git-dir=$D/origin.git"
echo "$*" >> "$D/gh.log"
arg_after() { k=$1; shift; while [ $# -gt 0 ]; do [ "$1" = "$k" ] && { echo "$2"; return; }; shift; done; }
num() { for a in "$@"; do case "$a" in number=*) echo "${a#number=}";; esac; done; }
case "$1 $2" in
  "repo view") echo o/r ;;
  "pr list")
    printf '['; sep=''
    for p in "$D"/pr/*; do
      [ "$(cat "$p/state")" = OPEN ] || continue
      printf '%s{"number":%s}' "$sep" "$(basename "$p")"; sep=','
    done
    echo ']' ;;
  "pr view")
    P="$D/pr/$3"; [ -d "$P" ] || { echo "no PR $3" >&2; exit 1; }
    head=$(cat "$P/head"); base=$(cat "$P/base")
    oid=$($G rev-parse -q --verify "refs/heads/$head" || echo 0000000000)
    case "$(cat "$P/ci")" in
      green) ci='[{"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"SUCCESS"}]' ;;
      red) ci='[{"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"FAILURE"}]' ;;
      *) ci='[]' ;;
    esac
    files=$($G diff --name-only "refs/heads/$base...refs/heads/$head" 2>/dev/null | sed 's/.*/{"path":"&"}/' | paste -sd, -)
    printf '{"number":%s,"title":"PR %s","state":"%s","isDraft":false,"headRefName":"%s","baseRefName":"%s","headRefOid":"%s","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","statusCheckRollup":%s,"files":[%s],"commits":[{"committedDate":"2026-12-20T00:00:00Z"}],"isCrossRepository":%s}\n' \
      "$3" "$3" "$(cat "$P/state")" "$head" "$base" "$oid" "$ci" "$files" "$(cat "$P/fork" 2>/dev/null || echo false)" ;;
  "pr merge")
    P="$D/pr/$3"; head=$(cat "$P/head"); base=$(cat "$P/base")
    oid=$($G rev-parse "refs/heads/$head")
    [ "$(arg_after --match-head-commit "$@")" = "$oid" ] || { echo "head moved" >&2; exit 1; }
    W="$D/merger-$3"; rm -rf "$W"
    git clone -q "$D/origin.git" "$W" 2>/dev/null && cd "$W" && git checkout -q "$base" \
      && git merge -q --squash "origin/$head" >/dev/null \
      && git -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q -m "PR $3" \
      && git push -q origin "HEAD:$base" && git push -q origin --delete "$head" || exit 1
    echo MERGED > "$P/state" ;;
  "api graphql")
    f="$D/pr/$(num "$@")/threads.json"
    case " $* " in *" after=c1 "*) f="$D/pr/$(num "$@")/threads2.json" ;; esac
    if [ -f "$f" ]; then cat "$f"; else echo '{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[]}}}}}'; fi ;;
  *) echo "fake gh: $*" >&2; exit 1 ;;
esac
"#;

struct Lab {
    dir: PathBuf,
    work: PathBuf,
    gh: String,
}

fn changelog(lines: &[&str]) -> String {
    let mut s = String::from("# Changelog\n\n## Unreleased\n\n");
    for l in lines {
        s += &format!("- {l}\n");
    }
    s + "- base entry\n"
}

impl Lab {
    fn new(name: &str) -> Lab {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/land-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("pr")).unwrap();
        git(&dir, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        git(&dir, &["clone", "-q", "origin.git", "work"]);
        let work = dir.join("work");
        for (k, v) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
        ] {
            git(&work, &["config", k, v]);
        }
        git(&work, &["checkout", "-q", "-b", "main"]);
        std::fs::create_dir_all(work.join("src")).unwrap();
        std::fs::write(work.join(CHANGELOG), changelog(&[])).unwrap();
        for f in ["a", "b", "c", "d"] {
            std::fs::write(
                work.join(format!("src/{f}.rs")),
                format!("{f}1\n{f}2\n{f}3\n"),
            )
            .unwrap();
        }
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-q", "-m", "start"]);
        git(&work, &["push", "-q", "origin", "main"]);
        git(&work, &["checkout", "-q", "--detach"]);
        let gh_path = dir.join("gh");
        std::fs::write(
            &gh_path,
            FAKE_GH.replacen(
                "#!/bin/sh\n",
                &format!("#!/bin/sh\nD='{}'\n", dir.display()),
                1,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        Lab {
            gh: gh_path.to_string_lossy().into_owned(),
            dir,
            work,
        }
    }

    /// A commit on `branch` (made from origin's `from`) with these files, pushed.
    fn commit(&self, branch: &str, from: &str, files: &[(&str, String)]) {
        git(&self.work, &["fetch", "-q", "origin"]);
        git(
            &self.work,
            &["checkout", "-q", "-B", branch, &format!("origin/{from}")],
        );
        for (p, text) in files {
            std::fs::write(self.work.join(p), text).unwrap();
        }
        git(&self.work, &["add", "-A"]);
        git(&self.work, &["commit", "-q", "-m", &format!("on {branch}")]);
        git(
            &self.work,
            &["push", "-q", "origin", &format!("HEAD:{branch}")],
        );
        git(&self.work, &["checkout", "-q", "--detach"]);
    }

    /// A PR `n` of branch `head` into main with CI `ci`.
    fn pr(&self, n: u64, head: &str, ci: &str) {
        let p = self.dir.join(format!("pr/{n}"));
        std::fs::create_dir_all(&p).unwrap();
        for (k, v) in [
            ("head", head),
            ("base", "main"),
            ("state", "OPEN"),
            ("ci", ci),
        ] {
            std::fs::write(p.join(k), format!("{v}\n")).unwrap();
        }
    }

    fn threads(&self, n: u64, threads: &[String]) {
        std::fs::write(
            self.dir.join(format!("pr/{n}/threads.json")),
            format!(
                r#"{{"data":{{"repository":{{"pullRequest":{{"reviewThreads":{{"nodes":[{}]}}}}}}}}}}"#,
                threads.join(",")
            ),
        )
        .unwrap();
    }

    fn opts(&self) -> Opts {
        Opts {
            gh: self.gh.clone(),
            git: "git".into(),
            repo: Some("o/r".into()),
            checkout: self.work.clone(),
            work_dir: self.dir.join("wt"),
            ci_timeout: Duration::from_secs(5),
            poll: Duration::from_millis(10),
            no_checks_grace: Duration::ZERO,
            mergeable_timeout: Duration::from_secs(2),
        }
    }

    fn origin(&self, args: &[&str]) -> String {
        let mut a = vec!["--git-dir=origin.git"];
        a.extend_from_slice(args);
        git(&self.dir, &a)
    }

    fn head_of(&self, branch: &str) -> String {
        self.origin(&["rev-parse", &format!("refs/heads/{branch}")])
    }

    fn gh_log(&self) -> String {
        std::fs::read_to_string(self.dir.join("gh.log")).unwrap_or_default()
    }

    fn own_worktrees_left(&self) -> Vec<String> {
        std::fs::read_dir(self.dir.join("wt"))
            .map(|d| {
                d.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.starts_with("land-"))
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn thread(resolved: bool, path: &str, comments: &[(&str, &str, &str)]) -> String {
    let c: Vec<String> = comments
        .iter()
        .map(|(who, at, body)| {
            serde_json::json!({"author": {"login": who}, "createdAt": at, "body": body}).to_string()
        })
        .collect();
    format!(
        r#"{{"isResolved":{resolved},"path":"{path}","comments":{{"nodes":[{}]}}}}"#,
        c.join(",")
    )
}

const NOTE: &str = "**<sub><sub>![P2 Badge](https://img.shields.io/badge/P2-yellow?style=flat)</sub></sub>  Treat a bare filename as a direct path**\n\nWhen a jar is…";

// ---------------------------------------------------------------- small parts

#[test]
fn checks_are_green_red_running_or_none() {
    let v = |s: &str| serde_json::from_str::<Value>(s).unwrap();
    assert_eq!(ci_of(&Value::Null), Ci::None);
    assert_eq!(ci_of(&v("[]")), Ci::None);
    assert_eq!(
        ci_of(&v(
            r#"[{"__typename":"CheckRun","name":"a","status":"COMPLETED","conclusion":"SUCCESS"},
               {"__typename":"CheckRun","name":"b","status":"COMPLETED","conclusion":"SKIPPED"},
               {"__typename":"StatusContext","context":"c","state":"SUCCESS"}]"#
        )),
        Ci::Green(3)
    );
    assert_eq!(
        ci_of(&v(
            r#"[{"__typename":"CheckRun","name":"a","status":"IN_PROGRESS","conclusion":""},
               {"__typename":"StatusContext","context":"c","state":"PENDING"}]"#
        )),
        Ci::Running(2)
    );
    // One failure is red even while others still run.
    assert_eq!(
        ci_of(&v(
            r#"[{"__typename":"CheckRun","name":"a","status":"IN_PROGRESS","conclusion":""},
               {"__typename":"CheckRun","name":"Build and test","status":"COMPLETED","conclusion":"FAILURE"},
               {"__typename":"StatusContext","context":"ci/x","state":"ERROR"}]"#
        )),
        Ci::Red(vec!["Build and test".into(), "ci/x".into()])
    );
}

#[test]
fn a_codex_note_title_loses_its_badge() {
    assert_eq!(note_title(NOTE), "Treat a bare filename as a direct path");
    assert_eq!(note_title("plain words\nmore"), "plain words");
}

#[test]
fn unanswered_codex_notes() {
    let at_new = "2026-12-24T00:00:00Z";
    let at_old = "2026-12-01T00:00:00Z";
    let v: Value = serde_json::from_str(&format!(
        r#"{{"data":{{"repository":{{"pullRequest":{{"reviewThreads":{{"nodes":[{}]}}}}}}}}}}"#,
        [
            thread(false, "a.rs", &[(CODEX, at_new, NOTE)]),
            thread(false, "b.rs", &[(CODEX, at_old, "**Old**")]),
            // answered by a person
            thread(
                false,
                "c.rs",
                &[(CODEX, at_new, "**x**"), ("me", at_new, "fixed")]
            ),
            // resolved
            thread(true, "d.rs", &[(CODEX, at_new, "**y**")]),
            // Codex answering itself is no answer
            thread(
                false,
                "e.rs",
                &[(CODEX, at_new, "**z**"), (CODEX, at_new, "again")]
            ),
            // a person's thread is not a Codex note
            thread(false, "f.rs", &[("someone", at_new, "hm")]),
        ]
        .join(",")
    ))
    .unwrap();
    let n = unanswered_codex(&v, "2026-12-20T00:00:00Z");
    let got: Vec<(&str, bool)> = n.iter().map(|n| (n.path.as_str(), n.newer)).collect();
    assert_eq!(got, [("a.rs", true), ("b.rs", false), ("e.rs", true)]);
    assert!(codex_stop(&n).unwrap().contains("2 unanswered"));
    assert_eq!(codex_stop(&n[1..2]), None);
}

fn pr_with(n: u64, head: &str, base: &str, files: &[&str]) -> Pr {
    Pr {
        number: n,
        title: String::new(),
        state: "OPEN".into(),
        draft: false,
        head: head.into(),
        base: base.into(),
        head_oid: String::new(),
        mergeable: String::new(),
        merge_state: String::new(),
        ci: Ci::None,
        files: files.iter().map(|f| f.to_string()).collect(),
        last_commit_at: String::new(),
        fork: false,
    }
}

#[test]
fn order_fewer_shared_files_first_and_a_stack_after_its_base() {
    let prs = [
        pr_with(30, "x", "main", &["CHANGELOG.md", "src/lib.rs", "src/a.rs"]),
        pr_with(31, "y", "main", &["CHANGELOG.md", "src/lib.rs"]),
        pr_with(32, "z", "main", &["CHANGELOG.md", "src/z.rs"]),
        // stacked on 30, and alone in its files
        pr_with(29, "w", "x", &["src/w.rs"]),
    ];
    assert_eq!(merge_order(&prs), [32, 30, 29, 31]);
}

#[test]
fn apply_list_parses() {
    assert_eq!(parse_list("32,34, #35").unwrap(), [32, 34, 35]);
    assert!(parse_list("32,x").is_err());
}

// ---------------------------------------------------------------- --plan

#[test]
fn plan_tells_ci_conflicts_codex_and_order() {
    let lab = Lab::new("plan");
    // green, no conflict
    lab.commit("p1", "main", &[("src/d.rs", "d1 p1\nd2\nd3\n".into())]);
    lab.pr(1, "p1", "green");
    // red, only CHANGELOG conflicts
    lab.commit(
        "p2",
        "main",
        &[
            (CHANGELOG, changelog(&["two"])),
            ("src/b.rs", "b1\nb2 p2\nb3\n".into()),
        ],
    );
    lab.pr(2, "p2", "red");
    // green, only CHANGELOG conflicts: ready
    lab.commit(
        "p3",
        "main",
        &[
            (CHANGELOG, changelog(&["three"])),
            ("src/c.rs", "c1 p3\nc2\nc3\n".into()),
        ],
    );
    lab.pr(3, "p3", "green");
    // a conflict in the code
    lab.commit(
        "p4",
        "main",
        &[
            (CHANGELOG, changelog(&["four"])),
            ("src/a.rs", "a1 p4\na2\na3\n".into()),
        ],
    );
    lab.pr(4, "p4", "green");
    // Codex notes: one newer than the last commit, unanswered; shares b.rs with p2
    lab.commit("p5", "main", &[("src/b.rs", "b1\nb2\nb3 p5\n".into())]);
    lab.pr(5, "p5", "green");
    lab.threads(
        5,
        &[
            thread(false, "src/b.rs", &[(CODEX, "2026-12-24T01:00:00Z", NOTE)]),
            thread(
                false,
                "src/b.rs",
                &[(CODEX, "2026-12-01T01:00:00Z", "**Old one**")],
            ),
            thread(
                false,
                "src/b.rs",
                &[
                    (CODEX, "2026-12-24T01:00:00Z", "**Answered**"),
                    ("me", "2026-12-24T02:00:00Z", "done"),
                ],
            ),
        ],
    );
    // main moves on: a CHANGELOG line and a change in a.rs
    lab.commit(
        "main",
        "main",
        &[
            (CHANGELOG, changelog(&["landed"])),
            ("src/a.rs", "a1 main\na2\na3\n".into()),
        ],
    );

    let p = plan(&lab.opts(), &[]).unwrap();
    let row = |n: u64| p.rows.iter().find(|r| r.pr.number == n).unwrap();
    assert_eq!(p.rows.len(), 5);
    assert_eq!(row(1).conflict, Conflict::None);
    assert_eq!(row(1).pr.ci, Ci::Green(1));
    assert!(row(1).blockers.is_empty());
    assert_eq!(row(2).conflict, Conflict::ChangelogOnly);
    assert_eq!(row(2).pr.ci, Ci::Red(vec!["build".into()]));
    assert_eq!(row(3).conflict, Conflict::ChangelogOnly);
    assert!(row(3).blockers.is_empty(), "{:?}", row(3).blockers);
    assert_eq!(
        row(4).conflict,
        Conflict::Code(vec![CHANGELOG.into(), "src/a.rs".into()])
    );
    assert_eq!(row(5).codex.len(), 2);
    assert_eq!(row(5).conflict, Conflict::None);
    assert!(row(5)
        .blockers
        .iter()
        .any(|b| b.contains("1 unanswered Codex")));
    assert_eq!(p.order, [1, 3, 4, 2, 5]);
    assert_eq!(p.ready(), [1, 3]);
    let text = render_plan(&p);
    assert!(
        text.contains("Ready now: brighella land --apply 1,3 --repo o/r"),
        "{text}"
    );
    assert!(text.contains("shared with #5 (src/b.rs)"), "{text}");
    assert!(
        text.contains("Treat a bare filename as a direct path (newer"),
        "{text}"
    );
    // It only looked: no branch moved, nothing merged.
    let log = lab.gh_log();
    assert!(!log.contains("pr merge"), "{log}");
    assert_eq!(lab.own_worktrees_left(), Vec::<String>::new());
}

// ---------------------------------------------------------------- --apply

#[test]
fn apply_unites_changelog_and_merges_only_the_list() {
    let lab = Lab::new("apply-merge");
    lab.commit(
        "p1",
        "main",
        &[
            (CHANGELOG, changelog(&["one"])),
            ("src/b.rs", "b1 p1\nb2\nb3\n".into()),
        ],
    );
    lab.pr(1, "p1", "green");
    // An answered note and one older than the last commit do not stop it.
    lab.threads(
        1,
        &[
            thread(
                false,
                "src/b.rs",
                &[
                    (CODEX, "2026-12-24T00:00:00Z", "**x**"),
                    ("me", "2026-12-24T01:00:00Z", "ok"),
                ],
            ),
            thread(
                false,
                "src/b.rs",
                &[(CODEX, "2026-12-01T00:00:00Z", "**old**")],
            ),
        ],
    );
    lab.commit(
        "p2",
        "main",
        &[
            (CHANGELOG, changelog(&["two"])),
            ("src/c.rs", "c1 p2\nc2\nc3\n".into()),
        ],
    );
    lab.pr(2, "p2", "green");
    // p2 is checked out in a worktree of the checkout: land uses it.
    let user_wt = lab.dir.join("user-p2");
    git(
        &lab.work,
        &["worktree", "add", "-q", &user_wt.to_string_lossy(), "p2"],
    );
    lab.commit(
        "p3",
        "main",
        &[
            (CHANGELOG, changelog(&["three"])),
            ("src/d.rs", "d1 p3\nd2\nd3\n".into()),
        ],
    );
    lab.pr(3, "p3", "green");
    let p3_before = lab.head_of("p3");

    let out = apply(&lab.opts(), &[1, 2]).unwrap();
    assert_eq!(out, [(1, Outcome::Merged), (2, Outcome::Merged)]);
    let main_log = lab.origin(&["log", "--format=%s", "main"]);
    assert_eq!(
        main_log.lines().collect::<Vec<_>>(),
        ["PR 2", "PR 1", "start"]
    );
    let cl = lab.origin(&["show", &format!("main:{CHANGELOG}")]);
    assert!(
        cl.contains("- one") && cl.contains("- two") && cl.contains("- base entry"),
        "{cl}"
    );
    assert!(!cl.contains("<<<<<<<") && !cl.contains(">>>>>>>"), "{cl}");
    assert_eq!(lab.origin(&["show", "main:src/c.rs"]), "c1 p2\nc2\nc3");
    // The PR outside the list is untouched.
    assert_eq!(lab.head_of("p3"), p3_before);
    assert_eq!(
        std::fs::read_to_string(lab.dir.join("pr/3/state")).unwrap(),
        "OPEN\n"
    );
    let log = lab.gh_log();
    assert!(
        !log.lines()
            .any(|l| l.starts_with("pr view 3") || l.starts_with("pr merge 3")),
        "{log}"
    );
    // Our own worktree is gone; the user's one stays, rebased.
    assert_eq!(lab.own_worktrees_left(), Vec::<String>::new());
    let wt_cl = std::fs::read_to_string(user_wt.join(CHANGELOG)).unwrap();
    assert!(
        wt_cl.contains("- one") && wt_cl.contains("- two"),
        "{wt_cl}"
    );
}

#[test]
fn apply_stops_on_a_conflict_in_code() {
    let lab = Lab::new("apply-code");
    lab.commit("p1", "main", &[("src/a.rs", "a1 p1\na2\na3\n".into())]);
    lab.pr(1, "p1", "green");
    lab.commit("p2", "main", &[("src/c.rs", "c1 p2\nc2\nc3\n".into())]);
    lab.pr(2, "p2", "green");
    lab.commit("main", "main", &[("src/a.rs", "a1 main\na2\na3\n".into())]);
    let p1_before = lab.head_of("p1");

    let out = apply(&lab.opts(), &[1, 2]).unwrap();
    match &out[0] {
        (1, Outcome::Stopped(why)) => assert_eq!(why, "conflict in code: src/a.rs"),
        o => panic!("{o:?}"),
    }
    assert_eq!(out[1], (2, Outcome::NotStarted));
    assert_eq!(lab.head_of("p1"), p1_before);
    assert!(!lab.gh_log().contains("pr merge"));
    assert_eq!(lab.own_worktrees_left(), Vec::<String>::new());
    assert!(render_outcomes(&out).contains("#2     not started"));
}

#[test]
fn apply_stops_on_red_ci() {
    let lab = Lab::new("apply-red");
    lab.commit(
        "p1",
        "main",
        &[
            (CHANGELOG, changelog(&["one"])),
            ("src/b.rs", "b1 p1\nb2\nb3\n".into()),
        ],
    );
    lab.pr(1, "p1", "red");
    lab.commit("main", "main", &[(CHANGELOG, changelog(&["landed"]))]);

    let out = apply(&lab.opts(), &[1]).unwrap();
    assert_eq!(out, [(1, Outcome::Stopped("CI red: build".into()))]);
    assert!(!lab.gh_log().contains("pr merge"));
    // It was rebased (both CHANGELOG lines) and pushed before the CI said red.
    let cl = lab.origin(&["show", &format!("p1:{CHANGELOG}")]);
    assert!(cl.contains("- one") && cl.contains("- landed"), "{cl}");
}

#[test]
fn apply_stops_on_an_unanswered_codex_note() {
    let lab = Lab::new("apply-codex");
    lab.commit(
        "p1",
        "main",
        &[
            (CHANGELOG, changelog(&["one"])),
            ("src/b.rs", "b1 p1\nb2\nb3\n".into()),
        ],
    );
    lab.pr(1, "p1", "green");
    lab.threads(
        1,
        &[thread(
            false,
            "src/b.rs",
            &[(CODEX, "2026-12-24T00:00:00Z", NOTE)],
        )],
    );
    lab.commit("main", "main", &[(CHANGELOG, changelog(&["landed"]))]);
    let before = lab.head_of("p1");

    let out = apply(&lab.opts(), &[1]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => {
            assert!(why.contains("unanswered Codex"), "{why}");
            assert!(why.contains("Treat a bare filename"), "{why}");
        }
        o => panic!("{o:?}"),
    }
    assert_eq!(lab.head_of("p1"), before, "nothing pushed");
    assert!(!lab.gh_log().contains("pr merge"));
}

// ---------------------------------------------------------------- forks, pages of threads

#[test]
fn forks_are_left_alone_and_the_others_still_known() {
    let lab = Lab::new("fork");
    lab.commit("p1", "main", &[("src/d.rs", "d1 p1\nd2\nd3\n".into())]);
    lab.pr(1, "p1", "green");
    // A PR from a fork: its branch is not in origin.
    lab.pr(2, "feature", "green");
    std::fs::write(lab.dir.join("pr/2/fork"), "true\n").unwrap();

    let p = plan(&lab.opts(), &[]).unwrap();
    let row = |n: u64| p.rows.iter().find(|r| r.pr.number == n).unwrap();
    assert_eq!(row(1).conflict, Conflict::None, "{:?}", row(1).conflict);
    assert_eq!(row(2).conflict, Conflict::Unknown(FORK.into()));
    assert_eq!(row(2).blockers, [FORK.to_string()]);
    assert_eq!(p.ready(), [1]);

    let out = apply(&lab.opts(), &[2]).unwrap();
    assert_eq!(out, [(2, Outcome::Stopped(FORK.into()))]);
    assert!(!lab.gh_log().contains("pr merge"));
}

#[test]
fn a_codex_note_on_a_later_page_of_threads_stops() {
    let lab = Lab::new("codex-pages");
    lab.commit(
        "p1",
        "main",
        &[
            (CHANGELOG, changelog(&["one"])),
            ("src/b.rs", "b1 p1\nb2\nb3\n".into()),
        ],
    );
    lab.pr(1, "p1", "green");
    let page = |threads: &[String], next: Option<&str>| {
        let info = match next {
            Some(c) => format!(r#"{{"hasNextPage":true,"endCursor":"{c}"}}"#),
            None => r#"{"hasNextPage":false,"endCursor":null}"#.into(),
        };
        format!(
            r#"{{"data":{{"repository":{{"pullRequest":{{"reviewThreads":{{"pageInfo":{info},"nodes":[{}]}}}}}}}}}}"#,
            threads.join(",")
        )
    };
    let answered = thread(
        false,
        "src/b.rs",
        &[
            (CODEX, "2026-12-24T00:00:00Z", "**x**"),
            ("me", "2026-12-24T01:00:00Z", "ok"),
        ],
    );
    let open = thread(false, "src/b.rs", &[(CODEX, "2026-12-24T00:00:00Z", NOTE)]);
    std::fs::write(
        lab.dir.join("pr/1/threads.json"),
        page(&[answered], Some("c1")),
    )
    .unwrap();
    std::fs::write(lab.dir.join("pr/1/threads2.json"), page(&[open], None)).unwrap();
    let before = lab.head_of("p1");

    let p = plan(&lab.opts(), &[1]).unwrap();
    assert_eq!(p.rows[0].codex.len(), 1, "{:?}", p.rows[0].codex);
    let out = apply(&lab.opts(), &[1]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => assert!(why.contains("Treat a bare filename"), "{why}"),
        o => panic!("{o:?}"),
    }
    assert_eq!(lab.head_of("p1"), before, "nothing pushed");
    assert!(!lab.gh_log().contains("pr merge"));
}
