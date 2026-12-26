use super::lex::{fn_spans, lex};
use super::rules::{allowed, kind, KINDS};
use super::*;

/// The kinds found in `text` as file `path`, every line taken as added.
fn kinds_in(path: &str, text: &str) -> Vec<&'static str> {
    let all: BTreeSet<usize> = (1..=text.lines().count()).collect();
    let mut k: Vec<&'static str> = review_file(path, text, &all)
        .into_iter()
        .map(|f| f.kind)
        .collect();
    k.dedup();
    k
}

fn kinds(text: &str) -> Vec<&'static str> {
    kinds_in("src/x.rs", text)
}

/// `bad` is caught as `k`; `good`, its look-alike done right, is not.
fn pair(k: &str, bad: &str, good: &str) {
    assert!(kind(k).is_some(), "{k} is not in KINDS");
    let b = kinds(bad);
    assert!(b.contains(&k), "{k} not caught in:\n{bad}\nfound {b:?}");
    let g = kinds(good);
    assert!(
        !g.contains(&k),
        "{k} caught in the right one:\n{good}\nfound {g:?}"
    );
}

#[test]
fn first_page_a_page_size_without_reading_on() {
    pair(
        "first-page",
        r#"fn checks(g: &Gh, r: &str, s: &str) -> Value {
    g.api(&format!("repos/{r}/commits/{s}/check-runs?per_page=100")).unwrap()
}"#,
        r#"fn checks(g: &Gh, r: &str, s: &str) -> Result<Vec<Value>, Cut> {
    g.api_pages(&format!("repos/{r}/commits/{s}/check-runs"), 100, 30)
}"#,
    );
    pair(
        "first-page",
        r#"fn mrs(get: &dyn Fn(&str) -> Vec<Value>) -> Vec<Value> {
    get("merge_requests?state=all&per_page=100")
}"#,
        r#"fn mrs(get: &dyn Fn(&str) -> Vec<Value>) -> Result<Vec<Value>, String> {
    let v = get("merge_requests?state=all&per_page=100");
    if v.len() >= 100 {
        return Err("more than 100: INCOMPLETE".into());
    }
    Ok(v)
}"#,
    );
}

#[test]
fn first_page_graphql_first_n() {
    pair(
        "first-page",
        r#"const Q: &str = "query {
  pullRequest(number: 1) {
    reviewThreads(first: 100) { nodes { isResolved path } } } }";"#,
        r#"const Q: &str = "query {
  pullRequest(number: 1) {
    reviewThreads(first: 100, after: $after) {
      pageInfo { hasNextPage endCursor }
      nodes { isResolved path } } } }";"#,
    );
    // asking for exactly one (the last commit) is not a cut list
    assert!(kinds(r#"const Q: &str = "commits(last: 1) { nodes { oid } }";"#).is_empty());
}

#[test]
fn first_page_limit_and_capped_loops() {
    pair(
        "first-page",
        r#"fn merged(gh: &Gh) -> Vec<Value> {
    gh.json(&["pr", "list", "--state", "merged",
        "--limit", "30"])
}"#,
        r#"fn merged(gh: &Gh) -> Result<Vec<Value>, String> {
    let v = gh.json(&["pr", "list", "--state", "merged",
        "--limit", "30"]);
    if v.len() >= 30 { return Err("the list may be cut".into()); }
    Ok(v)
}"#,
    );
    // our own command line's --limit is no request
    assert!(kinds(
        r#"fn main(a: &str) { match a {
    "--limit" => {}
    _ => eprintln!("--limit N"),
} }"#
    )
    .is_empty());
    pair(
        "first-page",
        r#"fn search(r: &Runner) -> Result<(), String> {
    for _page in 0..15 {
        if !r.next()? { return Ok(()); }
    }
    Ok(())
}"#,
        r#"fn search(r: &Runner) -> Result<(), String> {
    for _page in 0..15 {
        if !r.next()? { return Ok(()); }
    }
    Err("more than 15 pages; the rest is not read".into())
}"#,
    );
    pair(
        "first-page",
        r#"fn status(g: &Gh, repo: &str, sha: &str) -> Value {
    g.api(&format!("repos/{repo}/commits/{sha}/status")).unwrap()
}"#,
        r#"fn pull(g: &Gh, repo: &str, n: u64) -> Value {
    g.api(&format!("repos/{repo}/pulls/{n}")).unwrap()
}"#,
    );
}

/// Codex on #63: the endpoint bound to a variable, the single call on a
/// later line of the function — still one page.
#[test]
fn first_page_an_endpoint_bound_then_called() {
    pair(
        "first-page",
        r#"fn status(g: &Gh, repo: &str, sha: &str) -> Value {
    let path = format!("repos/{repo}/commits/{sha}/status");
    let v = g.api(&path).unwrap();
    v
}"#,
        r#"fn status(g: &Gh, repo: &str, sha: &str) -> Vec<Value> {
    let path = format!("repos/{repo}/commits/{sha}/status");
    let v = g.api_pages(&path, 100, 30).unwrap();
    v
}"#,
    );
    // the call on the line before the endpoint (found blind by mutate)
    assert!(kinds(
        r#"fn status(g: &Gh, repo: &str, sha: &str) -> Value {
    g.api(
        &format!("repos/{repo}/commits/{sha}/status"),
    )
    .unwrap()
}"#
    )
    .contains(&"first-page"));
    // a lone `format!(` above the endpoint is no call: paged, not suspected
    assert!(!kinds(
        r#"fn status(g: &Gh, repo: &str, sha: &str) -> Vec<Value> {
    let path =
        format!(
            "repos/{repo}/commits/{sha}/status",
        );
    g.api_pages(&path, 100, 30).unwrap()
}"#
    )
    .contains(&"first-page"));
    // another variable called: not this endpoint
    assert!(!kinds(
        r#"fn f(g: &Gh, repo: &str, n: u64) -> Value {
    let path = format!("repos/{repo}/commits/x/status");
    let other = format!("repos/{repo}/pulls/{n}");
    g.api(&other).unwrap()
}"#
    )
    .contains(&"first-page"));
}

#[test]
fn incomplete_as_complete() {
    let body = |cond: &str| {
        format!(
            r#"fn verdict(answered: usize, all: usize, hits: usize) -> Status {{
    let mut truncated = false;
    if hits > 50 {{
        truncated = true;
    }}
    if truncated {{
        note("more than read");
    }}
    let a = 1;
    let b = 2;
    let c = 3;
    let d = 4;
    let e = 5;
    if {cond} {{
        Status::Incomplete
    }} else {{
        Status::Complete
    }}
}}"#
        )
    };
    pair(
        "incomplete-as-complete",
        &body("answered < all"),
        &body("answered < all || truncated"),
    );
}

