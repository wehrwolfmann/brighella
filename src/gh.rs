//! Calling GitHub through `gh`, shared by `notifications` and
//! `codex-review`: a call with a timeout, tried again after a pause when the
//! network drops it (TLS timeouts come and go); REST lists read page by page,
//! and a list that broke off half-way is reported as cut, never as short.
//!
//! [`run_once`] and [`Hand`] are also `upstream-status`'s way of starting a
//! child (stdin, keys in its environment only, keys scrubbed from errors).

use crate::secret::Secret;
use serde_json::Value;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The login of the Codex reviewer on GitHub.
pub const CODEX: &str = "chatgpt-codex-connector[bot]";

pub struct Gh {
    pub prog: String,
    pub timeout: Duration,
    /// The pause before the second try; the third waits twice as long.
    pub retry_delay: Duration,
    pub attempts: u32,
}

/// A list that broke off: what was read before the error, and the error.
#[derive(Debug)]
pub struct Cut {
    pub got: Vec<Value>,
    pub error: String,
}

impl Gh {
    pub fn new(prog: &str) -> Gh {
        Gh {
            prog: prog.to_string(),
            timeout: Duration::from_secs(60),
            retry_delay: Duration::from_secs(3),
            attempts: 3,
        }
    }

    /// `gh ARGS…`; a failed call is tried again after a pause.
    pub fn run(&self, args: &[String]) -> Result<String, String> {
        let mut first = None;
        for i in 0..self.attempts.max(1) {
            if i > 0 {
                std::thread::sleep(self.retry_delay * i);
            }
            match run_once(&self.prog, args, self.timeout, &Hand::default()) {
                Ok(s) => return Ok(s),
                Err(e) => {
                    first.get_or_insert(e);
                }
            }
        }
        Err(first.unwrap_or_default())
    }

    /// `gh api PATH`, as JSON.
    pub fn api(&self, path: &str) -> Result<Value, String> {
        let out = self.run(&["api".to_string(), path.to_string()])?;
        serde_json::from_str(&out).map_err(|e| {
            let head: String = out.chars().take(80).collect();
            format!("gh api {path}: not JSON ({e}): {}", head.replace('\n', " "))
        })
    }

    /// Every page of a REST list (`per_page`, `page`), at most `max_pages`.
    /// A page that fails, or more pages than allowed, is a [`Cut`]: the
    /// caller must not take what it got for the whole list.
    pub fn api_pages(
        &self,
        path: &str,
        per_page: usize,
        max_pages: usize,
    ) -> Result<Vec<Value>, Cut> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut got = Vec::new();
        for page in 1..=max_pages {
            let v = match self.api(&format!("{path}{sep}per_page={per_page}&page={page}")) {
                Ok(v) => v,
                Err(error) => return Err(Cut { got, error }),
            };
            let Some(items) = v.as_array() else {
                let error = format!("gh api {path}: not a list: {}", short(&v.to_string(), 120));
                return Err(Cut { got, error });
            };
            let n = items.len();
            got.extend(items.iter().cloned());
            if n < per_page {
                return Ok(got);
            }
        }
        let error =
            format!("{path}: more than {max_pages} pages of {per_page}; the rest is not read");
        Err(Cut { got, error })
    }

    /// The login `gh` is signed in as.
    pub fn login(&self) -> Result<String, String> {
        let v = self.api("user")?;
        v["login"]
            .as_str()
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .ok_or_else(|| "gh api user: no login in the answer".to_string())
    }
}

/// What a child gets besides its arguments: text on its stdin, variables in
/// its own environment (keys go only these two ways), and the values to
/// scrub from any error that comes back.
#[derive(Default)]
pub struct Hand<'a> {
    pub input: Option<String>,
    pub env: Vec<(&'static str, &'a Secret)>,
    pub hide: Vec<&'a Secret>,
}

/// One call of `prog` with a timeout (killed then), fed and scrubbed as
/// `hand` says; a non-zero exit is an error with its first line.
pub fn run_once(
    prog: &str,
    args: &[String],
    timeout: Duration,
    hand: &Hand,
) -> Result<String, String> {
    let what = || {
        let mut w = prog.to_string();
        for a in args.iter().take(2) {
            w.push(' ');
            w.push_str(a);
        }
        w
    };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(if hand.input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &hand.env {
        cmd.env(k, v.expose());
    }
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", what()))?;
    if let Some(input) = &hand.input {
        let mut si = child.stdin.take().expect("piped stdin");
        let input = input.clone();
        std::thread::spawn(move || {
            use std::io::Write;
            let _ = si.write_all(input.as_bytes());
        });
    }
    let mut so = child.stdout.take().expect("piped stdout");
    let mut se = child.stderr.take().expect("piped stderr");
    let to = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        b
    });
    let te = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                // The readers are left behind: a grandchild may still hold the pipes.
                return Err(format!(
                    "{}: no answer within {} s",
                    what(),
                    timeout.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("{}: {e}", what())),
        }
    };
    let out = String::from_utf8_lossy(&to.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&te.join().unwrap_or_default()).into_owned();
    if !status.success() {
        let msg = err
            .lines()
            .chain(out.lines())
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .chars()
            .take(160)
            .collect::<String>();
        return Err(format!(
            "{}: exit {}: {msg}",
            what(),
            status.code().unwrap_or(-1)
        ));
    }
    Ok(out)
}

// ---------------------------------------------------------------- text

/// At most `n` characters of `t` on one line, `…` when cut.
pub fn short(t: &str, n: usize) -> String {
    let line = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = line.chars().take(n).collect();
    if line.chars().count() > n {
        out.push('…');
    }
    out
}

