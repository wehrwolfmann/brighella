//! `land` on a fake `gh` and real git: a bare `origin` in target/, a clone
//! of it as the checkout, and a `gh` that answers from files and from the
//! bare repository (heads, files and commits of a PR) and merges by
//! squashing into it — deleting the branch and moving the PRs based on it to
//! the merged PR's base, as GitHub does.

use super::*;
use crate::test_support::write_script;
use crate::util::shell_quote;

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
G() { git --git-dir="$D/origin.git" "$@"; }
echo "$*" >> "$D/gh.log"
arg_after() { k=$1; shift; while [ $# -gt 0 ]; do [ "$1" = "$k" ] && { echo "$2"; return; }; shift; done; }
num() { for a in "$@"; do case "$a" in number=*) echo "${a#number=}";; esac; done; }
val() { k=$1; shift; for a in "$@"; do case "$a" in "$k"=*) echo "${a#"$k"=}";; esac; done; }
pr_json() {
  n=$1; P="$D/pr/$n"
  head=$(cat "$P/head"); base=$(cat "$P/base"); state=$(cat "$P/state")
  if [ -f "$P/merged_oid" ]; then
    oid=$(cat "$P/merged_oid"); commits=$(cat "$P/commits.json"); files=''
  else
    oid=$(G rev-parse -q --verify "refs/heads/$head" || echo 0000000000)
    commits=$(G log --reverse --format='{"oid":"%H","messageHeadline":"%s","authoredDate":"%aI","committedDate":"%cI"}' "refs/heads/$base..refs/heads/$head" 2>/dev/null | paste -sd, -)
    files=$(G diff --name-only "refs/heads/$base...refs/heads/$head" 2>/dev/null | sed 's/.*/{"path":"&"}/' | paste -sd, -)
  fi
  [ -f "$P/hide_commits" ] && { commits=''; oid=''; }
  green='[{"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"SUCCESS"}]'
  case "$(cat "$P/ci")" in
    green) ci=$green ;;
    red) ci='[{"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"FAILURE"}]' ;;
    lost) if [ "$oid" = "$(cat "$P/ci_oid")" ] || [ -f "$P/reopened" ]; then ci=$green; else ci='[]'; fi ;;
    *) ci='[]' ;;
  esac
  printf '{"number":%s,"title":"PR %s","state":"%s","isDraft":false,"headRefName":"%s","baseRefName":"%s","headRefOid":"%s","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","statusCheckRollup":%s,"files":[%s],"commits":[%s],"isCrossRepository":%s,"author":{"login":"%s"}}' \
    "$n" "$n" "$state" "$head" "$base" "$oid" "$ci" "$files" "$commits" "$(cat "$P/fork" 2>/dev/null || echo false)" "$(cat "$P/author" 2>/dev/null || echo me)"
}
case "$1 $2" in
  "repo view") echo o/r ;;
  "pr list")
    limit=$(arg_after --limit "$@"); limit=${limit:-30}; got=0
    want_state=$(arg_after --state "$@" | tr a-z A-Z); want_head=$(arg_after --head "$@"); want_base=$(arg_after --base "$@")
    printf '['; sep=''
    for n in $(ls "$D/pr" | sort -r); do
      p="$D/pr/$n"
      [ "$got" -lt "$limit" ] || break
      [ -z "$want_state" ] || [ "$(cat "$p/state")" = "$want_state" ] || continue
      [ -z "$want_head" ] || [ "$(cat "$p/head")" = "$want_head" ] || continue
      [ -z "$want_base" ] || [ "$(cat "$p/base")" = "$want_base" ] || continue
      printf '%s' "$sep"; pr_json "$n"; sep=','
      got=$((got + 1))
    done
    echo ']' ;;
  "pr view")
    [ -d "$D/pr/$3" ] || { echo "no PR $3" >&2; exit 1; }
    pr_json "$3"; echo ;;
  "pr edit")
    P="$D/pr/$3"; b=$(arg_after --base "$@"); [ -n "$b" ] && echo "$b" > "$P/base" ;;
  "pr comment")
    P="$D/pr/$3"; [ -f "$P/after_ask.seq" ] && mv "$P/after_ask.seq" "$P/comments.seq"; : ;;
  "api user") echo me ;;
  "pr close") echo CLOSED > "$D/pr/$3/state" ;;
  "pr reopen") echo OPEN > "$D/pr/$3/state"; touch "$D/pr/$3/reopened" ;;
  "pr merge")
    P="$D/pr/$3"; head=$(cat "$P/head"); base=$(cat "$P/base")
    oid=$(G rev-parse "refs/heads/$head")
    [ "$(arg_after --match-head-commit "$@")" = "$oid" ] || { echo "head moved" >&2; exit 1; }
    G log --reverse --format='{"oid":"%H","messageHeadline":"%s","authoredDate":"%aI","committedDate":"%cI"}' "refs/heads/$base..refs/heads/$head" | paste -sd, - > "$P/commits.json"
    W="$D/merger-$3"; rm -rf "$W"
    git clone -q "$D/origin.git" "$W" 2>/dev/null && cd "$W" && git checkout -q "$base" \
      && git merge -q --squash "origin/$head" >/dev/null \
      && git -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q -m "PR $3" \
      && git push -q origin "HEAD:$base" || exit 1
    echo "$oid" > "$P/merged_oid"
    if [ ! -f "$P/keep_branch" ]; then
      git push -q origin --delete "$head" || exit 1
      for q in "$D"/pr/*; do
        [ "$(cat "$q/state")" = OPEN ] && [ "$(cat "$q/base")" = "$head" ] && echo "$base" > "$q/base"
      done
    fi
    echo MERGED > "$P/state"
    [ -f "$P/merge_says_no" ] && { echo "connection reset" >&2; exit 1; }
    : ;;
  "api graphql")
    case "$*" in *pullRequests\(states:*)
      first=$(val first "$@"); want_head=$(val head "$@"); want_base=$(val base "$@"); got=0; more=false
      printf '{"data":{"repository":{"pullRequests":{"nodes":['; sep=''
      for n in $(ls "$D/pr" | sort -rn); do
        p="$D/pr/$n"
        [ "$(cat "$p/state")" = MERGED ] || continue
        [ -z "$want_head" ] || [ "$(cat "$p/head")" = "$want_head" ] || continue
        [ -z "$want_base" ] || [ "$(cat "$p/base")" = "$want_base" ] || continue
        [ "$got" -lt "$first" ] || { more=true; break; }
        printf '%s' "$sep"; pr_json "$n" | sed -e 's/"commits":\[\([^]]*\)\]/"commits":{"nodes":[\1]}/' \
          -e 's/{"oid"/{"commit":{"oid"/g' -e 's/\("committedDate":"[^"]*"\)}/\1}}/g'; sep=','
        got=$((got + 1))
      done
      printf '],"pageInfo":{"hasNextPage":%s,"endCursor":"next"}}}}}\n' "$more"
      exit 0 ;;
    esac
    f="$D/pr/$(num "$@")/threads.json"
    case " $* " in *" after=c1 "*) f="$D/pr/$(num "$@")/threads2.json" ;; esac
    if [ -f "$f" ]; then cat "$f"; else echo '{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[]}}}}}'; fi ;;
  "api repos/"*)
    n=$(echo "$2" | sed 's|.*/issues/\([0-9]*\)/comments.*|\1|'); P="$D/pr/$n"
    cur=$(G rev-parse -q --verify "refs/heads/$(cat "$P/head")" || echo none)
    {     if [ -f "$P/comments.seq" ]; then
      f=$(head -n 1 "$P/comments.seq")
      [ "$(wc -l < "$P/comments.seq")" -gt 1 ] && sed -i 1d "$P/comments.seq"
      cat "$P/$f"
    elif [ -f "$P/comments.json" ]; then cat "$P/comments.json"
    else echo '[]'; fi; } | sed "s/@HEAD@/$cur/g" ;;
  *) echo "fake gh: $*" >&2; exit 1 ;;
