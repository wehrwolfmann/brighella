//! The kinds of `pre-review` that `codex-learn` proposed from the notes no
//! kind took (#65, #72, #75): a wrapped label compared as if it were the
//! bare one, `systemd-run` taken for a plain child, a float checked without
//! its infinities, Cargo's settings guessed instead of asked.
//!
//! Like the other rules, each looks at one added line with the file around
//! it, and only at code outside tests. The candidates that cannot be told by
//! their look are in docs/pre-review.md («What stays with Codex»).

use super::rules::Source;
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;

fn re(p: &str) -> Regex {
    Regex::new(p).expect("a valid pattern")
}

macro_rules! pat {
    ($name:ident, $p:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| re($p));
    };
}

// `s.api.rsplit_once("(library: ")`, also over several lines
pat!(
    UNWRAP,
    r#"\b\w+\s*\.\s*(\w+)\s*\.\s*(?:rsplit_once|split_once|strip_suffix|rfind|find)\(\s*"([^"]*\(\w[^"]*)""#
);
pat!(
    FLOAT_CMP,
    r"\b\w+(?:\.\w+)*\s*(?:<=|>=|<|>)\s*-?\d+\.\d+\b|\.is_nan\(\)"
);
pat!(
    FINITE,
    r"is_finite\(\)|is_infinite\(\)|try_from_secs_f64|f64::INFINITY|f64::MAX|::INFINITY"
);
pat!(FROM_SECS, r"\bfrom_secs_f(?:64|32)\(\s*([^)]*)\)");
pat!(
    BOUND,
    r"\b\w+(?:\.\w+)*\s*(<=|>=|<|>)\s*-?\d+\.\d+\b|-?\d+\.\d+\s*(<=|>=|<|>)\s*\w"
);
pat!(TARGET_ENV, r#"\bvar(?:_os)?\(\s*"CARGO_TARGET_DIR"\s*\)"#);
pat!(TARGET_ASKED, r"target_directory|--target-dir|target-dir");
pat!(DEFAULT_USE, r#"\[\s*"uses_default_features"\s*\]"#);
pat!(
    ENV_FORWARD,
    r#"env::vars|vars_os\(|"-E"|"--setenv=\{\w+\}"|--setenv=\{\w+\}""#
);
pat!(
    UNIT_STOP,
    r"systemctl[^;]*\b(?:stop|kill)\b|RuntimeMaxSec|\b(?:stop|kill)_unit\b"
);
pat!(
    KILLS,
    r"\bkill\(|\.kill\(\)|SIGKILL|SIGTERM|timeout|time_out|timed_out"
);

/// The findings of the kinds in this file for 0-based line `l` (outside
/// tests).
pub fn check(src: &Source, l: usize) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let code = line(src, l);
    if code.trim().is_empty() {
        return out;
    }
    let f = src.fn_of(l);
    if let Some(why) = wrapped_label(src, l) {
        out.push(("wrapped-label", why));
    }
    if let Some(why) = systemd_service(src, l, f) {
        out.push(("systemd-service", why));
    }
    if let Some(why) = non_finite(src, l, f) {
        out.push(("non-finite", why));
    }
    if let Some(why) = cargo_guess(src, l, f) {
        out.push(("cargo-guess", why));
    }
    out
}

fn line(src: &Source, l: usize) -> &str {
    src.lx.code.get(l).map(String::as_str).unwrap_or("")
}

fn clean(src: &Source, l: usize) -> &str {
    src.lx.clean.get(l).map(String::as_str).unwrap_or("")
}

fn span_clean(src: &Source, (a, b): (usize, usize)) -> String {
    let v = &src.lx.clean;
    (a..=b.min(v.len().saturating_sub(1)))
        .map(|k| v[k].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn whole(src: &Source) -> String {
    src.lx.clean.join("\n")
}

// ----------------------------------------------------------- wrapped-label

/// The fields this file unwraps somewhere (`s.api.rsplit_once("(library: ")`)
/// and the marker of the wrapping, as (field, marker).
fn unwrapped_fields(src: &Source) -> BTreeSet<(String, String)> {
    UNWRAP
        .captures_iter(&whole(src))
        .map(|c| (c[1].to_string(), c[2].to_string()))
        .collect()
}

fn wrapped_label(src: &Source, l: usize) -> Option<String> {
    let cl = clean(src, l);
    if !cl.contains('"') {
        return None;
    }
    for (field, marker) in unwrapped_fields(src) {
        // the bare marker word, `(library:` of `(library: `
        let word = marker.trim();
        if cl.contains(word) {
            continue;
        }
        let cmp = Regex::new(&format!(
            r#"\.{f}\s*(?:==|!=)\s*"|\.{f}\s*\.\s*(?:starts_with|ends_with|contains|strip_prefix)\(\s*""#,
            f = regex::escape(&field)
        ))
        .ok()?;
        if !cmp.is_match(cl) {
            continue;
        }
        return Some(format!(
            "`.{field}` is compared with a bare value, but this file wraps it (`{word} …)`) and unwraps it elsewhere: a wrapped `{field}` never equals the bare name, so the check misses every wrapper; compare the unwrapped value (or match both)"
        ));
    }
    None
}

// --------------------------------------------------------- systemd-service

/// Whether 0-based line `l` names `systemd-run` as a transient service
/// that runs a caller's command: no `--scope` in its function (a scope
/// runs the command as our own child, in our environment), and a `"--"`
/// there (a probe with a fixed command is no one's command).
fn service_line(src: &Source, l: usize) -> bool {
    let strs = src.lx.strs.get(l).map(String::as_str).unwrap_or("");
    if !strs.split_whitespace().any(|w| w == "systemd-run") {
        return false;
    }
    let fc = span_clean(src, src.fn_of(l));
    !(fc.contains("--scope") || fc.contains("\"-S\"")) && fc.contains("\"--\"")
}

const UNIT_LEFT: &str = "the service is the manager's child, not ours: a timeout or kill of the local systemd-run process leaves the unit running; stop the unit (`systemctl --user stop UNIT`, a `--unit=` name) or give it `-p RuntimeMaxSec=`";

fn systemd_service(src: &Source, l: usize, f: (usize, usize)) -> Option<String> {
    let file = whole(src);
    let stops = UNIT_STOP.is_match(&file);
    let code = line(src, l);
    // the kill itself, in a file that runs a service it never stops
    if !stops
        && (code.contains("kill(") || code.contains(".kill()"))
        && src.lx.strs.iter().any(|s| s.contains("systemd-run"))
        && (0..src.lx.code.len()).any(|k| service_line(src, k))
    {
        return Some(format!(
            "this kill reaches only our own processes, and this file runs a command through `systemd-run` without `--scope`: {UNIT_LEFT}"
        ));
    }
    if !service_line(src, l) {
        return None;
    }
    let fc = span_clean(src, f);
    let mut why = Vec::new();
    if !ENV_FORWARD.is_match(&fc) {
        why.push("the service starts in the service manager's clean environment: the caller's PATH, proxies and other variables are not there (only what `--setenv=K=V` names); forward them (`--setenv=NAME` per variable, from env::vars) or run it as `--scope`");
    }
    if KILLS.is_match(&file) && !stops {
        why.push(UNIT_LEFT);
    }
    if why.is_empty() {
        None
    } else {
        Some(format!(
            "`systemd-run` without `--scope`: {}",
            why.join("; ")
        ))
    }
}

// -------------------------------------------------------------- non-finite

fn non_finite(src: &Source, l: usize, f: (usize, usize)) -> Option<String> {
    let cl = clean(src, l);
    let code = line(src, l);
    if FLOAT_CMP.is_match(code) {
        // a check that turns a value away: the line or the three after it
        let rest = span_clean(src, (l, (l + 3).min(f.1)));
        // bounded on both sides, NaN named: nothing infinite gets through
        let (mut small, mut big) = (false, false);
        for c in BOUND.captures_iter(code) {
            let op = c.get(1).or(c.get(2)).map_or("", |m| m.as_str());
            let lit_first = c.get(2).is_some();
            if op.starts_with('<') != lit_first {
                small = true;
            } else {
                big = true;
            }
        }
        let closed = small && big && code.contains("is_nan()");
        if rest.contains("Err(") && !FINITE.is_match(&rest) && !closed {
            return Some("a float is checked by comparison only: `inf` passes `<=`/`>` checks (and NaN every comparison but `is_nan`), then panics or overflows later (`Duration::from_secs_f64`); check `is_finite()` too".into());
        }
    }
    if let Some(c) = FROM_SECS.captures(cl) {
        let arg = c[1].trim();
        let literal = arg.chars().all(|ch| ch.is_ascii_digit() || ch == '.');
        if !literal && !cl.contains("try_from") && !FINITE.is_match(&whole(src)) {
            return Some(format!(
                "`from_secs_f64({arg})` panics on a negative, NaN, infinite or too large value, and nothing in this file checks it is finite; validate it or use `Duration::try_from_secs_f64`"
            ));
        }
    }
    None
}

// ------------------------------------------------------------- cargo-guess

fn cargo_guess(src: &Source, l: usize, f: (usize, usize)) -> Option<String> {
    let cl = clean(src, l);
    if TARGET_ENV.is_match(cl) && !TARGET_ASKED.is_match(&whole(src)) {
        return Some("Cargo's target directory read from CARGO_TARGET_DIR (or `./target`): it also comes from `--target-dir` and `build.target-dir` in .cargo/config.toml; ask `cargo metadata` (`target_directory`) or pass `--target-dir` yourself".into());
    }
    if DEFAULT_USE.is_match(cl) && !span_clean(src, f).contains("optional") {
        return Some("a dependency entry of `cargo metadata` counted without asking whether it is `optional`: an optional dependency no feature turns on is not built; take the users from the resolved graph (`resolve`) or skip inactive optional entries".into());
    }
    None
}
