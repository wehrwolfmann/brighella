//! The output of an installation window, read the way a person reads it:
//! `brighella install-log` and the scenario step `do = "install_log"`.
//!
//! A desktop installer such as Rexon shows two layers of text in its
//! operation window: its OWN lines in the interface language — the steps
//! (`🔍 Checking…`, `🎨 Installing from the AUR…`, `🔧 Post-install setup`),
//! their results (`✅`, `⚠️`, `❌`) and the summaries (`⚠️ Some AUR packages
//! didn't install (6 of 9): …`, `   Reason: …`) — and, indented by four
//! spaces, the OUTPUT OF THE PROGRAMS it runs (pacman, makepkg, the AUR
//! helper), in whatever language those print. Until now a person had to copy
//! that text into a chat for someone to see what went wrong. This module
//! reads it (a transcript file the application writes, or the text copied
//! from the window) into a structure and finds the problems by itself:
//!
//! * the **outcome** (all done / done with warnings / packages left out /
//!   failed / cut off) and the packages that **did not install**, with the
//!   reason the window gives;
//! * **errors and warnings** of both layers, each with its step (the
//!   section it came under); the warnings of the build tools themselves
//!   (`==> WARNING:`, a meson notice) are notes, not defects;
//! * **contradictions**: «✅ already installed» about X and later «X is not
//!   on the system»; a package built but not installed; a window that ends
//!   with ✅ although packages were left out;
//! * **repeats**: the same build failing the same way twice, packages tried
//!   again after they had already failed;
//! * a **reason that does not match** the privileged helper's journal (the
//!   summary says «no administrator rights», the helper refused with
//!   `refused.conflict`);
//! * the application's **own lines not in the interface language** (`==>
//!   Rexon: fetching the AUR recipe of …` in a Russian window). English
//!   output of pacman or makepkg is NOT a defect: the layers are told apart.
//!
//! The transcript format (Rexon's `$XDG_STATE_HOME/rexon/operations/*.log`):
//! the window's lines as they are, between `# `-lines of the application —
//! `# Rexon operation: TITLE`, `# language: ru`, `# started: …`, `# finished:
//! STATUS`, `# continued: TITLE`. Text copied from the window has no such
//! lines and reads the same; the language is then guessed from the text.

use serde::Serialize;
use std::path::{Path, PathBuf};

// ── The transcript ─────────────────────────────────────────────────────────

/// Which layer a line belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    /// The application's own line, in the interface language.
    Own,
    /// Output of a program the application runs (indented).
    Program,
    /// A `# `-line of the transcript file itself.
    Meta,
}

/// One line of the window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Line {
    /// 1-based, in the text read.
    pub no: usize,
    pub layer: Layer,
    /// Leading spaces.
    pub indent: usize,
    /// Without the leading spaces.
    pub text: String,
    /// The index of the step it came under ([`Transcript::sections`]).
    pub section: Option<usize>,
}

/// A step of the operation: an own line at the left edge with a mark that
/// is not a result (`🔍`, `🎨`, `🔧`, `📥`, …).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Section {
    pub line: usize,
    pub title: String,
}

/// A window's text, read.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Transcript {
    /// The application's name (`Rexon` of `# Rexon operation:`).
    pub app: Option<String>,
    /// The operation (`# … operation: TITLE`).
    pub title: Option<String>,
    /// The interface language (`# language:`).
    pub language: Option<String>,
    /// The window's status at the outcome (`# finished:`); of the last part
    /// when the operation was continued (`# continued:`).
    pub finished: Option<String>,
    pub lines: Vec<Line>,
    pub sections: Vec<Section>,
}

fn first_char(s: &str) -> Option<char> {
    s.chars().next()
}

/// A result mark: done, warning, error.
fn mark(s: &str) -> Option<char> {
    match first_char(s)? {
        c @ ('✅' | '⚠' | '❌') => Some(c),
        _ => None,
    }
}

/// An own line of a step: a symbol (an emoji), not a letter or a result.
fn is_step_title(text: &str) -> bool {
    match first_char(text) {
        Some(c) => !c.is_alphanumeric() && !c.is_ascii() && mark(text).is_none(),
        None => false,
    }
}

/// An own line inside the program output: `==> Rexon: …`.
fn own_in_program(text: &str, app: &str) -> bool {
    text.strip_prefix("==>")
        .map(str::trim_start)
        .and_then(|r| r.strip_prefix(app))
        .is_some_and(|r| r.starts_with(':'))
}

/// Whether a transcript file holds its outcome: `# finished:` with no
/// `# continued:` after it (a continued operation is running again).
pub fn is_finished(text: &str) -> bool {
    text.lines()
        .rev()
        .find(|l| l.starts_with("# finished: ") || l.starts_with("# continued: "))
        .is_some_and(|l| l.starts_with("# finished: "))
}

/// Reads a window's text or a transcript file. `app` — the application whose
/// own lines may stand inside the program output (`==> APP: …`); `None` —
/// the name of the transcript's header, else `Rexon`.
pub fn parse(text: &str, app: Option<&str>) -> Transcript {
    let mut t = Transcript::default();
    for raw in text.lines() {
        if let Some(meta) = raw.strip_prefix("# ") {
            if let Some((who, title)) = meta.split_once(" operation: ") {
                t.app.get_or_insert_with(|| who.trim().to_string());
                t.title.get_or_insert_with(|| title.trim().to_string());
            } else if let Some(l) = meta.strip_prefix("language: ") {
                t.language = Some(l.trim().to_string());
            } else if let Some(s) = meta.strip_prefix("finished: ") {
                t.finished = Some(s.trim().to_string());
            } else if meta.starts_with("continued: ") {
                // The outcome before it was the earlier part's.
                t.finished = None;
            }
        }
    }
    let app_name = app
        .map(str::to_string)
        .or_else(|| t.app.clone())
        .unwrap_or_else(|| "Rexon".to_string());
    let mut current: Option<usize> = None;
    for (i, raw) in text.lines().enumerate() {
        let raw = raw.trim_end_matches('\r');
        let indent = raw.len() - raw.trim_start_matches(' ').len();
        let body = raw.trim();
        if body.is_empty() {
            continue;
        }
        let layer = if raw.starts_with("# ") {
            Layer::Meta
        } else if indent >= 4 && !own_in_program(body, &app_name) {
            Layer::Program
        } else {
            Layer::Own
        };
        if layer == Layer::Meta && body.starts_with("# continued: ") {
            current = None;
        }
        if layer == Layer::Own && indent == 0 && is_step_title(body) {
            t.sections.push(Section {
                line: i + 1,
                title: body.to_string(),
            });
            current = Some(t.sections.len() - 1);
        }
        t.lines.push(Line {
            no: i + 1,
            layer,
            indent,
            text: body.to_string(),
            section: current,
        });
    }
    t
}

// ── The helper's journal ───────────────────────────────────────────────────

/// What a refusal of the privileged helper was about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// The person did not give the rights (polkit dismissed, wrong password).
    Rights,
    /// The packages conflict with what is installed or in the repositories.
    Conflict,
    /// The request itself was refused as invalid (too many files, a path).
    InvalidRequest,
    Other,
}

/// A refusal in the journal of the privileged helper (or the application's
/// log line about it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Refusal {
    pub why: Why,
    /// `refused.conflict`, `invalid request: 5 files exceed the limit 4`.
    pub code: String,
    /// The helper's own lines about the same request.
    pub details: Vec<String>,
    /// The journal line, as is.
    pub line: String,
}

