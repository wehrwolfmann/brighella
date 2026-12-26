//! Numbers from live data in scenarios.
//!
//! A scenario written on the owner's machine easily expects a number that
//! is true only there: "Startup movies available: 9" holds while the
//! account owns two clips of the Points Shop besides the seven built in. A
//! third clip bought, and the scenario goes red with nothing broken; on
//! another machine it never meant anything. Three tools against that:
//!
//! * `scenario-lint` ([`main`]) finds such numbers in the expected texts of
//!   the steps (`contains`, `name`, `words`; not of `gone` steps) — "…: 9", "9 items",
//!   "Found 12", "(3)", "3 of 7" — unless the step says where the number
//!   comes from: `number_source = "fixed"` (a constant of the program) or
//!   `count_from = { … }`. Years, versions, sizes, times and numbers with a
//!   unit (`2026`, `0.1.5`, `1920×1080`, `12:30`, `30 s`, `50%`) are not
//!   counts and are left alone ([`count_like`]).
//!   The same command reports the scenarios that do not parse and the
//!   lookups that should be in sight ([`crate::in_sight::lint`]).
//! * `count_from = { file = "…", lines = "…", pattern = "…", plus = 7 }`
//!   ([`CountFrom`]): the expected number is computed before the step from
//!   the source the window reads itself — the matches of a regular
//!   expression in a file (or the first number a command prints) plus a
//!   constant part — and put in place of `{count}` in the step's texts.
//! * `do = "log_limit"` ([`over_limit`]): a number in the lines of a stand
//!   log above a limit — "downloaded … in 41.3 s" over 30 — is a warning
//!   (yellow, the run still passes) or, with `level = "fail"`, a failure.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Deserialize;

/// What a step's texts hold where the computed number goes.
pub const COUNT_PLACEHOLDER: &str = "{count}";

/// How long the command of `count_from = { command = […] }` may run.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// The most output a `count_from.command` may print: beyond it the count is
/// an error, not a count of a cut text (and the robot's memory is safe).
pub const COMMAND_OUTPUT_LIMIT: usize = 16 << 20;

/// `count_from = { … }` of a step as written.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawCountFrom {
    /// The file to count in: `~/…` (the HOME of the robot: the live data a
    /// stand shares) or an absolute path; a `*` in any part matches any run
    /// of characters (`~/.local/share/Steam/userdata/*/config/x.vdf`), the
    /// counts of every file it matches are added up.
    #[serde(default)]
    pub file: Option<String>,
    /// Files to count: `~/…` or absolute, `*` in any part; the number of
    /// files it matches (their names filtered by `pattern`, if given). None
    /// matching is a count of 0, not an error.
    #[serde(default)]
    pub files: Option<String>,
    /// A command (no shell: the program and its arguments) whose output is
    /// counted.
    #[serde(default)]
    pub command: Option<Vec<String>>,
    /// Only the lines matching this regular expression are counted in.
    #[serde(default)]
    pub lines: Option<String>,
    /// The regular expression whose matches are counted (in each line).
    /// Required for `file`; without it the first whole number of the
    /// command's output is the count.
    #[serde(default)]
    pub pattern: Option<String>,
    /// The constant part added to the count (what the program brings itself).
    #[serde(default)]
    pub plus: i64,
}

/// Where the number of a step comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CountSource {
    /// A file, `~/…` or absolute, `*` allowed in any part.
    File(String),
    /// The files a path with `*` matches, counted themselves.
    Files(String),
    /// A program and its arguments.
    Command(Vec<String>),
}

/// The expected number of a step, computed before it runs (`count_from`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountFrom {
    pub source: CountSource,
    /// Only the lines this regular expression matches are counted in.
    pub lines: Option<String>,
    /// What is counted; `None` — the first whole number of the text.
    pub pattern: Option<String>,
    /// Added to the count.
    pub plus: i64,
}

fn regex_of(what: &str, s: &str) -> Result<Regex, String> {
    if s.is_empty() {
        return Err(format!("{what} is empty"));
    }
    Regex::new(s).map_err(|e| format!("{what} = {s:?}: {e}"))
}

impl RawCountFrom {
    /// Checks the written form; `n` is the step number for the messages.
    pub fn check(&self, n: usize) -> Result<CountFrom, String> {
        let bad = |m: String| format!("step {n} (count_from): {m}");
        let plain = |key: &str, f: &str| {
            let ok = (f.starts_with("~/") || f.starts_with('/'))
                && !f.split('/').any(|p| p == "..")
                && !f.ends_with('/');
            if ok {
                Ok(())
            } else {
                Err(bad(format!(
                    "{key} = {f:?}: a path under ~/ or an absolute path, without .."
                )))
            }
        };
        let source = match (&self.file, &self.files, &self.command) {
            (Some(f), None, None) => {
                plain("file", f)?;
                if self.pattern.is_none() {
                    return Err(bad("file needs pattern (what to count in it)".into()));
                }
                CountSource::File(f.clone())
            }
            (None, Some(f), None) => {
                plain("files", f)?;
                if self.lines.is_some() {
                    return Err(bad(
                        "files counts files; lines is for file and command".into()
                    ));
                }
                CountSource::Files(f.clone())
            }
            (None, None, Some(c)) => {
                if c.first().is_none_or(|p| p.trim().is_empty()) {
                    return Err(bad("command = [] needs the program first".into()));
                }
                CountSource::Command(c.clone())
            }
            _ => return Err(bad("give file, files or command (one of them)".into())),
        };
        if let Some(l) = &self.lines {
            regex_of("lines", l).map_err(bad)?;
        }
        if let Some(p) = &self.pattern {
            regex_of("pattern", p).map_err(bad)?;
        }
        Ok(CountFrom {
            source,
            lines: self.lines.clone(),
            pattern: self.pattern.clone(),
            plus: self.plus,
        })
    }
}