#[test]
fn unknown_as_zero() {
    pair(
        "unknown-as-zero",
        r#"fn state(c: &Checkout) -> State {
    let ahead = c.ahead.unwrap_or(0);
    if ahead > 0 { State::Busy } else { State::Clean }
}"#,
        r#"fn state(c: &Checkout) -> State {
    let ahead = c.ahead.unwrap_or(0);
    println!("{ahead} ahead");
    State::Unknown
}"#,
    );
}

#[test]
fn swallowed_error() {
    pair(
        "swallowed-error",
        r#"fn log(path: &Path, line: &str) {
    let mut f = std::fs::File::create(path).unwrap();
    let _ = writeln!(f, "{line}");
}"#,
        r#"fn log(path: &Path, line: &str) -> std::io::Result<()> {
    let mut f = std::fs::File::create(path)?;
    writeln!(f, "{line}")?;
    let mut s = String::new();
    let _ = writeln!(s, "{line}");
    let _ = writeln!(std::io::stderr(), "{line}");
    Ok(())
}"#,
    );
    pair(
        "swallowed-error",
        "fn save(p: &Path, t: &str) {\n    let _ = std::fs::write(p, t);\n}",
        "fn save(p: &Path, t: &str) -> std::io::Result<()> {\n    std::fs::write(p, t)\n}",
    );
    pair(
        "swallowed-error",
        "fn hex(v: &[u8]) -> String {\n    v.iter().fold(String::new(), |mut s, x| {\n        let _ = write!(s, \"{x:02x}\");\n        s\n    })\n}\nfn f(o: &mut File) {\n    let _ = writeln!(\n        o,\n        \"x\"\n    );\n}",
        "fn hex(v: &[u8]) -> String {\n    v.iter().fold(String::new(), |mut s, x| {\n        let _ = write!(s, \"{x:02x}\");\n        s\n    })\n}",
    );
}

#[test]
fn stale_state() {
    let scan = |close: &str| {
        format!(
            r#"fn markers(t: &str) -> usize {{
    let mut open = false;
    let mut n = 0;
    for l in t.lines() {{
        if l.starts_with("<<<<<<< ") {{
            open = true;
        }}
        {close}
        if open && l == "=======" {{
            n += 1;
        }}
    }}
    n
}}"#
        )
    };
    pair(
        "stale-state",
        &scan(""),
        &scan(r#"if l.starts_with(">>>>>>> ") { open = false; }"#),
    );
    pair(
        "stale-state",
        r#"fn review(cr: &Value) -> Review {
    let commit = cr["commit_sha"].as_str().unwrap_or("");
    match cr["status"].as_str() {
        Some("completed") => Review::Done(commit.into()),
        _ => Review::Waiting,
    }
}"#,
        r#"fn review(cr: &Value, head: &str) -> Review {
    let commit = cr["commit_sha"].as_str().unwrap_or("");
    if commit != head {
        return Review::Waiting;
    }
    match cr["status"].as_str() {
        Some("completed") => Review::Done(commit.into()),
        _ => Review::Waiting,
    }
}"#,
    );
}

#[test]
fn look_alike() {
    pair(
        "look-alike",
        "fn same(&self, o: &C) -> bool {\n    self.authored == o.authored && self.headline == o.headline\n}",
        "fn same(&self, o: &C) -> bool {\n    self.oid == o.oid\n}",
    );
    pair(
        "look-alike",
        "fn pid(git: &str) -> Command {\n    let mut c = Command::new(git);\n    c.args([\"patch-id\", \"--stable\"]);\n    c\n}",
        "fn pid(git: &str) -> Command {\n    let mut c = Command::new(git);\n    c.args([\"patch-id\", \"--verbatim\"]);\n    c\n}",
    );
    pair(
        "look-alike",
        "fn name(m: &BTreeMap<String, String>) -> Option<&String> {\n    m.get(\"MIDlet-Name\")\n}",
        "fn name(m: &BTreeMap<String, String>) -> Option<&String> {\n    m.iter()\n        .find(|(k, _)| k.eq_ignore_ascii_case(\"MIDlet-Name\"))\n        .map(|(_, v)| v)\n}",
    );
    pair(
        "look-alike",
        "fn num(t: &str) -> f64 {\n    t.parse().unwrap_or(f64::NAN)\n}\nfn eq(a: f64, b: f64, tolerance: f64) -> bool {\n    (a - b).abs() <= tolerance\n}",
        "fn num(t: &str) -> Option<i128> {\n    t.parse::<i128>().ok()\n}\nfn eq(a: i128, b: i128, tolerance: i128) -> bool {\n    (a - b).abs() <= tolerance\n}",
    );
}

#[test]
fn relative_cwd() {
    pair(
        "relative-cwd",
        r#"fn go(out: &Path, case: &Path) -> bool {
    let mut argv = vec!["tool".to_string()];
    argv.push(out.display().to_string());
    Command::new(&argv[0]).args(&argv[1..]).current_dir(case).status().is_ok()
}"#,
        r#"fn go(out: &Path, case: &Path) -> bool {
    let out = std::path::absolute(out).unwrap_or(out.to_path_buf());
    let mut argv = vec!["tool".to_string()];
    argv.push(out.display().to_string());
    Command::new(&argv[0]).args(&argv[1..]).current_dir(case).status().is_ok()
}"#,
    );
    // a path in an error message is no argument
    assert!(!kinds(
        "fn go(case: &Path) -> Result<(), String> {\n    Command::new(\"x\").current_dir(case).status().map_err(|e| format!(\"{}: {e}\", case.display()))?;\n    Ok(())\n}"
    )
    .contains(&"relative-cwd"));
}

#[test]
fn path_by_slash() {
    pair(
        "path-by-slash",
        "fn hit(q: &str) -> bool {\n    if q.contains('/') && Path::new(q).is_file() {\n        return true;\n    }\n    false\n}",
        "fn hit(q: &str) -> bool {\n    if Path::new(q).is_file() {\n        return true;\n    }\n    false\n}",
    );
    pair(
        "path-by-slash",
        "fn url(repo: &str) -> String {\n    if repo.starts_with('/') || repo.starts_with(\"~/\") {\n        format!(\"file://{repo}\")\n    } else {\n        repo.to_string()\n    }\n}",
        "fn url(repo: &str) -> String {\n    if Path::new(repo).exists() {\n        format!(\"file://{repo}\")\n    } else {\n        repo.to_string()\n    }\n}",
    );
}