fn why_of(code: &str) -> Why {
    let c = code.to_lowercase();
    if c.contains("conflict") {
        Why::Conflict
    } else if c.contains("invalid request") || c.contains("invalid") || c.contains("exceed") {
        Why::InvalidRequest
    } else if [
        "auth",
        "dismiss",
        "cancel",
        "not authorized",
        "denied",
        "polkit",
    ]
    .iter()
    .any(|w| c.contains(w))
    {
        Why::Rights
    } else {
        Why::Other
    }
}

/// The part of a journal line after `program[pid]: ` (or after the level of
/// an application log line).
fn journal_message(line: &str) -> &str {
    if let Some(i) = line.find("]: ") {
        return &line[i + 3..];
    }
    line
}

/// The request number of `request 17 accepted: …` / `request 17: …`.
fn request_no(msg: &str) -> Option<u32> {
    let rest = msg.strip_prefix("request ")?;
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    rest[..end].parse().ok()
}

/// Reads the refusals of a helper journal (`journalctl -t rexon-priv-helper`)
/// and of the application's own log lines about the helper
/// (`… operation not executed: the helper refused: refused.conflict`,
/// `… invalid request: 5 files exceed the limit 4`). A request refused and
/// told about by both is counted once (the journal's line).
pub fn parse_journal(text: &str) -> Vec<Refusal> {
    let mut out: Vec<Refusal> = Vec::new();
    let mut open: Vec<(u32, Vec<String>)> = Vec::new();
    let mut last_request: Option<u32> = None;
    for line in text.lines() {
        let msg = journal_message(line).trim();
        if let Some(n) = request_no(msg) {
            last_request = Some(n);
            if msg.contains(" accepted:") {
                open.retain(|(k, _)| *k != n);
                open.push((n, Vec::new()));
                continue;
            }
            if let Some(code) = msg
                .split_once("Refused(\"")
                .and_then(|(_, r)| r.split_once("\")"))
                .map(|(c, _)| c.to_string())
            {
                let details = open
                    .iter()
                    .position(|(k, _)| *k == n)
                    .map(|i| open.remove(i).1)
                    .unwrap_or_default();
                out.push(Refusal {
                    why: why_of(&code),
                    code,
                    details,
                    line: line.trim().to_string(),
                });
            } else {
                open.retain(|(k, _)| *k != n);
            }
            continue;
        }
        if let Some(code) = msg
            .split_once("the helper refused: ")
            .map(|(_, c)| c.trim())
        {
            // The application's echo of a refusal the journal already holds.
            if !out.iter().any(|r| r.code == code) {
                out.push(Refusal {
                    why: why_of(code),
                    code: code.to_string(),
                    details: Vec::new(),
                    line: line.trim().to_string(),
                });
            }
            continue;
        }
        if let Some(code) = msg.split_once("invalid request: ").map(|(_, c)| c.trim()) {
            out.push(Refusal {
                why: Why::InvalidRequest,
                code: format!("invalid request: {code}"),
                details: Vec::new(),
                line: line.trim().to_string(),
            });
            continue;
        }
        // Any other line of an open request is a detail of it.
        if let Some(n) = last_request {
            if let Some((_, d)) = open.iter_mut().find(|(k, _)| *k == n) {
                d.push(msg.to_string());
            }
        }
    }
    out
}

/// Why a helper journal holds nothing to check the window against: `journalctl`
/// may not read it (the hint about the groups `adm`, `systemd-journal`), or
/// the helper wrote nothing. `None` — it has entries.
pub fn journal_gap(text: &str) -> Option<&'static str> {
    let hidden = text.contains("not seeing messages from other users");
    let entry = text.lines().any(|l| {
        let t = l.trim();
        !t.is_empty()
            && !t.starts_with("-- ")
            && !t.starts_with("Hint: ")
            && !t.starts_with("Users in groups ")
            && !t.starts_with("Pass -q ")
    });
    match (entry, hidden) {
        (true, _) => None,
        (false, true) => Some("the helper's journal was NOT checked: no right to read it"),
        (false, false) => Some("the helper's journal has no entries"),
    }
}

// ── The analysis ───────────────────────────────────────────────────────────

/// How the operation ended, from best to worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// ✅ and nothing went wrong.
    Ok,
    /// ✅, with warnings of the application.
    Warnings,
    /// The window ended, but packages were left out.
    Partial,
    /// The window ended with an error.
    Failed,
    /// No outcome in the text: the window was cut off (or the text copied
    /// before the end).
    Unknown,
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Warnings => "warnings",
            Outcome::Partial => "partial",
            Outcome::Failed => "failed",
            Outcome::Unknown => "unknown",
        }
    }

    /// `ok`, `warnings`, `partial`, `failed`, `any` (→ [`Outcome::Unknown`],
    /// the worst: everything passes).
    pub fn parse(s: &str) -> Option<Outcome> {
        Some(match s {
            "ok" => Outcome::Ok,
            "warnings" => Outcome::Warnings,
            "partial" => Outcome::Partial,
            "failed" => Outcome::Failed,
            "any" => Outcome::Unknown,
            _ => return None,
        })
    }
}

/// The kinds of problems found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A package the window says did not install.
    NotInstalled,
    /// An error line (`❌`, `==> ERROR:`, `error:`), either layer.
    Error,
    /// A warning of the application itself (`⚠️`).
    Warning,
    /// Two lines that cannot both be true.
    Contradiction,
    /// The same failure again, or packages tried again after they failed.
    Repeated,
    /// The reason the window gives is not what the helper's journal says.
    ReasonMismatch,
    /// An own line of the application not in the interface language.
    ForeignLanguage,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::NotInstalled => "not_installed",
            Kind::Error => "error",
            Kind::Warning => "warning",
            Kind::Contradiction => "contradiction",
            Kind::Repeated => "repeated",
            Kind::ReasonMismatch => "reason_mismatch",
            Kind::ForeignLanguage => "foreign_language",
        }
    }
}

/// One problem found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub kind: Kind,
    /// What is wrong, in one sentence.
    pub summary: String,
    /// The lines of the window it is about (1-based).
    pub lines: Vec<usize>,
    /// The steps those lines came under.
    pub sections: Vec<String>,
    /// The window's line (the first one), as is.
    pub text: String,
}

/// A package left out, with the reason the window gives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Missing {
    pub package: String,
    pub reason: Option<String>,
    pub line: usize,
}

/// Everything found in one window's text.
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub title: Option<String>,
    /// The interface language the own lines were judged in.
    pub language: Option<String>,
    /// Whether the language was guessed from the text.
    pub language_guessed: bool,
    pub outcome: Outcome,
    /// The last own result line (`✅ Done`) or the `# finished:` status.
    pub final_line: Option<String>,
    pub not_installed: Vec<Missing>,
    pub installed: Vec<String>,
    pub sections: Vec<Section>,
    pub findings: Vec<Finding>,
    /// Warnings of the programs (makepkg, meson, pacman): shown, not defects.
    pub program_notes: Vec<String>,
    pub own_lines: usize,
    pub program_lines: usize,
    /// The helper's refusals read from the journal.
    pub refusals: Vec<Refusal>,
}

