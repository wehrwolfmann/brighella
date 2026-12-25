//! `brighella weblate-watch` — the strings still waiting in our translations
//! on a Weblate (Hosted Weblate by default): the statistics of each
//! translation and every unit that is untranslated or needs editing (fuzzy),
//! with `--since-last` only those not shown before.
//!
//! READ ONLY: every call is a `GET` of the REST API (`/api/translations/
//! P/C/L/statistics/` and `/units/?q=state:<translated`, page by page). The
//! API key comes from the keyring ([`crate::secret`]) and goes to curl in a
//! config on its stdin, never in its arguments, the output or an error.
//!
//! A translation whose list could not be read to the end is `incomplete`:
//! what was read is shown, and `--since-last` does not move its memory, so
//! nothing is lost for the next run.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::secret::{self, Attributes, Lookup, Secret};

pub const DEFAULT_HOST: &str = "hosted.weblate.org";
/// The query of the units still waiting: empty (0) and needs editing (10).
pub const PENDING_QUERY: &str = "state:<translated";
/// Source and target are cut to this many characters in the text report.
pub const CUT: usize = 120;

const USAGE: &str = "usage: brighella weblate-watch [--config FILE] [--json] [--since-last] [--tsv FILE] [--state FILE] [--no-save]";

// ---------------------------------------------------------------- config

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// The Weblate of components that name none.
    pub host: String,
    /// Seconds one call may take.
    pub timeout_s: u64,
    /// Tries of one call (network errors, 429, 5xx, a cut-off answer).
    pub attempts: u32,
    /// Seconds between tries.
    pub retry_delay_s: u64,
    /// At most this many pages of units per translation.
    pub max_pages: usize,
    pub tools: Tools,
    pub component: Vec<Component>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            host: DEFAULT_HOST.into(),
            timeout_s: 60,
            attempts: 4,
            retry_delay_s: 5,
            max_pages: 50,
            tools: Tools::default(),
            component: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Tools {
    pub curl: String,
    pub secret_tool: String,
}

impl Default for Tools {
    fn default() -> Self {
        Tools {
            curl: "curl".into(),
            secret_tool: "secret-tool".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub project: String,
    pub component: String,
    pub lang: String,
    /// Default: the config's `host`.
    #[serde(default)]
    pub host: Option<String>,
    /// The key's attributes in the keyring; default `{ service = HOST }`.
    #[serde(default)]
    pub secret: Option<Attributes>,
}

impl Component {
    pub fn host<'a>(&'a self, cfg: &'a Config) -> &'a str {
        self.host.as_deref().unwrap_or(&cfg.host)
    }

    pub fn attrs(&self, cfg: &Config) -> Attributes {
        self.secret.clone().unwrap_or_else(|| {
            Attributes::from([("service".to_string(), self.host(cfg).to_string())])
        })
    }

    /// `HOST/PROJECT/COMPONENT/LANG`: the key of its memory and its name.
    pub fn key(&self, cfg: &Config) -> String {
        format!(
            "{}/{}/{}/{}",
            self.host(cfg),
            self.project,
            self.component,
            self.lang
        )
    }

    fn api(&self, cfg: &Config, what: &str) -> String {
        format!(
            "https://{}/api/translations/{}/{}/{}/{what}",
            self.host(cfg),
            enc(&self.project),
            enc(&self.component),
            enc(&self.lang)
        )
    }
}

pub fn load_config(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let cfg: Config = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    if cfg.component.is_empty() {
        return Err(format!("{}: no [[component]]", path.display()));
    }
    Ok(cfg)
}

/// Percent-encodes everything but the unreserved characters.
fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

// ---------------------------------------------------------------- transport

/// Why a call gave no JSON.
#[derive(Debug, Clone, PartialEq)]
pub enum Fail {
    /// Worth another try: the network, a timeout, 429, 5xx, a cut-off body.
    Transient(String),
    /// Not: 401, 403, 404, …
    Permanent(String),
}

impl Fail {
    fn text(&self) -> &str {
        match self {
            Fail::Transient(s) | Fail::Permanent(s) => s,
        }
    }
}

/// One `GET` of a JSON document (one try).
pub trait Get {
    fn get(&self, url: &str) -> Result<Value, Fail>;
}

/// `GET` through curl: the key in a config on curl's stdin, the HTTP status
/// from `--write-out`.
pub struct Curl<'a> {
    pub curl: &'a str,
    pub timeout_s: u64,
    pub key: &'a Secret,
}

impl Get for Curl<'_> {
    fn get(&self, url: &str) -> Result<Value, Fail> {
        let scrub = |t: &str| -> String {
            let t: String = self.key.redact(t).chars().take(200).collect();
            t.replace('\n', " ").trim().to_string()
        };
        let conf = format!(
            "header = \"Authorization: Token {}\"\n",
            self.key.expose().replace(['"', '\\', '\n', '\r'], "")
        );
        let child = Command::new(self.curl)
            .args([
                "-sS",
                "--max-time",
                &self.timeout_s.max(1).to_string(),
                "-H",
                "Accept: application/json",
                "--config",
                "-",
                "--write-out",
                "\n%{http_code}",
                url,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => return Err(Fail::Permanent(format!("{}: {e}", self.curl))),
        };
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(conf.as_bytes());
        }
        let out = match child.wait_with_output() {
            Ok(o) => o,
            Err(e) => return Err(Fail::Transient(format!("{}: {e}", self.curl))),
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        let (body, code) = stdout.rsplit_once('\n').unwrap_or(("", stdout.as_ref()));
        let code: u16 = code.trim().parse().unwrap_or(0);
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(Fail::Transient(format!(
                "curl exit {}: {}",
                out.status.code().unwrap_or(-1),
                scrub(&err)
            )));
        }
        if code != 200 {
            let detail = serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|v| v["detail"].as_str().map(str::to_string))
                .unwrap_or_else(|| body.chars().take(120).collect());
            let msg = format!("HTTP {code}: {}", scrub(&detail));
            return Err(if code == 429 || code >= 500 || code == 0 {
                Fail::Transient(msg)
            } else {
                Fail::Permanent(msg)
            });
        }
        serde_json::from_str(body).map_err(|e| Fail::Transient(format!("cut-off or not JSON: {e}")))
    }
}