#[test]
fn name_collision() {
    pair(
        "name-collision",
        r#"fn run(jars: &[PathBuf], dir: &Path) {
    for jar in jars {
        let stem = jar.file_stem().unwrap().to_string_lossy().into_owned();
        let out = dir.join(&stem);
        work(out);
    }
}"#,
        r#"fn run(jars: &[PathBuf], dir: &Path) {
    for (i, jar) in jars.iter().enumerate() {
        let stem = jar.file_stem().unwrap().to_string_lossy().into_owned();
        let out = dir.join(format!("{i}"));
        println!("{stem}");
        work(out);
    }
}"#,
    );
}

#[test]
fn non_atomic_replace() {
    pair(
        "non-atomic-replace",
        "fn put(built: &Path, dest: &Path) -> std::io::Result<()> {\n    std::fs::copy(built, dest)?;\n    Ok(())\n}",
        "fn put(built: &Path, dest: &Path) -> std::io::Result<()> {\n    let part = dest.with_extension(\"part\");\n    std::fs::copy(built, &part)?;\n    std::fs::rename(&part, dest)\n}",
    );
}

#[test]
fn env_vs_config() {
    pair(
        "env-vs-config",
        "fn build(dir: &Path) -> Command {\n    let mut c = Command::new(\"cargo\");\n    c.current_dir(dir).env_remove(\"CARGO_TARGET_DIR\");\n    c\n}",
        "fn build(dir: &Path) -> Command {\n    let mut c = Command::new(\"cargo\");\n    c.env_remove(\"CARGO_TARGET_DIR\")\n        .env(\"CARGO_TARGET_DIR\", dir.join(\"target\"));\n    c\n}",
    );
}

#[test]
fn overwrite_key() {
    let parse = |guard: &str| {
        format!(
            r#"fn parse(log: &str) -> BTreeMap<String, bool> {{
    let mut out = BTreeMap::new();
    let mut section = String::new();
    for line in log.lines() {{
        let Some((name, end)) = line.split_once(" ... ") else {{
            continue;
        }};
        let key = format!("{{section}} :: {{name}}");
        {guard}
        out.insert(key, end == "ok");
    }}
    out
}}"#
        )
    };
    pair(
        "overwrite-key",
        &parse(""),
        &parse("if out.contains_key(&key) { panic!(\"twice: {key}\") }"),
    );
    // a plain key of its own (no pieces of text) is not suspected
    assert!(!kinds(
        "fn f(v: &[(String, u32)]) -> HashMap<String, u32> {\n    let mut m = HashMap::new();\n    for (n, x) in v {\n        m.insert(n.clone(), *x);\n    }\n    m\n}"
    )
    .contains(&"overwrite-key"));
}

/// Codex on #63: an added line inside a multi-line shell template is
/// checked too, not only the line that opens the literal.
#[test]
fn shell_quote_in_an_added_line_of_a_multiline_template() {
    let text = "fn s(root: &Path, dir: &str) -> String {\n    format!(\n        \"#!/bin/sh\n         set -e\n         cd {dir} && make\n         echo done\n\"\n    )\n}\n";
    // only line 5 (`cd {dir} && make`) is added
    let one: BTreeSet<usize> = [5].into_iter().collect();
    let f = review_file("src/x.rs", text, &one);
    assert!(
        f.iter().any(|f| f.kind == "shell-quote" && f.line == 5),
        "{f:?}"
    );
    // the same line quoted: nothing; another added line of it: nothing
    let good = text.replace("cd {dir}", "cd \\\"{dir}\\\"");
    assert!(review_file("src/x.rs", &good, &one).is_empty());
    let six: BTreeSet<usize> = [6].into_iter().collect();
    assert!(review_file("src/x.rs", text, &six).is_empty());
}

#[test]
fn shell_quote_looks_into_tests_too() {
    let bad = "#[test]\nfn t() {\n    write_script(&p, &format!(\"#!/bin/sh\\ncat '{}'\\n\", f.display()));\n}";
    let good = "#[test]\nfn t() {\n    write_script(&p, &format!(\"#!/bin/sh\\ncat {}\\n\", shell_quote(&f.display().to_string())));\n}";
    assert!(kinds_in("tests/x.rs", bad).contains(&"shell-quote"));
    assert!(kinds(bad).contains(&"shell-quote"));
    assert!(!kinds(good).contains(&"shell-quote"));
    pair(
        "shell-quote",
        "fn s(dir: &str) -> String {\n    format!(\"#!/bin/sh\\ncd {dir} && make\\n\")\n}",
        "fn s(dir: &str) -> String {\n    format!(\"#!/bin/sh\\ncd \\\"{dir}\\\" && make\\n\")\n}",
    );
    // a message with «exit» in it is no script
    assert!(kinds(
        "fn m(log: &Path, c: Option<i32>) -> String {\n    format!(\"no test line (exit {:?}); its log {}\", c, log.display())\n}"
    )
    .is_empty());
    // shell_quote itself
    assert!(kinds("fn shell_quote(s: &str) -> String {\n    format!(\"'{}'\", s.replace('\\'', \"'\\\\''\"))\n}").is_empty());
}

#[test]
fn guessed_parse() {
    pair(
        "guessed-parse",
        "fn end(bare: &str) -> bool {\n    if bare.starts_with(\">>>>>>>\") {\n        return true;\n    }\n    false\n}",
        "fn end(bare: &str) -> bool {\n    if bare == \">>>>>>>\" || bare.starts_with(\">>>>>>> \") {\n        return true;\n    }\n    false\n}",
    );
    pair(
        "guessed-parse",
        "fn sections(log: &str) -> Vec<String> {\n    let mut v = Vec::new();\n    for line in log.lines() {\n        if let Some(i) = line.rfind(\" (\") {\n            v.push(line[..i].to_string());\n        }\n    }\n    v\n}",
        "fn sections(log: &str) -> Vec<String> {\n    let mut v = Vec::new();\n    for line in log.lines() {\n        if let Some(s) = line.strip_suffix(')') {\n            v.push(s.to_string());\n        }\n    }\n    v\n}",
    );
}

#[test]
fn an_allow_with_a_reason_silences_only_its_kind() {
    let bad = "fn log(f: &mut File) {\n    let _ = writeln!(f, \"x\");\n}";
    assert_eq!(kinds(bad), ["swallowed-error"]);
    let allowed_text = "fn log(f: &mut File) {\n    // pre-review: allow swallowed-error — the log is best effort\n    let _ = writeln!(f, \"x\");\n}";
    assert!(kinds(allowed_text).is_empty());
    let same_line = "fn log(f: &mut File) {\n    let _ = writeln!(f, \"x\"); // pre-review: allow swallowed-error: best effort\n}";
    assert!(kinds(same_line).is_empty());
    let other_kind = "fn log(f: &mut File) {\n    // pre-review: allow first-page — not this one\n    let _ = writeln!(f, \"x\");\n}";
    assert_eq!(kinds(other_kind), ["swallowed-error"]);
    let no_reason = "fn log(f: &mut File) {\n    // pre-review: allow swallowed-error\n    let _ = writeln!(f, \"x\");\n}";
    assert_eq!(kinds(no_reason), ["swallowed-error"]);
    let raw: Vec<String> = no_reason.lines().map(str::to_string).collect();
    assert!(allowed(&raw, 2).1, "an allow without a reason is noticed");
}