/// The count in `text`: the matches of `pattern` in every line (only the
/// lines `lines` matches, if given); without `pattern`, the first whole
/// number of those lines. `None` — no number there.
pub fn count_text(text: &str, lines: Option<&Regex>, pattern: Option<&Regex>) -> Option<i64> {
    let picked = text.lines().filter(|l| lines.is_none_or(|r| r.is_match(l)));
    match pattern {
        Some(p) => Some(picked.map(|l| p.find_iter(l).count() as i64).sum()),
        None => {
            let first = Regex::new(r"-?\d+").expect("a fixed expression");
            picked
                .filter_map(|l| first.find(l))
                .find_map(|m| m.as_str().parse().ok())
        }
    }
}

/// The files `pattern` names: `~/` is `home`; a part with `*` matches the
/// entries of its folder by [`crate::scenario::name_matches`]. Sorted.
pub fn glob_paths(pattern: &str, home: &str) -> Vec<PathBuf> {
    let full = match pattern.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", home.trim_end_matches('/')),
        None => pattern.to_string(),
    };
    let mut found = vec![PathBuf::from("/")];
    for part in full.split('/').filter(|p| !p.is_empty()) {
        let mut next = Vec::new();
        for dir in &found {
            if part.contains('*') {
                let Ok(rd) = std::fs::read_dir(dir) else {
                    continue;
                };
                for e in rd.flatten() {
                    // pre-review: allow name-collision — joined to its own folder below: a whole path
                    let name = e.file_name().to_string_lossy().into_owned();
                    if crate::scenario::name_matches(part, &name) {
                        next.push(dir.join(name));
                    }
                }
            } else {
                next.push(dir.join(part));
            }
        }
        found = next;
    }
    found.retain(|p| p.is_file());
    found.sort();
    found
}

/// Runs `argv` without a shell, at most [`COMMAND_TIMEOUT`]; its output.
fn command_output(argv: &[String]) -> Result<String, String> {
    command_output_within(argv, COMMAND_TIMEOUT, COMMAND_OUTPUT_LIMIT)
}

/// [`command_output`] with its own time limit. The output is read while
/// the command runs: a pipe holds some 64 KiB, and a command that prints
/// more would block on its write until the time ran out. More than `limit`
/// bytes is an error.
fn command_output_within(
    argv: &[String],
    timeout: Duration,
    limit: usize,
) -> Result<String, String> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{}: {e}", argv[0]))?;
    let (tx, rx) = std::sync::mpsc::channel::<Option<Vec<u8>>>();
    if let Some(so) = child.stdout.take() {
        std::thread::spawn(move || {
            // One byte over the limit tells that there is more.
            let mut bytes = Vec::new();
            let _ = so.take(limit as u64 + 1).read_to_end(&mut bytes);
            let _ = tx.send((bytes.len() <= limit).then_some(bytes));
        });
    } else {
        let _ = tx.send(Some(Vec::new()));
    }
    let start = Instant::now();
    let too_long = |argv: &[String]| {
        format!(
            "{}: still running after {} s",
            argv[0],
            timeout.as_secs_f32()
        )
    };
    let too_much = |argv: &[String]| format!("{}: printed more than {limit} bytes", argv[0]);
    let mut got: Option<Vec<u8>> = None;
    let status = loop {
        if got.is_none() {
            match rx.try_recv() {
                Ok(Some(b)) => got = Some(b),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(too_much(argv));
                }
                Err(_) => {}
            }
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(too_long(argv));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("{}: {e}", argv[0])),
        }
    };
    if !status.success() {
        return Err(format!("{}: exited with {status}", argv[0]));
    }
    // A child the command left behind may hold the pipe open: the output
    // ends with it, within the same time limit.
    let bytes = match got {
        Some(b) => b,
        None => rx
            .recv_timeout(timeout.saturating_sub(start.elapsed()))
            .map_err(|_| too_long(argv))?
            .ok_or_else(|| too_much(argv))?,
    };
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

impl CountFrom {
    /// The expected number and how it was found (for the report). `home`
    /// is what `~/` of a file means.
    pub fn count(&self, home: &str) -> Result<(i64, String), String> {
        let lines = self
            .lines
            .as_deref()
            .map(|l| regex_of("lines", l))
            .transpose()?;
        let pattern = self
            .pattern
            .as_deref()
            .map(|p| regex_of("pattern", p))
            .transpose()?;
        let (found, what) = match &self.source {
            CountSource::File(f) => {
                let paths = glob_paths(f, home);
                if paths.is_empty() {
                    return Err(format!("count_from: no file matches {f}"));
                }
                let mut sum = 0;
                for p in &paths {
                    let text = String::from_utf8_lossy(
                        &std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?,
                    )
                    .into_owned();
                    sum += count_text(&text, lines.as_ref(), pattern.as_ref()).unwrap_or(0);
                }
                let names = paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                let what = format!(
                    "{sum} match(es) of {:?} in {names}",
                    self.pattern.as_deref().unwrap_or_default()
                );
                (sum, what)
            }
            CountSource::Files(f) => {
                let n = glob_paths(f, home)
                    .iter()
                    .filter(|p| {
                        let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                        pattern
                            .as_ref()
                            .is_none_or(|r| name.is_some_and(|n| r.is_match(&n)))
                    })
                    .count() as i64;
                let what = match &self.pattern {
                    Some(p) => format!("{n} file(s) {f} named like {p:?}"),
                    None => format!("{n} file(s) {f}"),
                };
                (n, what)
            }
            CountSource::Command(argv) => {
                let out = command_output(argv)?;
                let n = count_text(&out, lines.as_ref(), pattern.as_ref())
                    .ok_or_else(|| format!("count_from: {} printed no number", argv.join(" ")))?;
                let what = match &self.pattern {
                    Some(p) => format!("{n} match(es) of {p:?} from {}", argv.join(" ")),
                    None => format!("{n} from {}", argv.join(" ")),
                };
                (n, what)
            }
        };
        let how = if self.plus == 0 {
            what
        } else {
            format!("{} + {what}", self.plus)
        };
        Ok((found + self.plus, how))
    }
}

