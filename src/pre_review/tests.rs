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

/// Rexon's conky_procs test before the fix: it fell in a full test-core
/// under load with «Text file busy» and passed alone.
const CONKY_BUSY: &str = r##"#[cfg(test)]
mod tests {
    #[test]
    fn failed_start_tells_the_reason_from_log() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rexon-conky-start-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("w")).unwrap();
        let fake = dir.join("conky");
        std::fs::write(
            &fake,
            "#!/bin/sh\necho \"lua script './x.lua' not found\" >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let conf = dir.join("w/conky.conf").to_string_lossy().into_owned();
        std::fs::write(&conf, "conky.text = [[x]]").unwrap();
        let log = dir.join("log/w.log").to_string_lossy().into_owned();
        let (ok, msg) = start_with(&io, &ctx(), &fake.to_string_lossy(), "w", &conf, &log);
        assert!(!ok);
        assert!(msg.contains("lua script './x.lua' not found"), "{msg}");
    }
}
"##;

#[test]
fn exec_busy_catches_the_old_conky_test() {
    let f: Vec<Finding> = {
        let all: BTreeSet<usize> = (1..=CONKY_BUSY.lines().count()).collect();
        review_file("rexon-core/src/conky_procs.rs", CONKY_BUSY, &all)
    };
    let busy: Vec<&Finding> = f.iter().filter(|f| f.kind == "exec-busy").collect();
    assert_eq!(busy.len(), 1, "{f:?}");
    assert_eq!(busy[0].line, 14, "{f:?}");
    assert!(busy[0].why.contains("`fake`"), "{}", busy[0].why);
    assert!(busy[0].why.contains("(line 18)"), "{}", busy[0].why);
    assert!(
        busy[0].why.contains("ExecutableFileBusy"),
        "{}",
        busy[0].why
    );
    // a direct Command::new in tests/, a File::create and a mode set apart
    let direct = "#[test]\nfn t() {\n    let p = dir.join(\"tool\");\n    let mut f = File::create(&p).unwrap();\n    f.write_all(b\"#!/bin/sh\\nexit 0\\n\").unwrap();\n    let mut m = f.metadata().unwrap().permissions();\n    m.set_mode(0o700);\n    std::fs::set_permissions(&p, m).unwrap();\n    let st = Command::new(&p).status().unwrap();\n    assert!(st.success());\n}\n";
    assert!(kinds_in("tests/x.rs", direct).contains(&"exec-busy"));
    // an argument of a call split over lines
    let split = "#[test]\nfn t() {\n    std::fs::write(&fake, \"#!/bin/sh\\n\").unwrap();\n    std::fs::set_permissions(&fake, Permissions::from_mode(0o755)).unwrap();\n    let r = run_tool(\n        &ctx,\n        &fake,\n    );\n}\n";
    assert!(kinds_in("tests/x.rs", split).contains(&"exec-busy"));
    // a helper that writes a script for its callers to run
    let helper = "fn script(d: &Path, name: &str, body: &str) -> String {\n    let p = d.join(name);\n    std::fs::write(&p, format!(\"#!/bin/sh\\n{body}\\n\")).unwrap();\n    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();\n    p.to_string_lossy().into_owned()\n}\n";
    assert!(kinds_in("tests/weblate_watch.rs", helper).contains(&"exec-busy"));
    // a fake tool in a directory put into PATH (Rexon's tests/conky_autostart.rs)
    let path = "#[test]\nfn t() {\n    std::fs::write(\n        bin.join(\"conky\"),\n        format!(\"#!/bin/sh\\npwd > '{}'\\n\", log.display()),\n    )\n    .unwrap();\n    std::fs::set_permissions(bin.join(\"conky\"), std::fs::Permissions::from_mode(0o755)).unwrap();\n    let st = std::process::Command::new(&argv[0])\n        .env(\"PATH\", format!(\"{}:/usr/bin:/bin\", bin.display()))\n        .status();\n}\n";
    assert!(kinds_in("tests/x.rs", path).contains(&"exec-busy"));
    // a closure that makes the fakes inside a test
    let closure = "#[test]\nfn t() {\n    let run = |v: &str| -> String {\n        let fake = tmp.join(\"conky\");\n        std::fs::write(&fake, format!(\"#!/bin/sh\\necho {v}\\n\")).unwrap();\n        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();\n        go(v)\n    };\n}\n";
    assert!(kinds_in("tests/x.rs", closure).contains(&"exec-busy"));
}

