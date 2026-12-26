//! `brighella push-gate` on throwaway git repositories, each with a tiny
//! Cargo package (no dependencies: a build takes a second or two).

use brighella::push_gate::{
    gate, hook_refs, install_hook, judge_tests, resolve_base, tally, test_scope, Opts, Outcome,
    Report, TestScope, HOOK_MARK,
};
use std::path::{Path, PathBuf};
use std::process::Command;

fn sh(dir: &Path, cmd: &str) -> String {
    let o = Command::new("sh")
        .args(["-c", cmd])
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.org")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.org")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{cmd}: {}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

const LIB: &str = "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() {\n        assert_eq!(super::add(2, 2), 4);\n    }\n}\n";
const EXTRA: &str = "#[test]\nfn extra_adds() {\n    assert_eq!(tiny::add(1, 2), 3);\n}\n";

/// A repository with `main` (the base) and a branch `work` checked out.
fn repo(tag: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("push-gate-{tag}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("src")).unwrap();
    std::fs::create_dir_all(d.join("tests")).unwrap();
    std::fs::write(
        d.join("Cargo.toml"),
        "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n",
    )
    .unwrap();
    std::fs::write(d.join("src/lib.rs"), LIB).unwrap();
    std::fs::write(d.join("tests/extra.rs"), EXTRA).unwrap();
    std::fs::write(d.join("README.md"), "# tiny\n").unwrap();
    std::fs::write(d.join(".gitignore"), "/target\n").unwrap();
    sh(
        &d,
        "git init -q -b main . && git add -A && git commit -qm base && git checkout -qb work",
    );
    d
}

fn commit(d: &Path, file: &str, text: &str) {
    std::fs::write(d.join(file), text).unwrap();
    sh(d, "git add -A && git commit -qm change");
}

fn opts(d: &Path) -> Opts {
    Opts {
        repo: d.to_path_buf(),
        base: Some("main".into()),
        heavy_run: false,
        pre_review: true,
        target_dir: Some(d.join("target")),
        ..Opts::default()
    }
}

fn step<'a>(r: &'a Report, name: &str) -> &'a brighella::push_gate::Step {
    r.steps
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no step {name}: {r:#?}"))
}

#[test]
fn a_clean_change_is_ready() {
    let d = repo("clean");
    commit(&d, "src/lib.rs", &LIB.replace("a + b", "b + a"));
    let r = gate(&opts(&d));
    assert!(r.ready, "{r:#?}");
    assert_eq!(r.verdict, "READY TO PUSH");
    let names: Vec<&str> = r.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["fmt", "clippy", "test", "pre-review"]);
    assert!(matches!(r.packages[0].tests, TestScope::All { .. }));
    // both the unit test and the integration test ran
    assert!(step(&r, "test").line.starts_with("2 passed"), "{r:#?}");
}

#[test]
fn only_a_changed_test_file_runs_only_its_target() {
    let d = repo("target");
    commit(
        &d,
        "tests/extra.rs",
        &EXTRA.replace("(1, 2), 3", "(2, 2), 4"),
    );
    let r = gate(&opts(&d));
    assert!(r.ready, "{r:#?}");
    assert_eq!(
        r.packages[0].tests,
        TestScope::Targets {
            names: vec!["extra".into()]
        }
    );
    let t = step(&r, "test");
    assert!(t.command.ends_with("--test extra"), "{}", t.command);
    assert!(t.line.starts_with("1 passed"), "{}", t.line);
}

