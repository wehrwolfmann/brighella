//! The bytecode audits and the name grades of a J2ME corpus
//! (`j2me-check --audits`, and after every `j2me-check`).
//!
//! Arlecchino answers three questions about a game's class files without
//! running it (docs/bytecode-audits.md there): does it compute with
//! floating point (`float-audit`), which places behave differently from
//! handset to handset and which device profile its reference run needs
//! (`device-audit`), and what several builds of one game share
//! (`variants`). Each has a `--self-test` that spoils its input and must
//! catch every spoil. The robot runs them for every game whose `[game.audit]`
//! says what they must answer, and fails the game when an answer changes —
//! a game that turns from `integer` to `float`, a recommended `--device`
//! that moves, a self-test that goes blind.
//!
//! `[[grade]]` entries are the name guesser's measurements: a command that
//! regenerates a port's names and grades them against a truth (a twin's
//! names, an open-source build's real names) and prints one JSON line
//! `{"right": N, "wrong": M, …}` last. The robot runs each and fails it
//! when `right` falls below `min_right` or `wrong` rises above `max_wrong`.
//!
//! The parsing and the verdicts are pure functions with tests here; the
//! runs go through the same process-group runner as the rest of j2me-check.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Write as _;

/// `[game.audit]`: what the audits of a game must answer.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GameAudit {
    /// `float-audit`'s verdict: `integer` or `float`.
    #[serde(default)]
    pub float: Option<String>,
    /// `device-audit`'s recommended run flags, in order
    /// (`["--size 240x320", "--device nokia"]`).
    #[serde(default)]
    pub run_flags: Option<Vec<String>>,
    /// Other builds of the game for `variants` (the game's jar is the base).
    #[serde(default)]
    pub variants: Vec<String>,
    /// `variants`: at least this many methods the same in every build.
    #[serde(default)]
    pub variants_min_same: Option<u64>,
}

/// `[[grade]]`: a measurement of the names.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Grade {
    pub name: String,
    /// The command (argv; `~` expanded); its last JSON line is the grade.
    pub cmd: Vec<String>,
    #[serde(default)]
    pub min_right: Option<u64>,
    #[serde(default)]
    pub max_wrong: Option<u64>,
}

/// One audit or grade of the report.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct AuditRow {
    pub game: String,
    /// `float`, `float-port`, `device`, `variants`, `grade`.
    pub audit: String,
    /// `ok`, `changed` (an answer moved), `blind` (a self-test missed a
    /// spoil), `error` (the tool did not answer).
    pub verdict: String,
    pub expected: String,
    pub got: String,
    pub log: String,
}

/// The verdict of `float-audit JAR --json`: `integer` / `float`.
pub fn float_verdict(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    let v = match &v {
        Value::Array(a) => a.first()?.clone(),
        _ => v,
    };
    v.get("verdict")?.as_str().map(str::to_string)
}

/// `port-rust`'s and `float-audit --port`'s line
/// `float check: … N f32/f64 line(s) where it has none; self-test K caught, B blind`
/// → (findings, caught, blind).
pub fn float_port_line(text: &str) -> Option<(u64, u64, u64)> {
    let line = text.lines().rev().find(|l| l.contains("f32/f64 line"))?;
    let num_before = |marker: &str| -> Option<u64> {
        let head = &line[..line.find(marker)?];
        head.split_whitespace().last()?.parse().ok()
    };
    let findings = num_before(" f32/f64 line")?;
    let caught = num_before(" caught").unwrap_or(0);
    let blind = num_before(" blind").unwrap_or(0);
    Some((findings, caught, blind))
}

/// The recommended run flags of `device-audit JAR --json`.
pub fn device_flags(json: &str) -> Option<Vec<String>> {
    let v: Value = serde_json::from_str(json).ok()?;
    let v = match &v {
        Value::Array(a) => a.first()?.clone(),
        _ => v,
    };
    Some(
        v.get("profile")?
            .get("run_flags")?
            .as_array()?
            .iter()
            .filter_map(|f| f.as_str().map(str::to_string))
            .collect(),
    )
}

/// The methods `variants --json` finds the same as the base in every other
/// build (the fewest of its per-build counts).
pub fn variants_same(json: &str) -> Option<u64> {
    let v: Value = serde_json::from_str(json).ok()?;
    // one entry per other build: the fewest the same
    v.get("counts")?
        .as_array()?
        .iter()
        .map(|c| c.get("same").and_then(Value::as_u64))
        .collect::<Option<Vec<u64>>>()?
        .into_iter()
        .min()
}

/// A self-test's exit: 0 — every spoil caught; 4 — one missed (blind).
pub fn self_test_verdict(code: Option<i32>) -> &'static str {
    match code {
        Some(0) => "ok",
        Some(4) => "blind",
        _ => "error",
    }
}

/// The last JSON object line of a grade command: (right, wrong).
pub fn grade_line(text: &str) -> Option<(u64, u64)> {
    text.lines().rev().find_map(|l| {
        let v: Value = serde_json::from_str(l.trim()).ok()?;
        Some((v.get("right")?.as_u64()?, v.get("wrong")?.as_u64()?))
    })
}

/// A grade against its bounds.
pub fn grade_verdict(g: &Grade, got: Option<(u64, u64)>) -> (String, String) {
    let Some((right, wrong)) = got else {
        return ("error".into(), "no grade line".into());
    };
    let low = g.min_right.is_some_and(|m| right < m);
    let high = g.max_wrong.is_some_and(|m| wrong > m);
    (
        if low || high { "changed" } else { "ok" }.into(),
        format!("right {right}, wrong {wrong}"),
    )
}