/// `count_from` as written: one source, or a list of them added up
/// (`count_from = [{ files = … }, { file = …, pattern = … }]`).
#[derive(Debug)]
pub enum RawCountSpec {
    One(RawCountFrom),
    Many(Vec<RawCountFrom>),
}

impl<'de> Deserialize<'de> for RawCountSpec {
    // By hand, not `untagged`: a wrong field keeps its own message
    // ("unknown field `extra`") instead of "did not match any variant".
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        match toml::Value::deserialize(d)? {
            toml::Value::Array(a) => a
                .into_iter()
                .map(|v| v.try_into().map_err(D::Error::custom))
                .collect::<Result<Vec<_>, _>>()
                .map(RawCountSpec::Many),
            v @ toml::Value::Table(_) => v
                .try_into()
                .map(RawCountSpec::One)
                .map_err(D::Error::custom),
            _ => Err(D::Error::custom(
                "count_from: a table { … } or a list of them",
            )),
        }
    }
}

impl RawCountSpec {
    /// Checks every source; `n` is the step number for the messages.
    pub fn check(&self, n: usize) -> Result<Vec<CountFrom>, String> {
        match self {
            RawCountSpec::One(r) => Ok(vec![r.check(n)?]),
            RawCountSpec::Many(v) if v.is_empty() => {
                Err(format!("step {n} (count_from): an empty list"))
            }
            RawCountSpec::Many(v) => v.iter().map(|r| r.check(n)).collect(),
        }
    }
}

/// The expected number of a step: the sum of its sources, and how it was
/// found (`{count} = 9 = 7 file(s) … + 2 match(es) of … in …`). `home` is
/// what `~/` means.
pub fn count_all(sources: &[CountFrom], home: &str) -> Result<(i64, String), String> {
    let mut total = 0;
    let mut parts = Vec::new();
    for s in sources {
        let (k, how) = s.count(home)?;
        total += k;
        parts.push(how);
    }
    Ok((
        total,
        format!("{{count}} = {total} = {}", parts.join(" + ")),
    ))
}

/// `s` with every `{count}` replaced by `n`.
pub fn fill(s: &str, n: i64) -> String {
    s.replace(COUNT_PLACEHOLDER, &n.to_string())
}

/// One line of a log whose number is above the limit of a `log_limit` step.
#[derive(Clone, Debug, PartialEq)]
pub struct OverLimit {
    /// The line without its time and process prefix.
    pub line: String,
    pub value: f64,
}

/// Checks the `pattern` of a `log_limit` step: a regular expression with a
/// group that captures the number.
pub fn limit_pattern(s: &str) -> Result<Regex, String> {
    let r = regex_of("pattern", s)?;
    if r.captures_len() < 2 {
        return Err(format!(
            "pattern = {s:?} needs a group around the number: (\\d+(?:\\.\\d+)?)"
        ));
    }
    Ok(r)
}

/// The lines of `text` where the number the first group of `pattern`
/// captures is above `max` (a decimal comma is read as a point).
pub fn over_limit(text: &str, pattern: &Regex, max: f64) -> Vec<OverLimit> {
    let mut v = Vec::new();
    for line in text.lines() {
        for c in pattern.captures_iter(line) {
            let Some(g) = c.get(1) else { continue };
            let Ok(value) = g.as_str().trim().replace(',', ".").parse::<f64>() else {
                continue;
            };
            if value > max {
                v.push(OverLimit {
                    line: crate::window_log::strip_prefix(line).to_string(),
                    value,
                });
            }
        }
    }
    v
}

// ---------------------------------------------------------------------------
// The lint: numbers in expected texts that look like counts of live data.

/// Words after a number that make it a measure, not a count (lowercase).
const UNITS: &[&str] = &[
    "px",
    "pt",
    "em",
    "dp",
    "dpi",
    "s",
    "sec",
    "secs",
    "second",
    "seconds",
    "ms",
    "min",
    "mins",
    "minute",
    "minutes",
    "h",
    "hr",
    "hrs",
    "hour",
    "hours",
    "day",
    "days",
    "week",
    "weeks",
    "month",
    "months",
    "year",
    "years",
    "b",
    "kb",
    "mb",
    "gb",
    "tb",
    "kib",
    "mib",
    "gib",
    "tib",
    "byte",
    "bytes",
    "bit",
    "bits",
    "kbps",
    "mbps",
    "fps",
    "hz",
    "khz",
    "mhz",
    "ghz",
    "k",
    "m",
    "x",
    "с",
    "сек",
    "мин",
    "ч",
    "мс",
    "кб",
    "мб",
    "гб",
    "тб",
    "байт",
    "бит",
    "кбайт",
    "мбайт",
    "гбайт",
    "пикс",
    "секунд",
    "секунды",
    "секунда",
    "минут",
    "минуты",
    "минута",
    "час",
    "часа",
    "часов",
    "день",
    "дня",
    "дней",
    "год",
    "года",
    "лет",
    "гц",
];