#[test]
fn only_added_lines_and_only_rust_count() {
    let text = "fn log(f: &mut File) {\n    let _ = writeln!(f, \"x\");\n}\n";
    assert!(review_file("src/x.rs", text, &BTreeSet::from([1, 3])).is_empty());
    assert_eq!(review_file("src/x.rs", text, &BTreeSet::from([2])).len(), 1);
    assert!(review_file("docs/x.md", text, &BTreeSet::from([2])).is_empty());
    // code in a comment or a string is not code
    let quiet = "fn f() {\n    // let _ = writeln!(f, \"x\");\n    let s = \"let _ = std::fs::write(p, t);\";\n}\n";
    assert!(kinds(quiet).is_empty());
}

#[test]
fn every_kind_is_documented_once() {
    let mut ids: Vec<&str> = KINDS.iter().map(|k| k.id).collect();
    let n = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), n);
    let doc = include_str!("../../docs/pre-review.md");
    for k in KINDS {
        assert!(
            doc.contains(&format!("`{}`", k.id)),
            "docs/pre-review.md lacks {}",
            k.id
        );
    }
}

#[test]
fn the_lexer_tells_code_from_strings_and_comments() {
    let l = lex("let a = \"x { y\"; // z {\nlet c = '{'; let r = r#\"q\"#;\nfn f() {\n}\n");
    assert_eq!(l.code[0].trim_end(), "let a = \"     \";");
    assert_eq!(l.code[0].len(), l.raw[0].len());
    assert_eq!(l.strs[0].trim(), "x { y");
    assert_eq!(l.code[1], "let c = ' '; let r = r#\" \"#;");
    assert_eq!(l.lits.len(), 2);
    assert_eq!(l.lits[1].text, "q");
    assert_eq!(fn_spans(&l.code), [(2, 3)]);
}

#[test]
fn added_lines_from_a_diff() {
    let d = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -3,0 +4,2 @@ fn x\n+one\n+two\n@@ -10 +12 @@\n-old\n+new\ndiff --git a/gone.rs b/gone.rs\n--- a/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n";
    let a = added_lines(d).unwrap();
    assert_eq!(a.len(), 1);
    assert_eq!(a["src/a.rs"], BTreeSet::from([4, 5, 12]));
}

