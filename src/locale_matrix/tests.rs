use super::*;

fn ran(locale: &str, serial: bool, failed: &[&str]) -> Ran {
    Ran {
        key: RunKey {
            locale: locale.into(),
            serial,
        },
        ok: failed.is_empty(),
        failed: failed.iter().map(|s| s.to_string()).collect(),
        secs: 0.0,
        log: PathBuf::new(),
    }
}

fn locales() -> Vec<String> {
    DEFAULT_LOCALES.iter().map(|s| s.to_string()).collect()
}

#[test]
fn failed_tests_are_read_from_both_kinds_of_output() {
    let out = "running 3 tests\n\
        test a::ok ... ok\n\
        test a::bad ... FAILED\n\
        ..F\n\
        failures:\n\n\
        ---- qt_steam_parity::foreign_tag_cache_keeps_every_startup_movie stdout ----\n\
        thread panicked\n\n\
        failures:\n    a::bad\n";
    let f = failed_tests(out);
    assert_eq!(
        f.into_iter().collect::<Vec<_>>(),
        [
            "a::bad",
            "qt_steam_parity::foreign_tag_cache_keeps_every_startup_movie"
        ]
    );
}

#[test]
fn the_serial_run_adds_test_threads_after_the_double_dash() {
    assert_eq!(serial_cmd("cargo test"), "cargo test -- --test-threads=1");
    assert_eq!(
        serial_cmd("'cargo' 'test' '--' '--nocapture'"),
        "'cargo' 'test' '--' '--nocapture' --test-threads=1"
    );
    assert_eq!(norm_locale("ru_RU.UTF-8"), norm_locale("ru_RU.utf8"));
}

#[test]
fn the_groups_are_told_apart() {
    let runs = [
        ran("C.UTF-8", false, &["race", "stable"]),
        ran("C.UTF-8", true, &["stable"]),
        ran("ru_RU.UTF-8", false, &["lang", "stable"]),
        ran("ru_RU.UTF-8", true, &["lang", "stable", "order"]),
    ];
    let v = judge(&runs, &locales(), true);
    assert_eq!(v.stable, ["stable"]);
    assert_eq!(v.locale.keys().collect::<Vec<_>>(), ["lang", "order"]);
    assert_eq!(v.locale["lang"], ["ru_RU.UTF-8"]);
    assert_eq!(v.parallel.keys().collect::<Vec<_>>(), ["race"]);
    assert_eq!(v.parallel["race"], ["C.UTF-8"]);
    assert_eq!(v.serial_only.keys().collect::<Vec<_>>(), ["order"]);
    assert!(v.unsorted.is_empty());
}

#[test]
fn without_serial_runs_nothing_is_called_locale_or_parallel() {
    let runs = [
        ran("C.UTF-8", false, &["race"]),
        ran("ru_RU.UTF-8", false, &["lang"]),
    ];
    let v = judge(&runs, &locales(), false);
    assert!(v.locale.is_empty() && v.parallel.is_empty());
    assert_eq!(v.unsorted.len(), 2);
}

#[test]
fn arguments() {
    let a = |v: &[&str]| parse(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    let o = a(&[]).unwrap();
    assert_eq!(o.locales, locales());
    assert_eq!(o.test_cmd, "cargo test");
    let o = a(&[
        "--locale",
        "de_DE.UTF-8",
        "--locale",
        "C",
        "--",
        "cargo",
        "test",
        "-q",
    ])
    .unwrap();
    assert_eq!(o.locales, ["de_DE.UTF-8", "C"]);
    assert_eq!(o.test_cmd, "'cargo' 'test' '-q'");
    assert!(a(&["--locale", "ru_RU.UTF-8", "--locale", "ru_RU.utf8"]).is_err());
    assert!(a(&["--locale", "C", "--no-serial"]).is_err());
    assert!(a(&["--bogus"]).is_err());
}

/// A crate of its own under `target/`: a test that reads LANG, two that
/// share a global, one that always fails, one that passes.
fn lab(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/locale-matrix-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"lm_lab\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .unwrap();
    fs::write(
        dir.join("src/lib.rs"),
        r#"
#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
    use std::time::Duration;
    static SHARED: AtomicU32 = AtomicU32::new(0);

    #[test]
    fn reads_lang() {
        let lang = std::env::var("LANG").unwrap_or_default();
        assert!(!lang.starts_with("ru"), "LANG={lang}");
    }

    #[test]
    fn global_a() {
        SHARED.store(1, SeqCst);
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(SHARED.load(SeqCst), 1);
    }

    #[test]
    fn global_b() {
        std::thread::sleep(Duration::from_millis(200));
        SHARED.store(2, SeqCst);
    }

    #[test]
    fn always_fails() {
        panic!("always");
    }

    #[test]
    fn fine() {}
}
"#,
    )
    .unwrap();
    dir
}

#[test]
fn on_a_small_crate_the_lang_test_the_race_and_the_stable_failure_are_found() {
    let dir = lab("crate");
    let o = Opts {
        repo: dir.clone(),
        locales: locales(),
        serial: true,
        heavy: false,
        logs: Some(dir.join("logs")),
        json: false,
        // Its own build folder; at least two threads for the parallel runs.
        test_cmd: format!(
            "CARGO_TARGET_DIR={} RUST_TEST_THREADS=${{RUST_TEST_THREADS:-4}} cargo test -q --offline",
            shell_quote(&dir.join("target").to_string_lossy())
        ),
    };
    let r = run(&o).unwrap();
    let text = render(&r);
    assert!(r.broken.is_empty(), "{text}");
    assert_eq!(r.verdict.stable, ["tests::always_fails"], "{text}");
    assert_eq!(
        r.verdict.locale.get("tests::reads_lang").map(Vec::as_slice),
        Some(&["ru_RU.UTF-8".to_string()][..]),
        "{text}"
    );
    assert_eq!(
        r.verdict.parallel.keys().collect::<Vec<_>>(),
        ["tests::global_a"],
        "{text}"
    );
    assert!(!r.verdict.locale.contains_key("tests::global_a"), "{text}");
    assert!(text.contains("Depend on the locale (1)"), "{text}");
    assert!(text.contains("Depend on running in parallel"), "{text}");
    assert_eq!(r.exit_code(), 3);
    assert!(render_json(&r).contains("\"tests::global_a\""));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_run_that_does_not_build_is_broken_not_green() {
    let dir = lab("broken");
    fs::write(dir.join("src/lib.rs"), "fn oops( {}\n").unwrap();
    let o = Opts {
        repo: dir.clone(),
        locales: locales(),
        serial: false,
        heavy: false,
        logs: Some(dir.join("logs")),
        json: false,
        test_cmd: format!(
            "CARGO_TARGET_DIR={} cargo test -q --offline",
            shell_quote(&dir.join("target").to_string_lossy())
        ),
    };
    let r = run(&o).unwrap();
    assert_eq!(r.broken.len(), 2, "{}", render(&r));
    assert_eq!(r.exit_code(), 1);
    assert!(render(&r).contains("BROKEN"));
    let _ = fs::remove_dir_all(&dir);
}