/// Words ending in `s` that are not English plurals.
const NOT_PLURAL: &[&str] = &[
    "is", "was", "has", "its", "this", "plus", "bus", "yes", "us", "as", "his", "less", "unless",
    "thus", "always", "versus", "status", "class", "process", "access", "address", "progress",
    "success", "press", "across", "ps", "os", "does", "goes",
];

/// Stems of Russian words that count things ("9 роликов", "3 файла").
const RU_COUNT_STEMS: &[&str] = &[
    "ролик",
    "файл",
    "элемент",
    "запис",
    "обо",
    "тем",
    "игр",
    "пакет",
    "обновлен",
    "карточ",
    "картин",
    "изображен",
    "видео",
    "окн",
    "результат",
    "приложен",
    "расширен",
    "виджет",
    "шрифт",
    "значк",
    "папк",
    "ошиб",
    "предупрежден",
    "совпаден",
    "штук",
    "пункт",
    "строк",
    "клип",
    "трек",
    "песен",
    "песн",
    "устройств",
    "монитор",
    "экран",
    "стол",
    "пользовател",
];

/// Words before a number that make it a count ("Found 12", "Всего 9").
const COUNT_WORDS: &[&str] = &[
    "found",
    "total",
    "count",
    "showing",
    "shown",
    "selected",
    "installed",
    "available",
    "items",
    "results",
    "найдено",
    "найден",
    "найдены",
    "всего",
    "итого",
    "выбрано",
    "установлено",
    "доступно",
    "показано",
];

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The word that starts `s` (letters only) and its length in bytes.
fn first_word(s: &str) -> &str {
    let end = s
        .char_indices()
        .find(|(_, c)| !c.is_alphabetic())
        .map_or(s.len(), |(i, _)| i);
    &s[..end]
}

/// The word that ends `s` (letters only).
fn last_word(s: &str) -> &str {
    let start = s
        .char_indices()
        .rev()
        .find(|(_, c)| !c.is_alphabetic())
        .map_or(0, |(i, c)| i + c.len_utf8());
    &s[start..]
}

fn counts_things(word: &str) -> bool {
    let w = word.to_lowercase();
    if w.chars().count() < 3 || UNITS.contains(&w.as_str()) {
        return false;
    }
    if w.is_ascii() {
        return w.ends_with('s') && !NOT_PLURAL.contains(&w.as_str());
    }
    RU_COUNT_STEMS.iter().any(|s| w.starts_with(s))
}

/// Why the number `s[i..j]` is no count, if it is none: part of a word, a
/// version or decimal, a time, a date, a size, a year, a measure.
fn not_a_count(s: &str, i: usize, j: usize) -> bool {
    let num = &s[i..j];
    let before = s[..i].chars().next_back();
    let before2 = s[..i].chars().rev().nth(1);
    let after = s[j..].chars().next();
    let after2 = s[j..].chars().nth(1);
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    // Part of a word or a name: mp3, Qt6, x86_64, H264, v2.
    if before.is_some_and(is_word_char) || after.is_some_and(is_word_char) {
        return true;
    }
    // A version, a decimal, a time, a date, a ratio, a size: 0.1.5, 2,5,
    // 12:30, 2026-12-26, 3/4, 1920×1080.
    let joiners = ['.', ',', ':', '-', '/', '×', '*'];
    if before.is_some_and(|c| joiners.contains(&c)) && digit(before2) {
        return true;
    }
    if after.is_some_and(|c| joiners.contains(&c)) && digit(after2) {
        return true;
    }
    if before == Some('×') || after == Some('×') || before == Some('#') {
        return true;
    }
    // A size written with spaces: 5120 × 2880, 640 x 480.
    let spaced = |side: &str| {
        let mut cs = side.chars().skip_while(|c| *c == ' ');
        matches!(cs.next(), Some('×' | 'x' | 'X')) && {
            let mut rest = cs.skip_while(|c| *c == ' ');
            rest.next().is_some_and(|c| c.is_ascii_digit())
        }
    };
    let left_rev: String = s[..i].chars().rev().collect();
    if spaced(&s[j..]) || spaced(&left_rev) {
        return true;
    }
    // A number with a leading zero is a code, not a count: patch 0023.
    if num.len() > 1 && num.starts_with('0') {
        return true;
    }
    // A year.
    if num.len() == 4 && (num.starts_with("19") || num.starts_with("20")) {
        return true;
    }
    // A measure: 50%, 30°, 30 s, 2 GB.
    if matches!(after, Some('%' | '°' | '‰' | '″' | '′')) {
        return true;
    }
    let rest = s[j..].trim_start_matches([' ', '\u{a0}']);
    let unit = first_word(rest).to_lowercase();
    !unit.is_empty() && UNITS.contains(&unit.as_str())
}