fn scratch(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("pre-review-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn sh_git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

/// The control: a branch with a known mistake fails (exit 1, the finding at
/// its line), the same branch made right passes (exit 0).
#[test]
fn it_can_fail_on_a_branch_and_pass_when_it_is_fixed() {
    let d = scratch("branch");
    sh_git(&d, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(d.join("src")).unwrap();
    std::fs::write(d.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    sh_git(&d, &["add", "."]);
    sh_git(&d, &["commit", "-q", "-m", "base"]);
    sh_git(&d, &["checkout", "-q", "-b", "topic"]);
    std::fs::write(
        d.join("src/lib.rs"),
        "pub fn a() {}\npub fn log(f: &mut std::fs::File) {\n    use std::io::Write;\n    let _ = writeln!(f, \"x\");\n}\n",
    )
    .unwrap();
    sh_git(&d, &["commit", "-q", "-am", "bad"]);
    let r = review(&d, "main", Some("HEAD"));
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.findings.len(), 1, "{:?}", r.findings);
    assert_eq!(
        (r.findings[0].line, r.findings[0].kind),
        (4, "swallowed-error")
    );
    let args = |more: &[&str]| -> Vec<String> {
        let mut v = vec![
            "--repo".to_string(),
            d.display().to_string(),
            "--base".into(),
            "main".into(),
        ];
        v.extend(more.iter().map(|s| s.to_string()));
        v
    };
    assert_eq!(main(&args(&["--json"])), 1);
    // the working tree is read too: fix it without committing
    std::fs::write(
        d.join("src/lib.rs"),
        "pub fn a() {}\npub fn log(f: &mut std::fs::File) -> std::io::Result<()> {\n    use std::io::Write;\n    writeln!(f, \"x\")\n}\n",
    )
    .unwrap();
    assert_eq!(main(&args(&["--json"])), 0);
    // a new file not yet added counts whole
    std::fs::write(
        d.join("src/new.rs"),
        "fn s(p: &std::path::Path) {\n    let _ = std::fs::write(p, \"x\");\n}\n",
    )
    .unwrap();
    let r = review(&d, "main", None);
    assert_eq!(r.findings.len(), 1);
    assert_eq!(r.findings[0].file, "src/new.rs");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_finding_is_near_a_note_by_line_or_function() {
    let text = "fn a() {\n    one();\n    two();\n    three();\n    four();\n    five();\n    six();\n    seven();\n    eight();\n}\nfn b() {\n}\n";
    let s = Source::new("src/x.rs", text);
    let f = |line| Finding {
        file: "src/x.rs".into(),
        line,
        kind: "first-page",
        why: String::new(),
        example: "",
        text: String::new(),
    };
    assert!(near(Some(&s), &f(2), "src/x.rs", 9, 9), "same function");
    assert!(near(None, &f(4), "src/x.rs", 9, 9), "within 5 lines");
    assert!(!near(None, &f(2), "src/x.rs", 9, 9));
    assert!(
        !near(Some(&s), &f(2), "src/x.rs", 12, 12),
        "another function"
    );
    assert!(!near(Some(&s), &f(2), "src/y.rs", 2, 2), "another file");
}

/// Codex on #63: a file that is one function is not "no function" — a
/// finding far from the note but in that function is at the note; in a file
/// with no function at all nothing past 5 lines is.
#[test]
fn a_function_that_is_the_whole_file_still_matches() {
    let text = "fn a() {\n    one();\n    two();\n    three();\n    four();\n    five();\n    six();\n    seven();\n    eight();\n}";
    let s = Source::new("src/x.rs", text);
    assert_eq!(s.fn_span(1), Some((0, s.lx.raw.len() - 1)));
    let f = |line| Finding {
        file: "src/x.rs".into(),
        line,
        kind: "first-page",
        why: String::new(),
        example: "",
        text: String::new(),
    };
    assert!(near(Some(&s), &f(2), "src/x.rs", 9, 9), "same function");
    let flat = Source::new(
        "src/x.rs",
        "const A: u8 = 1;\nconst B: u8 = 2;\nconst C: u8 = 3;\nconst D: u8 = 4;\nconst E: u8 = 5;\nconst F: u8 = 6;\nconst G: u8 = 7;\nconst H: u8 = 8;\nconst I: u8 = 9;\nconst J: u8 = 10;",
    );
    assert_eq!(flat.fn_span(1), None);
    assert!(!near(Some(&flat), &f(1), "src/x.rs", 10, 10), "no function");
}

#[test]
fn pr_ranges() {
    assert_eq!(parse_prs("34-36"), Some(vec![34, 35, 36]));
    assert_eq!(parse_prs("58"), Some(vec![58]));
    assert_eq!(parse_prs("36-34"), None);
    assert_eq!(parse_prs("x"), None);
}

#[test]
fn quoted_file_names_are_read_not_skipped() {
    assert_eq!(
        unquote_c(r#""b/src/\303\274ber.rs""#).as_deref(),
        Some("b/src/über.rs")
    );
    assert_eq!(
        unquote_c(r#""b/a\tb \"q\".rs""#).as_deref(),
        Some("b/a\tb \"q\".rs")
    );
    assert_eq!(unquote_c(r#""b/\9""#), None);
    let d = "diff --git \"a/src/\\303\\274ber.rs\" \"b/src/\\303\\274ber.rs\"\n--- \"a/src/\\303\\274ber.rs\"\n+++ \"b/src/\\303\\274ber.rs\"\n@@ -0,0 +1,2 @@\n+one\n++++ not a header\n";
    let a = added_lines(d).unwrap();
    assert_eq!(a["src/über.rs"], BTreeSet::from([1, 2]));
    // a header that cannot be read is an error, not a clean file
    let bad = "--- a/x.rs\n+++ \"b/\\9.rs\"\n@@ -0,0 +1 @@\n+x\n";
    assert!(added_lines(bad).is_err());
    let no_b = "--- a/x.rs\n+++ x.rs\n@@ -0,0 +1 @@\n+x\n";
    assert!(added_lines(no_b).is_err());
}

#[test]
fn a_file_with_a_non_ascii_name_is_checked() {
    let d = scratch("umlaut");
    sh_git(&d, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(d.join("src")).unwrap();
    std::fs::write(d.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    sh_git(&d, &["add", "."]);
    sh_git(&d, &["commit", "-q", "-m", "base"]);
    // quoted by git unless told otherwise
    sh_git(&d, &["config", "core.quotePath", "true"]);
    std::fs::write(
        d.join("src/über.rs"),
        "fn s(p: &std::path::Path) {\n    let _ = std::fs::write(p, \"x\");\n}\n",
    )
    .unwrap();
    sh_git(&d, &["add", "."]);
    sh_git(&d, &["commit", "-q", "-m", "ü"]);
    let r = review(&d, "HEAD~1", Some("HEAD"));
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.findings.len(), 1, "{:?}", r.findings);
    assert_eq!(
        (r.findings[0].file.as_str(), r.findings[0].line),
        ("src/über.rs", 2)
    );
    // untracked, in the working tree
    std::fs::write(
        d.join("src/ñu.rs"),
        "fn s(p: &std::path::Path) {\n    let _ = std::fs::write(p, \"x\");\n}\n",
    )
    .unwrap();
    let r = review(&d, "HEAD~1", None);
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.findings.len(), 2, "{:?}", r.findings);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn header_like_lines_inside_a_hunk_are_content() {
    let d = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -2 +2,3 @@\n--- a\n+++ b/foo.rs\n+++ x\n+tail\ndiff --git a/src/b.rs b/src/b.rs\n--- a/src/b.rs\n+++ b/src/b.rs\n@@ -0,0 +1 @@\n+b\n";
    let a = added_lines(d).unwrap();
    assert_eq!(a.keys().collect::<Vec<_>>(), ["src/a.rs", "src/b.rs"]);
    assert_eq!(a["src/a.rs"], BTreeSet::from([2, 3, 4]));
    assert_eq!(a["src/b.rs"], BTreeSet::from([1]));
    // a hunk cut short, or a line that does not fit it, is an error
    assert!(added_lines("--- a/x.rs\n+++ b/x.rs\n@@ -0,0 +1,2 @@\n+x\n").is_err());
    assert!(added_lines("--- a/x.rs\n+++ b/x.rs\n@@ -0,0 +1 @@\n-x\n").is_err());
}

#[test]
fn a_raw_string_with_diff_headers_in_it_does_not_move_the_findings() {
    let d = scratch("rawhdr");
    sh_git(&d, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(d.join("src")).unwrap();
    let before = "pub const T: &str = r\"\n-- a\nmiddle\n\";\n";
    std::fs::write(d.join("src/lib.rs"), before).unwrap();
    sh_git(&d, &["add", "."]);
    sh_git(&d, &["commit", "-q", "-m", "base"]);
    let after = "pub const T: &str = r\"\n++ b/foo.rs\nmiddle\n\";\nfn s(p: &std::path::Path) {\n    let _ = std::fs::write(p, \"x\");\n}\n";
    std::fs::write(d.join("src/lib.rs"), after).unwrap();
    sh_git(&d, &["commit", "-q", "-am", "raw"]);
    let r = review(&d, "HEAD~1", Some("HEAD"));
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.findings.len(), 1, "{:?}", r.findings);
    assert_eq!(
        (r.findings[0].file.as_str(), r.findings[0].line),
        ("src/lib.rs", 6)
    );
    let _ = std::fs::remove_dir_all(&d);
}

// ---------------------------------------------- the kinds of #65–#74

/// Codex on #65: an unreadable folder left out of the snapshot, git's
/// failure read as empty output.
#[test]
fn swallowed_failure_let_else_if_let_and_defaults() {
    pair(
        "swallowed-failure",
        r#"fn snapshot(root: &Path, stack: &mut Vec<PathBuf>, out: &mut Vec<PathBuf>) {
    while let Some(rel) = stack.pop() {
        let Ok(rd) = fs::read_dir(root.join(&rel)) else {
            continue;
        };
        out.extend(rd.flatten().map(|e| e.path()));
    }
}"#,
        r#"fn snapshot(root: &Path, stack: &mut Vec<PathBuf>, out: &mut Vec<PathBuf>) -> Result<(), String> {
    while let Some(rel) = stack.pop() {
        let Ok(rd) = fs::read_dir(root.join(&rel)) else {
            return Err(format!("{}: cannot be read", rel.display()));
        };
        out.extend(rd.flatten().map(|e| e.path()));
    }
    Ok(())
}"#,
    );
    pair(
        "swallowed-failure",
        r#"fn take(p: &Path, stack: &mut Vec<PathBuf>) {
    if let Ok(rd) = fs::read_dir(p) {
        stack.extend(rd.flatten().map(|e| e.path()));
    }
    stack.push(p.into());
}"#,
        r#"fn take(p: &Path, stack: &mut Vec<PathBuf>) -> Result<(), String> {
    if let Ok(rd) = fs::read_dir(p) {
        stack.extend(rd.flatten().map(|e| e.path()));
    } else {
        return Err("cannot list".into());
    }
    Ok(())
}"#,
    );
    pair(
        "swallowed-failure",
        r#"fn git_state(dir: &Path) -> String {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}"#,
        r#"fn git_state(dir: &Path) -> Result<String, String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}"#,
    );
    // a wrapper of ours that starts git counts as a process
    assert!(kinds(
        r#"fn run(a: &[&str]) -> Result<String, String> {
    let o = Command::new("git").args(a).output().map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}
fn log() -> String {
    run(&["log"]).unwrap_or_default()
}"#
    )
    .contains(&"swallowed-failure"));
    // a parse that may fail is no read: skipping a line that is not a number is fine
    assert!(!kinds(
        r#"fn nums(t: &str) -> Vec<u32> {
    let mut v = Vec::new();
    for l in t.lines() {
        let Ok(n) = l.parse::<u32>() else { continue };
        v.push(n);
    }
    v
}"#
    )
    .contains(&"swallowed-failure"));
}

/// Codex on #69: the pipe read only after the child exits.
#[test]
fn pipe_wait_reads_after_the_loop() {
    pair(
        "pipe-wait",
        r#"fn command_output(argv: &[String]) -> Result<String, String> {
    let mut child = Command::new(&argv[0])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}"#,
        r#"fn command_output(argv: &[String]) -> Result<String, String> {
    let mut child = Command::new(&argv[0])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut so = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut b = String::new();
        so.read_to_string(&mut b).map(|_| b)
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    };
    reader.join().unwrap().map_err(|e| e.to_string())
}"#,
    );
    // waiting after a kill is no deadlock
    assert!(!kinds(
        r#"fn stop(argv: &[String]) {
    let mut child = Command::new(&argv[0]).stdout(Stdio::piped()).spawn().unwrap();
    let mut so = child.stdout.take().unwrap();
    let _ = child.kill();
    let _ = child.wait();
}"#
    )
    .contains(&"pipe-wait"));
}

