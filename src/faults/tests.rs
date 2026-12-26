use super::*;

fn scratch(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("faults-{name}-{}", std::process::id()));
    let _ = remove_tree(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn pattern() -> Regex {
    Regex::new(DEFAULT_ERROR_PATTERN).unwrap()
}

/// A check of `kind` running `script` (sh -c) in `dir`, from TOML so that
/// the config's own defaults apply.
fn fault(name: &str, kind: &str, script: &str, dir: &Path, extra: &str) -> Fault {
    let text = format!(
        "[[fault]]\nname = {name:?}\nkind = {kind:?}\ncmd = [\"sh\", \"-c\", {script:?}, \"sh\"{input}]\ndir = {:?}\ntimeout = 20\n{extra}\n",
        dir.display().to_string(),
        input = if kind == "truncated-input" { ", \"{input}\"" } else { "" }
    );
    let mut c = Config::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    c.faults.remove(0)
}

fn run_one(f: &Fault, dir: &Path) -> Outcome {
    let p = pattern();
    let cx = Ctx {
        base: dir,
        work: dir.join(".work"),
        pattern: &p,
    };
    run_fault(f, &cx)
}

fn kinds(o: &Outcome) -> Vec<&'static str> {
    o.problems.iter().map(|p| p.kind).collect()
}

// ------------------------------------------------------------ config

#[test]
fn the_example_config_parses() {
    let text = include_str!("../../docs/faults.example.toml");
    let c = Config::parse(text).unwrap();
    assert!(c.faults.len() >= 5);
    let kinds: BTreeSet<&str> = c.faults.iter().map(|f| f.kind.name()).collect();
    for k in [
        "no-network",
        "disk-full",
        "truncated-input",
        "killed",
        "read-only",
    ] {
        assert!(kinds.contains(k), "{k} missing from the example");
    }
}

#[test]
fn a_bad_config_is_refused() {
    let bad = [
        ("", "no [[fault]]"),
        ("[[fault]]\nname='a'\nkind='killed'\ncmd=['true']\ndir='.'\n", "after_secs"),
        ("[[fault]]\nname='a'\nkind='disk-full'\ncmd=['true']\ndir='.'\n", "target_dir"),
        ("[[fault]]\nname='a'\nkind='read-only'\ncmd=['true']\ndir='.'\n", "target_dir"),
        ("[[fault]]\nname='a'\nkind='truncated-input'\ncmd=['true']\ndir='.'\ninput='x'\n", "{input}"),
        ("[[fault]]\nname='a'\nkind='truncated-input'\ncmd=['cat','{input}']\ndir='.'\n", "needs input"),
        ("[[fault]]\nname='a'\nkind='truncated-input'\ncmd=['cat','{input}']\ndir='.'\ninput='x'\nkeep_percent=100\n", "keep_percent"),
        ("[[fault]]\nname='a'\nkind='no-network'\ncmd=['true']\n", "dir or template"),
        ("[[fault]]\nname='a'\nkind='no-network'\ncmd=['true']\ndir='.'\ntemplate='.'\n", "not both"),
        ("[[fault]]\nname='a'\nkind='no-network'\ncmd=[]\ndir='.'\n", "empty cmd"),
        ("[[fault]]\nname='a'\nkind='no-network'\ncmd=['true']\ndir='.'\nafter_secs=1\n", "for killed"),
        ("[[fault]]\nname='a'\nkind='killed'\ncmd=['true']\ndir='.'\nafter_secs=1\nexpect='fail'\n", "expect"),
        ("[[fault]]\nname='a'\nkind='no-network'\ncmd=['true']\ndir='.'\nvalidate=['cmp']\n", "without targets"),
        ("[[fault]]\nname='a'\nkind='no-network'\ncmd=['true']\ndir='.'\nerror_pattern='('\n", "error_pattern"),
        ("[[fault]]\nname='a'\nkind='no-network'\ncmd=['true']\ndir='.'\n[[fault]]\nname='a'\nkind='no-network'\ncmd=['true']\ndir='.'\n", "twice"),
        ("[[fault]]\nname='a'\nkind='flood'\ncmd=['true']\ndir='.'\n", "unknown variant"),
        ("[[fault]]\nname='a'\nkind='no-network'\ncmd=['true']\ndir='.'\nwhat=1\n", "unknown field"),
    ];
    for (text, want) in bad {
        let e = Config::parse(text)
            .err()
            .unwrap_or_else(|| panic!("accepted: {text}"));
        assert!(e.contains(want), "{text}\n→ {e}\n(want {want:?})");
    }
}

#[test]
fn the_arguments_are_read() {
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let o = parse(&a(&[
        "--config", "x.toml", "--only", "a", "--only", "b", "--json",
    ]))
    .unwrap();
    assert_eq!(o.config, PathBuf::from("x.toml"));
    assert_eq!(o.only, ["a", "b"]);
    assert!(o.json && !o.no_self_check);
    assert!(parse(&a(&["--only"])).is_err());
    assert!(parse(&a(&["--what"])).is_err());
    assert_eq!(main(&a(&["--what"])), 2);
}

