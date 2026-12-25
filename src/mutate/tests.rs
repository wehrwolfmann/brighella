use super::rules::*;
use super::*;
use std::collections::BTreeMap;

fn all_lines(src: &str) -> BTreeSet<usize> {
    (1..=src.lines().count()).collect()
}

/// (rule, from, to, line) of every mutant of `src` on every line.
fn shapes(src: &str) -> Vec<(&'static str, String, String, usize)> {
    mutants("src/x.rs", src, &all_lines(src))
        .into_iter()
        .map(|m| (m.rule, m.from, m.to, m.line))
        .collect()
}

fn s(
    rule: &'static str,
    from: &str,
    to: &str,
    line: usize,
) -> (&'static str, String, String, usize) {
    (rule, from.into(), to.into(), line)
}

#[test]
fn comments_strings_and_chars_are_not_code() {
    let src = "let a = \"x == y\"; // a == b\nlet c = '='; /* != */ let d = r#\"<\"#;\nfn f<'a>(x: &'a u8) {}\n";
    let m = code_mask(src);
    let code: String = src
        .char_indices()
        .filter(|&(i, _)| m[i])
        .map(|(_, c)| c)
        .collect();
    assert!(!code.contains("=="), "{code}");
    assert!(!code.contains("!="), "{code}");
    assert!(code.contains("let d = ;"), "{code}");
    // a lifetime is code, not the start of a char literal
    assert!(code.contains("fn f<'a>(x: &'a u8) {}"), "{code}");
}

#[test]
fn every_kind_of_string_literal_is_not_code() {
    let src = r####"fn f() {
    let a = cr#"x == "y" && true"#;
    let b = c"a == b || !c";
    let c = br##"p < q "# true"##;
    let d = b"x >= 1";
    let e = b'!';
    let g = r"m != n";
    let h = cr"false";
}
"####;
    let got = shapes(src);
    assert!(got.is_empty(), "{got:#?}");
    // and the code after them is code again
    let after = format!("{src}fn k(a: bool) -> bool {{ !a }}\n");
    assert_eq!(shapes(&after), vec![s("not", "!", "", 10)]);
}

#[test]
fn the_simple_rules() {
    let src = "fn f(a: u32, b: u32, v: &[u8], ok: bool) -> u32 {
    if a == b && !ok {
        return 0;
    }
    if a < b || a >= 3 {
        return a + 1;
    }
    let t = v.is_empty();
    let u = true;
    b - 1
}
";
    let got = shapes(src);
    for want in [
        s("eq", "==", "!=", 2),
        s("logic", "&&", "||", 2),
        s("not", "!", "", 2),
        s("cmp", "<", ">=", 5),
        s("logic", "||", "&&", 5),
        s("cmp", ">=", "<", 5),
        s("one", "+", "-", 6),
        s("is-empty", "", "!", 8),
        s("bool", "true", "false", 9),
        s("one", "-", "+", 10),
    ] {
        assert!(got.contains(&want), "missing {want:?} in {got:#?}");
    }
    // the function's `->` and the slice type are not comparisons
    assert!(!got.iter().any(|g| g.0 == "cmp" && g.3 == 1), "{got:#?}");
}

#[test]
fn generics_macros_closures_and_question_marks_are_left_alone() {
    let src = "fn g() -> Result<Vec<u8>, String> {
    let f = || 1;
    let x: Option<u8> = None;
    assert!(x.is_none());
    let y = foo()?;
    let z = -1;
    #![allow(dead_code)]
    Ok(vec![])
}
";
    let got = shapes(src);
    assert!(got.is_empty(), "{got:#?}");
}

#[test]
fn an_early_error_return_is_made_to_never_fire() {
    let src = "fn h(n: usize) -> Result<(), String> {
    if n > 10 {
        return Err(\"big\".into());
    }
    if n == 3 {
        bail!(\"three\");
    }
    if let Some(x) = it() {
        return Err(x);
    }
    if n == 4 {
        log(n);
    }
    Ok(())
}
";
    let got = shapes(src);
    assert!(
        got.contains(&s("early-return", "n > 10", "false", 2)),
        "{got:#?}"
    );
    assert!(
        got.contains(&s("early-return", "n == 3", "false", 5)),
        "{got:#?}"
    );
    // `if let` and a block without an error exit are not this rule's
    assert!(
        !got.iter()
            .any(|g| g.0 == "early-return" && (g.3 == 8 || g.3 == 11)),
        "{got:#?}"
    );
    // only the `return Err` line added: the `if` above it is still found
    let only = mutants("src/x.rs", src, &BTreeSet::from([3]));
    assert_eq!(only.len(), 1, "{only:#?}");
    assert_eq!((only[0].rule, only[0].line), ("early-return", 2));
}

#[test]
fn some_becomes_none_only_where_it_is_returned() {
    let src = "fn k(v: u8) -> Option<u8> {
    let a = Some(v);
    match v {
        0 => Some(1),
        _ => {}
    }
    if v == 1 {
        return Some(2);
    }
    Some(v + 3)
}
";
    let got: Vec<_> = shapes(src).into_iter().filter(|g| g.0 == "none").collect();
    assert_eq!(
        got,
        vec![
            s("none", "Some(2)", "None", 8),
            s("none", "Some(v + 3)", "None", 10)
        ]
    );
}