/// Codex on #68: thirty commits kept before the related ones were put first.
#[test]
fn silent_cap_before_sorting_or_unsaid() {
    pair(
        "silent-cap",
        r#"fn commits(all: Vec<Commit>, terms: &[String]) -> Vec<Commit> {
    let mut v: Vec<Commit> = all.into_iter().take(LIST_MAX).collect();
    v.sort_by_key(|c| !c.related(terms));
    v
}"#,
        r#"fn commits(all: Vec<Commit>, terms: &[String]) -> (Vec<Commit>, usize) {
    let mut v = all;
    v.sort_by_key(|c| !c.related(terms));
    let omitted = v.len().saturating_sub(LIST_MAX);
    v.truncate(LIST_MAX);
    (v, omitted)
}"#,
    );
    pair(
        "silent-cap",
        r#"fn hits(mut v: Vec<String>) -> Vec<String> {
    v.truncate(20);
    v
}"#,
        r#"fn hits(mut v: Vec<String>) -> (usize, Vec<String>) {
    let total = v.len();
    v.truncate(20);
    (total, v)
}"#,
    );
    // a shortened line of text is not a list
    assert!(
        !kinds("fn short(t: &str) -> String {\n    t.chars().take(80).collect()\n}\n")
            .contains(&"silent-cap")
    );
}

/// Codex on #68: a run that exits 0 without writing the summary.
#[test]
fn stale_output_after_a_run() {
    pair(
        "stale-output",
        r#"fn run_and_read(argv: &[String], summary: &Path) -> Result<String, String> {
    let st = Command::new(&argv[0]).args(&argv[1..]).status().map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("failed".into());
    }
    std::fs::read_to_string(summary).map_err(|e| e.to_string())
}"#,
        r#"fn run_and_read(argv: &[String], summary: &Path) -> Result<String, String> {
    let _ = std::fs::remove_file(summary);
    let st = Command::new(&argv[0]).args(&argv[1..]).status().map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("failed".into());
    }
    std::fs::read_to_string(summary).map_err(|e| e.to_string())
}"#,
    );
    // freshness weighed only on the failure path
    assert!(kinds(
        r#"fn go(argv: &[String], path: &Path) -> String {
    let before = mtime(path);
    let res = run_in(argv);
    let fresh = mtime(path).is_some_and(|m| before != Some(m));
    match res {
        Ok(()) => "ran".into(),
        Err(e) if fresh => format!("ran, {e}"),
        Err(e) => format!("{e}"),
    }
}"#
    )
    .contains(&"stale-output"));
}

/// Codex on #68 and #74: a branch looked for on `origin` only, then a
/// remote name cut at its first '/'.
#[test]
fn origin_only_refs_and_splitn() {
    pair(
        "origin-only",
        r#"fn branch(g: &Git, name: &str) -> bool {
    g.has(&format!("refs/remotes/origin/{name}"))
}"#,
        r#"fn branch(g: &Git, name: &str) -> bool {
    g.remotes().iter().any(|r| g.has(&format!("refs/remotes/{r}/{name}")))
}"#,
    );
    pair(
        "origin-only",
        r#"fn on_remote(refs: &str, name: &str) -> bool {
    refs.lines().any(|r| {
        // refs/remotes/<remote>/<branch>
        r.splitn(4, '/').nth(3) == Some(name)
    })
}"#,
        r#"fn on_remote(refs: &str, remotes: &[String], name: &str) -> bool {
    refs.lines().any(|r| {
        remotes.iter().any(|m| r.strip_prefix("refs/remotes/").and_then(|x| x.strip_prefix(m.as_str())) == Some(name))
    })
}"#,
    );
    // our own command line's default is a default, not an assumption
    assert!(!kinds(
        "fn main() {\n    let mut base = \"origin/main\".to_string();\n    let _ = &mut base;\n}\n"
    )
    .contains(&"origin-only"));
}

/// Codex on #74: `git branch -r --contains` for every commit, then the
/// list cut to thirty.
#[test]
fn process_per_item_before_the_cut() {
    pair(
        "process-per-item",
        r#"fn pushed(h: &str) -> bool {
    Command::new("git").args(["branch", "-r", "--contains", h]).status().is_ok()
}
fn commits(all: Vec<String>) -> Vec<(String, bool)> {
    let mut v = Vec::new();
    for h in all {
        let p = pushed(&h);
        v.push((h, p));
    }
    v.truncate(30);
    v
}"#,
        r#"fn pushed(h: &str) -> bool {
    Command::new("git").args(["branch", "-r", "--contains", h]).status().is_ok()
}
fn commits(mut all: Vec<String>) -> Vec<(String, bool)> {
    all.truncate(30);
    let mut v = Vec::new();
    for h in all {
        let p = pushed(&h);
        v.push((h, p));
    }
    v
}"#,
    );
}