/// Words of a failed installation in the result lines (lower case).
const FAILED_WORDS: &[&str] = &[
    "не удалось установить",
    "установить не удалось",
    "не установил",
    "не установлен",
    "couldn't install",
    "could not install",
    "didn't install",
    "failed to install",
    "wasn't installed",
    "not installed",
];
/// «already installed» in a ✅ line.
const ALREADY_WORDS: &[&str] = &["уже установлен", "already installed", "already in place"];
/// «X is not on the system» after the quoted X.
const MISSING_WORDS: &[&str] = &[
    "в системе нет",
    "нет в системе",
    "не установлен",
    "not on the system",
    "isn't installed",
    "is not installed",
    "not found",
    "is missing",
];
/// The reason of a summary that blames the rights not given.
const RIGHTS_WORDS: &[&str] = &[
    "права администратора",
    "прав администратора",
    "не дали",
    "пароль",
    "administrator",
    "admin rights",
    "password",
    "not granted",
    "weren't given",
    "were not given",
];
/// The start of the reason line of a summary (`   Reason: …`).
const REASON_WORDS: &[&str] = &["причина:", "reason:"];
/// A built package that could not be installed (an error's text).
const BUILT_NOT_INSTALLED_WORDS: &[&str] = &[
    "собранный пакет не удалось установить",
    "built package could not be installed",
    "built package couldn't be installed",
];
/// Words of English that betray an untranslated line in a language written
/// in Latin letters (two of them in one line).
const ENGLISH_WORDS: &[&str] = &[
    "the",
    "of",
    "and",
    "is",
    "are",
    "was",
    "not",
    "from",
    "with",
    "for",
    "into",
    "installing",
    "building",
    "fetching",
    "fixed",
    "recipe",
    "package",
    "packages",
    "installed",
    "failed",
    "couldn't",
    "didn't",
    "done",
    "error",
    "checking",
    "removing",
    "setting",
    "already",
];
const CYRILLIC_LANGUAGES: &[&str] = &["ru", "uk", "be", "bg", "sr", "mk", "kk", "ky", "tg", "mn"];

fn lower(s: &str) -> String {
    s.to_lowercase()
}

fn has_any(text: &str, words: &[&str]) -> bool {
    let l = lower(text);
    words.iter().any(|w| l.contains(w))
}

fn is_cyrillic(c: char) -> bool {
    ('\u{0400}'..='\u{04FF}').contains(&c)
}

/// The base language code (`ru` of `ru_RU.UTF-8`).
fn base_language(l: &str) -> String {
    l.split(['_', '.', '@', '-'])
        .next()
        .unwrap_or("")
        .to_lowercase()
}

/// A list after the first `: ` (`… (6 of 9): a, b, c` → `[a, b, c]`).
fn list_after_colon(text: &str) -> Vec<String> {
    let Some((_, rest)) = text.rsplit_once("): ").or_else(|| text.split_once(": ")) else {
        return Vec::new();
    };
    rest.split(',')
        .map(|s| s.trim().trim_end_matches(['.', '…']).trim().to_string())
        .filter(|s| !s.is_empty() && !s.contains(' '))
        .collect()
}

/// A summary of packages left out: a ⚠ line with `(N … M): a, b, c`.
fn left_out_list(text: &str) -> Option<Vec<String>> {
    if mark(text) != Some('⚠') {
        return None;
    }
    let open = text.find('(')?;
    let close = open + text[open..].find("): ")?;
    let inside = &text[open + 1..close];
    let numbers = inside
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .count();
    if numbers != 2 {
        return None;
    }
    let list = list_after_colon(text);
    (!list.is_empty()).then_some(list)
}

/// The text in the first «…» or "…" of a line.
fn first_quoted(text: &str) -> Option<String> {
    for (open, close) in [('«', '»'), ('"', '"'), ('“', '”')] {
        if let Some(a) = text.find(open) {
            let rest = &text[a + open.len_utf8()..];
            if let Some(b) = rest.find(close) {
                let q = rest[..b].trim();
                if !q.is_empty() {
                    return Some(q.to_string());
                }
            }
        }
    }
    None
}

/// Names in the parentheses of a step's title (`… (Yaru-MATE, Ubuntu fonts)`).
fn names_in_parens(title: &str) -> Vec<String> {
    let Some(a) = title.find('(') else {
        return Vec::new();
    };
    let Some(b) = title[a..].find(')') else {
        return Vec::new();
    };
    title[a + 1..a + b]
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.contains(' '))
        .collect()
}

/// Whether two names are the same thing or one is a variant of the other
/// (`Yaru-MATE` and `Yaru-MATE-dark`, `Yaru` and `Yaru-MATE`).
fn related(a: &str, b: &str) -> bool {
    let (a, b) = (lower(a), lower(b));
    a == b || a.starts_with(&format!("{b}-")) || b.starts_with(&format!("{a}-"))
}

/// The package a build line is about: `Rexon: building X`, `Making package:
/// X 1.0-1 (…)`, `Сборка пакета X 1.0-1 (…)`, `Finished making: X …`.
fn build_start(text: &str) -> Option<String> {
    let body = text
        .strip_prefix("==>")
        .map(str::trim_start)
        .unwrap_or(text);
    let after = |p: &str| body.split_once(p).map(|(_, r)| r.trim().to_string());
    let rest = after(": building ")
        .or_else(|| after("Making package: "))
        .or_else(|| after("Сборка пакета "))?;
    rest.split_whitespace().next().map(str::to_string)
}

/// The package a FINISHED build line is about: `Finished making: X 1.0-1`,
/// `Сборка пакета X завершена` / `Завершена сборка пакета: X`.
fn build_done(text: &str) -> Option<String> {
    let body = text
        .strip_prefix("==>")
        .map(str::trim_start)
        .unwrap_or(text);
    let after = |p: &str| body.split_once(p).map(|(_, r)| r.trim().to_string());
    let rest = after("Finished making: ").or_else(|| after("Завершена сборка пакета: "))?;
    rest.split_whitespace().next().map(str::to_string)
}

/// An error line of the program output.
fn program_error(text: &str) -> bool {
    let l = lower(text);
    let body = l.strip_prefix("==>").map(str::trim_start).unwrap_or(&l);
    body.starts_with("error:")
        || body.starts_with("ошибка:")
        || body.starts_with("❌")
        || l.contains("failed to commit transaction")
}

/// A warning of the program output (a note, not a defect).
fn program_warning(text: &str) -> bool {
    let l = lower(text);
    let body = l.strip_prefix("==>").map(str::trim_start).unwrap_or(&l);
    body.starts_with("warning:")
        || body.starts_with("внимание:")
        || body.starts_with("предупреждение:")
        || body.starts_with('⚠')
}

/// The words of a line that read as English: lower-case Latin letters only,
/// three or more, outside quotes, `${…}` and paths.
fn english_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut in_quote = false;
    for token in text.split_whitespace() {
        if token.starts_with('«') {
            in_quote = true;
        }
        let quoted = in_quote;
        if token.contains('»') {
            in_quote = false;
        }
        if quoted || token.contains(['/', '~', '$', '{', '=', '_']) {
            continue;
        }
        let w = token.trim_matches(|c: char| ",.:;()!?…\"'".contains(c));
        if w.len() >= 3 && w.chars().all(|c| c.is_ascii_lowercase() || c == '\'') {
            words.push(w.to_string());
        }
    }
    words
}