esac
"#;

struct Lab {
    dir: PathBuf,
    work: PathBuf,
    gh: String,
    /// Seconds of the next commit's date: every commit has its own.
    tick: std::cell::Cell<u32>,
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
        // GitHub serves a commit by id (a merged PR's head after its branch went).
        git(
            &dir,
            &[
                "--git-dir=origin.git",
                "config",
                "uploadpack.allowAnySHA1InWant",
                "true",
            ],
        );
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
        std::fs::create_dir_all(work.join("docs")).unwrap();
        std::fs::write(work.join(CHANGELOG), changelog(&[])).unwrap();
        for f in ["a", "b", "c", "d"] {
            std::fs::write(
                work.join(format!("src/{f}.rs")),
                format!("{f}1\n{f}2\n{f}3\n"),
            )
            .unwrap();
        }
        std::fs::write(work.join("src/lib.rs"), "//! lib\npub mod a;\npub mod z;\n").unwrap();
        std::fs::write(work.join("src/commands.rs"), commands(&["agents", "zeta"])).unwrap();
        std::fs::write(work.join("docs/x.md"), "# X\n\nend\n").unwrap();
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-q", "-m", "start"]);
        git(&work, &["push", "-q", "origin", "main"]);
        git(&work, &["checkout", "-q", "--detach"]);
        let gh_path = dir.join("gh");
        write_script(
            &gh_path,
            &FAKE_GH.replacen(
                "#!/bin/sh\n",
                &format!("#!/bin/sh\nD={}\n", shell_quote(&dir.to_string_lossy())),
                1,
            ),
        );
        Lab {
            gh: gh_path.to_string_lossy().into_owned(),
            dir,
            work,
            tick: std::cell::Cell::new(0),
        }
    }

    /// A commit on `branch` (made from origin's `from`) with these files, pushed.
    fn commit(&self, branch: &str, from: &str, files: &[(&str, String)]) {
        git(&self.work, &["fetch", "-q", "origin"]);
        git(
            &self.work,
            &["checkout", "-q", "-B", branch, &format!("origin/{from}")],
        );
        self.commit_here(branch, files);
        git(&self.work, &["checkout", "-q", "--detach"]);
    }

    /// A commit on `branch` (from origin's `from`) with a given headline and
    /// author and committer date.
    fn commit_as(&self, branch: &str, from: &str, files: &[(&str, String)], msg: &str, date: &str) {
        git(&self.work, &["fetch", "-q", "origin"]);
        git(
            &self.work,
            &["checkout", "-q", "-B", branch, &format!("origin/{from}")],
        );
        for (p, text) in files {
            std::fs::write(self.work.join(p), text).unwrap();
        }
        git(&self.work, &["add", "-A"]);
        let o = Command::new("git")
            .args(["commit", "-q", "-m", msg])
            .current_dir(&self.work)
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        git(
            &self.work,
            &["push", "-q", "-f", "origin", &format!("HEAD:{branch}")],
        );
        git(&self.work, &["checkout", "-q", "--detach"]);
    }

    /// One more commit on top of `branch` as origin has it.
    fn commit_on(&self, branch: &str, files: &[(&str, String)]) {
        self.commit(branch, branch, files);
    }

    fn commit_here(&self, branch: &str, files: &[(&str, String)]) {
        for (p, text) in files {
            std::fs::write(self.work.join(p), text).unwrap();
        }
        git(&self.work, &["add", "-A"]);
        let t = self.tick.get();
        self.tick.set(t + 1);
        let date = format!("2026-12-20T00:{:02}:{:02}+00:00", t / 60, t % 60);
        let o = Command::new("git")
            .args(["commit", "-q", "-m", &format!("on {branch}")])
            .current_dir(&self.work)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        git(
            &self.work,
            &["push", "-q", "-f", "origin", &format!("HEAD:{branch}")],
        );
    }

    /// A PR `n` of branch `head` into main with CI `ci`.
    fn pr(&self, n: u64, head: &str, ci: &str) {
        self.pr_on(n, head, "main", ci);
    }

    /// A PR `n` of branch `head` into `base` with CI `ci`.
    fn pr_on(&self, n: u64, head: &str, base: &str, ci: &str) {
        let p = self.dir.join(format!("pr/{n}"));
        std::fs::create_dir_all(&p).unwrap();
        // A fork's branch is not in origin: no head there.
        let oid = Command::new("git")
            .args(["--git-dir=origin.git", "rev-parse", "-q", "--verify"])
            .arg(format!("refs/heads/{head}"))
            .current_dir(&self.dir)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        for (k, v) in [
            ("head", head),
            ("base", base),
            ("state", "OPEN"),
            ("ci", ci),
            ("ci_oid", oid.as_str()),
        ] {
            std::fs::write(p.join(k), format!("{v}\n")).unwrap();
        }
    }

    /// A file of PR `n`'s record (`keep_branch`, `hide_commits`, comments…).
    fn put(&self, n: u64, name: &str, text: &str) {
        std::fs::write(self.dir.join(format!("pr/{n}/{name}")), text).unwrap();
    }

    fn read(&self, n: u64, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(format!("pr/{n}/{name}")))
            .unwrap_or_default()
            .trim()
            .to_string()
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
            codex_wait: Duration::from_secs(3),
            no_codex_ok: false,
            check: String::new(),
            merged_limit: 1000,
            limit_state: None,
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