#[test]
fn every_failing_check_is_named_with_its_first_line() {
    let d = repo("bad");
    // badly formatted, a clippy warning, a failing test
    let lib = LIB
        .replace(
            "pub fn add(a: i32, b: i32) -> i32 {",
            "pub fn add(a: i32, b: i32) -> i32 {  let unused = 1;",
        )
        .replace("a + b\n", "a - b\n");
    commit(&d, "src/lib.rs", &lib);
    let r = gate(&opts(&d));
    assert!(!r.ready);
    let fmt = step(&r, "fmt");
    assert_eq!(fmt.outcome, Outcome::Failed);
    assert!(fmt.line.starts_with("Diff in "), "{}", fmt.line);
    let clippy = step(&r, "clippy");
    assert_eq!(clippy.outcome, Outcome::Failed);
    assert!(clippy.line.contains("unused"), "{}", clippy.line);
    assert!(clippy.line.contains("src/lib.rs:"), "{}", clippy.line);
    let test = step(&r, "test");
    assert_eq!(test.outcome, Outcome::Failed);
    assert!(test.line.contains("FAILED"), "{}", test.line);
    assert!(
        r.verdict.starts_with("NOT READY TO PUSH: fmt"),
        "{}",
        r.verdict
    );
    // the whole output is kept in the git folder
    let log = clippy.log.as_ref().unwrap();
    assert!(log.contains("/.git/push-gate/"), "{log}");
    assert!(std::fs::read_to_string(log).unwrap().contains("unused"));
}

#[test]
fn an_ignored_test_is_not_a_passed_one() {
    let d = repo("ignored");
    commit(
        &d,
        "src/lib.rs",
        &LIB.replace("    #[test]\n", "    #[test]\n    #[ignore]\n"),
    );
    let r = gate(&opts(&d));
    assert!(!r.ready, "{r:#?}");
    let t = step(&r, "test");
    assert!(
        t.line.contains("1 tests ignored, not run: tests::adds"),
        "{}",
        t.line
    );
    let mut o = opts(&d);
    o.allow_skipped = true;
    assert!(gate(&o).ready);
}

#[test]
fn a_dirty_tree_stops_before_any_build() {
    let d = repo("dirty");
    commit(&d, "src/lib.rs", &LIB.replace("a + b", "b + a"));
    std::fs::write(d.join("src/lib.rs"), LIB).unwrap();
    let r = gate(&opts(&d));
    assert!(!r.ready);
    assert_eq!(r.steps.len(), 1, "{r:#?}");
    assert!(
        r.steps[0].line.contains("src/lib.rs"),
        "{}",
        r.steps[0].line
    );
    let mut o = opts(&d);
    o.allow_dirty = true;
    o.pre_review = false;
    assert!(gate(&o).ready);
}

#[test]
fn markdown_no_code_names_needs_no_tests() {
    let d = repo("docs");
    commit(&d, "README.md", "# tiny\n\nMore words.\n");
    let r = gate(&opts(&d));
    assert!(r.ready, "{r:#?}");
    assert!(matches!(r.packages[0].tests, TestScope::None { .. }));
    assert!(r.steps.iter().all(|s| s.name != "test"));
}

#[test]
fn the_scope_of_files() {
    let yes = |_: &str| true;
    let no_rust = || Ok(vec!["fn main() {}".to_string()]);
    let readme_rust = || Ok(vec!["#![doc = include_str!(\"../README.md\")]".to_string()]);
    let f = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        test_scope(
            "crates/a",
            &f(&["crates/a/tests/x.rs", "crates/a/tests/y/main.rs"]),
            &yes,
            &no_rust
        )
        .unwrap(),
        TestScope::Targets {
            names: vec!["x".into(), "y".into()]
        }
    );
    // a fixture, a helper module of the tests, Cargo.toml: any test
    for file in [
        "tests/fixtures/a.txt",
        "tests/common/mod.rs",
        "Cargo.toml",
        "build.rs",
    ] {
        assert!(
            matches!(
                test_scope(".", &f(&[file]), &yes, &no_rust).unwrap(),
                TestScope::All { .. }
            ),
            "{file}"
        );
    }
    assert!(matches!(
        test_scope(".", &f(&["README.md"]), &yes, &readme_rust).unwrap(),
        TestScope::All { .. }
    ));
    assert!(matches!(
        test_scope(".", &f(&["docs/x.md"]), &yes, &no_rust).unwrap(),
        TestScope::None { .. }
    ));
    // a removed test file has no target left to run
    assert!(matches!(
        test_scope(".", &f(&["tests/gone.rs"]), &|_: &str| false, &no_rust).unwrap(),
        TestScope::None { .. }
    ));
}