/// Codex on #65: a symlink in the read-only tree skipped, its target left
/// writable.
#[test]
fn symlink_walk_skipped_or_unnamed() {
    pair(
        "symlink-walk",
        r#"fn take_write(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut saved = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(p) = stack.pop() {
        let m = fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
        if m.file_type().is_symlink() {
            continue;
        }
        if m.is_dir() {
            for e in fs::read_dir(&p).map_err(|e| e.to_string())? {
                stack.push(e.map_err(|e| e.to_string())?.path());
            }
        }
        saved.push(p);
    }
    Ok(saved)
}"#,
        r#"fn take_write(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut saved = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(p) = stack.pop() {
        let m = fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
        if m.file_type().is_symlink() {
            return Err(format!("{}: a symlink; read-only cannot cover it", p.display()));
        }
        if m.is_dir() {
            for e in fs::read_dir(&p).map_err(|e| e.to_string())? {
                stack.push(e.map_err(|e| e.to_string())?.path());
            }
        }
        saved.push(p);
    }
    Ok(saved)
}"#,
    );
    pair(
        "symlink-walk",
        r#"fn files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            files(&p, out)?;
        } else {
            out.push(p);
        }
    }
    Ok(())
}"#,
        r#"fn files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let t = e.file_type()?;
        if t.is_dir() {
            files(&e.path(), out)?;
        } else if t.is_file() {
            out.push(e.path());
        }
    }
    Ok(())
}"#,
    );
}

/// Codex on #70: clipped by the scroll area checked top and bottom only.
#[test]
fn one_axis_rectangles() {
    pair(
        "one-axis",
        r#"fn hidden(x: i32, y: i32, w: i32, h: i32, port: Option<(i32, i32)>) -> bool {
    if let Some((top, bottom)) = port {
        if y + h <= top {
            return true;
        }
        if y >= bottom {
            return true;
        }
    }
    false
}"#,
        r#"fn hidden(x: i32, y: i32, w: i32, h: i32, port: Option<(i32, i32, i32, i32)>) -> bool {
    if let Some((left, top, right, bottom)) = port {
        if y + h <= top || y >= bottom {
            return true;
        }
        if x + w <= left || x >= right {
            return true;
        }
    }
    false
}"#,
    );
    pair(
        "one-axis",
        r#"fn clips(x: i32, y: i32, w: i32, h: i32, a: (i32, i32, i32, i32)) -> bool {
    let (ax, ay, aw, ah) = a;
    if y >= ay && y + h <= ay + ah {
        return false;
    }
    let left = ax.max(0);
    let right = (ax + aw).max(0);
    let top = ay;
    let bottom = ay + ah;
    if bottom - top > 0 && right - left > 0 {
        return true;
    }
    false
}"#,
        r#"fn clips(x: i32, y: i32, w: i32, h: i32, a: (i32, i32, i32, i32)) -> bool {
    let (ax, ay, aw, ah) = a;
    if y >= ay && y + h <= ay + ah && x >= ax && x + w <= ax + aw {
        return false;
    }
    true
}"#,
    );
    // the area held on x in a block of its own (#70's fix): both axes are checked
    assert!(!kinds(
        r#"fn hidden(x: i32, y: i32, w: i32, h: i32, f: &F) -> bool {
    if let Some((top, bottom)) = f.port {
        if y + h <= top {
            return true;
        }
    }
    if let Some((left, right)) = f.port_x {
        if x + w <= left {
            return true;
        }
    }
    false
}"#
    )
    .contains(&"one-axis"));
    // a scroll offset is one axis by nature: no rectangle in sight
    assert!(!kinds("fn down(y: i32, top: i32) -> bool {\n    if y > top {\n        return true;\n    }\n    false\n}\n").contains(&"one-axis"));
}

/// Codex on #74: the cut was the added line; the loop of `git` processes
/// above it was already there. Only the cut line is new here.
#[test]
fn process_per_item_seen_from_the_cut() {
    let text = r#"fn pushed(h: &str) -> bool {
    Command::new("git").args(["branch", "-r", "--contains", h]).status().is_ok()
}
fn commits(all: Vec<String>) -> Vec<(String, bool)> {
    let mut v = Vec::new();
    for h in all {
        let p = pushed(&h);
        v.push((h, p));
    }
    v.sort();
    v.truncate(30);
    v
}"#;
    let cut: BTreeSet<usize> = [11].into();
    let found: Vec<&str> = review_file("src/x.rs", text, &cut)
        .into_iter()
        .map(|f| f.kind)
        .collect();
    assert!(found.contains(&"process-per-item"), "{found:?}");
}

/// #74's own fix: every remote listed by for-each-ref, then cut at '/'.
#[test]
fn origin_only_splitn_even_when_all_remotes_are_listed() {
    let k = kinds(
        r#"fn on_remote(g: &Git, name: &str) -> bool {
    g.run(&["for-each-ref", "--format=%(refname)", "refs/remotes/"])
        .map(|o| o.lines().any(|r| r.splitn(4, '/').nth(3) == Some(name)))
        .unwrap_or(false)
}"#,
    );
    assert!(k.contains(&"origin-only"), "{k:?}");
}

/// Codex on #72: a `Lib_*` wrapper of a vendor send or of Location carries
/// the API in `(library: …)`; the bare comparisons missed every wrapper.
#[test]
fn wrapped_label_compared_bare() {
    let unwrap = r#"fn base(s: &Site) -> &str {
    s.api
        .rsplit_once("(library: ")
        .map_or(s.api.as_str(), |(_, b)| b.trim_end_matches(')'))
}
"#;
    pair(
        "wrapped-label",
        &format!(
            "{unwrap}fn vendor(s: &Site) -> bool {{\n    s.api.starts_with(\"Siemens \") || s.api.starts_with(\"Samsung \")\n}}\nfn loc(s: &Site) -> bool {{\n    s.api == \"Location\"\n}}\n"
        ),
        &format!(
            "{unwrap}fn vendor(s: &Site) -> bool {{\n    base(s).starts_with(\"Siemens \") || base(s).starts_with(\"Samsung \")\n}}\n"
        ),
    );
    // both forms matched on the line: the wrapper is thought of
    assert!(!kinds(&format!(
        "{unwrap}fn sm(s: &Site) -> bool {{\n    s.api.starts_with(\"SM.send\") || s.api.contains(\"(library: SM.send\")\n}}\n"
    ))
    .contains(&"wrapped-label"));
    // no wrapping in the file: a plain comparison is just that
    assert!(
        !kinds("fn loc(s: &Site) -> bool {\n    s.api == \"Location\"\n}\n")
            .contains(&"wrapped-label")
    );
}