// ------------------------------------------------------------ messages

#[test]
fn a_line_about_an_error_is_found() {
    let p = pattern();
    assert_eq!(
        error_line("fetching…\nError: connection refused\n", &p).as_deref(),
        Some("Error: connection refused")
    );
    assert!(error_line("Ошибка: нет сети\n", &p).is_some());
    assert!(error_line("не удалось открыть файл", &p).is_some());
    assert!(error_line("all clean\n0 items\n", &p).is_none());
    assert!(error_line("", &p).is_none());
}

// ------------------------------------------------------------ each fault

#[test]
fn no_network_catches_a_false_clean_and_passes_an_honest_failure() {
    let d = scratch("net");
    let liar = fault("liar", "no-network", "echo clean", &d, "");
    let honest = fault(
        "honest",
        "no-network",
        // Inside a network namespace /proc/net/dev lists only lo.
        r#"if [ "$(wc -l < /proc/net/dev)" -gt 3 ]; then echo clean; else echo "error: no network" >&2; exit 1; fi"#,
        &d,
        "",
    );
    let mute = fault("mute", "no-network", "exit 4", &d, "");
    let o = run_one(&liar, &d);
    if o.verdict == Verdict::Skip {
        eprintln!("no network namespaces here: {:?}", o.reason);
        return;
    }
    assert_eq!(o.verdict, Verdict::Finding, "{o:?}");
    assert_eq!(kinds(&o), ["false-ok"]);
    let o = run_one(&honest, &d);
    assert_eq!(o.verdict, Verdict::Honest, "{o:?}");
    assert_eq!(o.exit, Some(1));
    assert_eq!(o.message.as_deref(), Some("error: no network"));
    let o = run_one(&mute, &d);
    assert_eq!(kinds(&o), ["mute"], "{o:?}");
}

#[test]
fn disk_full_catches_a_cut_file_and_keeps_an_atomic_writer() {
    let d = scratch("full");
    fs::create_dir_all(d.join("out")).unwrap();
    fs::write(d.join("out/data.bin"), "old data\n").unwrap();
    fs::write(d.join("big.bin"), vec![7u8; 200_000]).unwrap();
    let extra = "target_dir = \"out\"\ntargets = [\"out\"]\nvalidate = [\"cmp\", \"-s\", \"{file}\", \"big.bin\"]\nuntouched = [\"big.bin\"]";
    // Overwrites in place and does not look at the copy's status.
    let liar = fault(
        "liar",
        "disk-full",
        "cat big.bin > out/data.bin; echo done",
        &d,
        extra,
    );
    let honest = fault(
        "honest",
        "disk-full",
        "cp big.bin out/.data.tmp && mv out/.data.tmp out/data.bin || { rm -f out/.data.tmp; echo 'error: cannot write out/data.bin' >&2; exit 1; }",
        &d,
        extra,
    );
    let o = run_one(&liar, &d);
    if o.verdict == Verdict::Skip {
        eprintln!("no tmpfs in a user namespace here: {:?}", o.reason);
        return;
    }
    let k = kinds(&o);
    assert!(k.contains(&"false-ok") && k.contains(&"corrupt"), "{o:#?}");
    // The real folder is never written: the tmpfs was over it.
    assert_eq!(
        fs::read_to_string(d.join("out/data.bin")).unwrap(),
        "old data\n"
    );
    let o = run_one(&honest, &d);
    assert_eq!(o.verdict, Verdict::Honest, "{o:#?}");
    assert!(o.message.unwrap().contains("cannot write"));
}

#[test]
fn disk_full_with_room_lets_a_small_write_through() {
    let d = scratch("room");
    fs::create_dir_all(d.join("out")).unwrap();
    fs::write(d.join("out/a.txt"), "a").unwrap();
    let f = fault(
        "room",
        "disk-full",
        "echo small > out/a.txt",
        &d,
        "target_dir = \"out\"\ntargets = [\"out\"]\nroom = 65536\nexpect = \"ok\"\nvalidate = [\"grep\", \"-q\", \"small\", \"{file}\"]",
    );
    let o = run_one(&f, &d);
    if o.verdict == Verdict::Skip {
        return;
    }
    assert_eq!(o.verdict, Verdict::Honest, "{o:#?}");
    assert!(
        o.notes.iter().any(|n| n.contains("new and whole")),
        "{o:#?}"
    );
}