/// What a comment says, for one line: without HTML comments, quoted lines
/// (`> …`) and markup that only decorates, at most `n` characters.
pub fn gist(body: &str, n: usize) -> String {
    let mut t = String::new();
    let mut rest = body;
    while let Some(i) = rest.find("<!--") {
        t.push_str(&rest[..i]);
        rest = match rest[i..].find("-->") {
            Some(j) => &rest[i + j + 3..],
            None => "",
        };
    }
    t.push_str(rest);
    let kept: Vec<&str> = t
        .lines()
        .filter(|l| !l.trim_start().starts_with('>'))
        .collect();
    let mut s = kept.join(" ");
    for tag in [
        "<sub>",
        "</sub>",
        "<details>",
        "</details>",
        "<summary>",
        "</summary>",
        "**",
    ] {
        s = s.replace(tag, "");
    }
    short(&strip_images(&s), n)
}

/// `![alt](url)` taken out of the text.
pub fn strip_images(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("![") {
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        match after
            .find("](")
            .and_then(|j| after[j..].find(')').map(|k| j + k + 1))
        {
            Some(end) => rest = &after[end..],
            None => {
                out.push_str(after);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// A login of a bot: GitHub's `[bot]` apps and the `-bot`/`-robot` accounts
/// projects run as users (deepin-ci-robot).
pub fn is_bot_login(login: &str) -> bool {
    let l = login.to_ascii_lowercase();
    l.ends_with("[bot]") || l.ends_with("-bot") || l.ends_with("-robot") || l.ends_with("bot]")
}

/// The author of a GitHub object (`user`, else `actor`), and whether it is a bot.
pub fn author(v: &Value) -> (String, bool) {
    let u = if v["user"].is_object() {
        &v["user"]
    } else {
        &v["actor"]
    };
    let login = u["login"].as_str().unwrap_or("").to_string();
    let bot = u["type"].as_str() == Some("Bot") || is_bot_login(&login);
    (login, bot)
}

/// The Codex priority badge of a review comment (`![P2 Badge](…)` → 2).
pub fn codex_priority(body: &str) -> Option<u8> {
    let i = body.find("![P")?;
    let d = body[i + 3..].chars().next()?.to_digit(10)?;
    body[i + 4..].starts_with(" Badge]").then_some(d as u8)
}

/// The first phrase of a Codex comment: its bold title without the badge,
/// else the first sentence of the text.
pub fn codex_title(body: &str) -> String {
    let first = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let t = gist(first, 200);
    if !t.is_empty() {
        return t;
    }
    let all = gist(body, 400);
    let end = all.find(". ").map(|i| i + 1).unwrap_or(all.len());
    short(&all[..end], 200)
}

// ---------------------------------------------------------------- time

/// Now, UTC, as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn now_utc() -> String {
    utc(now_secs())
}

/// Now, in seconds since 1970.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Seconds since 1970 as `YYYY-MM-DDTHH:MM:SSZ` (days to civil date after
/// Howard Hinnant's algorithm).
pub fn utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// A time stamp cut to `YYYY-MM-DDTHH:MM:SS`, so `…:32Z` and `…:32.123Z`
/// compare as the same second (GitHub gives UTC everywhere).
pub fn ts(s: &str) -> &str {
    s.get(..19).unwrap_or(s)
}

/// `--since`: `30m`, `12h`, `3d`, `2w` back from `now`, a UTC stamp
/// (`2026-12-24` or `2026-12-24T10:00:00Z`), or `all` (no limit: `None`).
pub fn parse_since(v: &str, now: u64) -> Result<Option<String>, String> {
    if v == "all" || v == "0" {
        return Ok(None);
    }
    let unit = |c: char| match c {
        'm' => Some(60),
        'h' => Some(3600),
        'd' => Some(86_400),
        'w' => Some(7 * 86_400),
        _ => None,
    };
    if let Some(c) = v.chars().last() {
        if let (Some(mul), Ok(n)) = (unit(c), v[..v.len() - 1].parse::<u64>()) {
            return Ok(Some(utc(now.saturating_sub(n * mul))));
        }
    }
    let b = v.as_bytes();
    if b.len() >= 10 && b[4] == b'-' && b[7] == b'-' && v[..4].chars().all(|c| c.is_ascii_digit()) {
        return Ok(Some(if v.len() == 10 {
            format!("{v}T00:00:00Z")
        } else {
            v.to_string()
        }));
    }
    Err(format!(
        "--since {v}: not 30m / 12h / 3d / 2w, a date or `all`"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn since_reads_spans_dates_and_all() {
        let now = 1_766_628_000; // 2025-12-25T02:00:00Z
        assert_eq!(
            parse_since("12h", now).unwrap().unwrap(),
            "2025-12-24T14:00:00Z"
        );
        assert_eq!(
            parse_since("2d", now).unwrap().unwrap(),
            "2025-12-23T02:00:00Z"
        );
        assert_eq!(
            parse_since("2026-12-01", now).unwrap().unwrap(),
            "2026-12-01T00:00:00Z"
        );
        assert_eq!(parse_since("all", now).unwrap(), None);
        assert!(parse_since("soon", now).is_err());
    }

    #[test]
    fn codex_badges_and_titles() {
        let b = "**<sub><sub>![P2 Badge](https://img.shields.io/badge/P2-yellow?style=flat)</sub></sub>  Treat a bare filename as a direct path**\n\nWhen a jar is…";
        assert_eq!(codex_priority(b), Some(2));
        assert_eq!(codex_title(b), "Treat a bare filename as a direct path");
        assert_eq!(codex_priority("no badge"), None);
    }

    #[test]
    fn gist_drops_comments_and_quotes() {
        let b = "<!-- hidden -->\n> quoted\nThanks, **looks** fine";
        assert_eq!(gist(b, 150), "Thanks, looks fine");
    }
}