/// An answer against what it must be.
pub fn compare(expected: &str, got: Option<&str>) -> &'static str {
    match got {
        None => "error",
        Some(g) if g == expected => "ok",
        Some(_) => "changed",
    }
}

/// 0 — every row ok; 3 — an answer changed or a self-test is blind; 1 — a
/// tool did not answer.
pub fn audit_exit_code(rows: &[AuditRow]) -> i32 {
    if rows
        .iter()
        .any(|r| r.verdict == "changed" || r.verdict == "blind")
    {
        3
    } else if rows.iter().any(|r| r.verdict != "ok") {
        1
    } else {
        0
    }
}

pub fn audit_markdown(rows: &[AuditRow]) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "# j2me-check: audits and name grades\n");
    let _ = writeln!(
        s,
        "| game | audit | verdict | expected | got | log |\n|---|---|---|---|---|---|"
    );
    for r in rows {
        let _ = writeln!(
            s,
            "| {} | {} | **{}** | {} | {} | {} |",
            r.game,
            r.audit,
            r.verdict,
            r.expected.replace('|', "/"),
            r.got.replace('|', "/"),
            r.log
        );
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_corpus_file_takes_audits_and_grades() {
        let c = crate::j2me::Config::parse(
            r#"
[[game]]
name = "kof"
jar = "~/k.jar"
[game.audit]
float = "float"
run_flags = ["--size 240x320", "--device nokia"]
variants = ["~/k2.jar"]
variants_min_same = 10

[[grade]]
name = "names-vv"
cmd = ["bash", "~/g.sh", "twin", "vv"]
min_right = 3
"#,
        )
        .unwrap();
        let a = c.games[0].audit.as_ref().unwrap();
        assert_eq!(a.float.as_deref(), Some("float"));
        assert_eq!(a.variants_min_same, Some(10));
        assert_eq!(c.grades[0].min_right, Some(3));
        assert_eq!(c.grades[0].max_wrong, None);
        // negative control: a misspelt key is refused, not ignored
        assert!(crate::j2me::Config::parse(
            "[[game]]\nname = \"k\"\njar = \"k.jar\"\n[game.audit]\nflaot = \"float\"\n"
        )
        .is_err());
    }

    #[test]
    fn float_answers_are_read_and_a_change_is_caught() {
        let one = r#"{"jar":"g.jar","verdict":"integer","game_classes":15}"#;
        assert_eq!(float_verdict(one).as_deref(), Some("integer"));
        let many = r#"[{"jar":"g.jar","verdict":"float"}]"#;
        assert_eq!(float_verdict(many).as_deref(), Some("float"));
        assert_eq!(compare("integer", float_verdict(one).as_deref()), "ok");
        // negative control: the same game turned float is a change
        assert_eq!(
            compare("integer", float_verdict(many).as_deref()),
            "changed"
        );
        assert_eq!(
            compare("integer", float_verdict("not json").as_deref()),
            "error"
        );
    }

    #[test]
    fn the_port_float_line_counts_findings_and_blind_spoils() {
        let ok = "port-rust: float check: the original is float (149 methods with floating point); 0 f32/f64 line(s) where it has none; self-test 5 caught, 0 blind";
        assert_eq!(float_port_line(ok), Some((0, 5, 0)));
        let bad = "float check: the original is integer; 2 f32/f64 line(s) where it has none; self-test 4 caught, 1 blind";
        assert_eq!(float_port_line(bad), Some((2, 4, 1)));
        assert_eq!(float_port_line("nothing here"), None);
    }

    #[test]
    fn device_flags_and_variants_are_read() {
        let d = r#"{"jar":"g","profile":{"size":"240x320","run_flags":["--size 240x320","--device nokia"]}}"#;
        assert_eq!(
            device_flags(d),
            Some(vec![
                "--size 240x320".to_string(),
                "--device nokia".to_string()
            ])
        );
        // negative control: a moved recommendation is a change
        let want = ["--size 240x320", "--device motorola"].join(" ");
        assert_eq!(
            compare(&want, Some(&device_flags(d).unwrap().join(" "))),
            "changed"
        );
        assert_eq!(
            variants_same(r#"{"counts":[{"same":157,"differs":78},{"same":120}]}"#),
            Some(120)
        );
        assert_eq!(variants_same(r#"{"counts":[{"differs":3}]}"#), None);
    }

    #[test]
    fn grades_are_bounded_and_self_tests_must_see() {
        let g = Grade {
            name: "vv".into(),
            cmd: vec![],
            min_right: Some(3),
            max_wrong: Some(8),
        };
        let out = "port-rust: …\n{\"right\": 3, \"wrong\": 8, \"none\": 68}\n";
        assert_eq!(grade_verdict(&g, grade_line(out)).0, "ok");
        // negative controls: one right fewer, one wrong more, no line
        assert_eq!(grade_verdict(&g, Some((2, 8))).0, "changed");
        assert_eq!(grade_verdict(&g, Some((3, 9))).0, "changed");
        assert_eq!(grade_verdict(&g, grade_line("no json")).0, "error");
        assert_eq!(self_test_verdict(Some(0)), "ok");
        assert_eq!(self_test_verdict(Some(4)), "blind");
        assert_eq!(self_test_verdict(None), "error");
        let rows = |v: &str| {
            vec![AuditRow {
                verdict: v.into(),
                ..Default::default()
            }]
        };
        assert_eq!(audit_exit_code(&rows("ok")), 0);
        assert_eq!(audit_exit_code(&rows("blind")), 3);
        assert_eq!(audit_exit_code(&rows("error")), 1);
    }
}
