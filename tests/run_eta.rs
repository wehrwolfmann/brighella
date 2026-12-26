//! `brighella run-eta` on small recorded runs in the format of the real
//! ones (`tests/fixtures/run-eta`): two earlier runs (one with `out/` and a
//! `run.log`, one bare), a run that is going, and a scenario folder.

use brighella::run_eta::{
    dur, forecast, read_journal, read_run_log, scenario_names, stats, History, Stat,
};
use std::path::{Path, PathBuf};
use std::process::Command;

fn fx(p: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/run-eta")
        .join(p)
}

fn history() -> History {
    let mut h = History::default();
    for d in ["run-a", "run-b", "live"] {
        h.add_run(&fx(d)).unwrap();
    }
    h
}

fn stat<'a>(v: &'a [Stat], name: &str) -> &'a Stat {
    v.iter().find(|s| s.name == name).unwrap()
}

#[test]
fn a_journal_gives_its_last_stamp_and_whether_it_skipped() {
    assert_eq!(
        read_journal("[    0.0s] scenario \"x\"\n   no stamp\n[  845.2s] step 9: end\n"),
        Some((845.2, false))
    );
    assert_eq!(
        read_journal("[    0.0s] scenario \"x\"\n[    0.3s] SKIPPED: not here\n"),
        Some((0.3, true))
    );
    // a stamp inside a line is not a stamp; no stamp at all is no length
    assert_eq!(read_journal("step [  10.0s] x\n"), None);
    assert_eq!(read_journal(""), None);
}

#[test]
fn a_run_log_gives_what_started_and_how_it_ended() {
    let t = "   Compiling x\n[1/3] a\n      PASS a\n[2/3] grp/b c\n      STAND FAILED grp/b c\n[3/3] d\n      SKIPPED (not here) d\n      PASS not-started\n";
    let r = read_run_log(t);
    assert_eq!(r.total, Some(3));
    assert_eq!(r.started, ["a", "grp/b c", "d"]);
    assert_eq!(
        r.outcomes.get("grp/b c").map(String::as_str),
        Some("STAND FAILED")
    );
    assert_eq!(
        r.outcomes.get("d").map(String::as_str),
        Some("SKIPPED (not here)")
    );
    // a word for a name that never started is not an outcome
    assert!(!r.outcomes.contains_key("not-started"));
    assert!(!r.over);
    assert!(read_run_log("[1/1] a\n      PASS a\n== All scenarios ==\n").over);
}

#[test]
fn history_counts_finished_scenarios_of_every_run_once() {
    let mut h = history();
    // the same folder again (here through its out/) is not read twice
    h.add_run(&fx("run-a/out")).unwrap();
    assert_eq!(h.runs.len(), 3);
    let s = stats(&h);
    let names: Vec<&str> = s.iter().map(|s| s.name.as_str()).collect();
    // slowest first; `cut` and the live `delta` have no report.txt: not over
    assert_eq!(names, ["delta", "grp/beta", "alpha", "gamma"]);
    let alpha = stat(&s, "alpha");
    assert_eq!(
        (alpha.runs, alpha.median, alpha.max, alpha.min),
        (3, 11.0, 12.0, 10.0)
    );
    let delta = stat(&s, "delta");
    assert_eq!((delta.runs, delta.median, delta.max), (2, 120.0, 140.0));
    // the FAIL of run-a's run.log is counted; run-b has no run.log
    assert_eq!(delta.failed, 1);
    let gamma = stat(&s, "gamma");
    assert_eq!((gamma.skipped, gamma.failed), (1, 0));
}