/// Whether an own line is not in `language`.
fn foreign(text: &str, language: &str, in_program: bool) -> bool {
    let lang = base_language(language);
    if lang.is_empty() || lang == "en" {
        return false;
    }
    let body = if in_program {
        // `==> Rexon: …`: judge what follows the name.
        text.split_once(':').map(|(_, r)| r).unwrap_or(text)
    } else {
        text
    };
    let words = english_words(body);
    if CYRILLIC_LANGUAGES.contains(&lang.as_str()) {
        if body.chars().any(is_cyrillic) {
            return false;
        }
        words.len() >= if in_program { 1 } else { 2 }
    } else {
        words
            .iter()
            .filter(|w| ENGLISH_WORDS.contains(&w.as_str()))
            .count()
            >= 2
    }
}

/// The interface language guessed from the own lines: Russian when most of
/// those with letters are in Cyrillic.
fn guess_language(t: &Transcript) -> Option<String> {
    let (mut cyr, mut all) = (0, 0);
    for l in t.lines.iter().filter(|l| l.layer == Layer::Own) {
        if l.text.chars().any(char::is_alphabetic) {
            all += 1;
            if l.text.chars().any(is_cyrillic) {
                cyr += 1;
            }
        }
    }
    (all > 0 && cyr * 2 > all).then(|| "ru".to_string())
}

/// What a step needs to know to read a window: the interface language if
/// the text does not say it, and the helper's refusals.
#[derive(Clone, Debug, Default)]
pub struct Context {
    pub language: Option<String>,
    pub refusals: Vec<Refusal>,
}