/// The number in `s` that looks like a count of live data, with why it
/// looks so; `None` — no such number. A count is a number after a colon
/// ("available: 9"), after a counting word ("Found 12", "Всего 9"), in
/// brackets ("Downloads (3)"), before a plural ("9 items", "9 роликов"),
/// in "3 of 7" / "3 из 7", or a whole text that is only a number. Not
/// counts: numbers in words (mp3), versions and decimals (0.1.5, 2.5),
/// times and dates (12:30, 2026-12-26), sizes (1920×1080, 2x), years
/// (1999, 2026) and measures (30 s, 2 GB, 50%).
pub fn count_like(s: &str) -> Option<(String, &'static str)> {
    if s.trim().chars().all(|c| c.is_ascii_digit()) && !s.trim().is_empty() {
        // The same exceptions as a number inside a text: a year, a code with
        // a leading zero (007, 0023).
        let t = s.trim();
        return (!not_a_count(t, 0, t.len()))
            .then(|| (t.to_string(), "the whole text is a number"));
    }
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        let (start, end) = (i, j);
        i = j;
        if not_a_count(s, start, end) {
            continue;
        }
        let num = s[start..end].to_string();
        let left = s[..start].trim_end_matches([' ', '\u{a0}']);
        let right = s[end..].trim_start_matches([' ', '\u{a0}']);
        if left.ends_with(':') || left.ends_with('：') {
            let colon = left.len() - left.chars().next_back().map_or(0, char::len_utf8);
            if !left[..colon].ends_with(|c: char| c.is_ascii_digit()) {
                return Some((num, "a number after a colon"));
            }
        }
        if left.ends_with('(') && right.starts_with(')') {
            return Some((num, "a number in brackets"));
        }
        let lw = last_word(left).to_lowercase();
        if !lw.is_empty() && left.ends_with(last_word(left)) && COUNT_WORDS.contains(&lw.as_str()) {
            return Some((num, "a number after a counting word"));
        }
        let rw = first_word(right);
        if (rw.eq_ignore_ascii_case("of") || rw == "из")
            && right[rw.len()..]
                .trim_start()
                .starts_with(|c: char| c.is_ascii_digit())
        {
            return Some((num, "a number in \"N of M\""));
        }
        if counts_things(rw) {
            return Some((num, "a number before a plural"));
        }
    }
    None
}

/// One number of a scenario that looks like live data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// The line of the scenario file it is on (1-based).
    pub line: usize,
    /// The step number (1-based) and its `do`.
    pub step: usize,
    pub kind: String,
    /// The field it is in: `contains`, `name` or `words`.
    pub field: &'static str,
    /// The whole text and the number in it.
    pub text: String,
    pub number: String,
    /// Why it looks like a count ([`count_like`]).
    pub why: &'static str,
}

/// The fields of a step whose texts are what the screen must show. Not
/// `label`: a title of the report, it never decides a step (a number there
/// that repeats one of these is found here anyway).
const EXPECTED_FIELDS: &[&str] = &["contains", "name", "words"];