/// A `GET` tried up to `attempts` times, with a pause, while it fails in a
/// way worth trying again.
fn get_retry(g: &dyn Get, url: &str, attempts: u32, delay: Duration) -> Result<Value, String> {
    let mut last = String::new();
    for n in 1..=attempts.max(1) {
        match g.get(url) {
            Ok(v) => return Ok(v),
            Err(Fail::Permanent(e)) => return Err(e),
            Err(f) => last = f.text().to_string(),
        }
        if n < attempts {
            std::thread::sleep(delay);
        }
    }
    Err(format!("{last} (after {} tries)", attempts.max(1)))
}

// ---------------------------------------------------------------- model

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Stats {
    pub total: u64,
    pub translated: u64,
    pub translated_percent: f64,
    pub fuzzy: u64,
    pub failing: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Unit {
    pub id: u64,
    /// `untranslated` or `needs-editing`.
    pub state: &'static str,
    pub context: String,
    /// Plural forms joined with ` | `.
    pub source: String,
    pub target: String,
    pub location: String,
    pub note: String,
    pub web_url: String,
    /// Not shown by an earlier `--since-last` run.
    pub new: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Translation {
    pub key: String,
    pub url: String,
    pub stats: Option<Stats>,
    /// Every unit waiting (read so far, when incomplete).
    pub pending: usize,
    pub untranslated: usize,
    pub needs_editing: usize,
    /// The units the report lists: all of them, or with `--since-last` only
    /// the new ones.
    pub units: Vec<Unit>,
    /// Why not every page or the statistics could be read.
    pub incomplete: Option<String>,
}

fn forms(v: &Value) -> String {
    match v {
        Value::Array(a) => a
            .iter()
            .map(|x| x.as_str().unwrap_or_default())
            .collect::<Vec<_>>()
            .join(" | "),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

fn parse_unit(v: &Value) -> Option<Unit> {
    let id = v["id"].as_u64()?;
    let st = v["state"].as_u64().unwrap_or(0);
    let state = if st >= 20 {
        return None;
    } else if st == 10 || v["fuzzy"].as_bool() == Some(true) {
        "needs-editing"
    } else {
        "untranslated"
    };
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    Some(Unit {
        id,
        state,
        context: s("context"),
        source: forms(&v["source"]),
        target: forms(&v["target"]),
        location: s("location"),
        note: s("note"),
        web_url: s("web_url"),
        new: true,
    })
}

fn parse_stats(v: &Value) -> Option<Stats> {
    Some(Stats {
        total: v["total"].as_u64()?,
        translated: v["translated"].as_u64().unwrap_or(0),
        translated_percent: v["translated_percent"].as_f64().unwrap_or(0.0),
        fuzzy: v["fuzzy"].as_u64().unwrap_or(0),
        failing: v["failing"].as_u64().unwrap_or(0),
    })
}

/// The host of an absolute URL.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map(|x| x.1).unwrap_or(url);
    rest.split(['/', '?']).next().unwrap_or_default()
}

/// Reads one translation: its statistics and every unit waiting.
pub fn read_translation(
    cfg: &Config,
    c: &Component,
    g: &dyn Get,
) -> (Option<Stats>, Vec<Unit>, Option<String>) {
    let delay = Duration::from_secs(cfg.retry_delay_s);
    let mut problems: Vec<String> = Vec::new();
    let stats = match get_retry(g, &c.api(cfg, "statistics/"), cfg.attempts, delay) {
        Ok(v) => {
            let s = parse_stats(&v);
            if s.is_none() {
                problems.push("statistics: no `total` in the answer".into());
            }
            s
        }
        Err(e) => {
            problems.push(format!("statistics: {e}"));
            None
        }
    };
    let mut units = Vec::new();
    let mut seen = BTreeSet::new();
    let mut url = format!("{}?q={}", c.api(cfg, "units/"), enc(PENDING_QUERY));
    let mut count: Option<u64> = None;
    let mut page = 0;
    loop {
        page += 1;
        if page > cfg.max_pages {
            problems.push(format!("units: more than {} pages", cfg.max_pages));
            break;
        }
        let v = match get_retry(g, &url, cfg.attempts, delay) {
            Ok(v) => v,
            Err(e) => {
                problems.push(format!("units page {page}: {e}"));
                break;
            }
        };
        let Some(results) = v["results"].as_array() else {
            problems.push(format!("units page {page}: no `results` in the answer"));
            break;
        };
        if count.is_none() {
            count = v["count"].as_u64();
        }
        for r in results {
            if let Some(u) = parse_unit(r) {
                if seen.insert(u.id) {
                    units.push(u);
                }
            }
        }
        match v["next"].as_str() {
            Some(next) if !next.is_empty() => {
                // The key goes only to the host it belongs to.
                if host_of(next) != c.host(cfg) || !next.starts_with("https://") {
                    problems.push(format!("units: next page on another host ({next})"));
                    break;
                }
                url = next.to_string();
            }
            _ => break,
        }
    }
    // No `count` (newer Weblate may leave it out) is no problem: every page
    // up to the last `next` was read, and that is the whole list.
    if problems.is_empty() {
        if let Some(n) = count.filter(|&n| n as usize != units.len()) {
            problems.push(format!(
                "units: the answer promised {n}, the pages held {}",
                units.len()
            ));
        }
    }
    let why = (!problems.is_empty()).then(|| problems.join("; "));
    (stats, units, why)
}

// ---------------------------------------------------------------- memory

/// What `--since-last` remembers: per translation, the ids of the units
/// waiting at the last complete run (all of them were shown by then). A
/// unit translated since drops out; if it comes back, it is new again.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct State {
    pub version: u32,
    pub translations: BTreeMap<String, Seen>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Seen {
    pub ids: BTreeSet<u64>,
    /// Unix seconds of the run that wrote it.
    pub at: u64,
}

pub fn default_state() -> PathBuf {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    match std::env::var("XDG_CACHE_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => home.join(".cache"),
    }
    .join("brighella/weblate-state.json")
}

pub fn default_config() -> PathBuf {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => home.join(".config"),
    }
    .join("brighella/weblate.toml")
}

pub fn load_state(path: &Path) -> Result<State, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub fn save_state(path: &Path, s: &State) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text + "\n").map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------- the run

/// Reads every translation of the config. With `since_last`, marks and keeps
/// only the units not in `state`, and returns the state to save (complete
/// translations move, incomplete ones keep their old memory).
pub fn watch<'g>(
    cfg: &Config,
    getter: &dyn Fn(&Component) -> Result<&'g dyn Get, String>,
    state: &State,
    since_last: bool,
) -> (Vec<Translation>, State) {
    let mut out = Vec::new();
    let mut next = state.clone();
    next.version = 1;
    for c in &cfg.component {
        let key = c.key(cfg);
        let url = format!(
            "https://{}/translate/{}/{}/{}/?q={}",
            c.host(cfg),
            enc(&c.project),
            enc(&c.component),
            enc(&c.lang),
            enc(PENDING_QUERY)
        );
        let (stats, mut units, incomplete) = match getter(c) {
            Ok(g) => read_translation(cfg, c, g),
            Err(e) => (None, Vec::new(), Some(e)),
        };
        let old = state.translations.get(&key);
        for u in &mut units {
            u.new = old.is_none_or(|s| !s.ids.contains(&u.id));
        }
        let pending = units.len();
        let untranslated = units.iter().filter(|u| u.state == "untranslated").count();
        if incomplete.is_none() {
            next.translations.insert(
                key.clone(),
                Seen {
                    ids: units.iter().map(|u| u.id).collect(),
                    at: now(),
                },
            );
        }
        if since_last {
            units.retain(|u| u.new);
        }
        out.push(Translation {
            key,
            url,
            stats,
            pending,
            untranslated,
            needs_editing: pending - untranslated,
            units,
            incomplete,
        });
    }
    (out, next)
}