/// Codex on #65: the systemd-run fallback of no-network got only the
/// configured variables, and a timeout killed only the local wrapper.
#[test]
fn systemd_service_environment_and_stop() {
    pair(
        "systemd-service",
        r#"fn prefix(env: &[(String, String)]) -> Vec<String> {
    let mut a: Vec<String> = ["systemd-run", "--user", "--wait", "--pipe"].map(String::from).to_vec();
    for (k, v) in env {
        a.push(format!("--setenv={k}={v}"));
    }
    a.push("--".into());
    a
}
fn stop(pid: i32) {
    unsafe { libc::kill(-pid, libc::SIGKILL) };
}"#,
        r#"fn prefix(env: &[(String, String)]) -> Vec<String> {
    let mut a: Vec<String> = ["systemd-run", "--user", "--scope", "--quiet"].map(String::from).to_vec();
    a.push("--".into());
    a
}
fn stop(pid: i32) {
    unsafe { libc::kill(-pid, libc::SIGKILL) };
}"#,
    );
    // the environment forwarded and the unit stopped on a timeout
    assert!(!kinds(
        r#"fn prefix(unit: &str) -> Vec<String> {
    let mut a: Vec<String> = ["systemd-run", "--user", "--wait", "--pipe"].map(String::from).to_vec();
    a.push(format!("--unit={unit}"));
    for (k, _) in std::env::vars() {
        a.push(format!("--setenv={k}"));
    }
    a.push("--".into());
    a
}
fn on_timeout(unit: &str) {
    let _ = Command::new("systemctl").args(["--user", "stop", unit]).status();
}"#
    )
    .contains(&"systemd-service"));
    // a probe with a fixed command
    assert!(!kinds(
        "fn probe() -> bool {\n    quiet_ok(&[\"systemd-run\", \"--user\", \"--wait\", \"-p\", \"PrivateNetwork=yes\", \"true\"])\n}\n"
    )
    .contains(&"systemd-service"));
}

/// Codex on #65: `timeout = inf` passed `t.is_nan() || t <= 0.0` and
/// panicked in `Duration::from_secs_f64`.
#[test]
fn non_finite_floats() {
    pair(
        "non-finite",
        r#"fn check(t: Option<f64>) -> Result<(), String> {
    if t.is_some_and(|t| t.is_nan() || t <= 0.0) {
        return Err("timeout must be above 0".into());
    }
    Ok(())
}"#,
        r#"fn check(t: Option<f64>) -> Result<(), String> {
    if t.is_some_and(|t| !t.is_finite() || t <= 0.0) {
        return Err("timeout must be above 0".into());
    }
    Ok(())
}"#,
    );
    pair(
        "non-finite",
        "fn limit(t: Option<f64>) -> Duration {\n    Duration::from_secs_f64(t.unwrap_or(60.0))\n}\n",
        "fn limit(t: f64) -> Option<Duration> {\n    Duration::try_from_secs_f64(t).ok()\n}\n",
    );
    // a comparison that turns nothing away; a literal duration
    assert!(!kinds(
        "fn f(x: f64) -> f64 {\n    if x < 0.5 {\n        return 0.0;\n    }\n    x\n}\n"
    )
    .contains(&"non-finite"));
    assert!(
        !kinds("fn f() -> Duration {\n    Duration::from_secs_f64(0.25)\n}\n")
            .contains(&"non-finite")
    );
}

/// Codex on #75: the timing report looked for under CARGO_TARGET_DIR or
/// ./target; optional dependencies nobody turns on counted as users.
#[test]
fn cargo_guess_target_dir_and_optional() {
    pair(
        "cargo-guess",
        r#"fn report(root: &Path) -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target"))
}"#,
        r#"fn report(meta: &Value) -> PathBuf {
    PathBuf::from(meta["target_directory"].as_str().unwrap_or("target"))
}"#,
    );
    pair(
        "cargo-guess",
        r#"fn users(p: &Value, out: &mut Vec<String>) {
    for d in p["dependencies"].as_array().into_iter().flatten() {
        if d["uses_default_features"].as_bool() == Some(true) {
            out.push(d["name"].to_string());
        }
    }
}"#,
        r#"fn users(p: &Value, out: &mut Vec<String>) {
    for d in p["dependencies"].as_array().into_iter().flatten() {
        if d["optional"].as_bool() == Some(true) {
            continue;
        }
        if d["uses_default_features"].as_bool() == Some(true) {
            out.push(d["name"].to_string());
        }
    }
}"#,
    );
    // our own setting of the variable for a child is not a guess
    assert!(!kinds(
        "fn run(c: &mut Command, d: &Path) {\n    c.env(\"CARGO_TARGET_DIR\", d);\n}\n"
    )
    .contains(&"cargo-guess"));
}

/// What replay on #65/#72 taught: a percentage bounded on both sides with
/// NaN named lets nothing infinite through; the kill of a file that runs a
/// systemd service is where the unit is left running; a bare comparison is
/// wrong even when the same function matches the wrapped form elsewhere.
#[test]
fn new_kinds_after_replay() {
    let k = kinds("fn check(p: f64) -> Result<(), String> {\n    if p.is_nan() || p <= 0.0 || p >= 100.0 {\n        return Err(\"0..100\".into());\n    }\n    Ok(())\n}\n");
    assert!(!k.contains(&"non-finite"), "{k:?}");
    let text = r#"fn prefix(env: &[(String, String)]) -> Vec<String> {
    let mut a: Vec<String> = ["systemd-run", "--user", "--wait"].map(String::from).to_vec();
    for (k, v) in env {
        a.push(format!("--setenv={k}={v}"));
    }
    a.push("--".into());
    a
}
fn stop(pid: i32) {
    unsafe { libc::kill(-pid, libc::SIGKILL) };
}"#;
    let kill: BTreeSet<usize> = [10].into();
    let found: Vec<&str> = review_file("src/x.rs", text, &kill)
        .into_iter()
        .map(|f| f.kind)
        .collect();
    assert!(found.contains(&"systemd-service"), "{found:?}");
    let k = kinds(
        r#"fn base(s: &Site) -> &str {
    s.api.rsplit_once("(library: ").map_or(s.api.as_str(), |(_, b)| b)
}
fn need(s: &Site) -> bool {
    let sm = s.api.contains("(library: SM.send");
    sm || s.api == "Location"
}"#,
    );
    assert!(k.contains(&"wrapped-label"), "{k:?}");
}