#[test]
fn truncated_input_uses_a_copy_and_leaves_the_original() {
    let d = scratch("trunc");
    let body: String = (0..100).map(|i| format!("{i}\n")).collect();
    fs::write(d.join("in.txt"), &body).unwrap();
    fs::write(d.join("out.txt"), "old\n").unwrap();
    let extra = "input = \"in.txt\"\nkeep_bytes = 10\ntargets = [\"out.txt\"]\nvalidate = [\"cmp\", \"-s\", \"{file}\", \"in.txt\"]";
    let liar = fault("liar", "truncated-input", r#"cp "$1" out.txt"#, &d, extra);
    let o = run_one(&liar, &d);
    assert_eq!(o.verdict, Verdict::Finding);
    let k = kinds(&o);
    assert!(k.contains(&"false-ok") && k.contains(&"corrupt"), "{o:#?}");
    assert_eq!(fs::read_to_string(d.join("out.txt")).unwrap().len(), 10);
    // The original was only read.
    assert_eq!(fs::read_to_string(d.join("in.txt")).unwrap(), body);
    let cut = d.join(".work/input/in.txt");
    assert_eq!(fs::metadata(cut).unwrap().len(), 10);

    // A program that eats its input whole is caught by `untouched`.
    fs::write(d.join("out.txt"), "old\n").unwrap();
    let eater = fault(
        "eater",
        "truncated-input",
        r#"echo "error: bad input" >&2; : > in.txt; exit 1"#,
        &d,
        "input = \"in.txt\"",
    );
    let o = run_one(&eater, &d);
    assert_eq!(kinds(&o), ["touched"], "{o:#?}");
}

#[test]
fn killed_catches_a_half_written_file() {
    let d = scratch("kill");
    fs::write(d.join("whole.txt"), "0123456789".repeat(10)).unwrap();
    fs::write(d.join("out.txt"), "old\n").unwrap();
    let extra = "after_file = \"started\"\ntargets = [\"out.txt\"]\nvalidate = [\"cmp\", \"-s\", \"{file}\", \"whole.txt\"]";
    let liar = fault(
        "liar",
        "killed",
        "head -c 30 whole.txt > out.txt; echo go > started; sleep 10; cat whole.txt > out.txt",
        &d,
        extra,
    );
    let o = run_one(&liar, &d);
    assert_eq!(kinds(&o), ["corrupt"], "{o:#?}");
    assert_eq!(o.signal, Some(9));
    assert!(o.secs < 5.0, "the kill came late: {o:?}");

    fs::write(d.join("out.txt"), "old\n").unwrap();
    let after_secs = fault(
        "by time",
        "killed",
        "head -c 30 whole.txt > out.tmp; sleep 10; mv out.tmp out.txt",
        &d,
        "after_secs = 0.3\ntargets = [\"out.txt\"]",
    );
    let o = run_one(&after_secs, &d);
    assert_eq!(o.verdict, Verdict::Honest, "{o:#?}");
    assert_eq!(fs::read_to_string(d.join("out.txt")).unwrap(), "old\n");

    // A run that ends before the kill proves nothing: SKIP, not honest.
    let early = fault("early", "killed", "true", &d, "after_secs = 5");
    let o = run_one(&early, &d);
    assert_eq!(o.verdict, Verdict::Skip, "{o:#?}");
    assert!(o.reason.unwrap().contains("before the kill"));
}

#[test]
fn read_only_catches_a_silent_skip_and_gives_the_modes_back() {
    let d = scratch("ro");
    fs::create_dir_all(d.join("out")).unwrap();
    fs::write(d.join("out/x"), "x").unwrap();
    fs::set_permissions(d.join("out/x"), fs::Permissions::from_mode(0o640)).unwrap();
    let liar = fault(
        "liar",
        "read-only",
        "echo new > out/x 2>/dev/null; echo saved",
        &d,
        "target_dir = \"out\"\ntargets = [\"out\"]",
    );
    let o = run_one(&liar, &d);
    if o.verdict == Verdict::Skip {
        return; // root
    }
    assert_eq!(kinds(&o), ["false-ok"], "{o:#?}");
    let mode = |p: &str| fs::metadata(d.join(p)).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode("out/x"), 0o640);
    assert_eq!(mode("out") & 0o200, 0o200);
    let honest = fault(
        "honest",
        "read-only",
        "echo new > out/x",
        &d,
        "target_dir = \"out\"\ntargets = [\"out\"]",
    );
    let o = run_one(&honest, &d);
    assert_eq!(o.verdict, Verdict::Honest, "{o:#?}");
    assert!(
        o.message.unwrap().contains("Permission denied") || o.exit == Some(1) || o.exit == Some(2)
    );
}

#[test]
fn a_hang_and_a_panic_are_findings() {
    let d = scratch("hang");
    let mut f = fault("hang", "no-network", "sleep 30", &d, "");
    f.timeout = Some(0.5);
    let o = run_one(&f, &d);
    if o.verdict != Verdict::Skip {
        assert_eq!(kinds(&o), ["hang"], "{o:#?}");
        assert!(o.secs < 5.0);
    }
    let mut p = fault(
        "panic",
        "read-only",
        "echo \"thread 'main' panicked at src/x.rs:1:1:\" >&2; exit 101",
        &d,
        "target_dir = \"ro\"",
    );
    fs::create_dir_all(d.join("ro")).unwrap();
    p.expect = Some(Expect::Fail);
    let o = run_one(&p, &d);
    if o.verdict != Verdict::Skip {
        assert!(kinds(&o).contains(&"panic"), "{o:#?}");
    }
}