fn cut(s: &str, n: usize) -> String {
    let one = s.replace(['\n', '\t'], " ");
    if one.chars().count() <= n {
        one
    } else {
        let mut c: String = one.chars().take(n - 1).collect();
        c.push('…');
        c
    }
}

pub fn render_text(ts: &[Translation], since_last: bool) -> String {
    let mut o = String::new();
    let (mut pending, mut new, mut bad) = (0, 0, 0);
    for t in ts {
        o.push_str(&format!("== {}", t.key));
        if t.incomplete.is_some() {
            o.push_str("  [incomplete]");
        }
        o.push('\n');
        match &t.stats {
            Some(s) => o.push_str(&format!(
                "   {} strings, {:.1}% translated, {} fuzzy, {} failing checks\n",
                s.total, s.translated_percent, s.fuzzy, s.failing
            )),
            None => o.push_str("   statistics: not read\n"),
        }
        let new_here = if since_last {
            t.units.len()
        } else {
            t.units.iter().filter(|u| u.new).count()
        };
        o.push_str(&format!(
            "   waiting: {} untranslated, {} needs editing",
            t.untranslated, t.needs_editing
        ));
        if since_last {
            o.push_str(&format!(" — {new_here} new since the last run"));
        }
        o.push('\n');
        if let Some(why) = &t.incomplete {
            o.push_str(&format!("   ! incomplete: {why}\n"));
        }
        for u in &t.units {
            o.push_str(&format!("   #{} {}", u.id, u.state));
            if !u.context.is_empty() {
                o.push_str(&format!("  ctx: {}", cut(&u.context, 60)));
            }
            if !u.location.is_empty() {
                o.push_str(&format!("  at {}", cut(&u.location, 80)));
            }
            o.push('\n');
            o.push_str(&format!("      source: {}\n", cut(&u.source, CUT)));
            if !u.target.is_empty() {
                o.push_str(&format!("      target: {}\n", cut(&u.target, CUT)));
            }
        }
        if !t.units.is_empty() || t.pending > 0 {
            o.push_str(&format!("   {}\n", t.url));
        }
        pending += t.pending;
        new += new_here;
        bad += t.incomplete.is_some() as usize;
    }
    o.push_str(&format!(
        "{} translation{}: {pending} strings waiting",
        ts.len(),
        if ts.len() == 1 { "" } else { "s" }
    ));
    if since_last {
        o.push_str(&format!(", {new} new"));
    }
    o.push_str(&format!(", {bad} incomplete\n"));
    o
}

