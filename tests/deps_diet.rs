//! `deps-diet` on the synthetic workspace of `tests/fixtures/deps-diet/ws`:
//! path dependencies only, so `cargo metadata --offline` reads it anywhere.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn ws() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/deps-diet/ws")
}

fn run(args: &[&str]) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_brighella"))
        .arg("deps-diet")
        .args(args)
        .output()
        .unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn json(args: &[&str]) -> (i32, Value) {
    let mut a = vec!["--json", "--repo"];
    let w = ws();
    a.push(w.to_str().unwrap());
    a.extend_from_slice(args);
    let (code, out, err) = run(&a);
    (
        code,
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}{err}")),
    )
}

fn names(v: &Value, list: &str) -> Vec<String> {
    v[list]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| {
            format!(
                "{}:{}:{}",
                u["member"].as_str().unwrap(),
                u["dependency"].as_str().unwrap(),
                u["confidence"].as_str().or(u["to"].as_str()).unwrap_or("")
            )
        })
        .collect()
}

#[test]
fn the_fixture_with_cargo_metadata() {
    let (code, v) = json(&[]);
    assert_eq!(code, 3, "{v:#}");
    assert_eq!(v["metadata"], true, "{v:#}");
    assert_eq!(v["packages"]["in_lock"], 16);
    assert_eq!(v["packages"]["external"], 0);
    // unused: a comment is not code; `gen` is unnamed but `gen-derive` is
    // used (its macros may need it); `quiet` is silenced by cargo-machete's
    // list; `mdh`, the library name of md-hash, is found; the rename and the
    // dev and build dependencies are found where they belong.
    assert_eq!(names(&v, "unused"), ["app:gen:check", "app:unused:likely"]);
    assert_eq!(
        names(&v, "moves"),
        [
            "app:bothuse:build-dependencies",
            "app:buildonly:build-dependencies"
        ]
    );
    // bothuse is used by the build script AND a test: moving it to the
    // build table alone would break the test, so the hint names both.
    let why = v["moves"][0]["why"].as_str().unwrap();
    assert!(why.contains("[dev-dependencies]"), "{why}");
    assert_eq!(v["moves"][1]["why"], "used only in the build script");
    let dups = v["duplicates"].as_array().unwrap();
    assert_eq!(dups.len(), 1);
    assert_eq!(dups[0]["name"], "dup");
    assert_eq!(dups[0]["versions"][0]["version"], "0.1.0");
    assert_eq!(dups[0]["versions"][0]["dependents"][0], "base@0.1.0");
    assert_eq!(dups[0]["versions"][1]["dependents"][0], "app@0.1.0");
    // feat: app turns its defaults on, base does not — a hint for app only.
    let d = v["default_features"].as_array().unwrap();
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0]["member"], "app");
    assert_eq!(d[0]["dependency"], "feat");
    assert_eq!(d[0]["defaults"][0], "extra");
    // heavy: dup 0.2.0 leaves with its line; feat stays (base needs it).
    let heavy = v["heavy"].as_array().unwrap();
    let get = |dep: &str, member: &str| {
        heavy
            .iter()
            .find(|h| h["dependency"] == dep && h["member"] == member)
            .unwrap()
            .clone()
    };
    assert_eq!(get("dup", "app")["exclusive"], 1);
    assert_eq!(get("feat", "app")["exclusive"], 0);
    assert_eq!(get("feat", "app")["exclusive_built"], 0);
    assert!(heavy.iter().all(|h| h["dependency"] != "base"));
}

#[test]
fn without_metadata_the_library_name_is_guessed() {
    let (code, v) = json(&["--no-metadata"]);
    assert_eq!(code, 3);
    assert!(v["metadata"].as_str().unwrap().contains("--no-metadata"));
    // md-hash calls its library `mdh`: without cargo metadata nothing says so.
    assert_eq!(
        names(&v, "unused"),
        ["app:gen:check", "app:md-hash:likely", "app:unused:likely"]
    );
    assert!(v["default_features"].as_array().unwrap().is_empty());
}

#[test]
fn a_timings_report_gives_the_seconds_that_would_go() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("deps-diet-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("cargo-timing.html");
    std::fs::write(
        &f,
        "<td>Total time:</td><td>9.0s</td>\nconst UNIT_DATA = [\
         {\"name\":\"dup\",\"version\":\"0.2.0\",\"target\":\"\",\"duration\":2.5},\
         {\"name\":\"dup\",\"version\":\"0.1.0\",\"target\":\"\",\"duration\":1.0},\
         {\"name\":\"app\",\"version\":\"0.1.0\",\"target\":\" bin \\\"app\\\"\",\"duration\":4.0}];\n",
    )
    .unwrap();
    let (_, v) = json(&["--no-metadata", "--timings", f.to_str().unwrap()]);
    let h = v["heavy"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["dependency"] == "dup" && h["member"] == "app")
        .unwrap()
        .clone();
    assert_eq!(h["exclusive_secs"], 2.5);
    assert_eq!(v["timings"]["total_secs"], 9.0);
    assert_eq!(v["timings"]["slowest"][0]["package"], "app@0.1.0");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_text_report_and_the_exit_codes() {
    let w = ws();
    let (code, out, _) = run(&["--repo", w.to_str().unwrap(), "--no-metadata", "--top", "3"]);
    assert_eq!(code, 3);
    assert!(out.contains("UNUSED (3)"), "{out}");
    assert!(out.contains("DUPLICATES (1)"), "{out}");
    assert!(out.contains("dup 0.1.0 / 0.2.0"), "{out}");
    assert!(out.contains("HEAVY (top 3 of"), "{out}");
    assert!(out.contains("buildonly"), "{out}");

    // A package with nothing to cut: 0.
    let lib = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/deps-diet/libs/used");
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("deps-diet-clean-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::copy(lib.join("Cargo.toml"), dir.join("Cargo.toml")).unwrap();
    std::fs::copy(lib.join("src/lib.rs"), dir.join("src/lib.rs")).unwrap();
    std::fs::write(
        dir.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"used\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let (code, out, err) = run(&["--repo", dir.to_str().unwrap(), "--no-metadata"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("0 unused, 0 duplicated"), "{out}");

    // No lock: 1. Bad arguments: 2.
    std::fs::remove_file(dir.join("Cargo.lock")).unwrap();
    let (code, _, err) = run(&["--repo", dir.to_str().unwrap(), "--no-metadata"]);
    assert_eq!(code, 1);
    assert!(err.contains("Cargo.lock"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(run(&["--top", "0"]).0, 2);
    assert_eq!(run(&["--bogus"]).0, 2);
    assert_eq!(run(&["--build", "--json"]).0, 2);
    assert_eq!(run(&["--timings", "x", "--build"]).0, 2);
}