/// Finds the problems of a window's text.
pub fn analyze(t: &Transcript, ctx: &Context) -> Report {
    let (language, guessed) = match t.language.clone().or_else(|| ctx.language.clone()) {
        Some(l) => (Some(l), false),
        None => (guess_language(t), true),
    };
    let section_title =
        |i: Option<usize>| i.and_then(|i| t.sections.get(i)).map(|s| s.title.clone());
    let mut findings: Vec<Finding> = Vec::new();
    let push = |findings: &mut Vec<Finding>, kind: Kind, summary: String, lines: &[&Line]| {
        let mut sections: Vec<String> = Vec::new();
        for l in lines {
            if let Some(s) = section_title(l.section) {
                if !sections.contains(&s) {
                    sections.push(s);
                }
            }
        }
        findings.push(Finding {
            kind,
            summary,
            lines: lines.iter().map(|l| l.no).collect(),
            sections,
            text: lines.first().map(|l| l.text.clone()).unwrap_or_default(),
        });
    };

    let lines: Vec<&Line> = t.lines.iter().filter(|l| l.layer != Layer::Meta).collect();
    let own = |l: &&Line| l.layer == Layer::Own;

    // Packages left out, what did install, the reason.
    let mut not_installed: Vec<Missing> = Vec::new();
    let mut installed: Vec<String> = Vec::new();
    let mut reason: Option<(String, usize)> = None;
    let mut summary_line: Option<usize> = None;
    for (i, l) in lines.iter().enumerate() {
        if !own(l) {
            continue;
        }
        let Some(list) = left_out_list(&l.text) else {
            continue;
        };
        summary_line.get_or_insert(l.no);
        // The indented lines under the summary: what did install, the reason.
        let mut why = None;
        for m in lines[i + 1..].iter().take_while(|m| own(m) && m.indent > 0) {
            if mark(&m.text) == Some('✅') {
                installed.extend(list_after_colon(&m.text));
            } else if REASON_WORDS.iter().any(|w| lower(&m.text).starts_with(w)) {
                let r = m.text.split_once(':').map(|(_, r)| r.trim()).unwrap_or("");
                why = Some(r.to_string());
                reason.get_or_insert((r.to_string(), m.no));
            }
        }
        for p in list {
            if !not_installed.iter().any(|x| x.package == p) {
                not_installed.push(Missing {
                    package: p,
                    reason: why.clone(),
                    line: l.no,
                });
            }
        }
    }
    let mut summaries: Vec<usize> = not_installed.iter().map(|m| m.line).collect();
    summaries.dedup();
    for at in summaries {
        let these: Vec<&Missing> = not_installed.iter().filter(|m| m.line == at).collect();
        let names = these
            .iter()
            .map(|m| m.package.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let line = lines.iter().find(|l| l.no == at).copied();
        push(
            &mut findings,
            Kind::NotInstalled,
            match these.first().and_then(|m| m.reason.as_ref()) {
                Some(r) => format!(
                    "{} package(s) did not install: {names}; the window says: «{r}»",
                    these.len()
                ),
                None => format!(
                    "{} package(s) did not install: {names}; the window gives no reason",
                    these.len()
                ),
            },
            &line.into_iter().collect::<Vec<_>>(),
        );
    }

    // Errors of both layers, warnings of our own, notes of the programs.
    let mut program_notes: Vec<String> = Vec::new();
    let mut errors: Vec<(String, Vec<&Line>)> = Vec::new();
    for l in &lines {
        let is_error = if own(l) {
            mark(&l.text) == Some('❌') || program_error(&l.text)
        } else {
            program_error(&l.text)
        };
        if is_error {
            match errors.iter_mut().find(|(k, _)| *k == l.text) {
                Some((_, v)) => v.push(l),
                None => errors.push((l.text.clone(), vec![l])),
            }
        } else if own(l) && mark(&l.text) == Some('⚠') {
            // A summary of packages left out is told package by package.
            if summary_line != Some(l.no) {
                push(
                    &mut findings,
                    Kind::Warning,
                    format!("warning: {}", l.text),
                    &[l],
                );
            }
        } else if !own(l) && program_warning(&l.text) && !program_notes.contains(&l.text) {
            program_notes.push(l.text.clone());
        }
    }
    for (text, at) in &errors {
        push(&mut findings, Kind::Error, format!("error: {text}"), at);
        if at.len() > 1 {
            let pkg = text
                .trim_start_matches("==>")
                .trim()
                .split_once(':')
                .and_then(|(_, r)| r.trim().split_once(':'))
                .map(|(p, _)| p.trim().to_string());
            let builds = pkg.as_ref().map_or(0, |p| {
                lines
                    .iter()
                    .filter(|l| build_start(&l.text).is_some_and(|b| b == *p))
                    .count()
            });
            let built = if builds > 1 {
                format!(", after building it {builds} times")
            } else {
                String::new()
            };
            push(
                &mut findings,
                Kind::Repeated,
                format!(
                    "the same failure {} times{built}: nothing changed between the tries",
                    at.len()
                ),
                at,
            );
        }
    }

    // Built, but not installed.
    let mut built_not_installed: Vec<String> = Vec::new();
    for l in &lines {
        if !has_any(&l.text, BUILT_NOT_INSTALLED_WORDS) {
            continue;
        }
        let body = l.text.trim_start_matches("==>").trim();
        let body = body.split_once(':').map(|(_, r)| r.trim()).unwrap_or(body);
        if let Some((pkg, _)) = body.split_once(':') {
            let pkg = pkg.trim().to_string();
            if !built_not_installed.contains(&pkg) {
                built_not_installed.push(pkg);
            }
        }
    }
    for m in &not_installed {
        if built_not_installed.contains(&m.package) {
            continue;
        }
        if lines
            .iter()
            .any(|l| build_done(&l.text).is_some_and(|b| b == m.package))
        {
            built_not_installed.push(m.package.clone());
        }
    }
    for p in &built_not_installed {
        let at: Vec<&Line> = lines
            .iter()
            .filter(|l| {
                build_start(&l.text).is_some_and(|b| b == *p)
                    || build_done(&l.text).is_some_and(|b| b == *p)
                    || (has_any(&l.text, BUILT_NOT_INSTALLED_WORDS) && l.text.contains(p.as_str()))
            })
            .copied()
            .collect();
        push(
            &mut findings,
            Kind::Contradiction,
            format!("{p} was built, but the built package was not installed"),
            &at,
        );
    }

    // Packages tried again after they had already failed.
    if let Some(after) = summary_line {
        for (i, l) in lines.iter().enumerate() {
            if l.no <= after || !own(l) || mark(&l.text).is_some() {
                continue;
            }
            let again: Vec<&str> = not_installed
                .iter()
                .map(|m| m.package.as_str())
                .filter(|p| {
                    l.text
                        .split([' ', ',', ':'])
                        .any(|w| w.trim_end_matches(['.', '…']) == *p)
                })
                .collect();
            if again.is_empty() || is_step_title(&l.text) && l.indent == 0 {
                continue;
            }
            let failed_again = lines[i + 1..]
                .iter()
                .take_while(|m| !(m.indent == 0 && own(m)))
                .find(|m| own(m) && mark(&m.text) == Some('⚠') && has_any(&m.text, FAILED_WORDS));
            let mut at = vec![*l];
            at.extend(failed_again);
            push(
                &mut findings,
                Kind::Repeated,
                format!(
                    "tried again after they had already failed (line {after}): {}{}",
                    again.join(", "),
                    if failed_again.is_some() {
                        " — and failed again"
                    } else {
                        ""
                    }
                ),
                &at,
            );
        }
    }

    // «✅ already installed» about X, later «X is not on the system».
    let mut have: Vec<(String, &Line)> = Vec::new();
    for l in &lines {
        if !own(l) {
            continue;
        }
        if mark(&l.text) == Some('✅') && has_any(&l.text, ALREADY_WORDS) {
            let after: Vec<String> = l
                .text
                .split_once(": ")
                .map(|(_, r)| list_after_colon(&format!(": {r}")))
                .unwrap_or_default();
            let names = if after.is_empty() {
                section_title(l.section)
                    .map(|s| names_in_parens(&s))
                    .unwrap_or_default()
            } else {
                after
            };
            have.extend(names.into_iter().map(|n| (n, *l)));
        } else if mark(&l.text) == Some('⚠') && has_any(&l.text, MISSING_WORDS) {
            let Some(gone) = first_quoted(&l.text) else {
                continue;
            };
            if let Some((name, said)) = have.iter().find(|(n, _)| related(n, &gone)) {
                push(&mut findings,
                    Kind::Contradiction,
                    format!(
                        "«{gone}» is not on the system, but line {} said «{}» is already installed ({name})",
                        said.no, said.text
                    ),
                    &[*said, l],
                );
            }
        }
    }

    // The outcome.
    let last_mark = lines
        .iter()
        .rev()
        .find(|l| own(l) && l.indent == 0 && mark(&l.text).is_some())
        .copied();
    // A transcript file (it has a header) without `# finished:` was cut off,
    // whatever its last mark says: a ✅ in the middle is a step's result.
    let cut_off = t.title.is_some() && t.finished.is_none();
    let ended_ok = match &t.finished {
        Some(s) => s.contains('✅'),
        None if cut_off => false,
        None => last_mark.is_some_and(|l| mark(&l.text) == Some('✅')),
    };
    let ended_failed = match &t.finished {
        Some(s) => !s.contains('✅'),
        None if cut_off => false,
        None => last_mark.is_some_and(|l| mark(&l.text) == Some('❌')),
    };
    let couldnt = lines
        .iter()
        .any(|l| own(l) && mark(&l.text) == Some('⚠') && has_any(&l.text, FAILED_WORDS));
    let outcome = if ended_failed {
        Outcome::Failed
    } else if !ended_ok {
        Outcome::Unknown
    } else if !not_installed.is_empty() || couldnt {
        Outcome::Partial
    } else if findings.iter().any(|f| f.kind != Kind::ForeignLanguage) {
        Outcome::Warnings
    } else {
        Outcome::Ok
    };
    let final_line = last_mark
        .map(|l| l.text.clone())
        .or_else(|| t.finished.clone());
    if outcome == Outcome::Partial {
        if let Some(l) = last_mark.filter(|l| mark(&l.text) == Some('✅')) {
            let what = if not_installed.is_empty() {
                "something could not be installed".to_string()
            } else {
                format!("{} package(s) did not install", not_installed.len())
            };
            push(
                &mut findings,
                Kind::Contradiction,
                format!("the window ends with «{}» although {what}", l.text),
                &[l],
            );
        }
    }

    // The reason against the helper's journal.
    if let Some((why, no)) = &reason {
        let blames_rights = has_any(why, RIGHTS_WORDS);
        let other: Vec<&Refusal> = ctx
            .refusals
            .iter()
            .filter(|r| r.why != Why::Rights)
            .collect();
        if blames_rights && !other.is_empty() {
            let line = lines.iter().find(|l| l.no == *no).copied();
            let told: Vec<String> = other
                .iter()
                .map(|r| {
                    if r.details.is_empty() {
                        r.code.clone()
                    } else {
                        format!("{} ({})", r.code, r.details.join("; "))
                    }
                })
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            push(&mut findings,
                Kind::ReasonMismatch,
                format!(
                    "the window blames the rights not given («{why}»), the helper's journal says: {}",
                    told.join(" | ")
                ),
                &line.into_iter().collect::<Vec<_>>(),
            );
        }
    }

    // Own lines not in the interface language.
    if let Some(lang) = &language {
        let mut seen: Vec<String> = Vec::new();
        for l in &lines {
            if !own(l) || !foreign(&l.text, lang, l.indent >= 4) || seen.contains(&l.text) {
                continue;
            }
            seen.push(l.text.clone());
            let all: Vec<&Line> = lines.iter().filter(|m| m.text == l.text).copied().collect();
            push(
                &mut findings,
                Kind::ForeignLanguage,
                format!(
                    "an own line not in the interface language ({lang}): {}",
                    l.text
                ),
                &all,
            );
        }
    }

    // A warning line a contradiction or a repeat already tells about is not
    // told again on its own.
    let told: Vec<usize> = findings
        .iter()
        .filter(|f| matches!(f.kind, Kind::Contradiction | Kind::Repeated))
        .flat_map(|f| f.lines.clone())
        .collect();
    findings.retain(|f| f.kind != Kind::Warning || !f.lines.iter().any(|n| told.contains(n)));

    Report {
        title: t.title.clone(),
        language,
        language_guessed: guessed,
        outcome,
        final_line,
        not_installed,
        installed,
        sections: t.sections.clone(),
        findings,
        program_notes,
        own_lines: lines.iter().filter(|l| own(l)).count(),
        program_lines: lines.iter().filter(|l| l.layer == Layer::Program).count(),
        refusals: ctx.refusals.clone(),
    }
}

// ── Judging ────────────────────────────────────────────────────────────────

/// What a check requires of a window.
#[derive(Clone, Debug)]
pub struct Require {
    /// The worst outcome that still passes.
    pub outcome: Outcome,
    /// Findings whose summary or line holds one of these pass.
    pub allow: Vec<String>,
}

impl Default for Require {
    fn default() -> Self {
        Require {
            outcome: Outcome::Ok,
            allow: Vec::new(),
        }
    }
}

/// The findings `req` does not allow.
pub fn unallowed<'a>(r: &'a Report, req: &Require) -> Vec<&'a Finding> {
    r.findings
        .iter()
        .filter(|f| {
            !req.allow
                .iter()
                .any(|a| f.summary.contains(a.as_str()) || f.text.contains(a.as_str()))
        })
        .collect()
}