/// A `src/commands.rs` with a table of these names.
fn commands(names: &[&str]) -> String {
    let mut s = String::from("pub const COMMANDS: &[Command] = &[\n");
    for n in names {
        s += &row(n);
    }
    s + "];\n"
}

fn row(n: &str) -> String {
    format!(
        "    Command {{ name: \"{n}\", reach: Brighella, run: crate::x::main, usage: \"{n}\" }},\n"
    )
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
        commits: Vec::new(),
        author: "me".into(),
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
    assert_eq!(
        row(2).conflict,
        Conflict::Resolvable(vec![CHANGELOG.into()])
    );
    assert_eq!(row(2).pr.ci, Ci::Red(vec!["build".into()]));
    assert_eq!(
        row(3).conflict,
        Conflict::Resolvable(vec![CHANGELOG.into()])
    );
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

// ---------------------------------------------------------------- stacked PRs

/// PR 1 (`m`): two commits, the second changing the first's line; PR 2
/// (`n`) built on `m`. Main moves on in another file, so landing PR 1
/// rewrites its commits; its squash is not what PR 2 carries.
fn stacked_lab(name: &str) -> Lab {
    let lab = Lab::new(name);
    lab.commit("m", "main", &[("src/a.rs", "a1 m\na2\na3\n".into())]);
    lab.commit_on("m", &[("src/a.rs", "a1 M\na2\na3\n".into())]);
    lab.pr(1, "m", "green");
    lab.commit("n", "m", &[("src/c.rs", "c1 n\nc2\nc3\n".into())]);
    lab.pr_on(2, "n", "m", "green");
    lab
}

#[test]
fn a_pr_stacked_on_a_squashed_pr_moves_onto_main_without_its_commits() {
    let lab = stacked_lab("stack-moved");
    lab.commit("main", "main", &[("src/d.rs", "d1 main\nd2\nd3\n".into())]);

    let out = apply(&lab.opts(), &[1, 2]).unwrap();
    assert_eq!(
        out,
        [(1, Outcome::Merged), (2, Outcome::Merged)],
        "{}",
        lab.gh_log()
    );
    // GitHub moved PR 2's base to main when `m` went; land found PR 1's
    // commits in it by headline and author date and left them out.
    assert_eq!(lab.read(2, "base"), "main");
    let main_log = lab.origin(&["log", "--format=%s", "main"]);
    assert_eq!(
        main_log.lines().collect::<Vec<_>>(),
        ["PR 2", "PR 1", "on main", "start"]
    );
    assert_eq!(lab.origin(&["show", "main:src/a.rs"]), "a1 M\na2\na3");
    assert_eq!(lab.origin(&["show", "main:src/c.rs"]), "c1 n\nc2\nc3");
    // PR 2's squash holds only its own change.
    let diff = lab.origin(&["diff", "--name-only", "main~1", "main"]);
    assert_eq!(diff, "src/c.rs");
}

#[test]
fn a_pr_on_the_kept_branch_of_a_merged_pr_gets_main_as_its_base() {
    let lab = stacked_lab("stack-kept");
    lab.put(1, "keep_branch", "");

    let out = apply(&lab.opts(), &[1, 2]).unwrap();
    assert_eq!(
        out,
        [(1, Outcome::Merged), (2, Outcome::Merged)],
        "{}",
        lab.gh_log()
    );
    // Its base stayed `m` on GitHub; land changed it to main before pushing.
    let log = lab.gh_log();
    assert!(log.contains("pr edit 2 --repo o/r --base main"), "{log}");
    let edit = log.find("pr edit 2").unwrap();
    let merge = log.find("pr merge 2").unwrap();
    assert!(edit < merge, "{log}");
    assert_eq!(lab.read(2, "base"), "main");
    assert_eq!(
        lab.origin(&["diff", "--name-only", "main~1", "main"]),
        "src/c.rs"
    );
}

#[test]
fn without_the_merged_pr_s_commits_known_a_stack_stops_and_nothing_is_pushed() {
    // The control: the same stack, but GitHub tells nothing of PR 1's
    // commits. A plain rebase replays PR 1's first commit onto its own
    // squash — a conflict in code; land must stop there.
    let lab = stacked_lab("stack-control");
    lab.commit("main", "main", &[("src/d.rs", "d1 main\nd2\nd3\n".into())]);
    let out = apply(&lab.opts(), &[1]).unwrap();
    assert_eq!(out, [(1, Outcome::Merged)]);
    lab.put(1, "hide_commits", "");
    let before = lab.head_of("n");

    let out = apply(&lab.opts(), &[2]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => assert_eq!(why, "conflict in code: src/a.rs"),
        o => panic!("{o:?}"),
    }
    assert_eq!(lab.head_of("n"), before, "nothing pushed");
    assert!(!lab.gh_log().contains("pr merge 2"));
    assert_eq!(lab.own_worktrees_left(), Vec::<String>::new());
}

#[test]
fn plan_tells_a_stack_and_its_conflict_without_the_base_s_commits() {
    let lab = stacked_lab("stack-plan");
    lab.commit("main", "main", &[("src/d.rs", "d1 main\nd2\nd3\n".into())]);
    apply(&lab.opts(), &[1]).unwrap();

    let p = plan(&lab.opts(), &[2]).unwrap();
    let r = &p.rows[0];
    let s = r.stack.as_ref().expect("a stack");
    assert_eq!((s.on, s.onto.as_str(), s.own), (1, "main", 1));
    // As a plain merge it would conflict in src/a.rs; without PR 1's
    // commits it does not.
    assert_eq!(r.conflict, Conflict::None);
    assert!(r.blockers.is_empty(), "{:?}", r.blockers);
    let text = render_plan(&p);
    assert!(text.contains("stacked on merged #1"), "{text}");
    assert_eq!(p.ready(), [2]);
}

#[test]
fn stack_on_finds_the_last_carried_commit() {
    let c = |oid: &str, h: &str, at: &str| CommitInfo {
        oid: oid.into(),
        headline: h.into(),
        authored: at.into(),
    };
    let mut pr = pr_with(9, "n", "main", &[]);
    pr.commits = vec![
        c("o1", "base one", "t1"),
        c("o2", "base two", "t2"),
        c("n1", "mine", "t3"),
    ];
    // PR 8 was rebased before its merge: other ids, same headlines and dates.
    let merged = serde_json::json!([{"number": 8, "state": "MERGED", "baseRefName": "main",
        "headRefOid": "r2", "commits": [
            {"oid": "r1", "messageHeadline": "base one", "authoredDate": "t1"},
            {"oid": "r2", "messageHeadline": "base two", "authoredDate": "t2"}]},
        {"number": 7, "state": "MERGED", "baseRefName": "main", "headRefOid": "x",
         "commits": [{"oid": "x", "messageHeadline": "other", "authoredDate": "t0"}]}]);
    let mut alike = |_: &str, _: &str| Ok(true);
    let s = stack_on(&pr, merged.as_array().unwrap(), &mut alike)
        .unwrap()
        .unwrap();
    assert_eq!((s.on, s.old_base.as_str(), s.own), (8, "o2", 1));
    // Nothing of its own: an error, not an empty landing.
    pr.commits.pop();
    assert!(stack_on(&pr, merged.as_array().unwrap(), &mut alike)
        .unwrap_err()
        .contains("nothing of its own"));
    // Alike in headline and date, but another change: a stop, not a cut.
    pr.commits.push(c("n1", "mine", "t3"));
    let mut differ = |_: &str, _: &str| Ok(false);
    let e = stack_on(&pr, merged.as_array().unwrap(), &mut differ).unwrap_err();
    assert!(e.contains("another change"), "{e}");
    let mut unknown = |_: &str, _: &str| Err("commit r2 is not here".to_string());
    let e = stack_on(&pr, merged.as_array().unwrap(), &mut unknown).unwrap_err();
    assert!(e.contains("cannot be confirmed"), "{e}");
}

// ---------------------------------------------------------------- both sides added lines

fn union_lab(name: &str) -> Lab {
    let lab = Lab::new(name);
    lab.commit(
        "p1",
        "main",
        &[
            (CHANGELOG, changelog(&["one"])),
            (
                "src/lib.rs",
                "//! lib\npub mod a;\npub mod b;\npub mod z;\n".into(),
            ),
            ("src/commands.rs", commands(&["agents", "land", "zeta"])),
            ("docs/x.md", "# X\n\nfrom the PR\nend\n".into()),
            ("src/b.rs", "b1 p1\nb2\nb3\n".into()),
        ],
    );
    lab.pr(1, "p1", "green");
    lab.commit(
        "main",
        "main",
        &[
            (CHANGELOG, changelog(&["landed"])),
            (
                "src/lib.rs",
                "//! lib\npub mod a;\npub mod m;\npub mod z;\n".into(),
            ),
            ("src/commands.rs", commands(&["agents", "grade", "zeta"])),
            ("docs/x.md", "# X\n\nfrom main\nend\n".into()),
        ],
    );
    lab
}

#[test]
fn apply_unites_lists_both_sides_added_to_and_runs_the_checks() {
    let lab = union_lab("union");
    let marks = lab.dir.join("check.log");
    let check = lab.dir.join("check");
    write_script(
        &check,
        &format!(
            "#!/bin/sh\necho \"checked $(pwd)\" >> {}\n",
            shell_quote(&marks.to_string_lossy())
        ),
    );
    let mut o = lab.opts();
    // `--check` is a shell command line: the path is one word of it
    o.check = shell_quote(&check.to_string_lossy());

    let out = apply(&o, &[1]).unwrap();
    assert_eq!(out, [(1, Outcome::Merged)]);
    assert_eq!(
        lab.origin(&["show", "main:src/lib.rs"]),
        "//! lib\npub mod a;\npub mod b;\npub mod m;\npub mod z;"
    );
    assert_eq!(
        lab.origin(&["show", "main:src/commands.rs"]) + "\n",
        commands(&["agents", "grade", "land", "zeta"])
    );
    assert_eq!(
        lab.origin(&["show", "main:docs/x.md"]),
        "# X\n\nfrom main\nfrom the PR\nend"
    );
    let cl = lab.origin(&["show", &format!("main:{CHANGELOG}")]);
    assert!(cl.contains("- landed\n- one\n"), "{cl}");
    let ran = std::fs::read_to_string(&marks).unwrap_or_default();
    assert_eq!(ran.lines().count(), 1, "the checks ran once: {ran}");
}

#[test]
fn red_local_checks_after_a_union_stop_before_the_push() {
    let lab = union_lab("union-red");
    let mut o = lab.opts();
    o.check = "echo 'test result: FAILED. 1 failed' >&2; exit 101".into();
    let before = lab.head_of("p1");

    let out = apply(&o, &[1]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => {
            assert!(why.contains("local checks are red (exit 101)"), "{why}");
            assert!(why.contains("1 failed"), "{why}");
        }
        o => panic!("{o:?}"),
    }
    assert_eq!(lab.head_of("p1"), before, "nothing pushed");
    assert!(!lab.gh_log().contains("pr merge"));
}

#[test]
fn plan_counts_list_additions_as_resolvable_and_code_in_a_list_file_not() {
    let lab = union_lab("union-plan");
    // PR 2 puts code where main added a `pub mod`.
    lab.commit(
        "p2",
        "main~1",
        &[(
            "src/lib.rs",
            "//! lib\npub mod a;\nfn x() {}\npub mod z;\n".into(),
        )],
    );
    lab.pr(2, "p2", "green");
    let p = plan(&lab.opts(), &[1, 2]).unwrap();
    let mut files = vec![
        CHANGELOG.to_string(),
        "docs/x.md".into(),
        "src/commands.rs".into(),
        "src/lib.rs".into(),
    ];
    files.sort();
    assert_eq!(p.rows[0].conflict, Conflict::Resolvable(files));
    assert_eq!(
        p.rows[1].conflict,
        Conflict::Code(vec!["src/lib.rs".into()])
    );
    assert_eq!(p.ready(), [1]);
}

// ---------------------------------------------------------------- Codex's review

/// Codex's summary comment for the head the fake shows now.
fn codex_state(status: &str, any: bool, unresolved: bool) -> String {
    codex_state_for("@HEAD@", status, any, unresolved)
}

fn codex_state_for(commit: &str, status: &str, any: bool, unresolved: bool) -> String {
    let body = format!(
        "<!-- codex-pull-request-review-summary -->\n<!-- codex-review-state:v1 {} -->\n<details>…",
        serde_json::json!({"code_review": {"commit_sha": commit, "status": status,
            "has_any_findings": any, "has_unresolved_findings": unresolved}})
    );
    serde_json::json!([{"user": {"login": "chatgpt-codex-connector[bot]"},
        "created_at": "2026-12-25T10:00:00Z", "updated_at": "2026-12-25T10:00:00Z",
        "body": body}])
    .to_string()
}

const LIMIT_COMMENT: &str = r#"[{"user":{"login":"chatgpt-codex-connector[bot]"},"created_at":"2026-12-25T10:00:02Z","updated_at":"2026-12-25T10:00:02Z","body":"You have reached your Codex usage limits for code reviews. You can see your limits in the [Codex usage dashboard](https://chatgpt.com/codex/cloud/settings/usage)."}]"#;

fn simple_pr(name: &str) -> Lab {
    let lab = Lab::new(name);
    lab.commit("p1", "main", &[("src/b.rs", "b1 p1\nb2\nb3\n".into())]);
    lab.pr(1, "p1", "green");
    lab
}

#[test]
fn apply_waits_while_codex_reviews_then_merges_a_clean_review() {
    let lab = simple_pr("codex-wait");
    lab.put(1, "running.json", &codex_state("running", false, false));
    lab.put(1, "done.json", &codex_state("completed", false, false));
    lab.put(
        1,
        "comments.seq",
        "running.json\nrunning.json\nrunning.json\ndone.json\n",
    );

    let out = apply(&lab.opts(), &[1]).unwrap();
    assert_eq!(out, [(1, Outcome::Merged)]);
    let looks = lab
        .gh_log()
        .lines()
        .filter(|l| l.contains("/issues/1/comments"))
        .count();
    assert!(looks >= 4, "looked {looks} times");
}

#[test]
fn a_review_running_past_the_wait_stops() {
    let lab = simple_pr("codex-forever");
    lab.put(1, "comments.json", &codex_state("running", false, false));
    let mut o = lab.opts();
    o.codex_wait = Duration::from_millis(200);
    let out = apply(&o, &[1]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => assert!(why.contains("still runs after"), "{why}"),
        o => panic!("{o:?}"),
    }
    assert!(!lab.gh_log().contains("pr merge"));
}

#[test]
fn a_finding_on_the_last_commit_stops() {
    let lab = simple_pr("codex-finding");
    lab.put(1, "comments.json", &codex_state("completed", true, true));
    lab.threads(
        1,
        &[thread(
            false,
            "src/b.rs",
            &[(CODEX, "2026-12-25T10:00:00Z", NOTE)],
        )],
    );
    let out = apply(&lab.opts(), &[1]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => assert!(why.contains("Treat a bare filename"), "{why}"),
        o => panic!("{o:?}"),
    }
    assert!(!lab.gh_log().contains("pr merge"));
}

#[test]
fn codex_usage_limits_stop_unless_the_owner_says_so() {
    let lab = simple_pr("codex-limit");
    lab.put(1, "comments.json", LIMIT_COMMENT);
    let before = lab.head_of("p1");
    let out = apply(&lab.opts(), &[1]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => {
            assert!(why.contains("usage limits"), "{why}");
            assert!(why.contains("--no-codex-ok"), "{why}");
        }
        o => panic!("{o:?}"),
    }
    assert_eq!(lab.head_of("p1"), before);
    assert!(!lab.gh_log().contains("pr merge"));
    let p = plan(&lab.opts(), &[1]).unwrap();
    assert!(p.ready().is_empty());

    let mut o = lab.opts();
    o.no_codex_ok = true;
    assert_eq!(apply(&o, &[1]).unwrap(), [(1, Outcome::Merged)]);
}

// ---------------------------------------------------------------- the network lies

#[test]
fn a_merge_whose_answer_is_lost_counts_when_github_shows_it_merged() {
    let lab = simple_pr("merge-lost");
    lab.put(1, "merge_says_no", "");
    assert_eq!(apply(&lab.opts(), &[1]).unwrap(), [(1, Outcome::Merged)]);
}

#[test]
fn no_checks_on_a_new_head_reopen_the_pr_once() {
    let lab = Lab::new("ci-lost");
    lab.commit(
        "p1",
        "main",
        &[
            (CHANGELOG, changelog(&["one"])),
            ("src/b.rs", "b1 p1\nb2\nb3\n".into()),
        ],
    );
    // Checks only on the old head, until the PR is reopened.
    lab.pr(1, "p1", "lost");
    lab.commit("main", "main", &[(CHANGELOG, changelog(&["landed"]))]);

    assert_eq!(apply(&lab.opts(), &[1]).unwrap(), [(1, Outcome::Merged)]);
    let log = lab.gh_log();
    assert!(
        log.contains("pr close 1") && log.contains("pr reopen 1"),
        "{log}"
    );
}

// ---------------------------------------------------------------- Codex's review of another head

const OLD: &str = "1111111111111111111111111111111111111111";

fn asks(lab: &Lab, n: u64) -> usize {
    lab.gh_log()
        .lines()
        .filter(|l| l.starts_with(&format!("pr comment {n} ")) && l.contains("@codex review"))
        .count()
}

#[test]
fn a_review_of_another_head_asks_codex_once_and_merges_its_review_of_the_head() {
    let lab = simple_pr("codex-stale");
    lab.put(
        1,
        "comments.json",
        &codex_state_for(OLD, "completed", false, false),
    );
    lab.put(1, "running.json", &codex_state("running", false, false));
    lab.put(1, "done.json", &codex_state("completed", false, false));
    lab.put(1, "after_ask.seq", "running.json\ndone.json\n");

    let out = apply(&lab.opts(), &[1]).unwrap();
    assert_eq!(out, [(1, Outcome::Merged)], "{}", lab.gh_log());
    assert_eq!(asks(&lab, 1), 1, "{}", lab.gh_log());
}

#[test]
fn a_stale_review_codex_does_not_redo_stops() {
    let lab = simple_pr("codex-stale-silent");
    lab.put(
        1,
        "comments.json",
        &codex_state_for(OLD, "completed", false, false),
    );
    let mut o = lab.opts();
    o.codex_wait = Duration::from_millis(300);
    let out = apply(&o, &[1]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => assert!(why.contains("no review of it within"), "{why}"),
        o => panic!("{o:?}"),
    }
    assert_eq!(asks(&lab, 1), 1);
    assert!(!lab.gh_log().contains("pr merge"));
}

#[test]
fn a_stale_review_answered_with_usage_limits_stops() {
    let lab = simple_pr("codex-stale-limit");
    lab.put(
        1,
        "comments.json",
        &codex_state_for(OLD, "completed", false, false),
    );
    let limit = LIMIT_COMMENT.replace("2026-12-25T10:00:02Z", "2099-01-01T00:00:00Z");
    let both = format!(
        "[{},{}]",
        codex_state_for(OLD, "completed", false, false)
            .trim_start_matches('[')
            .trim_end_matches(']'),
        limit.trim_start_matches('[').trim_end_matches(']')
    );
    lab.put(1, "limit.json", &both);
    lab.put(1, "after_ask.seq", "limit.json\n");
    let out = apply(&lab.opts(), &[1]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => assert!(why.contains("usage limits"), "{why}"),
        o => panic!("{o:?}"),
    }
    assert!(!lab.gh_log().contains("pr merge"));
}

#[test]
fn our_own_rebase_keeps_the_review_when_the_change_is_the_same() {
    let lab = simple_pr("codex-rebased");
    // Reviewed: the head as it is; then main moves in another file.
    let reviewed = lab.head_of("p1");
    lab.put(
        1,
        "comments.json",
        &codex_state_for(&reviewed, "completed", false, false),
    );
    lab.commit("main", "main", &[("src/d.rs", "d1 main\nd2\nd3\n".into())]);

    let out = apply(&lab.opts(), &[1]).unwrap();
    assert_eq!(out, [(1, Outcome::Merged)], "{}", lab.gh_log());
    assert_eq!(asks(&lab, 1), 0, "the same patch: no new review asked");
}

#[test]
fn a_rebase_that_changes_the_patch_asks_for_a_new_review() {
    // The control of the one above: the union in CHANGELOG.md changes the
    // PR's patch, so the review of the old head no longer stands.
    let lab = Lab::new("codex-rebased-other");
    lab.commit(
        "p1",
        "main",
        &[
            (CHANGELOG, changelog(&["one"])),
            ("src/b.rs", "b1 p1\nb2\nb3\n".into()),
        ],
    );
    lab.pr(1, "p1", "green");
    let reviewed = lab.head_of("p1");
    lab.put(
        1,
        "comments.json",
        &codex_state_for(&reviewed, "completed", false, false),
    );
    lab.put(1, "done.json", &codex_state("completed", false, false));
    lab.put(1, "after_ask.seq", "done.json\n");
    lab.commit("main", "main", &[(CHANGELOG, changelog(&["landed"]))]);

    let out = apply(&lab.opts(), &[1]).unwrap();
    assert_eq!(out, [(1, Outcome::Merged)], "{}", lab.gh_log());
    assert_eq!(asks(&lab, 1), 1, "{}", lab.gh_log());
}

#[test]
fn plan_says_whose_review_it_is_and_asks_nothing() {
    let lab = simple_pr("codex-stale-plan");
    lab.put(
        1,
        "comments.json",
        &codex_state_for(OLD, "completed", false, false),
    );
    let p = plan(&lab.opts(), &[1]).unwrap();
    let text = render_plan(&p);
    assert!(text.contains("review is for 1111111111, head is"), "{text}");
    assert!(text.contains("asks `@codex review`"), "{text}");
    assert_eq!(asks(&lab, 1), 0);
}

// ---------------------------------------------------------------- alike, but another change

#[test]
fn a_commit_alike_in_headline_and_date_but_another_change_stops_the_stack() {
    // PR 2 has a commit of its own with the headline and author date of
    // PR 1's last commit, but another change. Taken for PR 1's, it would be
    // the old base, and `rebase --onto` would drop it without a word.
    let lab = stacked_lab("stack-alike");
    let m2 = lab.origin(&["log", "-1", "--format=%aI", "m"]);
    lab.commit_as(
        "n",
        "n",
        &[("src/b.rs", "b1 n\nb2\nb3\n".into())],
        "on m",
        &m2,
    );
    lab.commit_on("n", &[("src/d.rs", "d1 n\nd2\nd3\n".into())]);
    lab.pr_on(2, "n", "m", "green");
    lab.commit("main", "main", &[("src/a.rs", "a1\na2\na3 main\n".into())]);
    assert_eq!(apply(&lab.opts(), &[1]).unwrap(), [(1, Outcome::Merged)]);
    let before = lab.head_of("n");

    let out = apply(&lab.opts(), &[2]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => {
            assert!(why.contains("another change"), "{why}");
            assert!(why.contains("not cutting the PR on a guess"), "{why}");
        }
        o => panic!("{o:?}"),
    }
    assert_eq!(lab.head_of("n"), before, "nothing pushed, nothing dropped");
    assert!(!lab.gh_log().contains("pr merge 2"));
}

// ---------------------------------------------------------------- whitespace, long lists

#[test]
fn commits_that_differ_only_in_whitespace_are_not_the_same_change() {
    let lab = Lab::new("whitespace");
    lab.commit("w1", "main", &[("src/b.rs", "b1 x\nb2\nb3\n".into())]);
    lab.commit("w2", "main", &[("src/b.rs", "b1  x\nb2\nb3\n".into())]);
    let (a, b) = (lab.head_of("w1"), lab.head_of("w2"));
    let o = lab.opts();
    git(&lab.work, &["fetch", "-q", "origin"]);
    assert!(!same_commit_patch(&o, 0, &a, &b).unwrap());
    assert!(
        same_commit_patch(&o, 0, &a, &a).unwrap(),
        "the control: one commit is itself"
    );
    // The whole PR too: a review of one is not a review of the other.
    assert!(!same_pr_change(&o, 0, "refs/remotes/origin/main", &a, &b));
    assert!(same_pr_change(&o, 0, "refs/remotes/origin/main", &a, &a));
}

/// Thirty merged PRs into main newer than PR 1 (records only).
fn thirty_newer_merged(lab: &Lab) {
    for n in 3..=32 {
        lab.pr(n, "main", "green");
        lab.put(n, "state", "MERGED\n");
        lab.put(
            n,
            "merged_oid",
            "0000000000000000000000000000000000000000\n",
        );
        lab.put(n, "commits.json", "");
        lab.put(n, "head", &format!("gone-{n}\n"));
    }
}

#[test]
fn a_stack_s_parent_past_the_first_thirty_merged_prs_is_found() {
    let lab = stacked_lab("stack-31st");
    lab.commit("main", "main", &[("src/d.rs", "d1 main\nd2\nd3\n".into())]);
    assert_eq!(apply(&lab.opts(), &[1]).unwrap(), [(1, Outcome::Merged)]);
    thirty_newer_merged(&lab);

    let out = apply(&lab.opts(), &[2]).unwrap();
    assert_eq!(out, [(2, Outcome::Merged)], "{}", lab.gh_log());
    assert_eq!(
        lab.origin(&["diff", "--name-only", "main~1", "main"]),
        "src/c.rs"
    );
}

#[test]
fn a_list_of_merged_prs_that_may_be_cut_stops() {
    let lab = stacked_lab("stack-cut");
    lab.commit("main", "main", &[("src/d.rs", "d1 main\nd2\nd3\n".into())]);
    assert_eq!(apply(&lab.opts(), &[1]).unwrap(), [(1, Outcome::Merged)]);
    thirty_newer_merged(&lab);
    let before = lab.head_of("n");
    let mut o = lab.opts();
    o.merged_limit = 10;

    let out = apply(&o, &[2]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => assert!(why.contains("the list may be cut"), "{why}"),
        o => panic!("{o:?}"),
    }
    assert_eq!(lab.head_of("n"), before);
    assert!(!lab.gh_log().contains("pr merge 2"));
}

#[test]
fn a_pr_line_shaped_like_a_conflict_marker_stops_the_union() {
    let lab = Lab::new("union-marker");
    lab.commit(
        "p1",
        "main",
        &[(
            CHANGELOG,
            changelog(&["one"]).replace("- one\n", "- one\n>>>>>>> shown in the docs\n- two\n"),
        )],
    );
    lab.pr(1, "p1", "green");
    lab.commit("main", "main", &[(CHANGELOG, changelog(&["landed"]))]);
    let before = lab.head_of("p1");

    let out = apply(&lab.opts(), &[1]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => assert!(why.contains("ambiguous conflict"), "{why}"),
        o => panic!("{o:?}"),
    }
    assert_eq!(lab.head_of("p1"), before, "nothing pushed");
    assert!(!lab.gh_log().contains("pr merge"));
    let p = plan(&lab.opts(), &[1]).unwrap();
    assert_eq!(p.rows[0].conflict, Conflict::Code(vec![CHANGELOG.into()]));
}

// ---------------------------------------------------------------- an own commit before the merged ones

#[test]
fn stack_on_will_not_cut_past_an_own_commit() {
    let c = |oid: &str, h: &str, at: &str| CommitInfo {
        oid: oid.into(),
        headline: h.into(),
        authored: at.into(),
    };
    let merged = serde_json::json!([{"number": 8, "state": "MERGED", "baseRefName": "main",
        "headRefOid": "r2", "commits": [
            {"oid": "r1", "messageHeadline": "base one", "authoredDate": "t1"},
            {"oid": "r2", "messageHeadline": "base two", "authoredDate": "t2"}]}]);
    let mut alike = |_: &str, _: &str| Ok(true);
    let mut pr = pr_with(9, "n", "main", &[]);
    pr.commits = vec![
        c("e0", "mine first", "t0"),
        c("o1", "base one", "t1"),
        c("o2", "base two", "t2"),
        c("n1", "mine", "t3"),
    ];
    let e = stack_on(&pr, merged.as_array().unwrap(), &mut alike).unwrap_err();
    assert!(e.contains("\"mine first\" comes before merged #8"), "{e}");
    // The control: without that commit the cut is made.
    pr.commits.remove(0);
    let s = stack_on(&pr, merged.as_array().unwrap(), &mut alike)
        .unwrap()
        .unwrap();
    assert_eq!((s.old_base.as_str(), s.own), ("o2", 1));
}

#[test]
fn an_own_commit_before_the_merged_pr_s_copies_stops_and_nothing_is_dropped() {
    // PR 2: a commit of its own, then copies of PR 1's two commits (same
    // headline, date and change), then another of its own. Cut at the last
    // copy, `rebase --onto` would drop the first commit too.
    let lab = stacked_lab("stack-own-first");
    let date = |rev: &str| lab.origin(&["log", "-1", "--format=%aI", rev]);
    let (m1, m2) = (date("m~1"), date("m"));
    lab.commit("o", "main", &[("src/b.rs", "b1 own\nb2\nb3\n".into())]);
    lab.commit_as(
        "o",
        "o",
        &[("src/a.rs", "a1 m\na2\na3\n".into())],
        "on m",
        &m1,
    );
    lab.commit_as(
        "o",
        "o",
        &[("src/a.rs", "a1 M\na2\na3\n".into())],
        "on m",
        &m2,
    );
    lab.commit_on("o", &[("src/d.rs", "d1\nd2 own\nd3\n".into())]);
    lab.pr(3, "o", "green");
    lab.commit("main", "main", &[("src/c.rs", "c1\nc2\nc3 main\n".into())]);
    assert_eq!(apply(&lab.opts(), &[1]).unwrap(), [(1, Outcome::Merged)]);
    let before = lab.head_of("o");

    let out = apply(&lab.opts(), &[3]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => assert!(why.contains("would drop it"), "{why}"),
        o => panic!("{o:?}"),
    }
    assert_eq!(lab.head_of("o"), before, "nothing pushed");
    assert!(!lab.gh_log().contains("pr merge 3"));
}

/// `land --plan` on a real repository: `gh pr list --json commits` asked
/// every commit for its authors and GitHub refused the query ("requesting
/// up to 1,000,000 possible nodes … exceeds the maximum limit of 500,000").
/// The own query asks no authors and stays far below the limit.
#[test]
fn the_merged_pr_query_stays_under_githubs_node_limit() {
    let args = merged_query_args("o", "r", "--base", "main", MERGED_PAGE, None);
    let query = args.iter().find_map(|a| a.strip_prefix("query=")).unwrap();
    assert!(!query.contains("authors"), "{query}");
    assert!(args.contains(&"base=main".to_string()), "{args:?}");
    assert!(!args.iter().any(|a| a.starts_with("head=")), "{args:?}");
    // Possible nodes: every `first: N` multiplies what is inside it.
    let mut nodes = 0usize;
    let mut scale = 1usize;
    let mut depth_scale = vec![1usize];
    let mut pending: Option<usize> = None;
    let mut rest = query;
    while let Some(i) = rest.find(['(', '{', '}']) {
        let c = rest.as_bytes()[i];
        if c == b'(' {
            let close = rest[i..].find(')').unwrap() + i;
            let inner = &rest[i..close];
            pending = inner.find(" first: ").map(|k| {
                let n = &inner[k + 8..];
                let end = n
                    .find(|c: char| !c.is_ascii_alphanumeric() && c != '$')
                    .unwrap_or(n.len());
                match &n[..end] {
                    "$first" => MERGED_PAGE,
                    x => x.parse().unwrap(),
                }
            });
            rest = &rest[close + 1..];
            continue;
        }
        if c == b'{' {
            if let Some(n) = pending.take() {
                scale *= n;
                nodes += scale;
            }
            depth_scale.push(scale);
        } else {
            depth_scale.pop();
            scale = *depth_scale.last().unwrap();
        }
        rest = &rest[i + 1..];
    }
    assert!(nodes > 0 && nodes <= 500_000, "{nodes} possible nodes");
    // the next page names its cursor; `--head` asks by head
    let next = merged_query_args("o", "r", "--head", "feat", 7, Some("c2"));
    assert!(next.contains(&"head=feat".to_string()));
    assert!(next.contains(&"first=7".to_string()));
    assert!(next.contains(&"after=c2".to_string()));
}

// ---------------------------------------------------------------- what `brighella mutate` found blind

/// Mutant `no_codex_ok: false → true` in `Opts::default()` survived: merging
/// without Codex's review is the owner's word, never the default.
#[test]
fn merging_without_codex_is_not_the_default() {
    let o = Opts::default();
    assert!(!o.no_codex_ok);
    assert_eq!(o.merged_limit, 1000);
}

/// Mutant "not ours → ask anyway" survived: in someone else's PR a stale
/// review is a stop, and Codex is not asked there.
#[test]
fn a_stale_review_in_someone_else_s_pr_does_not_ask_codex() {
    let lab = simple_pr("codex-stale-theirs");
    lab.put(1, "author", "bob");
    lab.put(
        1,
        "comments.json",
        &codex_state_for(OLD, "completed", false, false),
    );
    let out = apply(&lab.opts(), &[1]).unwrap();
    match &out[0].1 {
        Outcome::Stopped(why) => assert!(why.contains("not asking Codex there"), "{why}"),
        o => panic!("{o:?}"),
    }
    assert_eq!(asks(&lab, 1), 0, "{}", lab.gh_log());
    assert!(!lab.gh_log().contains("pr merge"));
}

/// Mutant "the same id → not the merged PR's" survived: commits carried with
/// their very ids (no rebase) before the cut are the merged PR's.
#[test]
fn stack_on_takes_commits_carried_with_their_own_ids() {
    let c = |oid: &str, h: &str, at: &str| CommitInfo {
        oid: oid.into(),
        headline: h.into(),
        authored: at.into(),
    };
    let mut pr = pr_with(9, "n", "main", &[]);
    pr.commits = vec![
        c("o1", "base one", "t1"),
        c("o2", "base two", "t2"),
        c("n1", "mine", "t3"),
    ];
    let merged = serde_json::json!([{"number": 8, "state": "MERGED", "baseRefName": "main",
        "headRefOid": "o2", "commits": [
            {"oid": "o1", "messageHeadline": "base one", "authoredDate": "t1"},
            {"oid": "o2", "messageHeadline": "base two", "authoredDate": "t2"}]}]);
    // the same ids need no patch check: one that fails shows it is not asked
    let mut never = |_: &str, _: &str| Err("not to be asked".to_string());
    let s = stack_on(&pr, merged.as_array().unwrap(), &mut never)
        .unwrap()
        .unwrap();
    assert_eq!((s.on, s.old_base.as_str(), s.own), (8, "o2", 1));
}

/// Mutant `own > 0 → own <= 0` survived: the plan's words for a stack.
#[test]
fn a_stack_says_how_many_commits_are_its_own() {
    let mut s = Stack {
        on: 8,
        old_base: "0123456789abcdef".into(),
        onto: "main".into(),
        own: 2,
    };
    assert_eq!(
        s.word(),
        "stacked on merged #8: its 2 commit(s) go onto main without #8's (after 0123456789)"
    );
    s.own = 0;
    assert_eq!(
        s.word(),
        "stacked on merged #8: its own commits go onto main without #8's (after 0123456789)"
    );
}

/// A page of merged PRs: flattened commits, the next cursor, the last page
/// when `hasNextPage` is false or missing, and a stop on a stuck cursor.
#[test]
fn a_page_of_merged_prs_reads() {
    let node = serde_json::json!({"number": 8, "state": "MERGED", "headRefOid": "h",
        "commits": {"nodes": [{"commit": {"oid": "a", "messageHeadline": "x", "authoredDate": "t"}}]}});
    let page = |info: serde_json::Value| serde_json::json!({"data": {"repository": {"pullRequests": {"nodes": [node.clone()], "pageInfo": info}}}});
    let (prs, next) = merged_page(
        &page(serde_json::json!({"hasNextPage": true, "endCursor": "c2"})),
        None,
    )
    .unwrap();
    assert_eq!(next.as_deref(), Some("c2"));
    assert_eq!(prs[0]["commits"][0]["oid"], "a");
    assert_eq!(commits_of(&prs[0]).len(), 1);
    let (_, next) = merged_page(
        &page(serde_json::json!({"hasNextPage": false, "endCursor": "c3"})),
        None,
    )
    .unwrap();
    assert_eq!(next, None);
    // no pageInfo at all: the last page, not an endless read
    let (_, next) = merged_page(&page(serde_json::json!(null)), None).unwrap();
    assert_eq!(next, None);
    let e = merged_page(
        &page(serde_json::json!({"hasNextPage": true, "endCursor": "c2"})),
        Some("c2"),
    )
    .unwrap_err();
    assert!(e.contains("without a new cursor"), "{e}");
    assert!(merged_page(&serde_json::json!({"data": {}}), None).is_err());
}
