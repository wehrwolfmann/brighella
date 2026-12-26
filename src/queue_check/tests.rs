use super::*;
use std::path::PathBuf;
use std::time::Duration;

fn fixture(name: &str) -> String {
    std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/queue-check")
            .join(name),
    )
    .unwrap()
}

/// A folder of its own under `target/` (not /tmp), removed on drop.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/queue-check-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("answers")).unwrap();
        Scratch { dir }
    }

    /// A fake `gh` that answers `gh api PATH` from files of `answers/`
    /// (an `OFFLINE` file there: no network), as codex-learn's tests do.
    fn gh(&self) -> Gh {
        let prog = self.dir.join("gh");
        if !prog.exists() {
            crate::test_support::write_script(
                &prog,
                "#!/bin/sh\n[ \"$1\" = api ] || { echo \"fake gh: $*\" >&2; exit 1; }\n\
                 d=\"$(dirname \"$0\")/answers\"\n\
                 f=\"$d/$(printf %s \"$2\" | tr '/?&=:@' '______').json\"\n\
                 [ -f \"$d/OFFLINE\" ] && { echo 'error connecting to api.github.com' >&2; exit 1; }\n\
                 [ -f \"$f\" ] || { echo \"fake gh: nothing for $2\" >&2; exit 1; }\ncat \"$f\"\n",
            );
        }
        Gh {
            prog: prog.to_string_lossy().into_owned(),
            timeout: Duration::from_secs(20),
            retry_delay: Duration::ZERO,
            attempts: 1,
        }
    }

    fn put(&self, path: &str, body: &str) {
        let name: String = path
            .chars()
            .map(|c| if "/?&=:@".contains(c) { '_' } else { c })
            .collect();
        std::fs::write(self.dir.join("answers").join(format!("{name}.json")), body).unwrap();
    }

    /// The answers gh gave on 26.12.2026 for the lesson's two pull requests.
    fn lesson_answers(&self) {
        self.put(
            "repos/Seafoam-Labs/Shelly-ALPM/pulls/2339",
            &fixture("shelly-pulls-2339.json"),
        );
        self.put(
            "repos/Seafoam-Labs/Shelly-ALPM/compare/development...382ab70a6dff6c8b5650a8403d4e9187b98ddf2d",
            &fixture("shelly-compare.json"),
        );
        self.put(
            "repos/waywallen/waywallen/pulls?state=all&head=wehrwolfmann:ui/start-page&per_page=100&page=1",
            &fixture("waywallen-pulls-head.json"),
        );
        self.put(
            "repos/waywallen/waywallen/pulls/527",
            &fixture("waywallen-pulls-527.json"),
        );
        self.put(
            "repos/waywallen/waywallen/issues/527",
            &fixture("waywallen-issues-527.json"),
        );
    }

    fn sh(&self, dir: &str, cmd: &str) {
        let d = self.dir.join(dir);
        std::fs::create_dir_all(&d).unwrap();
        let o = std::process::Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .current_dir(&d)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{cmd}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }

    fn path(&self, p: &str) -> String {
        self.dir.join(p).to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn opts() -> Options {
    Options {
        fetch: false,
        fetch_timeout: Duration::from_secs(30),
    }
}

fn one(s: &Scratch, sig: Signal) -> Check {
    let r = run(
        "t",
        &[Item {
            title: "t".into(),
            line: None,
            signals: vec![sig],
        }],
        &s.gh(),
        &opts(),
    );
    r.items[0].checks[0].clone()
}

#[test]
fn the_example_config_parses_into_the_lessons_three_items() {
    let text = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/queue-check.example.toml"),
    )
    .unwrap();
    let items = parse_toml(&text).unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(
        items[0].signals,
        vec![Signal::Pr {
            repo: "Seafoam-Labs/Shelly-ALPM".into(),
            number: 2339,
            want: Want::Rebased
        }]
    );
    assert_eq!(
        items[1].signals,
        vec![Signal::PrHead {
            repo: "waywallen/waywallen".into(),
            head: "wehrwolfmann:ui/start-page".into(),
            want: Want::Open
        }]
    );
    match &items[2].signals[..] {
        [Signal::File {
            repo,
            path,
            contains,
            at,
        }] => {
            assert!(repo.ends_with("Projects/arlecchino"), "{repo:?}");
            assert_eq!(path, "docs/midletpascal.md");
            assert_eq!(contains.as_deref(), Some("recursive-descent parser"));
            assert_eq!(at.as_deref(), Some("main"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn bad_configs_are_refused_with_the_reason() {
    let bad = [
        (
            "[[item]]\ntitle = \"x\"\npr = \"nope\"\n",
            "not OWNER/REPO#N",
        ),
        (
            "[[item]]\ntitle = \"x\"\ninto = \"main\"\n",
            "into needs branch or commit",
        ),
        ("[[item]]\ntitle = \"x\"\ncontains = \"a\"\n", "need file"),
        (
            "[[item]]\ntitle = \"x\"\nbranch = \"nocolon\"\n",
            "REPO-PATH:BRANCH",
        ),
        (
            "[[item]]\ntitle = \"x\"\ncommit = \"r:xyz!\"\n",
            "not a commit id",
        ),
        (
            "[[item]]\ntitle = \"x\"\npr = \"a/b#1\"\nwant = \"soon\"\n",
            "merged, open, rebased",
        ),
        ("[[item]]\ntitle = \"x\"\nwant = \"open\"\n", "want needs"),
        (
            "[[item]]\ntitle = \"x\"\npr_head = \"a/b@main\"\n",
            "OWNER/REPO@USER:BRANCH",
        ),
        (
            "[[item]]\ntitle = \"x\"\nprr = \"a/b#1\"\n",
            "unknown field",
        ),
        ("[[item]]\ntitle = \"\"\n", "no title"),
    ];
    for (text, want) in bad {
        let e = parse_toml(text).unwrap_err();
        assert!(e.contains(want), "{text:?}: {e}");
    }
}

#[test]
fn markdown_list_items_with_signs_and_bare_references() {
    let md = "# Queue\n\
        Some prose about Seafoam-Labs/Shelly-ALPM#1 that is not an item.\n\
        \n\
        - [ ] Rebase Shelly `pr=Seafoam-Labs/Shelly-ALPM#2339` `want=rebased`\n\
        * [x] waywallen --page, https://github.com/waywallen/waywallen/pull/527 (also waywallen/waywallen#527)\n\
        3. Write docs `file=~/x:docs/a.md` `contains=parser` and `code` stays\n\
        + Ask about o/r#12 and https://github.com/o/r/issues/13\n\
        - Nothing to check here\n";
    let items = parse_list(md, false).unwrap();
    assert_eq!(items.len(), 5, "{items:#?}");
    assert_eq!(items[0].title, "Rebase Shelly");
    assert_eq!(items[0].line, Some(4));
    assert_eq!(
        items[0].signals,
        vec![Signal::Pr {
            repo: "Seafoam-Labs/Shelly-ALPM".into(),
            number: 2339,
            want: Want::Rebased
        }]
    );
    // The link and the bare reference are one pull request.
    assert_eq!(
        items[1].signals,
        vec![Signal::Pr {
            repo: "waywallen/waywallen".into(),
            number: 527,
            want: Want::Merged
        }]
    );
    assert_eq!(items[2].title, "Write docs and `code` stays");
    assert!(matches!(&items[2].signals[..], [Signal::File { path, .. }] if path == "docs/a.md"));
    assert_eq!(
        items[3].signals,
        vec![
            Signal::Issue {
                repo: "o/r".into(),
                number: 13,
                want: Want::Merged
            },
            Signal::Issue {
                repo: "o/r".into(),
                number: 12,
                want: Want::Merged
            },
        ]
    );
    assert!(items[4].signals.is_empty());
    // A text file: every line is an item, # lines are comments.
    let txt = parse_list("# plan\nfirst o/r#1\n\n- second\n", true).unwrap();
    assert_eq!(
        txt.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(),
        ["first o/r#1", "second"]
    );
    // A key given twice on one line is refused.
    let e = parse_list("- x `pr=a/b#1` `pr=a/b#2`\n", false).unwrap_err();
    assert!(e.contains("line 1: pr given twice"), "{e}");
}

#[test]
fn an_unreadable_sign_makes_the_item_unchecked_not_undone() {
    let c = |v| Check {
        what: "w".into(),
        verdict: v,
        detail: String::new(),
    };
    use Verdict::*;
    assert_eq!(combine(&[c(Done), c(Done)]), Done);
    assert_eq!(combine(&[c(NotDone), c(NotDone)]), NotDone);
    assert_eq!(combine(&[c(Done), c(NotDone)]), Partial);
    assert_eq!(combine(&[c(Partial)]), Partial);
    assert_eq!(combine(&[c(Done), c(Unknown)]), Unknown);
    assert_eq!(combine(&[]), Unknown);
}

/// The lesson's three items, through recorded gh answers and a real git
/// repository standing in for Arlecchino's.
#[test]
fn the_lessons_three_items_are_seen_as_done() {
    let s = Scratch::new("lesson");
    s.lesson_answers();
    s.sh("origin.git", "git init -q --bare -b main");
    s.sh(
        "arl",
        "git init -q -b main && git remote add origin ../origin.git && mkdir docs && \
         printf '# MIDletPascal\\nIts compiler is a\\nrecursive-descent parser that writes bytecode\\n' > docs/midletpascal.md && \
         git add -A && git commit -qm docs && git push -q origin main",
    );
    let toml = format!(
        "[[item]]\ntitle = \"Rebase Shelly\"\npr = \"Seafoam-Labs/Shelly-ALPM#2339\"\nwant = \"rebased\"\n\
         [[item]]\ntitle = \"waywallen --page\"\npr_head = \"waywallen/waywallen@wehrwolfmann:ui/start-page\"\nwant = \"open\"\n\
         [[item]]\ntitle = \"MIDletPascal docs\"\nfile = \"{}:docs/midletpascal.md\"\ncontains = \"recursive-descent parser\"\nat = \"origin/main\"\n",
        s.path("arl")
    );
    let items = parse_toml(&toml).unwrap();
    let r = run("lesson.toml", &items, &s.gh(), &opts());
    let v: Vec<Verdict> = r.items.iter().map(|i| i.verdict).collect();
    // On 26.12 the rebased pull request had fallen 28 commits behind again:
    // partly done, said so with the number; the other two are done.
    assert_eq!(
        v,
        [Verdict::Partial, Verdict::Done, Verdict::Done],
        "{}",
        render(&r)
    );
    assert!(
        r.items[0].checks[0]
            .detail
            .contains("28 commits behind development"),
        "{}",
        render(&r)
    );
    assert!(
        r.items[1].checks[0].detail.starts_with("#527 open (filed)"),
        "{}",
        render(&r)
    );
    assert!(
        r.items[2].checks[0]
            .detail
            .contains("found in origin/main, line 3"),
        "{}",
        render(&r)
    );
    let text = render(&r);
    assert!(text.starts_with(
        "queue-check: lesson.toml — 3 items: 2 already done, 1 partly done, 0 not done, 0 can't check\n"
    ));
    assert!(
        text.contains("\nalready done  waywallen --page\n"),
        "{text}"
    );
    let json = serde_json::to_value(&r).unwrap();
    assert_eq!(json["items"][1]["verdict"], "done");
    assert_eq!(
        json["items"][0]["checks"][0]["what"],
        "pr Seafoam-Labs/Shelly-ALPM#2339"
    );
}

#[test]
fn pull_requests_and_issues_by_what_is_wanted() {
    let s = Scratch::new("gh");
    s.lesson_answers();
    let pr = |want| Signal::Pr {
        repo: "waywallen/waywallen".into(),
        number: 527,
        want,
    };
    assert_eq!(one(&s, pr(Want::Open)).verdict, Verdict::Done);
    let c = one(&s, pr(Want::Merged));
    assert_eq!(c.verdict, Verdict::Partial);
    assert!(c.detail.contains("open, not merged yet"), "{}", c.detail);
    // A bare reference that is a pull request is checked as one.
    let c = one(
        &s,
        Signal::Issue {
            repo: "waywallen/waywallen".into(),
            number: 527,
            want: Want::Open,
        },
    );
    assert_eq!(c.verdict, Verdict::Done, "{}", c.detail);
    // Merged, closed, issues.
    s.put("repos/o/r/pulls/1", r#"{"number":1,"title":"a","state":"closed","merged":true,"merged_at":"2026-12-20T10:00:00Z"}"#);
    s.put("repos/o/r/pulls/2", r#"{"number":2,"title":"b","state":"closed","merged":false,"merged_at":null,"closed_at":"2026-12-21T10:00:00Z"}"#);
    s.put("repos/o/r/issues/3", r#"{"number":3,"title":"c","state":"closed","state_reason":"completed","closed_at":"2026-12-22T10:00:00Z"}"#);
    s.put("repos/o/r/issues/4", r#"{"number":4,"title":"d","state":"closed","state_reason":"not_planned","closed_at":"2026-12-22T10:00:00Z"}"#);
    s.put(
        "repos/o/r/issues/5",
        r#"{"number":5,"title":"e","state":"open"}"#,
    );
    let p = |n| Signal::Pr {
        repo: "o/r".into(),
        number: n,
        want: Want::Rebased,
    };
    let i = |n| Signal::Issue {
        repo: "o/r".into(),
        number: n,
        want: Want::Merged,
    };
    let c = one(&s, p(1));
    assert_eq!(
        (c.verdict, c.detail.as_str()),
        (Verdict::Done, "#1 merged 2026-12-20 — a")
    );
    assert_eq!(one(&s, p(2)).verdict, Verdict::NotDone);
    assert_eq!(one(&s, i(3)).verdict, Verdict::Done);
    assert!(one(&s, i(4)).detail.contains("not planned"));
    assert_eq!(one(&s, i(5)).verdict, Verdict::NotDone);
    // No pull request from a head.
    s.put(
        "repos/o/r/pulls?state=all&head=me:x&per_page=100&page=1",
        "[]",
    );
    let c = one(
        &s,
        Signal::PrHead {
            repo: "o/r".into(),
            head: "me:x".into(),
            want: Want::Open,
        },
    );
    assert_eq!(
        (c.verdict, c.detail.as_str()),
        (Verdict::NotDone, "no pull request from me:x")
    );
}

#[test]
fn heads_are_read_page_by_page_and_a_cut_list_is_not_an_answer() {
    let s = Scratch::new("pages");
    let open =
        |n: u64| format!(r#"{{"number":{n},"title":"t","state":"closed","merged_at":null}}"#);
    let page1: Vec<String> = (1..=100).map(open).collect();
    s.put(
        "repos/o/r/pulls?state=all&head=me:x&per_page=100&page=1",
        &format!("[{}]", page1.join(",")),
    );
    s.put(
        "repos/o/r/pulls?state=all&head=me:x&per_page=100&page=2",
        r#"[{"number":101,"title":"late","state":"closed","merged_at":"2026-12-01T00:00:00Z"}]"#,
    );
    let sig = Signal::PrHead {
        repo: "o/r".into(),
        head: "me:x".into(),
        want: Want::Merged,
    };
    let c = one(&s, sig.clone());
    assert_eq!(
        c.verdict,
        Verdict::Done,
        "the merged one is on page 2: {}",
        c.detail
    );
    assert!(c.detail.starts_with("#101 merged"));
    // Page 2 fails: the 100 closed ones are not taken for the whole list.
    std::fs::remove_file(
        s.dir
            .join("answers/repos_o_r_pulls_state_all_head_me_x_per_page_100_page_2.json"),
    )
    .unwrap();
    let c = one(&s, sig);
    assert_eq!(c.verdict, Verdict::Unknown, "{}", c.detail);
}

#[test]
fn no_network_is_cant_check_and_exit_one() {
    let s = Scratch::new("offline");
    s.lesson_answers();
    std::fs::write(s.dir.join("answers/OFFLINE"), "").unwrap();
    let items = parse_list(
        "- Rebase `pr=Seafoam-Labs/Shelly-ALPM#2339`\n- empty\n",
        false,
    )
    .unwrap();
    let r = run("q.md", &items, &s.gh(), &opts());
    assert_eq!(r.items[0].verdict, Verdict::Unknown);
    assert!(
        r.items[0].checks[0].detail.contains("error connecting"),
        "{}",
        r.items[0].checks[0].detail
    );
    assert_eq!(r.items[1].verdict, Verdict::Unknown);
    assert!(r.items[1].checks[0].detail.starts_with("no sign to check"));
    assert_eq!((r.done, r.not_done, r.unknown), (0, 0, 2));
}

/// A repository with a remote: merged, squashed, partly picked, not
/// merged, only on the remote, deleted.
#[test]
fn branches_merged_squashed_partial_or_not() {
    let s = Scratch::new("branches");
    s.sh("origin.git", "git init -q --bare -b main");
    s.sh(
        "r",
        "git init -q -b main && git remote add origin ../origin.git && echo a > a && git add a && git commit -qm a && \
         git push -q origin main && \
         git checkout -qb merged && echo m > m && git add m && git commit -qm m && \
         git checkout -q main && git merge -q --no-ff -m merge merged && \
         git checkout -qb squashed && echo s1 > s1 && git add s1 && git commit -qm s1 && echo s2 > s2 && git add s2 && git commit -qm s2 && \
         git checkout -q main && git merge -q --squash squashed && git commit -qm squash && \
         git checkout -qb partial && echo p1 > p1 && git add p1 && git commit -qm p1 && echo p2 > p2 && git add p2 && git commit -qm p2 && \
         git checkout -q main && echo z > z && git add z && git commit -qm z && git cherry-pick partial~1 >/dev/null && \
         git checkout -qb open && echo o > o && git add o && git commit -qm o && \
         git checkout -q main && git checkout -qb remote-only && echo ro > ro && git add ro && git commit -qm ro && git checkout -q main && \
         git merge -q --no-ff -m m2 remote-only && git push -q origin main remote-only && git branch -qD remote-only && \
         git fetch -q origin",
    );
    let repo = s.dir.join("r");
    let b = |name: &str, into: Option<&str>| Signal::Branch {
        repo: repo.clone(),
        branch: name.into(),
        into: into.map(str::to_string),
    };
    let c = one(&s, b("merged", Some("main")));
    assert_eq!(
        (c.verdict, c.detail.as_str()),
        (Verdict::Done, "merged is merged into main")
    );
    let c = one(&s, b("squashed", Some("main")));
    assert_eq!(c.verdict, Verdict::Done, "{}", c.detail);
    assert!(
        c.detail.contains("content is already in main"),
        "{}",
        c.detail
    );
    let c = one(&s, b("partial", Some("main")));
    assert_eq!(c.verdict, Verdict::Partial, "{}", c.detail);
    assert!(
        c.detail.contains("1 of 2 commits in main, 1 not"),
        "{}",
        c.detail
    );
    let c = one(&s, b("open", Some("main")));
    assert_eq!(c.verdict, Verdict::NotDone, "{}", c.detail);
    // Only origin/remote-only is left; into defaults through origin/main.
    s.sh("r", "git push -q origin main");
    let c = one(&s, b("remote-only", None));
    assert_eq!(c.verdict, Verdict::Done, "{}", c.detail);
    assert!(
        c.detail
            .starts_with("origin/remote-only is merged into origin/main"),
        "{}",
        c.detail
    );
    assert!(c.detail.contains("remotes fetched"), "{}", c.detail);
    let c = one(&s, b("gone", Some("main")));
    assert_eq!(c.verdict, Verdict::Unknown, "{}", c.detail);
    assert!(c.detail.contains("deleted after a merge, or not fetched?"));
    assert_eq!(one(&s, b("merged", Some("nope"))).verdict, Verdict::Unknown);
    let c = one(
        &s,
        Signal::Branch {
            repo: s.dir.join("answers"),
            branch: "x".into(),
            into: None,
        },
    );
    assert_eq!(c.verdict, Verdict::Unknown);
}

#[test]
fn commits_and_files() {
    let s = Scratch::new("commits");
    s.sh(
        "r",
        "git init -q -b main && echo a > a && git add a && git commit -qm a && \
         git checkout -qb side && echo b > b && git add b && git commit -qm b && \
         git checkout -qb picked main && echo p > p && git add p && git commit -qm p && \
         git checkout -q main && echo z > z && git add z && git commit -qm z && git cherry-pick picked >/dev/null && \
         mkdir docs && printf 'one\\ntwo parser\\n' > docs/x.md && git add docs && git commit -qm docs && \
         printf 'changed\\n' > docs/x.md",
    );
    let repo = s.dir.join("r");
    let rev = |r: &str| {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", r])
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    let (side, picked) = (rev("side"), rev("picked"));
    let cm = |sha: &str, into: Option<&str>| Signal::Commit {
        repo: repo.clone(),
        sha: sha.into(),
        into: into.map(str::to_string),
    };
    assert_eq!(one(&s, cm(&side, None)).verdict, Verdict::Done);
    let c = one(&s, cm(&side, Some("main")));
    assert_eq!(
        (c.verdict, c.detail.as_str()),
        (Verdict::Partial, "the commit is here, not in main")
    );
    let c = one(&s, cm(&picked, Some("main")));
    assert_eq!(c.verdict, Verdict::Done, "{}", c.detail);
    assert!(c.detail.contains("by content"));
    assert_eq!(one(&s, cm("deadbeef", None)).verdict, Verdict::NotDone);
    let f = |contains: Option<&str>, at: Option<&str>, path: &str| Signal::File {
        repo: repo.clone(),
        path: path.into(),
        contains: contains.map(str::to_string),
        at: at.map(str::to_string),
    };
    // The working tree was changed after the commit; at = main reads the commit.
    let c = one(&s, f(Some("parser"), Some("main"), "docs/x.md"));
    assert_eq!(
        (c.verdict, c.detail.as_str()),
        (Verdict::Done, "found in main, line 2")
    );
    assert_eq!(
        one(&s, f(Some("parser"), None, "docs/x.md")).verdict,
        Verdict::NotDone
    );
    assert_eq!(
        one(&s, f(Some("changed"), None, "docs/x.md")).verdict,
        Verdict::Done
    );
    assert_eq!(one(&s, f(None, None, "docs/x.md")).verdict, Verdict::Done);
    assert_eq!(
        one(&s, f(None, None, "docs/none.md")).verdict,
        Verdict::NotDone
    );
    assert_eq!(
        one(&s, f(None, Some("main"), "docs/none.md")).verdict,
        Verdict::NotDone
    );
    assert_eq!(
        one(&s, f(None, Some("nope"), "docs/x.md")).verdict,
        Verdict::Unknown
    );
}

#[test]
fn a_failed_fetch_is_cant_check() {
    let s = Scratch::new("fetch");
    s.sh(
        "r",
        "git init -q -b main && echo a > a && git add a && git commit -qm a && \
         git remote add origin ../missing.git",
    );
    let items = vec![Item {
        title: "t".into(),
        line: None,
        signals: vec![Signal::Branch {
            repo: s.dir.join("r"),
            branch: "main".into(),
            into: Some("main".into()),
        }],
    }];
    let o = Options {
        fetch: true,
        fetch_timeout: Duration::from_secs(30),
    };
    let r = run("q", &items, &s.gh(), &o);
    assert_eq!(r.items[0].verdict, Verdict::Unknown);
    assert!(
        r.items[0].checks[0].detail.starts_with("git fetch failed"),
        "{}",
        r.items[0].checks[0].detail
    );
}

#[test]
fn arguments() {
    assert_eq!(main(&[]), 2);
    assert_eq!(main(&["--bogus".into()]), 2);
    assert_eq!(main(&["a".into(), "b".into()]), 2);
    assert_eq!(main(&["/nonexistent/queue.toml".into()]), 2);
}

#[test]
fn want_in_a_list_line_goes_with_its_links() {
    let items = parse_list(
        "- x https://github.com/o/r/pull/9 and o/r#10 `want=open`\n",
        false,
    )
    .unwrap();
    assert_eq!(
        items[0].signals,
        vec![
            Signal::Pr {
                repo: "o/r".into(),
                number: 9,
                want: Want::Open
            },
            Signal::Issue {
                repo: "o/r".into(),
                number: 10,
                want: Want::Open
            },
        ]
    );
    let e = parse_list("- y `want=open`\n", false).unwrap_err();
    assert!(e.contains("line 1: want needs"), "{e}");
    let e = parse_list("- z o/r#1 `want=later`\n", false).unwrap_err();
    assert!(e.contains("merged, open, rebased"), "{e}");
}

/// A clone whose only remote is not `origin` and has a slash in its name:
/// the branch and `into` are found on it, by its full name.
#[test]
fn a_remote_that_is_not_origin() {
    let s = Scratch::new("remotes");
    s.sh("up.git", "git init -q --bare -b main");
    s.sh(
        "w",
        "git init -q -b main && git remote add origin ../up.git && echo a > a && git add a && git commit -qm a && \
         git checkout -qb feat/x && echo x > x && git add x && git commit -qm x && git checkout -q main && \
         git merge -q --no-ff -m m feat/x && git push -q origin main feat/x",
    );
    s.sh(
        "c",
        "git init -q -b side && git remote add my/fork ../up.git && git fetch -q my/fork",
    );
    let c = one(
        &s,
        Signal::Branch {
            repo: s.dir.join("c"),
            branch: "feat/x".into(),
            into: Some("main".into()),
        },
    );
    assert_eq!(c.verdict, Verdict::Done, "{}", c.detail);
    assert!(
        c.detail
            .starts_with("my/fork/feat/x is merged into my/fork/main"),
        "{}",
        c.detail
    );
    let c = one(
        &s,
        Signal::Branch {
            repo: s.dir.join("c"),
            branch: "feat/x".into(),
            into: None,
        },
    );
    assert_eq!(
        c.verdict,
        Verdict::Done,
        "main found on my/fork without into: {}",
        c.detail
    );
}