#[test]
fn test_modules_and_test_only_files_are_skipped() {
    let src = "pub fn f(a: bool) -> bool {
    !a
}

#[cfg(test)]
mod tests {
    #[test]
    fn t() {
        assert!(super::f(false) == true);
    }
}
";
    let got = shapes(src);
    assert_eq!(got, vec![s("not", "!", "", 2)]);
    assert!(declared_test_only(
        "pub mod a;\n#[cfg(test)]\nmod test_support;\n",
        "test_support"
    ));
    assert!(!declared_test_only(
        "pub mod a;\n#[cfg(test)]\nmod test_support;\n",
        "a"
    ));
    assert!(is_source_path("src/land.rs"));
    assert!(is_source_path("crates/x/src/a/b.rs"));
    assert!(!is_source_path("tests/commands.rs"));
    assert!(!is_source_path("src/land/tests.rs"));
    assert!(!is_source_path("build.rs"));
    assert_eq!(
        parents_of("src/land/review.rs").unwrap(),
        (
            "review".to_string(),
            vec![
                "src/land.rs".to_string(),
                "src/land/mod.rs".into(),
                "src/land/lib.rs".into(),
                "src/land/main.rs".into()
            ]
        )
    );
}

#[test]
fn the_added_lines_of_a_zero_context_diff() {
    let diff = "diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -3,0 +4,2 @@ fn x() {
+    a
+    b
@@ -10 +12 @@
-old
+new
@@ -20,3 +23,0 @@
-gone
diff --git a/src/gone.rs b/src/gone.rs
--- a/src/gone.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-x
-y
";
    let got = added_lines(diff);
    let want: BTreeMap<String, BTreeSet<usize>> =
        BTreeMap::from([("src/a.rs".to_string(), BTreeSet::from([4, 5, 12]))]);
    assert_eq!(got, want);
}

fn fake(file: &str, line: usize) -> Mutant {
    Mutant {
        file: file.into(),
        line,
        col: 1,
        rule: "eq",
        start: 0,
        end: 0,
        from: String::new(),
        to: String::new(),
    }
}

#[test]
fn the_choice_is_even_over_files_and_places() {
    let mut all: Vec<Mutant> = (1..=30).map(|l| fake("src/big.rs", l)).collect();
    all.extend((1..=2).map(|l| fake("src/small.rs", l)));
    all.extend((1..=5).map(|l| fake("src/mid.rs", l)));
    let got = pick(all.clone(), 10);
    let per = |f: &str| got.iter().filter(|m| m.file == f).count();
    assert_eq!(
        (per("src/big.rs"), per("src/mid.rs"), per("src/small.rs")),
        (4, 4, 2)
    );
    let big: Vec<usize> = got
        .iter()
        .filter(|m| m.file == "src/big.rs")
        .map(|m| m.line)
        .collect();
    assert_eq!(big, vec![1, 8, 16, 23], "spread over the file, not its top");
    // the same every time, whatever the input order
    let mut rev = all.clone();
    rev.reverse();
    rev.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    assert_eq!(pick(rev, 10), got);
    assert_eq!(pick(all.clone(), 100).len(), all.len());
}

#[test]
fn every_mutant_of_the_rules_changes_the_text() {
    let src = include_str!("rules.rs");
    for m in mutants("src/mutate/rules.rs", src, &all_lines(src)) {
        assert_ne!(m.apply(src), src, "{m:?}");
        assert!(
            src.is_char_boundary(m.start) && src.is_char_boundary(m.end),
            "{m:?}"
        );
    }
}