#[test]
fn libtest_output_is_read_whole() {
    let out = "running 2 tests\ntest a ... ok\ntest b ... ignored, needs a VM\n\ntest result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
    let t = tally(out);
    assert_eq!((t.binaries, t.passed, t.ignored), (2, 1, 1));
    assert_eq!(t.ignored_names, ["b"]);
    assert_eq!(judge_tests(true, out, false).0, Outcome::Failed);
    assert_eq!(judge_tests(true, out, true).0, Outcome::Passed);
    // no `test result:` at all is not a pass, whatever the exit code
    assert_eq!(
        judge_tests(true, "   Compiling x\n", true).0,
        Outcome::Failed
    );
    let none = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
    assert_eq!(judge_tests(true, none, false).0, Outcome::Failed);
    let fail = "test a ... FAILED\n\nthread 'a' (7) panicked at src/lib.rs:9:9:\nassertion failed\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n";
    let (o, line) = judge_tests(false, fail, false);
    assert_eq!(o, Outcome::Failed);
    assert!(
        line.starts_with(
            "test a FAILED: thread 'a' (7) panicked at src/lib.rs:9:9: assertion failed"
        ),
        "{line}"
    );
}

#[test]
fn the_hook_checks_only_a_push_of_head() {
    let head = "a".repeat(40);
    let other = "b".repeat(40);
    let zero = "0".repeat(40);
    assert_eq!(hook_refs("", &head), None);
    assert_eq!(
        hook_refs(&format!("refs/heads/x {head} refs/heads/x {zero}\n"), &head),
        Some(Ok(()))
    );
    // a deletion pushes no commit
    assert_eq!(
        hook_refs(&format!("(delete) {zero} refs/heads/x {other}\n"), &head),
        None
    );
    let e = hook_refs(
        &format!("refs/heads/y {other} refs/heads/y {zero}\n"),
        &head,
    )
    .unwrap()
    .unwrap_err();
    assert!(e.contains("not HEAD") && e.contains("--no-verify"), "{e}");
    assert!(hook_refs("garbage\n", &head).unwrap().is_err());
}

#[test]
fn the_installed_hook_stops_a_push_and_no_verify_passes() {
    let d = repo("hook");
    let remote = d.with_file_name("push-gate-hook-remote.git");
    let _ = std::fs::remove_dir_all(&remote);
    sh(&d, &format!("git init -q --bare {}", remote.display()));
    sh(&d, &format!("git remote add up {}", remote.display()));
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_brighella"));
    let p = install_hook(&d, &bin, false).unwrap();
    assert!(std::fs::read_to_string(&p).unwrap().contains(HOOK_MARK));
    // ours is replaced quietly; someone else's is kept unless forced
    install_hook(&d, &bin, false).unwrap();
    std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
    assert!(install_hook(&d, &bin, false)
        .unwrap_err()
        .contains("someone else"));
    install_hook(&d, &bin, true).unwrap();
    // a dirty tree: the gate refuses before any build (and before heavy-run)
    commit(&d, "src/lib.rs", &LIB.replace("a + b", "b + a"));
    std::fs::write(d.join("src/lib.rs"), LIB).unwrap();
    let o = Command::new("git")
        .args(["push", "-q", "up", "work"])
        .current_dir(&d)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success(), "{err}");
    assert!(err.contains("NOT READY TO PUSH: tree"), "{err}");
    assert!(err.contains("git push --no-verify"), "{err}");
    sh(&d, "git push -q --no-verify up work");
}

#[test]
fn the_base_is_the_upstream_else_a_remotes_main() {
    let d = repo("base");
    let remote = d.with_file_name("push-gate-base-remote.git");
    let _ = std::fs::remove_dir_all(&remote);
    sh(&d, &format!("git init -q --bare {}", remote.display()));
    sh(&d, &format!("git remote add up {}", remote.display()));
    // no upstream, no remote main yet: an error, not a guess
    assert!(resolve_base(&d, None).is_err());
    sh(&d, "git push -q --no-verify up main");
    assert_eq!(resolve_base(&d, None).unwrap(), "up/main");
    sh(&d, "git push -q --no-verify -u up work");
    assert_eq!(resolve_base(&d, None).unwrap(), "up/work");
    assert_eq!(resolve_base(&d, Some("main")).unwrap(), "main");
    // detached: no branch, no upstream
    sh(&d, "git checkout -q --detach");
    assert_eq!(resolve_base(&d, None).unwrap(), "up/main");
}