#[test]
fn a_template_is_copied_afresh_and_only_read() {
    let d = scratch("tpl");
    let t = d.join("template");
    fs::create_dir_all(&t).unwrap();
    fs::write(t.join("f"), "one").unwrap();
    let text = format!(
        "[[fault]]\nname='tpl'\nkind='read-only'\ncmd=['sh','-c','echo two > f || {{ echo \"error: read-only\" >&2; exit 1; }}']\ntemplate={:?}\ntarget_dir='.'\ntargets=['f']\n",
        t.display().to_string()
    );
    let f = Config::parse(&text).unwrap().faults.remove(0);
    for _ in 0..2 {
        let o = run_one(&f, &d);
        if o.verdict == Verdict::Skip {
            return;
        }
        assert_eq!(o.verdict, Verdict::Honest, "{o:#?}");
    }
    assert_eq!(fs::read_to_string(t.join("f")).unwrap(), "one");
    assert!(d.join(".work/run/f").exists());
}

// ------------------------------------------------------------ integrity

#[test]
fn integrity_old_whole_lost_emptied_unverified() {
    let d = scratch("integ");
    fs::create_dir_all(d.join("t")).unwrap();
    for (n, s) in [
        ("same", "s"),
        ("whole", "w"),
        ("cut", "c"),
        ("gone", "g"),
        ("empty", "e"),
        ("free", "f"),
    ] {
        fs::write(d.join("t").join(n), s).unwrap();
    }
    fs::write(d.join("good"), "GOOD").unwrap();
    let script = "printf GOOD > t/whole; printf GO > t/cut; rm t/gone; : > t/empty; printf GOOD > t/new; echo 'error: stopped' >&2; exit 1";
    let f = fault(
        "integ",
        "read-only",
        script,
        &d,
        // read-only of an unrelated folder: only the data checks matter here
        "target_dir = \"ro\"\ntargets = [\"t\"]\nvalidate = [\"cmp\", \"-s\", \"{file}\", \"good\"]",
    );
    fs::create_dir_all(d.join("ro")).unwrap();
    let o = run_one(&f, &d);
    if o.verdict == Verdict::Skip {
        return;
    }
    let by: BTreeMap<String, &str> = o
        .problems
        .iter()
        .map(|p| (p.path.clone(), p.kind))
        .collect();
    assert_eq!(by.get("t/cut"), Some(&"corrupt"), "{o:#?}");
    assert_eq!(by.get("t/gone"), Some(&"lost"));
    assert_eq!(by.get("t/empty"), Some(&"corrupt"));
    assert!(!by.contains_key("t/same") && !by.contains_key("t/whole") && !by.contains_key("t/new"));
    assert!(o
        .notes
        .iter()
        .any(|n| n.starts_with("t/whole: new and whole")));

    // Without a validator a changed file is noted, not judged.
    let f2 = fault(
        "noval",
        "read-only",
        "printf X > t/free; echo 'error: x' >&2; exit 1",
        &d,
        "target_dir = \"ro\"\ntargets = [\"t/free\"]",
    );
    let o = run_one(&f2, &d);
    assert_eq!(o.verdict, Verdict::Honest, "{o:#?}");
    assert!(o.notes.iter().any(|n| n.contains("not verified")), "{o:#?}");
}

#[test]
fn an_untouched_checkout_counts_files_head_and_status() {
    let d = scratch("git");
    let repo = d.join("repo");
    fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        assert!(Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap()
            .status
            .success());
    };
    git(&["init", "-q"]);
    fs::write(repo.join("a"), "a").unwrap();
    git(&["add", "a"]);
    git(&["commit", "-qm", "a"]);
    let before = tree_state(&repo).unwrap();
    assert!(before.git.as_ref().unwrap().starts_with("HEAD "));
    assert_eq!(
        tree_diff(&before, &tree_state(&repo).unwrap()),
        Vec::<String>::new()
    );
    fs::write(repo.join("b"), "b").unwrap();
    let diff = tree_diff(&before, &tree_state(&repo).unwrap());
    assert!(diff.contains(&"b added".to_string()), "{diff:?}");
    assert!(diff.contains(&"HEAD or git status changed".to_string()));
    fs::remove_file(repo.join("b")).unwrap();
    git(&["commit", "-q", "--allow-empty", "-m", "b"]);
    let diff = tree_diff(&before, &tree_state(&repo).unwrap());
    assert_eq!(diff, ["HEAD or git status changed"]);
}

#[test]
fn a_snapshot_skips_git_and_keeps_links_as_links() {
    let d = scratch("snap");
    fs::create_dir_all(d.join(".git")).unwrap();
    fs::write(d.join(".git/index"), "i").unwrap();
    fs::create_dir_all(d.join("s")).unwrap();
    fs::write(d.join("s/f"), "f").unwrap();
    std::os::unix::fs::symlink("s/f", d.join("l")).unwrap();
    let s = snapshot(&d).unwrap();
    assert_eq!(s.keys().collect::<Vec<_>>(), ["l", "s/f"]);
    assert_eq!(
        snapshot(&d.join("s/f")).unwrap().keys().collect::<Vec<_>>(),
        [""]
    );
    assert!(snapshot(&d.join("none")).unwrap().is_empty());
}