fn strings_of(v: &toml::Value) -> Vec<String> {
    match v {
        toml::Value::String(s) => vec![s.clone()],
        toml::Value::Array(a) => a
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// The numbers from live data in a scenario's TOML text: in the expected
/// texts of each `[[step]]` without `number_source = "fixed"` or
/// `count_from`. Each text once per step (a label repeating its `contains`
/// is one finding).
pub fn live_numbers(text: &str) -> Result<Vec<Finding>, String> {
    let doc: toml::Value = toml::from_str(text).map_err(|e| e.to_string())?;
    let steps = doc
        .get("step")
        .and_then(|s| s.as_array())
        .cloned()
        .unwrap_or_default();
    // Where each [[step]] starts, for the line numbers.
    let starts: Vec<usize> = text
        .lines()
        .enumerate()
        .filter(|(_, l)| l.trim_start().starts_with("[[step]]"))
        .map(|(i, _)| i)
        .collect();
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    for (k, step) in steps.iter().enumerate() {
        // A `gone` step says what must NOT be there ("Animated (0)"): a
        // number in it cannot turn the run red with nothing broken.
        if step.get("gone").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        if step.get("count_from").is_some()
            || step.get("number_source").and_then(|v| v.as_str()) == Some("fixed")
        {
            continue;
        }
        let kind = step
            .get("do")
            .and_then(|v| v.as_str())
            .unwrap_or("?")
            .to_string();
        let mut seen: Vec<String> = Vec::new();
        for field in EXPECTED_FIELDS {
            let Some(v) = step.get(*field) else { continue };
            for s in strings_of(v) {
                if seen.contains(&s) {
                    continue;
                }
                let Some((number, why)) = count_like(&s) else {
                    continue;
                };
                seen.push(s.clone());
                let from = starts.get(k).copied().unwrap_or(0);
                let until = starts.get(k + 1).copied().unwrap_or(lines.len());
                let line = (from..until)
                    .find(|&i| {
                        let l = lines[i].trim_start();
                        l.starts_with(field) && l.contains(&number)
                    })
                    .unwrap_or(from);
                found.push(Finding {
                    line: line + 1,
                    step: k + 1,
                    kind: kind.clone(),
                    field,
                    text: s,
                    number,
                    why,
                });
            }
        }
    }
    Ok(found)
}

/// The scenario files under `p`: the file itself, or the `*.toml` of the
/// folder and of its folders one level down (as `--all` takes them).
fn scenario_files(p: &Path) -> Result<Vec<PathBuf>, String> {
    if p.is_file() {
        return Ok(vec![p.to_path_buf()]);
    }
    let mut v = Vec::new();
    let rd = std::fs::read_dir(p).map_err(|e| format!("{}: {e}", p.display()))?;
    for e in rd.flatten() {
        let path = e.path();
        if path.is_dir()
            && !e.file_name().to_string_lossy().starts_with('.')
            && path.file_name().is_some_and(|n| n != "golden")
        {
            if let Ok(sub) = std::fs::read_dir(&path) {
                v.extend(
                    sub.flatten()
                        .map(|f| f.path())
                        .filter(|f| f.is_file() && f.extension().is_some_and(|x| x == "toml")),
                );
            }
        } else if path.is_file() && path.extension().is_some_and(|x| x == "toml") {
            v.push(path);
        }
    }
    v.sort();
    Ok(v)
}

const USAGE: &str = "usage: scenario-lint [--json] [--strict] [FILE_OR_DIR…]
  The numbers in the expected texts of scenario steps that look like counts
  of live data (\"…: 9\", \"9 items\", \"Found 12\"). Mark a constant one
  number_source = \"fixed\", compute a live one with count_from = { … }.
  Also the scenarios that do not parse (errors) and the tree lookups right
  after a press that folds or switches the page that should be in sight
  (visible = true; see \"In sight\" in docs/robot.md).
  Default folder: tools/robot-scenarios of the tree you are in.
  Exit: 0 — checked (findings are warnings); 1 — a scenario does not parse;
  3 — findings with --strict; 2 — bad arguments or a file that does not
  read as TOML.";

/// `scenario-lint`: see the module documentation and `docs/robot.md`.
pub fn main(args: &[String]) -> i32 {
    let (mut json, mut strict, mut paths) = (false, false, Vec::new());
    for a in args {
        match a.as_str() {
            "--json" => json = true,
            "--strict" => strict = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            o if o.starts_with('-') => {
                eprintln!("scenario-lint: unknown option {o}\n{USAGE}");
                return 2;
            }
            p => paths.push(PathBuf::from(p)),
        }
    }
    if paths.is_empty() {
        match std::env::current_dir()
            .ok()
            .and_then(|d| crate::scenario::scenario_dir_from(&d))
        {
            Some(d) => paths.push(d),
            None => {
                eprintln!("scenario-lint: tools/robot-scenarios not found, give a folder\n{USAGE}");
                return 2;
            }
        }
    }
    let mut files = Vec::new();
    for p in &paths {
        match scenario_files(p) {
            Ok(v) => files.extend(v),
            Err(e) => {
                eprintln!("scenario-lint: {e}");
                return 2;
            }
        }
    }
    let (mut all, mut broken) = (Vec::new(), 0usize);
    // The other two looks of the lint: scenarios that do not parse, and
    // tree lookups that should be in sight (`crate::in_sight::lint`).
    let (mut errors, mut sight) = (Vec::new(), Vec::new());
    for f in &files {
        let text = match std::fs::read_to_string(f) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("scenario-lint: {}: {e}", f.display());
                broken += 1;
                continue;
            }
        };
        match live_numbers(&text) {
            Ok(v) => all.extend(v.into_iter().map(|x| (f.clone(), x))),
            Err(e) => {
                eprintln!("scenario-lint: {}: not TOML: {e}", f.display());
                broken += 1;
                continue;
            }
        }
        match crate::scenario::parse(&text) {
            Ok(s) => sight.extend(
                crate::in_sight::lint(&s)
                    .into_iter()
                    .map(|w| (f.clone(), w)),
            ),
            Err(e) => errors.push((f.clone(), e)),
        }
    }
    let with = {
        let mut v: Vec<&PathBuf> = all.iter().map(|(f, _)| f).collect();
        v.dedup();
        v.len()
    };
    if json {
        let list: Vec<serde_json::Value> = all
            .iter()
            .map(|(f, x)| {
                serde_json::json!({
                    "file": f.display().to_string(),
                    "line": x.line,
                    "step": x.step,
                    "do": x.kind,
                    "field": x.field,
                    "text": x.text,
                    "number": x.number,
                    "why": x.why,
                })
            })
            .collect();
        let doc = serde_json::json!({
            "scenarios": files.len(),
            "unreadable": broken,
            "live_numbers": list,
            "errors": errors
                .iter()
                .map(|(f, e)| serde_json::json!({"file": f.display().to_string(), "error": e}))
                .collect::<Vec<_>>(),
            "in_sight": sight
                .iter()
                .map(|(f, w)| serde_json::json!({"file": f.display().to_string(), "warning": w}))
                .collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
    } else {
        for (f, e) in &errors {
            println!("{}: error: {e}", f.display());
        }
        for (f, w) in &sight {
            println!("{}: warning: {w}", f.display());
        }
        for (f, x) in &all {
            println!(
                "{}:{}: step {} ({}) {} {:?}: {} — {}: a number from live data? Check it against its source (count_from = {{ … }}, {{count}} in the text) or mark the step number_source = \"fixed\"",
                f.display(),
                x.line,
                x.step,
                x.kind,
                x.field,
                x.text,
                x.number,
                x.why
            );
        }
        println!(
            "scenario-lint: {} number(s) that may come from live data, in {with} of {} scenario(s){}",
            all.len(),
            files.len(),
            if broken > 0 {
                format!("; {broken} unreadable")
            } else {
                String::new()
            }
        );
        println!(
            "scenario-lint: {} error(s), {} lookup(s) that should be in sight",
            errors.len(),
            sight.len()
        );
    }
    if broken > 0 {
        2
    } else if !errors.is_empty() {
        1
    } else if strict && !(all.is_empty() && sight.is_empty()) {
        3
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(s: &str) -> Option<String> {
        count_like(s).map(|(n, _)| n)
    }

    #[test]
    fn counts_of_live_data_are_caught() {
        // A whole text that is a code with a leading zero is no count either.
        assert_eq!(hit("007"), None);
        assert_eq!(hit(" 0023 "), None);
        assert_eq!(hit("0").as_deref(), Some("0"));
        assert_eq!(hit("42").as_deref(), Some("42"));
        assert_eq!(hit("Startup movies available: 9").as_deref(), Some("9"));
        assert_eq!(hit("9 items").as_deref(), Some("9"));
        assert_eq!(hit("Found 12").as_deref(), Some("12"));
        assert_eq!(hit("found: 12 wallpapers").as_deref(), Some("12"));
        assert_eq!(hit("Downloads (3)").as_deref(), Some("3"));
        assert_eq!(hit("3 of 7 installed").as_deref(), Some("3"));
        assert_eq!(hit("Найдено 9").as_deref(), Some("9"));
        assert_eq!(hit("9 роликов").as_deref(), Some("9"));
        assert_eq!(hit("3 из 7").as_deref(), Some("3"));
        assert_eq!(hit("Доступно роликов: 9").as_deref(), Some("9"));
        assert_eq!(hit("42").as_deref(), Some("42"));
        assert_eq!(hit("Всего: 0").as_deref(), Some("0"));
    }

    #[test]
    fn years_versions_sizes_times_and_measures_are_not_counts() {
        for s in [
            "© 2026 Rexon",
            "Heroes Lore 2 (2006)",
            "Rexon 0.1.5",
            "Version: 0.1.5",
            "Cinnamon 6.8",
            "Resolution: 1920×1080",
            "Window 640x480",
            "Scale: 2x",
            "12:30",
            "Aspect 16:9",
            "Updated 2026-12-26",
            "Timeout: 30 s",
            "Size: 2 GB",
            "Volume: 50%",
            "Year: 2026",
            "mp3 files",
            "Qt6 theme",
            "x86_64",
            "Windows 11 theme",
            "Fallout 76 is here",
            "Issue #42",
            "Через 5 минут",
            "2026",
            "Speed: 2.5 MB/s",
            "Step 3",
            "Крупный просмотр: 5120 × 2880",
            "640 x 480",
            "Remove (patch 0023 names its icon)",
        ] {
            assert_eq!(hit(s), None, "{s:?} is no count");
        }
    }

    #[test]
    fn lint_finds_live_numbers_and_respects_marks() {
        let text = r#"name = "x"

[[step]]
do = "open"
section = "Steam"

[[step]]
do = "wait"
label = "Startup movies available: 9"
contains = "Startup movies available: 9"

[[step]]
do = "assert"
name = ["Found 3 themes", "Rexon 0.1.5"]
number_source = "fixed"

[[step]]
do = "wait"
contains = "Startup movies available: {count}"
count_from = { file = "~/x", pattern = "y", plus = 7 }

[[step]]
do = "assert"
words = ["12 wallpapers"]

[[step]]
do = "assert"
label = "Found 3 themes"
name = "Themes"

[[step]]
do = "assert"
name = "Animated (0)"
gone = true
"#;
        let f = live_numbers(text).unwrap();
        assert_eq!(f.len(), 2, "{f:?}");
        assert_eq!(
            (f[0].step, f[0].field, f[0].line, f[0].number.as_str()),
            (2, "contains", 10, "9")
        );
        assert_eq!(f[0].kind, "wait");
        assert_eq!((f[1].step, f[1].field, f[1].line), (5, "words", 24));
        assert!(live_numbers("name = ").is_err());
    }

    #[test]
    fn count_from_is_checked_as_written() {
        let ok = RawCountFrom {
            file: Some("~/a/*/b.vdf".into()),
            pattern: Some("x".into()),
            plus: 7,
            ..Default::default()
        };
        assert_eq!(ok.check(2).unwrap().plus, 7);
        let mut bad = RawCountFrom {
            file: Some("rel/b".into()),
            pattern: Some("x".into()),
            ..Default::default()
        };
        assert!(bad.check(2).unwrap_err().contains("under ~/"));
        bad.file = Some("~/../etc".into());
        assert!(bad.check(2).is_err());
        bad.file = Some("~/a".into());
        bad.pattern = None;
        assert!(bad.check(2).unwrap_err().contains("needs pattern"));
        bad.pattern = Some("(".into());
        assert!(bad.check(2).unwrap_err().contains("pattern"));
        bad.command = Some(vec!["echo".into()]);
        assert!(bad.check(2).unwrap_err().contains("one of them"));
        bad.file = None;
        bad.pattern = None;
        assert!(bad.check(2).is_ok());
        bad.command = Some(vec![]);
        assert!(bad.check(2).is_err());
        bad.command = Some(vec!["echo".into()]);
        bad.lines = Some("[".into());
        assert!(bad.check(2).unwrap_err().contains("lines"));
    }

    #[test]
    fn counting_in_text() {
        let text = "a \"movie_webm\" b \"movie_webm\"\nGetStartupMovies x\nother \"movie_webm\"\n";
        let p = Regex::new("\"movie_webm\"").unwrap();
        assert_eq!(count_text(text, None, Some(&p)), Some(3));
        let l = Regex::new("movie_webm\" b").unwrap();
        assert_eq!(count_text(text, Some(&l), Some(&p)), Some(2));
        assert_eq!(count_text("none here", None, Some(&p)), Some(0));
        assert_eq!(count_text("total: 41 items\n7", None, None), Some(41));
        assert_eq!(count_text("nothing", None, None), None);
    }

    #[test]
    fn count_from_a_file_and_a_command() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-live-numbers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home dir");
        for id in ["111", "222"] {
            let d = home.join(format!("userdata/{id}/config"));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("local.vdf"),
                "\"GetStartupMovies\" \"[{movie_webm},{movie_webm}]\"\n\"other\" \"movie_webm\"\n",
            )
            .unwrap();
        }
        let c = RawCountFrom {
            file: Some("~/userdata/*/config/local.vdf".into()),
            lines: Some("GetStartupMovies".into()),
            pattern: Some("movie_webm".into()),
            plus: 7,
            ..Default::default()
        }
        .check(1)
        .unwrap();
        let h = home.to_str().unwrap();
        let (n, how) = count_all(std::slice::from_ref(&c), h).unwrap();
        assert_eq!(n, 11, "{how}");
        assert!(how.starts_with("{count} = 11 = 7 + 4 match(es)"), "{how}");
        // Files counted themselves, by name; none at all is 0, not an error.
        let movies = home.join("steamui/movies");
        std::fs::create_dir_all(&movies).unwrap();
        for f in [
            "deck_startup.webm",
            "oled_startup.webm",
            "deck-suspend.webm",
        ] {
            std::fs::write(movies.join(f), "").unwrap();
        }
        let files = RawCountFrom {
            files: Some("~/steamui/movies/*.webm".into()),
            pattern: Some("^(deck|oled)_startup\\.webm$".into()),
            ..Default::default()
        }
        .check(1)
        .unwrap();
        let custom = RawCountFrom {
            files: Some("~/config/uioverrides/movies/*".into()),
            ..Default::default()
        }
        .check(1)
        .unwrap();
        let both = count_all(&[files, c.clone(), custom], h).unwrap();
        assert_eq!(both.0, 13, "{}", both.1);
        assert!(
            both.1
                .contains("2 file(s) ~/steamui/movies/*.webm named like"),
            "{}",
            both.1
        );
        assert!(both.1.contains("0 file(s) ~/config"), "{}", both.1);
        let none = CountFrom {
            source: CountSource::File("~/nothing/*.vdf".into()),
            ..c.clone()
        };
        assert!(none
            .count(home.to_str().unwrap())
            .unwrap_err()
            .contains("no file matches"));
        let cmd = CountFrom {
            source: CountSource::Command(vec!["sh".into(), "-c".into(), "echo found 5".into()]),
            lines: None,
            pattern: None,
            plus: 1,
        };
        assert_eq!(cmd.count("/").unwrap().0, 6);
        let failing = CountFrom {
            source: CountSource::Command(vec!["false".into()]),
            ..cmd.clone()
        };
        assert!(failing.count("/").is_err());
        let silent = CountFrom {
            source: CountSource::Command(vec!["true".into()]),
            ..cmd
        };
        assert!(silent.count("/").unwrap_err().contains("no number"));
        assert_eq!(fill("available: {count}", 9), "available: 9");
    }

    #[test]
    fn slow_downloads_over_the_limit() {
        let log = "\
2026-12-26 02:10:01.100 [77] INFO startup movie: Points Shop clip downloaded to /p/a.webm in 12.4 s
startup movie: Points Shop clip downloaded to /p/b.webm in 41.3 s
startup movie: Points Shop clip https://x/c.webm not downloaded in 120,0 s: timeout
startup movie: something else in 99 s
";
        let p = limit_pattern(r"downloaded (?:to .* )?in (\d+(?:[.,]\d+)?) s").unwrap();
        let over = over_limit(log, &p, 30.0);
        assert_eq!(over.len(), 2, "{over:?}");
        assert_eq!(over[0].value, 41.3);
        assert!(over[0].line.starts_with("startup movie:"));
        assert_eq!(over[1].value, 120.0);
        assert!(over_limit(log, &p, 200.0).is_empty());
        assert!(limit_pattern(r"in \d+ s").unwrap_err().contains("group"));
        assert!(limit_pattern("(").is_err());
    }

    #[test]
    fn command_output_drains_big_output_while_running() {
        // A pipe holds ~64 KiB: a command printing 2 MB blocks on write
        // unless its output is read while it runs.
        let argv: Vec<String> = vec![
            "sh".into(),
            "-c".into(),
            "head -c 2000000 /dev/zero | tr '\\0' 'x'; echo; echo total 7".into(),
        ];
        let out =
            command_output_within(&argv, Duration::from_secs(5), COMMAND_OUTPUT_LIMIT).unwrap();
        assert!(out.len() > 2_000_000, "{}", out.len());
        assert!(out.ends_with("total 7\n"));
        let slow: Vec<String> = vec!["sleep".into(), "10".into()];
        let err = command_output_within(&slow, Duration::from_millis(300), COMMAND_OUTPUT_LIMIT)
            .unwrap_err();
        assert!(err.contains("still running"), "{err}");
        // More than the limit is an error, not a count of a cut text.
        let err = command_output_within(&argv, Duration::from_secs(5), 1_000_000).unwrap_err();
        assert!(err.contains("more than 1000000 bytes"), "{err}");
    }
}