/// `id\tsource\ttarget` per unit listed; tabs, newlines and backslashes
/// escaped as `\t`, `\n`, `\\`.
pub fn render_tsv(ts: &[Translation]) -> String {
    let esc = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('\t', "\\t")
            .replace('\r', "")
            .replace('\n', "\\n")
    };
    let mut o = String::new();
    for t in ts {
        for u in &t.units {
            o.push_str(&format!(
                "{}\t{}\t{}\n",
                u.id,
                esc(&u.source),
                esc(&u.target)
            ));
        }
    }
    o
}

// ---------------------------------------------------------------- main

pub fn main(args: &[String]) -> i32 {
    let mut config: Option<PathBuf> = None;
    let mut state_path = default_state();
    let mut tsv: Option<PathBuf> = None;
    let (mut json, mut since_last, mut save) = (false, false, true);
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a, None),
        };
        let mut value = || -> Option<String> {
            inline.clone().or_else(|| {
                i += 1;
                args.get(i).cloned()
            })
        };
        match flag {
            "--config" | "--state" | "--tsv" => {
                let Some(v) = value() else {
                    eprintln!("weblate-watch: {flag} needs a file\n{USAGE}");
                    return 2;
                };
                let p = PathBuf::from(v);
                match flag {
                    "--config" => config = Some(p),
                    "--state" => state_path = p,
                    _ => tsv = Some(p),
                }
            }
            "--json" => json = true,
            "--since-last" => since_last = true,
            "--no-save" => save = false,
            "-h" | "--help" => {
                eprintln!("{USAGE}\n(see docs/robot.md, \"Strings waiting on Weblate\")");
                return 0;
            }
            _ => {
                eprintln!("weblate-watch: unknown argument {a}\n{USAGE}");
                return 2;
            }
        }
        i += 1;
    }
    let path = config.unwrap_or_else(default_config);
    let cfg = match load_config(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("weblate-watch: {e}");
            return 2;
        }
    };
    let state = if since_last {
        match load_state(&state_path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("weblate-watch: {e}");
                return 2;
            }
        }
    } else {
        State::default()
    };
    // Keys: looked up once per attribute set, before any call.
    let mut keys: BTreeMap<Attributes, Secret> = BTreeMap::new();
    for c in &cfg.component {
        let attrs = c.attrs(&cfg);
        if keys.contains_key(&attrs) {
            continue;
        }
        match secret::lookup(&cfg.tools.secret_tool, &attrs, Duration::from_secs(30)) {
            Lookup::Found(k) => {
                keys.insert(attrs, k);
            }
            Lookup::Missing => {
                eprintln!(
                    "weblate-watch: no API key in the keyring ({}) for {}; store yours (Weblate: profile → API access) with\n  secret-tool store --label='Weblate API key' {}",
                    secret::describe(&attrs),
                    c.key(&cfg),
                    attrs.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(" ")
                );
                return 2;
            }
            Lookup::Unavailable(why) => {
                eprintln!(
                    "weblate-watch: cannot read the keyring ({}): {why}",
                    secret::describe(&attrs)
                );
                return 2;
            }
        }
    }
    let curls: BTreeMap<&Attributes, Curl> = keys
        .iter()
        .map(|(a, k)| {
            let c = Curl {
                curl: &cfg.tools.curl,
                timeout_s: cfg.timeout_s,
                key: k,
            };
            (a, c)
        })
        .collect();
    let getter = |c: &Component| match curls.get(&c.attrs(&cfg)) {
        Some(g) => Ok(g as &dyn Get),
        None => Err("no key".to_string()),
    };
    let (ts, next) = watch(&cfg, &getter, &state, since_last);
    // The last line of defence: no key in anything printed or written.
    let scrub = |t: String| keys.values().fold(t, |t, k| k.redact(&t));
    let report = if json {
        let v = serde_json::json!({ "since_last": since_last, "translations": ts });
        serde_json::to_string_pretty(&v).unwrap_or_default() + "\n"
    } else {
        render_text(&ts, since_last)
    };
    // A closed pipe (`| head`) is not an error worth a panic.
    let _ = std::io::stdout().write_all(scrub(report).as_bytes());
    if let Some(p) = &tsv {
        if let Err(e) = std::fs::write(p, scrub(render_tsv(&ts))) {
            eprintln!("weblate-watch: {}: {e}", p.display());
            return 2;
        }
    }
    if since_last && save {
        if let Err(e) = save_state(&state_path, &next) {
            eprintln!("weblate-watch: {e}");
            return 2;
        }
    }
    if ts.iter().any(|t| t.incomplete.is_some()) {
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::shell_quote as q;
    use std::cell::RefCell;

    /// Answers by URL from a table; a URL missing from it is a network error.
    /// Each answer can fail its first few tries.
    struct Table {
        pages: BTreeMap<String, Result<Value, Fail>>,
        flaky: RefCell<BTreeMap<String, u32>>,
        calls: RefCell<Vec<String>>,
    }

    impl Table {
        fn new(pages: &[(&str, &str)]) -> Table {
            Table {
                pages: pages
                    .iter()
                    .map(|(u, b)| {
                        let v = serde_json::from_str(b)
                            .map_err(|e| Fail::Transient(format!("cut-off: {e}")));
                        (u.to_string(), v)
                    })
                    .collect(),
                flaky: RefCell::new(BTreeMap::new()),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl Get for Table {
        fn get(&self, url: &str) -> Result<Value, Fail> {
            self.calls.borrow_mut().push(url.to_string());
            if let Some(n) = self.flaky.borrow_mut().get_mut(url) {
                if *n > 0 {
                    *n -= 1;
                    return Err(Fail::Transient("connection reset".into()));
                }
            }
            self.pages
                .get(url)
                .cloned()
                .unwrap_or_else(|| Err(Fail::Transient(format!("no route: {url}"))))
        }
    }

    const BASE: &str =
        "https://hosted.weblate.org/api/translations/faugus-launcher/faugus-launcher/ru/";
    const STATS: &str =
        r#"{"total":437,"translated":430,"translated_percent":98.4,"fuzzy":2,"failing":6}"#;

    fn units_url() -> String {
        format!("{BASE}units/?q=state%3A%3Ctranslated")
    }

    fn unit(id: u64, state: u64, src: &str, tgt: &str) -> String {
        serde_json::json!({
            "id": id, "state": state, "fuzzy": state == 10, "context": format!("ctx{id}"),
            "source": [src], "target": [tgt], "location": format!("faugus/launcher.py:{id}"),
            "note": "", "web_url": format!("https://hosted.weblate.org/translate/x/?checksum={id}")
        })
        .to_string()
    }

    fn page(count: u64, next: Option<&str>, units: &[String]) -> String {
        format!(
            r#"{{"count":{count},"next":{},"previous":null,"results":[{}]}}"#,
            next.map(|n| format!("\"{n}\"")).unwrap_or("null".into()),
            units.join(",")
        )
    }

    fn cfg() -> Config {
        let mut c: Config = toml::from_str(
            "[[component]]\nproject = \"faugus-launcher\"\ncomponent = \"faugus-launcher\"\nlang = \"ru\"\n",
        )
        .unwrap();
        c.retry_delay_s = 0;
        c
    }

    fn run_table(t: &Table, state: &State, since: bool) -> (Vec<Translation>, State) {
        let getter = |_: &Component| Ok(t as &dyn Get);
        watch(&cfg(), &getter, state, since)
    }

    fn two_pages() -> Table {
        let p2 = format!("{BASE}units/?page=2&q=state%3A%3Ctranslated");
        Table::new(&[
            (&format!("{BASE}statistics/"), STATS),
            (
                &units_url(),
                &page(
                    3,
                    Some(&p2),
                    &[
                        unit(1, 0, "Play", ""),
                        unit(2, 10, "Stop the game\nnow", "Остановить"),
                    ],
                ),
            ),
            (&p2, &page(3, None, &[unit(3, 0, &"x".repeat(300), "")])),
        ])
    }

    #[test]
    fn two_pages_with_fuzzy_are_read_whole() {
        let t = two_pages();
        let (ts, _) = run_table(&t, &State::default(), false);
        let tr = &ts[0];
        assert_eq!(tr.incomplete, None);
        assert_eq!(
            tr.key,
            "hosted.weblate.org/faugus-launcher/faugus-launcher/ru"
        );
        assert_eq!((tr.pending, tr.untranslated, tr.needs_editing), (3, 2, 1));
        let s = tr.stats.as_ref().unwrap();
        assert_eq!((s.total, s.fuzzy, s.failing), (437, 2, 6));
        assert_eq!(tr.units[1].state, "needs-editing");
        assert_eq!(tr.units[1].location, "faugus/launcher.py:2");
        let text = render_text(&ts, false);
        assert!(
            text.contains("437 strings, 98.4% translated, 2 fuzzy, 6 failing checks"),
            "{text}"
        );
        assert!(
            text.contains("#2 needs-editing  ctx: ctx2  at faugus/launcher.py:2"),
            "{text}"
        );
        assert!(text.contains("source: Stop the game now"), "{text}");
        assert!(text.contains("target: Остановить"), "{text}");
        // 300 characters are cut to 120.
        let long = text.lines().find(|l| l.contains("xxxx")).unwrap();
        assert_eq!(
            long.trim().trim_start_matches("source: ").chars().count(),
            CUT
        );
        assert!(
            text.ends_with("1 translation: 3 strings waiting, 0 incomplete\n"),
            "{text}"
        );
        let tsv = render_tsv(&ts);
        assert_eq!(tsv.lines().count(), 3);
        assert_eq!(
            tsv.lines().nth(1).unwrap(),
            "2\tStop the game\\nnow\tОстановить"
        );
        assert_eq!(tsv.lines().nth(2).unwrap().len(), 2 + 300 + 1);
    }

    #[test]
    fn nothing_waiting_is_said_plainly() {
        let t = Table::new(&[
            (
                &format!("{BASE}statistics/"),
                r#"{"total":437,"translated":437,"translated_percent":100.0,"fuzzy":0,"failing":6}"#,
            ),
            (&units_url(), &page(0, None, &[])),
        ]);
        let (ts, st) = run_table(&t, &State::default(), true);
        assert_eq!(ts[0].incomplete, None);
        assert!(ts[0].units.is_empty());
        let text = render_text(&ts, true);
        assert!(
            text.contains("waiting: 0 untranslated, 0 needs editing — 0 new"),
            "{text}"
        );
        assert!(st.translations[&ts[0].key].ids.is_empty());
        assert_eq!(render_tsv(&ts), "");
    }

    #[test]
    fn a_page_lost_for_good_is_incomplete_and_keeps_the_memory() {
        let p2 = format!("{BASE}units/?page=2&q=state%3A%3Ctranslated");
        let t = Table::new(&[
            (&format!("{BASE}statistics/"), STATS),
            (
                &units_url(),
                &page(3, Some(&p2), &[unit(1, 0, "Play", ""), unit(2, 0, "B", "")]),
            ),
            // The second page comes cut off, every time.
            (&p2, r#"{"count":3,"next":null,"results":[{"id":3"#),
        ]);
        let old = State {
            version: 1,
            translations: BTreeMap::from([(
                "hosted.weblate.org/faugus-launcher/faugus-launcher/ru".to_string(),
                Seen {
                    ids: BTreeSet::from([1, 9]),
                    at: 5,
                },
            )]),
        };
        let (ts, st) = run_table(&t, &old, true);
        let why = ts[0].incomplete.as_deref().unwrap();
        assert!(
            why.contains("units page 2") && why.contains("after 4 tries"),
            "{why}"
        );
        assert_eq!(t.calls.borrow().iter().filter(|u| **u == p2).count(), 4);
        // What was read is shown; the memory is left as it was.
        assert_eq!(
            ts[0].units.iter().map(|u| u.id).collect::<Vec<_>>(),
            vec![2]
        );
        assert_eq!(st, State { version: 1, ..old });
        let text = render_text(&ts, true);
        assert!(
            text.contains("[incomplete]") && text.contains("1 incomplete"),
            "{text}"
        );
    }

    #[test]
    fn fewer_units_than_promised_is_incomplete() {
        let t = Table::new(&[
            (&format!("{BASE}statistics/"), STATS),
            (&units_url(), &page(5, None, &[unit(1, 0, "Play", "")])),
        ]);
        let (ts, _) = run_table(&t, &State::default(), false);
        assert!(ts[0].incomplete.as_deref().unwrap().contains("promised 5"));
    }

    #[test]
    fn a_flaky_network_is_tried_again() {
        let t = two_pages();
        t.flaky.borrow_mut().insert(units_url(), 2);
        let (ts, _) = run_table(&t, &State::default(), false);
        assert_eq!(ts[0].incomplete, None);
        assert_eq!(ts[0].pending, 3);
    }

    #[test]
    fn a_next_page_on_another_host_is_not_followed() {
        let evil = "https://evil.example/api/units/?page=2";
        let t = Table::new(&[
            (&format!("{BASE}statistics/"), STATS),
            (
                &units_url(),
                &page(2, Some(evil), &[unit(1, 0, "Play", "")]),
            ),
        ]);
        let (ts, _) = run_table(&t, &State::default(), false);
        assert!(ts[0]
            .incomplete
            .as_deref()
            .unwrap()
            .contains("another host"));
        assert!(!t.calls.borrow().iter().any(|u| u.contains("evil")));
    }

    #[test]
    fn since_last_shows_only_new_units_and_forgets_translated_ones() {
        // First run: everything is new.
        let (ts, st1) = run_table(&two_pages(), &State::default(), true);
        assert_eq!(ts[0].units.len(), 3);
        // Second run, same strings: nothing new, the counts stay.
        let (ts, st2) = run_table(&two_pages(), &st1, true);
        assert!(ts[0].units.is_empty());
        assert_eq!(ts[0].pending, 3);
        assert!(render_text(&ts, true).contains("— 0 new since the last run"));
        // Third: 1 got translated, 4 appeared.
        let t = Table::new(&[
            (&format!("{BASE}statistics/"), STATS),
            (
                &units_url(),
                &page(
                    3,
                    None,
                    &[
                        unit(2, 10, "S", "О"),
                        unit(3, 0, "x", ""),
                        unit(4, 0, "New one", ""),
                    ],
                ),
            ),
        ]);
        let (ts, st3) = run_table(&t, &st2, true);
        assert_eq!(
            ts[0].units.iter().map(|u| u.id).collect::<Vec<_>>(),
            vec![4]
        );
        assert_eq!(st3.translations[&ts[0].key].ids, BTreeSet::from([2, 3, 4]));
        // Without --since-last every unit is listed, the new ones marked.
        let (ts, _) = run_table(&two_pages(), &st3, false);
        assert_eq!(ts[0].units.len(), 3);
        assert_eq!(ts[0].units.iter().filter(|u| u.new).count(), 1); // id 1 came back
                                                                     // The memory round-trips through its file.
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/weblate-tests/state-{}/w.json",
            std::process::id()
        ));
        save_state(&p, &st3).unwrap();
        assert_eq!(load_state(&p).unwrap(), st3);
        assert_eq!(
            load_state(&p.with_file_name("none.json")).unwrap(),
            State::default()
        );
    }

    // ---- through curl and secret-tool stand-ins

    fn dir(name: &str) -> PathBuf {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/weblate-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn script(d: &Path, name: &str, body: &str) -> String {
        let p = d.join(name);
        crate::test_support::write_script(&p, &format!("#!/bin/sh\n{body}\n"));
        p.to_string_lossy().into_owned()
    }

    const KEY: &str = "wlu_SECRET0123456789abcdef";

    #[test]
    fn the_key_goes_on_stdin_and_never_into_args_output_or_errors() {
        let d = dir("curl");
        let stats = d.join("stats.json");
        std::fs::write(&stats, STATS).unwrap();
        let units = d.join("units.json");
        std::fs::write(&units, page(1, None, &[unit(7, 0, "Play", "")])).unwrap();
        let args = d.join("args.txt");
        let stdin = d.join("stdin.txt");
        // A curl that writes down what it got, and answers by URL; a page it
        // does not know is a 401 that echoes the header back (as a careless
        // server could).
        let curl = script(
            &d,
            "curl",
            &format!(
                "echo \"$*\" >> {a}\ncat >> {s}\nfor u; do :; done\ncase \"$u\" in\n  *statistics/) cat {st}; printf '\\n200' ;;\n  *units/*) cat {un}; printf '\\n200' ;;\n  *) printf '{{\"detail\":\"bad token {KEY}\"}}\\n401' ;;\nesac",
                a = q(&args.to_string_lossy()),
                s = q(&stdin.to_string_lossy()),
                st = q(&stats.to_string_lossy()),
                un = q(&units.to_string_lossy())
            ),
        );
        let key = Secret::new(KEY);
        let g = Curl {
            curl: &curl,
            timeout_s: 5,
            key: &key,
        };
        let c = cfg();
        let (s, u, why) = read_translation(&c, &c.component[0], &g);
        assert_eq!(why, None);
        assert_eq!(s.unwrap().total, 437);
        assert_eq!(u[0].id, 7);
        let argv = std::fs::read_to_string(&args).unwrap();
        assert!(!argv.contains(KEY), "the key in curl's arguments: {argv}");
        assert!(argv.contains("state%3A%3Ctranslated"), "{argv}");
        let si = std::fs::read_to_string(&stdin).unwrap();
        assert!(si.contains(&format!("Authorization: Token {KEY}")), "{si}");
        // A 401 is not tried again, and its message is scrubbed.
        let e = g.get("https://hosted.weblate.org/api/other/").unwrap_err();
        assert!(
            matches!(&e, Fail::Permanent(m) if m.contains("HTTP 401") && m.contains("***") && !m.contains(KEY)),
            "{e:?}"
        );
    }

    #[test]
    fn main_without_a_key_stops_before_any_call() {
        let d = dir("nokey");
        let st = script(&d, "secret-tool", "exit 1");
        let called = d.join("called");
        let curl = script(
            &d,
            "curl",
            &format!("touch {}; exit 7", q(&called.to_string_lossy())),
        );
        let conf = d.join("weblate.toml");
        std::fs::write(
            &conf,
            format!(
                "[tools]\ncurl = \"{curl}\"\nsecret_tool = \"{st}\"\n[[component]]\nproject = \"p\"\ncomponent = \"c\"\nlang = \"ru\"\n"
            ),
        )
        .unwrap();
        let code = main(&["--config".into(), conf.to_string_lossy().into_owned()]);
        assert_eq!(code, 2);
        assert!(!called.exists(), "curl was called without a key");
        // (The message itself: tests/weblate_watch.rs.)
    }

    /// Pages without `count` (newer Weblate leaves it out), followed by
    /// `next` to the end: the list is whole, the memory moves.
    #[test]
    fn pages_without_a_count_read_to_the_end_are_whole() {
        let p2 = format!("{BASE}units/?page=2&q=state%3A%3Ctranslated");
        let no_count = |next: Option<&str>, units: &[String]| {
            format!(
                r#"{{"next":{},"previous":null,"results":[{}]}}"#,
                next.map(|n| format!("\"{n}\"")).unwrap_or("null".into()),
                units.join(",")
            )
        };
        let t = Table::new(&[
            (&format!("{BASE}statistics/"), STATS),
            (
                &units_url(),
                &no_count(Some(&p2), &[unit(1, 0, "Play", ""), unit(2, 0, "B", "")]),
            ),
            (&p2, &no_count(None, &[unit(3, 0, "C", "")])),
        ]);
        let (ts, st) = run_table(&t, &State::default(), true);
        assert_eq!(ts[0].incomplete, None);
        assert_eq!(ts[0].pending, 3);
        assert_eq!(st.translations[&ts[0].key].ids, BTreeSet::from([1, 2, 3]));
    }
}