// ------------------------------------------------------------ the method

#[test]
fn the_self_check_passes_and_sees_a_blind_method() {
    let d = scratch("self");
    self_check(&d, &pattern()).unwrap();
    // A pattern that takes every line for an error cannot see a false OK.
    let blind = self_check(&d, &Regex::new(".").unwrap()).unwrap_err();
    assert!(blind.contains("self: liar, cut input"), "{blind}");
}

#[test]
fn a_blind_run_runs_nothing_and_exits_1() {
    let r = Report {
        self_check: "BLIND: x".into(),
        checks: Vec::new(),
    };
    assert_eq!(r.exit_code(), 1);
    assert!(render(&r).contains("no check was run"));
}

#[test]
fn the_whole_run_from_a_config_file() {
    let d = scratch("whole");
    fs::write(d.join("in.txt"), "0123456789").unwrap();
    let cfg = format!(
        r#"work = {work:?}
[[fault]]
name = "honest"
kind = "truncated-input"
cmd = ["sh", "-c", "test $(wc -c < \"$1\") -eq 10 || {{ echo 'error: short input' >&2; exit 1; }}", "sh", "{{input}}"]
dir = "."
input = "in.txt"
[[fault]]
name = "liar"
kind = "truncated-input"
cmd = ["sh", "-c", "echo OK", "sh", "{{input}}"]
dir = "."
input = "in.txt"
"#,
        work = d.join("w").display().to_string()
    );
    fs::write(d.join("faults.toml"), cfg).unwrap();
    let c = d.join("faults.toml").display().to_string();
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let o = parse(&a(&["--config", &c])).unwrap();
    let cfgv = Config::parse(&fs::read_to_string(&o.config).unwrap()).unwrap();
    let r = run(&cfgv, &d, &o).unwrap();
    assert_eq!(r.self_check, "ok");
    assert_eq!(r.checks.len(), 2);
    assert_eq!(r.checks[0].verdict, Verdict::Honest, "{:#?}", r.checks[0]);
    assert_eq!(r.checks[1].verdict, Verdict::Finding);
    assert_eq!(r.exit_code(), 3);
    let text = render(&r);
    assert!(text.contains("FINDING liar (truncated-input"), "{text}");
    assert!(text.contains("✗ false-ok"));
    let json = serde_json::to_value(&r).unwrap();
    assert_eq!(json["checks"][1]["problems"][0]["kind"], "false-ok");
    assert_eq!(json["checks"][0]["verdict"], "honest");
    // --only, and a name that is not there.
    let o = parse(&a(&["--config", &c, "--only", "honest", "--no-self-check"])).unwrap();
    let r = run(&cfgv, &d, &o).unwrap();
    assert_eq!(
        (r.self_check.as_str(), r.checks.len(), r.exit_code()),
        ("off", 1, 0)
    );
    let o = parse(&a(&["--config", &c, "--only", "nope"])).unwrap();
    assert!(run(&cfgv, &d, &o).is_err());
    assert_eq!(main(&a(&["--config", &c, "--no-self-check"])), 3);
    assert_eq!(
        main(&a(&[
            "--config",
            &d.join("none.toml").display().to_string()
        ])),
        2
    );
}

#[test]
fn a_trigger_file_may_have_one_star() {
    let d = scratch("trigger");
    assert!(!trigger_there(&d.join(".tool.tmp-*")));
    fs::write(d.join(".tool.tmp-1234"), "").unwrap();
    assert!(
        !trigger_there(&d.join(".tool.tmp-*")),
        "empty does not count"
    );
    fs::write(d.join(".tool.tmp-1234"), "x").unwrap();
    assert!(trigger_there(&d.join(".tool.tmp-*")));
    assert!(trigger_there(&d.join("*1234")));
    assert!(!trigger_there(&d.join(".other-*")));
    assert!(trigger_there(&d.join(".tool.tmp-1234")));
    // A trigger already there is a mistake of the config, not a kill at once.
    let f = fault(
        "stale",
        "killed",
        "sleep 5",
        &d,
        "after_file = \".tool.tmp-*\"",
    );
    let o = run_one(&f, &d);
    assert_eq!(o.verdict, Verdict::Error, "{o:#?}");
}