#[test]
fn the_fixture_has_its_two_mutants() {
    let (die, live) = fixture_mutants();
    assert_eq!((die.rule, die.to.as_str()), ("cmp", "<"));
    assert_eq!((live.rule, live.to.as_str()), ("eq", "!="));
}

#[test]
fn the_build_form_of_a_test_command() {
    let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        build_of(&v(&[
            "cargo",
            "test",
            "-p",
            "a b",
            "--",
            "--test-threads=1"
        ]))
        .as_deref(),
        Some("'cargo' 'test' '--no-run' '-p' 'a b'")
    );
    assert_eq!(build_of(&v(&["make", "check"])), None);
}

#[test]
fn options() {
    let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let o = parse(&v(&[
        "--base", "x^", "--max=5", "--json", "--", "cargo", "test", "it's",
    ]))
    .unwrap();
    assert_eq!((o.base.as_str(), o.max, o.json), ("x^", 5, true));
    assert_eq!(o.test_cmd, "'cargo' 'test' 'it'\\''s'");
    assert_eq!(
        o.build_cmd.as_deref(),
        Some("'cargo' 'test' '--no-run' 'it'\\''s'")
    );
    assert!(o
        .work
        .ends_with(Path::new("build/mutate").join(o.repo.file_name().unwrap())));
    assert!(parse(&v(&["--max", "0"])).is_err());
    assert!(parse(&v(&["--bogus"])).is_err());
}

// ---------------------------------------------------------------- a real run

fn scratch(name: &str) -> PathBuf {
    // on disk under target/, not in /tmp (RAM on the dev machine)
    let d = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("test-mutate-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn sh(dir: &Path, cmd: &str) {
    let st = Command::new("sh")
        .args(["-c", cmd])
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .status()
        .unwrap();
    assert!(st.success(), "{cmd}");
}

/// Every file under `dir` (but `.git/` objects and `target/`) with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(d: &Path, root: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            let rel = p.strip_prefix(root).unwrap().to_path_buf();
            if rel.starts_with("target") || rel.starts_with(".git/objects") {
                continue;
            }
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// A crate whose branch adds a tested and an untested function: the run
/// kills the mutants of the first, finds the survivors in the second, and
/// leaves the checkout exactly as it was. Builds the crate a few times.
#[test]
fn a_real_run_kills_finds_survivors_and_never_touches_the_checkout() {
    let root = scratch("run");
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        FIXTURE_TOML.replace("mutate-self-check", "demo"),
    )
    .unwrap();
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn zero() -> u32 {\n    0\n}\n",
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main . && git add -A && git commit -qm base && git tag base",
    );
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn zero() -> u32 {\n    0\n}\n\n".to_string() + FIXTURE_LIB,
    )
    .unwrap();
    sh(&repo, "git add -A && git commit -qm branch");
    // an uncommitted edit stays in the checkout and out of the run
    fs::write(repo.join("NOTES"), "mine\n").unwrap();
    let before = snapshot(&repo);
    let status_before = git(&repo, &["status", "--porcelain"]).unwrap();
    let o = Opts {
        repo: repo.clone(),
        base: "base".into(),
        head: "HEAD".into(),
        max: 40,
        timeout: Some(300),
        test_cmd: DEFAULT_TEST.into(),
        build_cmd: Some("cargo test --no-run -q".into()),
        work: root.join("work"),
        heavy_run: false,
        no_self_check: false,
        json: false,
    };
    let r = run(&o).unwrap();
    let text = render(&r);
    assert_eq!(snapshot(&repo), before, "the checkout changed");
    assert_eq!(
        git(&repo, &["status", "--porcelain"]).unwrap(),
        status_before
    );
    let verdict = |line: usize, from: &str| {
        r.tried
            .iter()
            .find(|t| t.mutant.line == line && t.mutant.from == from)
            .map(|t| t.verdict)
    };
    // lines of FIXTURE_LIB moved down by 4
    assert_eq!(verdict(6, ">="), Some(Verdict::Killed), "{text}");
    assert_eq!(verdict(10, "=="), Some(Verdict::Survived), "{text}");
    assert_eq!(r.exit_code(), 3, "{text}");
    assert!(text.contains("src/lib.rs:10:7  eq  `==` → `!=`"), "{text}");
    // the test module's own `!` is not a mutant
    assert!(r.tried.iter().all(|t| t.mutant.line < 13), "{text}");
    let j: serde_json::Value = serde_json::from_str(&render_json(&r)).unwrap();
    assert_eq!(j["survived"], 1);
    let _ = fs::remove_dir_all(&root);
}
