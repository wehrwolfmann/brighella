use super::*;
use crate::test_support::write_script;

/// A folder of its own under `target/` with `check`, a small sh script like
/// Rexon's `scripts/check`: `--vm`, `--quick`, `--no-build`, scenario names,
/// a plan-only mode (`--plan`, or `CHECK_PLAN_ONLY=1`). With `lose_vm` it
/// has the bug: naming scenarios turns the virtual machines off, silently.
struct Lab {
    dir: PathBuf,
}

impl Lab {
    fn new(name: &str, lose_vm: bool) -> Lab {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/flag-matrix-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        let bug = if lose_vm {
            "[ -n \"$names\" ] && vm=0\n"
        } else {
            ""
        };
        write_script(
            &dir.join("scripts/check"),
            &format!(
                "#!/bin/sh\nvm=0 quick=0 build=1 plan=${{CHECK_PLAN_ONLY:-0}} names=\n\
                 for a; do case \"$a\" in\n\
                   --vm) vm=1;; --quick) quick=1;; --no-build) build=0;; --plan) plan=1;;\n\
                   --all) echo 'check: --all is gone' >&2; exit 2;;\n\
                   -*) echo \"check: unknown $a\" >&2; exit 2;;\n\
                   *) names=\"$names $a\";;\n\
                 esac; done\n\
                 {bug}\
                 [ \"$plan\" = 1 ] || {{ echo 'would really run'; exit 9; }}\n\
                 echo \"started $(date +%s%N)\"\n\
                 echo \"build=$build vm=$vm quick=$quick\"\n\
                 echo \"scenarios:${{names:- reliable set}}\"\n"
            ),
        );
        Lab { dir }
    }

    fn config(&self, extra: &str) -> Config {
        let text = format!(
            "script = \"scripts/check\"\n\
             flags = [\"--vm\", \"--quick\", \"--no-build\"]\n\
             positionals = [[], [\"login-basic\"], [\"login-basic\", \"settings\"]]\n\
             ignore = [\"^started \"]\n{extra}"
        );
        let p = self.dir.join("flag-matrix.toml");
        std::fs::write(&p, text).unwrap();
        load(&p).unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_flag_lost_with_named_scenarios_is_caught() {
    let lab = Lab::new("lost", true);
    let c = lab.config("dry_run_flag = \"--plan\"\n");
    let r = run(&c, &lab.dir).unwrap();
    // 8 combinations of 3 flags × 3 sets of names.
    assert_eq!(r.plans.len(), 24);
    let silent: Vec<String> = r.findings.iter().map(Finding::word).collect();
    assert!(
        silent.contains(
            &"SILENT: --vm changed nothing with [login-basic] (the same plan as without it)"
                .to_string()
        ),
        "{silent:#?}"
    );
    assert!(silent.iter().all(|s| s.contains("--vm ")), "{silent:#?}");
    // Every combination with names, 4 per set of names, two sets.
    assert_eq!(r.findings.len(), 8, "{silent:#?}");
    assert!(render(&r, false).contains("8 finding(s)"));
}

#[test]
fn a_script_that_hears_every_flag_has_no_findings() {
    let lab = Lab::new("fine", false);
    let c = lab.config("dry_run_flag = \"--plan\"\n");
    let r = run(&c, &lab.dir).unwrap();
    assert!(r.findings.is_empty(), "{}", render(&r, true));
    // A relative folder (tests run in the crate folder) is not counted twice.
    let rel = lab.dir.strip_prefix(env!("CARGO_MANIFEST_DIR")).unwrap();
    assert!(rel.is_relative());
    assert!(run(&c, rel).unwrap().findings.is_empty());
}

#[test]
fn without_a_dry_run_flag_the_env_variable_puts_it_in_plan_mode() {
    let lab = Lab::new("env", true);
    let c = lab.config("max_flags = 1\n[dry_run_env]\nCHECK_PLAN_ONLY = \"1\"\n");
    let r = run(&c, &lab.dir).unwrap();
    assert_eq!(r.plans.len(), 12);
    assert!(r
        .plans
        .iter()
        .all(|(_, p)| !p.output.contains("would really run")));
    assert!(r.mode.contains("CHECK_PLAN_ONLY=1"));
    assert_eq!(r.findings.len(), 2, "{}", render(&r, false));
}

#[test]
fn noop_excuses_a_flag_where_it_is_meant_to_change_nothing() {
    let lab = Lab::new("noop", true);
    let c = lab
        .config("dry_run_flag = \"--plan\"\n[[noop]]\nflag = \"--vm\"\nwhen = [\"login-basic\"]\n");
    let r = run(&c, &lab.dir).unwrap();
    assert!(r.findings.is_empty(), "{}", render(&r, false));
}

#[test]
fn cases_check_the_exit_and_the_output() {
    let lab = Lab::new("cases", false);
    let c = lab.config(
        "dry_run_flag = \"--plan\"\n\
         [[case]]\nargs = [\"--all\"]\nexit = 2\ncontains = [\"is gone\"]\n\
         [[case]]\nargs = [\"--vm\", \"login-basic\"]\nexit = 0\ncontains = [\"vm=1\"]\nnot_contains = [\"vm=0\"]\n\
         [[case]]\nargs = [\"--quick\"]\nexit = 1\ncontains = [\"quick=0\"]\n",
    );
    let r = run(&c, &lab.dir).unwrap();
    let words: Vec<String> = r.findings.iter().map(Finding::word).collect();
    assert_eq!(
        words,
        ["CASE [--quick]: exit 0 (expected 1); no \"quick=0\" in the output"],
        "{words:#?}"
    );
}

#[test]
fn a_script_that_really_runs_or_hangs_is_an_error() {
    let lab = Lab::new("hang", false);
    write_script(&lab.dir.join("scripts/check"), "#!/bin/sh\nsleep 30\n");
    let c = lab.config("dry_run_flag = \"--plan\"\ntimeout = 1\n");
    let e = run(&c, &lab.dir).err().unwrap();
    assert!(e.contains("plan-only mode"), "{e}");
}

#[test]
fn a_config_without_a_plan_mode_or_with_a_stray_noop_is_refused() {
    let lab = Lab::new("bad", false);
    let p = lab.dir.join("bad.toml");
    std::fs::write(&p, "script = \"scripts/check\"\nflags = [\"--vm\"]\n").unwrap();
    assert!(load(&p).unwrap_err().contains("really run"));
    std::fs::write(
        &p,
        "script = \"scripts/check\"\ndry_run_flag = \"--plan\"\nflags = [\"--vm\"]\n[[noop]]\nflag = \"--nope\"\n",
    )
    .unwrap();
    assert!(load(&p).unwrap_err().contains("not in flags"));
    std::fs::write(
        &p,
        "script = \"scripts/check\"\ndry_run_flag = \"--plan\"\nflags = [\"--vm\", [\"--out\", \"x\"]]\n",
    )
    .unwrap();
    let c = load(&p).unwrap();
    assert_eq!(c.flags[1].args(), ["--out", "x"]);
}

#[test]
fn subsets_go_from_small_to_large() {
    assert_eq!(
        subsets(3, 2),
        vec![
            vec![],
            vec![0],
            vec![1],
            vec![2],
            vec![0, 1],
            vec![0, 2],
            vec![1, 2]
        ]
    );
    assert_eq!(subsets(4, 4).len(), 16);
}

#[test]
fn the_example_config_in_docs_reads() {
    let p =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/flag-matrix.rexon-check.example.toml");
    let c = load(&p).unwrap();
    assert!(c.flags.iter().any(|f| f.word() == "--with-vm"));
}