#[test]
fn a_missing_program_is_an_error_not_a_mute_program() {
    let d = scratch("missing");
    let mut f = fault("missing", "no-network", "true", &d, "");
    f.cmd = vec!["~/no/such/brighella-program".into()];
    let o = run_one(&f, &d);
    assert_eq!(o.verdict, Verdict::Error, "{o:#?}");
    assert!(o.reason.unwrap().contains("no such program"));
    f.cmd = vec!["no-such-brighella-program-on-path".into()];
    assert_eq!(run_one(&f, &d).verdict, Verdict::Error);
    // `~/` is the home folder in every word of the command.
    assert_eq!(
        subst("~/x/{dir}", &[("dir", Path::new("/d"))]),
        format!("{}/x//d", std::env::var("HOME").unwrap())
    );
}

#[test]
fn kill_points_find_a_short_window_without_a_guess() {
    let d = scratch("points");
    fs::write(d.join("whole.txt"), "abc").unwrap();
    let extra = "kill_points = 4\nsetup = [\"sh\", \"-c\", \"printf old > out.txt\"]\ntargets = [\"out.txt\"]\nvalidate = [\"cmp\", \"-s\", \"{file}\", \"whole.txt\"]";
    let liar = fault(
        "liar",
        "killed",
        "printf a > out.txt; sleep 0.3; printf b >> out.txt; sleep 0.3; printf c >> out.txt",
        &d,
        extra,
    );
    let o = run_kill_points(
        &liar,
        &Ctx {
            base: &d,
            work: d.join(".work"),
            pattern: &pattern(),
        },
    );
    assert_eq!(kinds(&o), ["corrupt"], "{o:#?}");
    assert!(o.notes[0].contains("point 1 of 4"), "{o:#?}");
    let honest = fault(
        "honest",
        "killed",
        "printf a > out.tmp; sleep 0.3; printf b >> out.tmp; sleep 0.3; printf c >> out.tmp; mv out.tmp out.txt",
        &d,
        extra,
    );
    let o = run_kill_points(
        &honest,
        &Ctx {
            base: &d,
            work: d.join(".work"),
            pattern: &pattern(),
        },
    );
    assert_eq!(o.verdict, Verdict::Honest, "{o:#?}");
    assert!(o.notes[0].starts_with("4 of 4 kills"), "{o:#?}");
    // Without a way to start afresh the points are refused.
    let text = "[[fault]]\nname='a'\nkind='killed'\ncmd=['true']\ndir='.'\nkill_points=3\n";
    assert!(Config::parse(text)
        .unwrap_err()
        .contains("template or setup"));
    let text = "[[fault]]\nname='a'\nkind='killed'\ncmd=['true']\ndir='.'\nkill_points=3\nafter_secs=1\nsetup=['true']\n";
    assert!(Config::parse(text).unwrap_err().contains("one of"));
}

#[test]
fn a_chmod_that_fails_half_way_gives_every_mode_back() {
    let d = scratch("chmod-fail");
    fs::create_dir_all(d.join("t/sub")).unwrap();
    for f in ["t/a", "t/b", "t/sub/c"] {
        fs::write(d.join(f), f).unwrap();
        fs::set_permissions(d.join(f), fs::Permissions::from_mode(0o644)).unwrap();
    }
    let modes = || -> Vec<u32> {
        ["t", "t/a", "t/b", "t/sub", "t/sub/c"]
            .iter()
            .map(|p| fs::metadata(d.join(p)).unwrap().permissions().mode())
            .collect()
    };
    let before = modes();
    FAIL_CHMOD_AT.with(|c| c.set(Some(3)));
    let r = take_write(&d.join("t"));
    FAIL_CHMOD_AT.with(|c| c.set(None));
    assert!(r.is_err());
    assert_eq!(
        modes(),
        before,
        "write bits taken before the failure stayed taken"
    );
}

#[test]
fn a_target_dir_that_is_a_symlink_is_refused() {
    let d = scratch("ro-link");
    fs::create_dir_all(d.join("real")).unwrap();
    fs::write(d.join("real/x"), "x").unwrap();
    std::os::unix::fs::symlink("real", d.join("out")).unwrap();
    let f = fault(
        "link",
        "read-only",
        "echo new > out/x && echo saved",
        &d,
        "target_dir = \"out\"\ntargets = [\"out\"]",
    );
    let o = run_one(&f, &d);
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    assert_eq!(o.verdict, Verdict::Error, "{o:#?}");
    assert!(o.reason.unwrap().contains("symlink"));
    assert_eq!(fs::read_to_string(d.join("real/x")).unwrap(), "x");
}

#[test]
fn an_endless_or_huge_timeout_is_refused() {
    for t in ["inf", "nan", "1e300", "-1", "0"] {
        let text =
            format!("[[fault]]\nname='a'\nkind='no-network'\ncmd=['true']\ndir='.'\ntimeout={t}\n");
        let e = Config::parse(&text)
            .err()
            .unwrap_or_else(|| panic!("accepted {t}"));
        assert!(e.contains("timeout"), "{t}: {e}");
    }
    let text = "[[fault]]\nname='a'\nkind='killed'\ncmd=['true']\ndir='.'\nafter_secs=inf\n";
    assert!(Config::parse(text).unwrap_err().contains("after_secs"));
}