#[test]
fn exec_busy_is_quiet_where_busy_is_waited_out() {
    // the fixed conky test: a retry on ExecutableFileBusy before the start
    let fixed = CONKY_BUSY.replace(
        "        let conf = dir.join(\"w/conky.conf\")",
        "        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match std::process::Command::new(&fake).status() {
                Ok(_) => break,
                Err(e)
                    if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => panic!(\"the fake conky does not run: {e}\"),
            }
        }
        let conf = dir.join(\"w/conky.conf\")",
    );
    assert_ne!(fixed, CONKY_BUSY);
    assert!(!kinds_in("rexon-core/src/conky_procs.rs", &fixed).contains(&"exec-busy"));
    // Rexon's tests/sudo_shim.rs: spawn through spawn_retry_busy
    let shim = "fn spawn_retry_busy(cmd: &mut Command) -> std::process::Child {\n    loop {\n        match cmd.spawn() {\n            Ok(c) => return c,\n            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {}\n            Err(e) => panic!(\"{e}\"),\n        }\n    }\n}\n#[test]\nfn t() {\n    std::fs::write(&tool, \"#!/bin/sh\\n\").unwrap();\n    std::fs::set_permissions(&tool, Permissions::from_mode(0o755)).unwrap();\n    let mut cmd = Command::new(&tool);\n    let mut child = spawn_retry_busy(&mut cmd);\n}\n";
    assert!(!kinds_in("tests/sudo_shim.rs", shim).contains(&"exec-busy"));
    // a mode with no execute bit, a file only read back, code outside tests
    let plain = "#[test]\nfn t() {\n    std::fs::write(&p, \"x\").unwrap();\n    std::fs::set_permissions(&p, Permissions::from_mode(0o644)).unwrap();\n    let r = check(&p);\n}\n";
    assert!(!kinds_in("tests/x.rs", plain).contains(&"exec-busy"));
    let read_back = "#[test]\nfn t() {\n    std::fs::write(&p, \"x\").unwrap();\n    std::fs::set_permissions(&p, Permissions::from_mode(0o755)).unwrap();\n    assert!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o111 != 0);\n    let _ = std::fs::remove_file(&p);\n}\n";
    assert!(!kinds_in("tests/x.rs", read_back).contains(&"exec-busy"));
    let prod = "fn install(p: &Path) {\n    std::fs::write(p, \"#!/bin/sh\\n\").unwrap();\n    std::fs::set_permissions(p, Permissions::from_mode(0o755)).unwrap();\n    Command::new(p).status().unwrap();\n}\n";
    assert!(!kinds(prod).contains(&"exec-busy"));
    // Rexon's tests that keep a mode and run nothing: a script packed with
    // its exec bit, a locked directory, an old image handed to the updater
    let packed = "#[test]\nfn tar_keeps_exec_bits() {\n    std::fs::write(src.join(\"run.sh\"), \"#!/bin/sh\\n\").expect(\"written\");\n    std::fs::set_permissions(src.join(\"run.sh\"), std::fs::Permissions::from_mode(0o755))\n        .unwrap();\n    let tree = pack_tree(&src).unwrap();\n}\n";
    assert!(!kinds_in("src/unpack.rs", packed).contains(&"exec-busy"));
    let locked = "#[test]\nfn t() {\n    std::fs::create_dir_all(&theme).unwrap();\n    std::fs::write(theme.join(\"a\"), \"x\").unwrap();\n    std::fs::set_permissions(&theme, std::fs::Permissions::from_mode(0o555)).unwrap();\n    let (ok, msg) = uninstall(&theme);\n}\n";
    assert!(!kinds_in("tests/x.rs", locked).contains(&"exec-busy"));
    let image = "#[test]\nfn t() {\n    std::fs::write(&image, b\"OLD\").unwrap();\n    std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o755)).unwrap();\n    let r = apply_appimage(\n        &image,\n        key,\n    );\n}\n";
    assert!(!kinds_in("tests/x.rs", image).contains(&"exec-busy"));
}