/// Whether the report passes `req`; the reasons when it does not.
pub fn judge(r: &Report, req: &Require) -> Result<(), String> {
    let bad = unallowed(r, req);
    let mut why = Vec::new();
    if r.outcome > req.outcome {
        why.push(format!(
            "outcome {} (required: {} or better)",
            r.outcome.name(),
            req.outcome.name()
        ));
    }
    if !bad.is_empty() {
        let mut kinds: Vec<(&str, usize)> = Vec::new();
        for f in &bad {
            match kinds.iter_mut().find(|(k, _)| *k == f.kind.name()) {
                Some((_, n)) => *n += 1,
                None => kinds.push((f.kind.name(), 1)),
            }
        }
        why.push(format!(
            "{} finding(s): {}; first: {}",
            bad.len(),
            kinds
                .iter()
                .map(|(k, n)| format!("{n} {k}"))
                .collect::<Vec<_>>()
                .join(", "),
            bad[0].summary
        ));
    }
    if why.is_empty() {
        Ok(())
    } else {
        Err(why.join("; "))
    }
}

/// The report for a person.
pub fn render(r: &Report) -> String {
    let mut o = String::new();
    o.push_str(&format!(
        "install-log: {}\n",
        r.title
            .as_deref()
            .unwrap_or("(no title: text copied from the window)")
    ));
    o.push_str(&format!(
        "language: {}{} · {} own line(s), {} line(s) of program output · {} step(s)\n",
        r.language.as_deref().unwrap_or("unknown"),
        if r.language_guessed { " (guessed)" } else { "" },
        r.own_lines,
        r.program_lines,
        r.sections.len()
    ));
    o.push_str(&format!(
        "outcome: {}{}\n",
        r.outcome.name().to_uppercase(),
        r.final_line
            .as_ref()
            .map(|l| format!(" — the window ends with «{l}»"))
            .unwrap_or_default()
    ));
    if !r.not_installed.is_empty() {
        o.push_str(&format!(
            "not installed ({}): {}\n",
            r.not_installed.len(),
            r.not_installed
                .iter()
                .map(|m| m.package.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
        if let Some(why) = r.not_installed.iter().find_map(|m| m.reason.as_ref()) {
            o.push_str(&format!("  reason given: {why}\n"));
        }
    }
    if !r.installed.is_empty() {
        o.push_str(&format!("installed: {}\n", r.installed.join(", ")));
    }
    if r.findings.is_empty() {
        o.push_str("findings: none\n");
    } else {
        o.push_str(&format!("findings ({}):\n", r.findings.len()));
        for (i, f) in r.findings.iter().enumerate() {
            let at = f
                .lines
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            o.push_str(&format!(
                "{:>3}. [{}] {}\n",
                i + 1,
                f.kind.name(),
                f.summary
            ));
            o.push_str(&format!("     line {at}"));
            if !f.sections.is_empty() {
                o.push_str(&format!(" · step: {}", f.sections.join(" → ")));
            }
            o.push('\n');
        }
    }
    if !r.refusals.is_empty() {
        o.push_str(&format!("helper refusals ({}):\n", r.refusals.len()));
        for x in &r.refusals {
            o.push_str(&format!("  - {}", x.code));
            if !x.details.is_empty() {
                o.push_str(&format!(" — {}", x.details.join("; ")));
            }
            o.push('\n');
        }
    }
    if !r.program_notes.is_empty() {
        o.push_str(&format!(
            "program warnings (not defects of the application): {}\n",
            r.program_notes.len()
        ));
        for n in r.program_notes.iter().take(5) {
            o.push_str(&format!("  - {n}\n"));
        }
    }
    o
}

// ── Files ──────────────────────────────────────────────────────────────────

/// The newest file of `dir` whose name matches `pattern` (a `*` matches any
/// run of characters), by modification time, then name.
pub fn newest(dir: &Path, pattern: &str) -> Option<PathBuf> {
    let mut v: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| crate::scenario::name_matches(pattern, &e.file_name().to_string_lossy()))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .filter(|(_, p)| p.is_file())
        .collect();
    v.sort();
    v.pop().map(|(_, p)| p)
}

// ── The command ────────────────────────────────────────────────────────────

const USAGE: &str = "usage: brighella install-log FILE|DIR|- [--journal FILE]… [--lang CODE] [--app NAME] [--outcome ok|warnings|partial|failed|any] [--allow TEXT]… [--json]";

/// `brighella install-log`: reads a window's text (a transcript file, the
/// newest `*.log` of a folder, or `-` for the standard input) and prints the
/// report. Exits 0 when it passes (`--outcome`, default `ok`, and no finding
/// beyond `--allow`), 1 when not, 2 on a usage error.
pub fn main(args: &[String]) -> i32 {
    let mut file: Option<String> = None;
    let mut journals: Vec<String> = Vec::new();
    let mut lang: Option<String> = None;
    let mut app: Option<String> = None;
    let mut req = Require::default();
    let mut json = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| -> Result<String, i32> {
            it.next().cloned().ok_or_else(|| {
                eprintln!("install-log: {name} needs a value\n{USAGE}");
                2
            })
        };
        match a.as_str() {
            "--journal" => match value("--journal") {
                Ok(v) => journals.push(v),
                Err(c) => return c,
            },
            "--lang" => match value("--lang") {
                Ok(v) => lang = Some(v),
                Err(c) => return c,
            },
            "--app" => match value("--app") {
                Ok(v) => app = Some(v),
                Err(c) => return c,
            },
            "--allow" => match value("--allow") {
                Ok(v) => req.allow.push(v),
                Err(c) => return c,
            },
            "--outcome" => {
                match value("--outcome").map(|v| Outcome::parse(&v)) {
                    Ok(Some(o)) => req.outcome = o,
                    Ok(None) => {
                        eprintln!("install-log: --outcome is ok, warnings, partial, failed or any\n{USAGE}");
                        return 2;
                    }
                    Err(c) => return c,
                }
            }
            "--json" => json = true,
            "-h" | "--help" => {
                println!("{USAGE}\n(see docs/install-log.md)");
                return 0;
            }
            s if file.is_none() && (s == "-" || !s.starts_with('-')) => file = Some(s.to_string()),
            s => {
                eprintln!("install-log: unknown argument {s}\n{USAGE}");
                return 2;
            }
        }
    }
    let Some(file) = file else {
        eprintln!("{USAGE}");
        return 2;
    };
    let text = if file == "-" {
        let mut s = String::new();
        if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut s) {
            eprintln!("install-log: standard input: {e}");
            return 2;
        }
        s
    } else {
        let mut path = PathBuf::from(&file);
        if path.is_dir() {
            match newest(&path, "*.log") {
                Some(p) => path = p,
                None => {
                    eprintln!("install-log: no *.log in {file}");
                    return 2;
                }
            }
            eprintln!("install-log: {}", path.display());
        }
        match std::fs::read(&path) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) => {
                eprintln!("install-log: {}: {e}", path.display());
                return 2;
            }
        }
    };
    let mut ctx = Context {
        language: lang,
        refusals: Vec::new(),
    };
    for j in &journals {
        match std::fs::read(j) {
            Ok(b) => ctx
                .refusals
                .extend(parse_journal(&String::from_utf8_lossy(&b))),
            Err(e) => {
                eprintln!("install-log: {j}: {e}");
                return 2;
            }
        }
    }
    let report = analyze(&parse(&text, app.as_deref()), &ctx);
    if json {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("install-log: {e}");
                return 2;
            }
        }
    } else {
        print!("{}", render(&report));
    }
    match judge(&report, &req) {
        Ok(()) => 0,
        Err(why) => {
            if !json {
                println!("FAIL: {why}");
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARTIAL: &str = include_str!("../tests/fixtures/install-log/mate-cachyos-partial.log");
    const COPIED: &str =
        include_str!("../tests/fixtures/install-log/mate-cachyos-partial.copied.txt");
    const JOURNAL: &str =
        include_str!("../tests/fixtures/install-log/mate-cachyos-partial.helper-journal.txt");
    const GOOD: &str = include_str!("../tests/fixtures/install-log/mate-good.log");
    const TREELAND: &str = include_str!("../tests/fixtures/install-log/treeland-rebuild-good.log");

    fn report(text: &str, journal: &str) -> Report {
        analyze(
            &parse(text, None),
            &Context {
                language: None,
                refusals: parse_journal(journal),
            },
        )
    }

    fn of(r: &Report, k: Kind) -> Vec<&Finding> {
        r.findings.iter().filter(|f| f.kind == k).collect()
    }

    #[test]
    fn the_header_and_the_layers_are_read() {
        let t = parse(PARTIAL, None);
        assert_eq!(t.app.as_deref(), Some("Rexon"));
        assert_eq!(t.title.as_deref(), Some("Проверка и восстановление MATE"));
        assert_eq!(t.language.as_deref(), Some("ru"));
        assert_eq!(t.finished.as_deref(), Some("Готово ✅"));
        let line = |s: &str| t.lines.iter().find(|l| l.text.starts_with(s)).unwrap();
        assert_eq!(line("==> Rexon: fetching").layer, Layer::Own);
        assert_eq!(line("==> Making package").layer, Layer::Program);
        assert_eq!(line(":: PKGBUILD").layer, Layer::Program);
        assert_eq!(line("✅ Уже установлено").layer, Layer::Own);
        assert_eq!(line("Причина:").indent, 3);
        let titles: Vec<&str> = t.sections.iter().map(|s| s.title.as_str()).collect();
        assert!(
            titles.contains(&"🔧 Настройка после установки"),
            "{titles:?}"
        );
        assert!(
            titles.contains(&"🎨 Ставлю из AUR 9 пакетов…"),
            "{titles:?}"
        );
        // The program output belongs to the step it came under.
        let err = line("==> ERROR");
        assert_eq!(
            t.sections[err.section.unwrap()].title,
            "🎨 Ставлю из AUR 9 пакетов…"
        );
    }

    #[test]
    fn the_helper_journal_gives_the_refusals_with_their_details() {
        let r = parse_journal(JOURNAL);
        let codes: Vec<&str> = r.iter().map(|x| x.code.as_str()).collect();
        assert_eq!(
            codes,
            [
                "refused.conflict",
                "invalid request: 5 files exceed the limit 4",
                "refused.conflict"
            ]
        );
        assert_eq!(r[0].why, Why::Conflict);
        assert_eq!(
            r[0].details,
            ["aur-install-built: appmenu-glib-translator is an official repository package"]
        );
        assert_eq!(r[1].why, Why::InvalidRequest);
        // Done requests are no refusals; an echo of a known refusal counts once.
        let echo =
            "x WARN privilege: operation not executed: the helper refused: refused.conflict\n";
        assert_eq!(parse_journal(&format!("{JOURNAL}{echo}")).len(), 3);
        assert_eq!(parse_journal(echo)[0].why, Why::Conflict);
    }

    #[test]
    fn a_journal_with_nothing_to_check_against_is_told() {
        assert_eq!(journal_gap(JOURNAL), None);
        assert!(journal_gap("-- No entries --\n")
            .unwrap()
            .contains("no entries"));
        // LMDE 7, 30.12.2026: the live user may not read the system journal.
        let hint = "Hint: You are currently not seeing messages from other users and the system.\n      Users in groups 'adm', 'systemd-journal' can see all messages.\n      Pass -q to turn off this notice.\n";
        for t in [hint.to_string(), format!("{hint}-- No entries --\n")] {
            assert!(journal_gap(&t).unwrap().contains("NOT checked"), "{t}");
        }
        assert_eq!(journal_gap(&format!("{hint}{JOURNAL}")), None);
    }

    #[test]
    fn the_mate_install_of_29_12_shows_every_defect() {
        let r = report(PARTIAL, JOURNAL);
        assert_eq!(r.outcome, Outcome::Partial);
        assert_eq!(r.language.as_deref(), Some("ru"));
        // Six packages left out, with the window's reason.
        let missing: Vec<&str> = r.not_installed.iter().map(|m| m.package.as_str()).collect();
        assert_eq!(
            missing,
            [
                "ayatana-indicator-application",
                "ayatana-indicator-session",
                "ayatana-indicator-datetime",
                "ayatana-indicator-sound",
                "ayatana-indicator-notifications",
                "vala-panel-appmenu-mate"
            ]
        );
        assert!(r.not_installed[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("права администратора"));
        assert_eq!(
            r.installed,
            [
                "mate-tweak",
                "mate-indicator-applet",
                "vala-panel-appmenu-registrar"
            ]
        );
        let ni = of(&r, Kind::NotInstalled);
        assert_eq!(ni.len(), 1);
        assert!(ni[0]
            .summary
            .starts_with("6 package(s) did not install: ayatana-indicator-application"));

        // The reason is not the journal's.
        let mismatch = of(&r, Kind::ReasonMismatch);
        assert_eq!(mismatch.len(), 1, "{mismatch:?}");
        assert!(
            mismatch[0].summary.contains("refused.conflict"),
            "{}",
            mismatch[0].summary
        );
        assert!(mismatch[0].summary.contains("official repository package"));
        assert!(mismatch[0].summary.contains("5 files exceed the limit 4"));

        // The same build failed the same way twice; Ayatana tried again.
        let repeated = of(&r, Kind::Repeated);
        assert!(
            repeated
                .iter()
                .any(|f| f.summary.contains("the same failure 2 times")
                    && f.summary.contains("after building it 2 times")
                    && f.sections.iter().any(|s| s.starts_with("📋"))),
            "{repeated:#?}"
        );
        assert!(
            repeated.iter().any(|f| f.summary.contains("tried again")
                && f.summary.contains("ayatana-indicator-application")
                && f.summary.contains("failed again")),
            "{repeated:#?}"
        );

        // Contradictions: Yaru installed and missing; built not installed;
        // ✅ at the end of a partial install.
        let contra = of(&r, Kind::Contradiction);
        assert!(
            contra
                .iter()
                .any(|f| f.summary.contains("«Yaru-MATE-dark» is not on the system")),
            "{contra:#?}"
        );
        assert!(contra
            .iter()
            .any(|f| f.summary.contains("«Yaru» is not on the system")));
        assert!(contra
            .iter()
            .any(|f| f.summary.contains("vala-panel-appmenu-mate was built, but")));
        assert!(contra.iter().any(|f| f
            .summary
            .contains("ends with «✅ Готово» although 6 package(s)")));

        // The error, once, with both of its lines and both of its steps.
        let errors = of(&r, Kind::Error);
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert_eq!(errors[0].lines.len(), 2);
        assert_eq!(errors[0].sections.len(), 2);

        // Our own English lines; not the English of makepkg.
        let foreign: Vec<&str> = of(&r, Kind::ForeignLanguage)
            .iter()
            .map(|f| f.text.as_str())
            .collect();
        assert_eq!(foreign.len(), 4, "{foreign:#?}");
        assert!(
            foreign.iter().all(|t| t.starts_with("==> Rexon:")),
            "{foreign:#?}"
        );

        // Warnings of our own lines with their steps; makepkg's are notes.
        let warnings = of(&r, Kind::Warning);
        assert!(warnings
            .iter()
            .any(|f| f.text.contains("«Показать в папке»")));
        assert!(!warnings.iter().any(|f| f.text.contains("meson_version")));
        assert!(r.program_notes.iter().any(|n| n.contains("meson_version")));
        assert!(r.program_notes.iter().any(|n| n.contains("ВНИМАНИЕ")));
        assert!(judge(&r, &Require::default()).is_err());
    }

    #[test]
    fn text_copied_from_the_window_reads_the_same() {
        let file = report(PARTIAL, JOURNAL);
        let copied = report(COPIED, JOURNAL);
        assert!(copied.language_guessed);
        assert_eq!(copied.language.as_deref(), Some("ru"));
        assert_eq!(copied.outcome, file.outcome);
        let kinds = |r: &Report| r.findings.iter().map(|f| f.kind).collect::<Vec<_>>();
        assert_eq!(kinds(&copied), kinds(&file));
    }

    #[test]
    fn good_windows_have_no_findings() {
        for (name, text) in [("mate", GOOD), ("treeland", TREELAND)] {
            let r = report(text, "");
            assert_eq!(r.outcome, Outcome::Ok, "{name}: {}", render(&r));
            assert!(r.findings.is_empty(), "{name}: {}", render(&r));
            assert!(judge(&r, &Require::default()).is_ok());
        }
        // makepkg's and pacman's English and warnings are no defects.
        let r = report(TREELAND, "");
        assert!(r
            .program_notes
            .iter()
            .any(|n| n.contains("Skipping verification")));
        assert!(r.program_lines > 5);
    }

    #[test]
    fn an_unfinished_or_failed_window() {
        let cut =
            "# Rexon operation: X\n# language: ru\n🔍 Проверка\n    resolving dependencies...\n";
        assert_eq!(report(cut, "").outcome, Outcome::Unknown);
        // A ✅ of a step is not the outcome of a file that was cut off.
        let step = "# Rexon operation: X\n# language: en\n🔍 Checking\n✅ Already installed: a\n";
        assert_eq!(report(step, "").outcome, Outcome::Unknown);
        assert!(!is_finished(step));
        // The outcome before `# continued:` is the earlier part's.
        let done = format!("{step}# finished: Finished ✅\n");
        assert!(is_finished(&done));
        assert_eq!(report(&done, "").outcome, Outcome::Ok);
        let again = format!("{done}# continued: Updating the system\n🔄 Updating\n");
        assert!(!is_finished(&again));
        assert_eq!(report(&again, "").outcome, Outcome::Unknown);
        assert_eq!(
            report(&format!("{again}# finished: Error\n"), "").outcome,
            Outcome::Failed
        );
        let failed = "🔍 Проверка\n    error: failed to commit transaction (conflicting files)\n❌ Установить не удалось\n";
        let r = report(failed, "");
        assert_eq!(r.outcome, Outcome::Failed);
        assert_eq!(of(&r, Kind::Error).len(), 2);
        let status = "# Rexon operation: X\n🔍 Проверка\n✅ Готово\n# finished: Ошибка\n";
        assert_eq!(report(status, "").outcome, Outcome::Failed);
    }

    #[test]
    fn requirements_allow_what_they_name() {
        let r = report(PARTIAL, JOURNAL);
        let all: Vec<String> = r.findings.iter().map(|f| f.text.clone()).collect();
        let req = Require {
            outcome: Outcome::Unknown,
            allow: all,
        };
        assert!(judge(&r, &req).is_ok());
        let only_outcome = Require {
            outcome: Outcome::Warnings,
            allow: r.findings.iter().map(|f| f.text.clone()).collect(),
        };
        let e = judge(&r, &only_outcome).unwrap_err();
        assert!(e.contains("outcome partial"), "{e}");
        let warn = "🔍 Проверка\n⚠️ «Показать в папке» сейчас открывает caja\n✅ Готово\n";
        let w = report(warn, "");
        assert_eq!(w.outcome, Outcome::Warnings);
        let allowed = Require {
            outcome: Outcome::Warnings,
            allow: vec!["«Показать в папке»".into()],
        };
        assert!(judge(&w, &allowed).is_ok());
    }

    #[test]
    fn languages_other_than_russian() {
        // Latin-script languages: two English words betray a line.
        assert!(foreign("✅ All packages are installed", "de", false));
        assert!(!foreign("✅ Alle Pakete sind installiert", "de", false));
        assert!(!foreign("anything at all", "en", false));
        // Package names, paths and quoted names are not words.
        assert!(!foreign("🎨 vala-panel-appmenu-mate", "ru", false));
        assert!(!foreign("  ⚠️ «Yaru» — «mate»", "ru", false));
        assert!(foreign("==> Rexon: building x-y", "ru", true));
        assert!(!foreign("==> Rexon: собираю x-y", "ru", true));
        assert_eq!(base_language("ru_RU.UTF-8"), "ru");
    }

    #[test]
    fn the_report_reads_for_a_person_and_as_json() {
        let r = report(PARTIAL, JOURNAL);
        let text = render(&r);
        assert!(
            text.contains("outcome: PARTIAL — the window ends with «✅ Готово»"),
            "{text}"
        );
        assert!(text.contains("not installed (6): ayatana-indicator-application"));
        assert!(text.contains("[reason_mismatch]"));
        assert!(text.contains("step: 🎨 Ставлю из AUR 9 пакетов… → 📋"));
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["outcome"], "partial");
        assert_eq!(json["not_installed"].as_array().unwrap().len(), 6);
        assert!(json["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["kind"] == "reason_mismatch"));
    }

    #[test]
    fn the_newest_file_of_a_folder() {
        let dir =
            std::env::temp_dir().join(format!("brighella-install-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("20261229-100000-a.log"), "a").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("20261229-110000-b.log"), "b").unwrap();
        std::fs::write(dir.join("notes.txt"), "c").unwrap();
        assert_eq!(
            newest(&dir, "*.log").unwrap().file_name().unwrap(),
            "20261229-110000-b.log"
        );
        assert!(newest(&dir, "*.none").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