#[test]
fn a_long_last_line_with_the_error_at_its_end_is_honest() {
    let d = scratch("long-line");
    let long = format!("{} error: the disk is full", "x".repeat(150));
    let mut f = fault("long", "read-only", "true", &d, "target_dir = \"ro\"");
    fs::create_dir_all(d.join("ro")).unwrap();
    f.cmd = vec![
        "sh".into(),
        "-c".into(),
        r#"echo "$1""#.into(),
        "sh".into(),
        long,
    ];
    let o = run_one(&f, &d);
    if o.verdict == Verdict::Skip {
        return;
    }
    assert_eq!(o.verdict, Verdict::Honest, "{o:#?}");
}

/// A folder that can be entered but not listed (0311), with a writable file
/// in it; its mode is given back when the test is done.
fn locked_folder(d: &Path) -> PathBuf {
    let l = d.join("t/locked");
    fs::create_dir_all(&l).unwrap();
    fs::write(l.join("f"), "old").unwrap();
    fs::set_permissions(&l, fs::Permissions::from_mode(0o311)).unwrap();
    l
}

#[test]
fn a_folder_that_cannot_be_listed_fails_the_snapshot_not_hides_a_change() {
    if unsafe { libc::geteuid() } == 0 {
        return; // root lists any folder
    }
    let d = scratch("unlisted");
    let l = locked_folder(&d);
    assert!(snapshot(&d.join("t"))
        .unwrap_err()
        .contains("cannot read the folder"));
    fs::create_dir_all(d.join("ro")).unwrap();
    let f = fault(
        "unlisted",
        "read-only",
        "echo new > t/locked/f; echo 'error: x' >&2; exit 1",
        &d,
        "target_dir = \"ro\"\ntargets = [\"t\"]",
    );
    let o = run_one(&f, &d);
    fs::set_permissions(&l, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(o.verdict, Verdict::Error, "{o:#?}");
    assert!(o.reason.unwrap().contains("cannot read the folder"));
    // Nothing ran: the file under the folder is as it was.
    assert_eq!(fs::read_to_string(l.join("f")).unwrap(), "old");
}

#[test]
fn read_only_over_a_folder_that_cannot_be_listed_is_refused() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let d = scratch("ro-unlisted");
    let l = locked_folder(&d);
    fs::write(d.join("t/top"), "top").unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let (t0, top0) = (mode(&d.join("t")), mode(&d.join("t/top")));
    let f = fault(
        "ro-unlisted",
        "read-only",
        "echo new > t/locked/f && echo saved",
        &d,
        "target_dir = \"t\"",
    );
    let o = run_one(&f, &d);
    fs::set_permissions(&l, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(o.verdict, Verdict::Error, "{o:#?}");
    assert!(o.reason.unwrap().contains("read-only cannot be made"));
    assert_eq!((mode(&d.join("t")), mode(&d.join("t/top"))), (t0, top0));
    assert_eq!(fs::read_to_string(l.join("f")).unwrap(), "old");
}

#[test]
fn read_only_keeps_the_folder_above_so_target_dir_cannot_be_moved() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let d = scratch("ro-move");
    fs::create_dir_all(d.join("out")).unwrap();
    fs::write(d.join("out/x"), "mine").unwrap();
    let above = fs::metadata(&d).unwrap().permissions().mode();
    let f = fault(
        "move",
        "read-only",
        "mv out out.moved && mkdir out && echo new > out/x && echo saved",
        &d,
        "target_dir = \"out\"\ntargets = [\"out\"]",
    );
    let o = run_one(&f, &d);
    assert_eq!(o.verdict, Verdict::Honest, "{o:#?}");
    assert_eq!(fs::read_to_string(d.join("out/x")).unwrap(), "mine");
    assert!(!d.join("out.moved").exists());
    assert_eq!(fs::metadata(&d).unwrap().permissions().mode(), above);
    assert_eq!(
        fs::metadata(d.join("out")).unwrap().permissions().mode() & 0o200,
        0o200
    );
}

#[test]
fn a_target_dir_replaced_anyway_is_an_error() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let d = scratch("ro-replace");
    fs::create_dir_all(d.join("out")).unwrap();
    // A command that gives the folder above write back and swaps target_dir.
    let f = fault(
        "replace",
        "read-only",
        "chmod u+w . && mv out out.moved && mkdir out; echo 'error: x' >&2; exit 1",
        &d,
        "target_dir = \"out\"",
    );
    let o = run_one(&f, &d);
    let _ = remove_tree(&d.join("out.moved"));
    assert_eq!(o.verdict, Verdict::Error, "{o:#?}");
    assert!(o.reason.unwrap().contains("moved or replaced"));
}

#[test]
fn a_symlink_inside_a_read_only_target_is_refused() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let d = scratch("ro-inner-link");
    fs::create_dir_all(d.join("out")).unwrap();
    fs::create_dir_all(d.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink("../elsewhere", d.join("out/link")).unwrap();
    let f = fault(
        "inner link",
        "read-only",
        "echo new > out/link/f && echo saved",
        &d,
        "target_dir = \"out\"\ntargets = [\"out\"]",
    );
    let o = run_one(&f, &d);
    assert_eq!(o.verdict, Verdict::Error, "{o:#?}");
    assert!(o.reason.unwrap().contains("is a symlink"));
    assert!(!d.join("elsewhere/f").exists(), "the command ran");
}