#[test]
fn the_forecast_sums_medians_of_what_is_left() {
    let s = stats(&history());
    let log = read_run_log(&std::fs::read_to_string(fx("live/run.log")).unwrap());
    // left: gamma 0.3 + grp/beta 40 + zeta (unknown: median of medians
    // 0.3, 11, 40, 120 → 25.5) + delta 120 − 30 running
    let all = scenario_names(&fx("scenarios")).unwrap();
    assert_eq!(all, ["alpha", "delta", "gamma", "grp/beta", "zeta"]);
    let f = forecast(&log, &s, Some(30.0), Some(&all));
    assert_eq!((f.done, f.total), (1, Some(5)));
    assert_eq!(f.current.as_ref().unwrap().name, "delta");
    let names: Vec<Option<&str>> = f.left.iter().map(|l| l.name.as_deref()).collect();
    assert_eq!(names, [Some("gamma"), Some("grp/beta"), Some("zeta")]);
    assert!(!f.left[2].known);
    assert_eq!(f.unknown_guess, Some(25.5));
    assert!((f.secs.unwrap() - 155.8).abs() < 1e-9, "{:?}", f.secs);
    // worst: 0.3 + 50 + 31 (median of the longest times) + 140 − 30
    assert!(
        (f.worst_secs.unwrap() - 191.3).abs() < 1e-9,
        "{:?}",
        f.worst_secs
    );

    // without the scenario files: the names in history after `delta`, and
    // one place `[2/5]` says is there with no name
    let g = forecast(&log, &s, Some(30.0), None);
    let names: Vec<Option<&str>> = g.left.iter().map(|l| l.name.as_deref()).collect();
    assert_eq!(names, [Some("gamma"), Some("grp/beta"), None]);
    assert_eq!(g.secs, f.secs);

    // running longer than it ever did: counted as ending now, and said
    let h = forecast(&log, &s, Some(500.0), Some(&all));
    assert!((h.secs.unwrap() - 65.8).abs() < 1e-9);
    assert!(
        h.notes
            .iter()
            .any(|n| n.contains("longer than it ever did")),
        "{:?}",
        h.notes
    );
    // no journal yet: the current one counts whole, and that is said
    let k = forecast(&log, &s, None, Some(&all));
    assert!((k.secs.unwrap() - 185.8).abs() < 1e-9);
    assert!(k.notes.iter().any(|n| n.contains("no journal yet")));
}

#[test]
fn no_history_is_no_estimate() {
    let log = read_run_log("[1/3] a\n");
    let f = forecast(&log, &[], Some(1.0), None);
    assert_eq!(f.secs, None);
    assert_eq!(f.left.len(), 2);
    assert!(f.notes.iter().any(|n| n.contains("nothing to estimate")));
}

#[test]
fn durations_read_as_people_say_them() {
    assert_eq!(dur(45.25), "45.2 s");
    assert_eq!(dur(750.0), "12 min 30 s");
    assert_eq!(dur(3900.0), "1 h 05 min");
}

#[test]
fn the_command_reads_a_live_run() {
    let o = Command::new(env!("CARGO_BIN_EXE_brighella"))
        .arg("run-eta")
        .arg("--history")
        .arg(fx("run-a"))
        .arg(fx("run-b"))
        .arg("--live")
        .arg(fx("live/run.log"))
        .arg("--scenarios")
        .arg(fx("scenarios"))
        .arg("--json")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let f = &v["forecast"];
    assert_eq!(f["done"], 1);
    assert_eq!(f["total"], 5);
    assert_eq!(f["current"]["name"], "delta");
    assert_eq!(f["left"].as_array().unwrap().len(), 3);
    // the live run's own finished scenario (alpha, 11 s) is history too
    assert_eq!(v["history"].as_array().unwrap().len(), 3);
    // slow: over 120 s by median or max
    assert_eq!(v["slow"], serde_json::json!(["delta"]));

    let t = Command::new(env!("CARGO_BIN_EXE_brighella"))
        .args(["run-eta", "--table", "--slow", "20", "--history"])
        .arg(fx("run-a"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&t.stdout);
    assert!(text.contains("median"), "{text}");
    assert!(
        text.contains("slow (median or max over 20.0 s): 2"),
        "{text}"
    );
    let bad = Command::new(env!("CARGO_BIN_EXE_brighella"))
        .args(["run-eta", "--history"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
}