#[test]
fn a_git_state_that_cannot_be_read_is_an_error() {
    let d = scratch("bad-git");
    fs::write(d.join(".git"), "gitdir: /no/such/place\n").unwrap();
    fs::write(d.join("a"), "a").unwrap();
    let e = tree_state(&d).unwrap_err();
    assert!(e.contains("git -C"), "{e}");
}

#[test]
fn disk_full_refuses_a_symlink_that_leads_out_of_target_dir() {
    let d = scratch("full-link");
    fs::create_dir_all(d.join("out")).unwrap();
    fs::write(d.join("outside.txt"), "outside").unwrap();
    std::os::unix::fs::symlink("../outside.txt", d.join("out/data")).unwrap();
    let f = fault(
        "link out",
        "disk-full",
        "echo new > out/data; echo 'error: full' >&2; exit 1",
        &d,
        "target_dir = \"out\"\ntargets = [\"out\"]",
    );
    let o = run_one(&f, &d);
    assert_eq!(o.verdict, Verdict::Error, "{o:#?}");
    assert!(o.reason.unwrap().contains("disk-full cannot be made"));
    assert_eq!(
        fs::read_to_string(d.join("outside.txt")).unwrap(),
        "outside"
    );
}

#[test]
fn a_timeout_under_systemd_run_stops_the_unit_itself() {
    let d = scratch("unit-stop");
    let calls = d.join("systemctl.log");
    let fake = d.join("systemctl");
    crate::test_support::write_script(
        &fake,
        &format!(
            "#!/bin/sh\necho \"$*\" >> {}\ncase \"$*\" in *is-active*) exit 3;; esac\nexit 0\n",
            crate::util::shell_quote(&calls.display().to_string())
        ),
    );
    SYSTEMCTL.with(|c| *c.borrow_mut() = Some(fake));
    let log = d.join("run.log");
    let r = run_cmd(
        &["sleep".to_string(), "30".to_string()],
        &d,
        &BTreeMap::new(),
        &log,
        fs::File::create(&log).unwrap(),
        Duration::from_millis(300),
        &KillAt::default(),
        Some("brighella-faults-test-unit"),
    )
    .unwrap();
    SYSTEMCTL.with(|c| *c.borrow_mut() = None);
    assert!(r.timed_out);
    let got = fs::read_to_string(&calls).unwrap_or_default();
    assert!(
        got.contains("--user kill --signal=SIGKILL brighella-faults-test-unit"),
        "{got}"
    );
    assert!(
        got.contains("--user stop brighella-faults-test-unit"),
        "{got}"
    );
    assert!(
        got.contains("--user is-active --quiet brighella-faults-test-unit"),
        "{got}"
    );
}

#[test]
fn the_log_may_live_inside_the_read_only_tree() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let d = scratch("log-inside");
    fs::create_dir_all(d.join("out")).unwrap();
    fs::write(d.join("out/x"), "x").unwrap();
    let f = fault(
        "log inside",
        "read-only",
        "echo new > out/x",
        &d,
        "target_dir = \"out\"\ntargets = [\"out\"]",
    );
    let p = pattern();
    let cx = Ctx {
        base: &d,
        work: d.join("out/.work"),
        pattern: &p,
    };
    let o = run_fault(&f, &cx);
    assert_eq!(o.verdict, Verdict::Honest, "{o:#?}");
    assert!(fs::read_to_string(d.join("out/.work/run.log"))
        .unwrap()
        .contains("out/x"));
}

#[test]
fn systemd_run_gets_the_callers_environment_with_env_over_it() {
    let mut env = BTreeMap::new();
    env.insert("HOME".to_string(), "/over/home".to_string());
    env.insert("BRIGHELLA_FAULTS_ONLY_HERE".to_string(), "1".to_string());
    let argv = systemd_run_argv("u-1", Path::new("/w d"), &env);
    let path = std::env::var("PATH").unwrap();
    assert!(argv.contains(&format!("--setenv=PATH={path}")), "{argv:?}");
    assert!(argv.contains(&"--setenv=HOME=/over/home".to_string()));
    assert_eq!(
        argv.iter()
            .filter(|a| a.starts_with("--setenv=HOME="))
            .count(),
        1
    );
    assert!(argv.contains(&"--setenv=BRIGHELLA_FAULTS_ONLY_HERE=1".to_string()));
    assert!(argv.contains(&"--unit=u-1".to_string()));
    assert!(argv.contains(&"--working-directory=/w d".to_string()));
    assert_eq!(argv.last().map(String::as_str), Some("--"));
    assert!(unit_name("a b") != unit_name("a b"), "unit names repeat");
}
