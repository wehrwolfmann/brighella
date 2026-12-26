//! J2ME games and their ports: the check of a corpus (`j2me-check`) and the
//! scouting of a new game (`j2me-check --scout`).
//!
//! The robot does not translate or run a game itself: Arlecchino does
//! (`decompile`, `port-rust`, `port-check`, `run --record`, `replay`, and the
//! midp-rt runtime under its deterministic scheduler, det-v1). What the robot
//! does is the chain around them, the same every time, and the verdict:
//!
//! * **check** — for every game of a corpus (a TOML file outside git, see
//!   `docs/robot.md`, "J2ME games and their ports"): `port-rust` with readable
//!   names and without, `cargo build --release` of both crates, `port-check`
//!   of both against every recording of the game, the comparison of the two
//!   (readable names must not change what a port does — Arlecchino's
//!   `names-check`), and Arlecchino's `determinism-gate.sh` on the corpus's
//!   jars. One table: game / recording / ticks / verdict / `todo_ai` / first
//!   divergence with its key and pictures. Exit code as `port-check`'s.
//! * **scout** — a jar without recordings: its manifest, its classes, the
//!   platform API it calls (against the `port-rust` API table: what `jrt`
//!   lacks), a trial `port-rust` and build, the `todo_ai` left, and a run of
//!   the original in midp-rt for N ticks under det-v1 with robot keys —
//!   recorded as a playthrough, replayed with frames (snapshots), and
//!   compared with the trial port. Many scouted games make one summary: what
//!   translates at once, and which missing API is wanted by how many games.
//!
//! Every Java run is silent (ALSA sees a null device only, Pulse/PipeWire
//! clients cannot connect) and offline (midp-rt under det-v1 refuses every
//! connection). Each step has a time limit and runs in a process group of
//! its own, killed whole at the limit. The parsing of the tools' reports, the
//! class-file scan and the summaries are pure functions with tests here.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::playthrough::{read_recording, Recording};

// ─────────────────────────────────────────────────────────────────────────────
// The configuration (outside git)
// ─────────────────────────────────────────────────────────────────────────────

/// `~/.config/brighella/j2me-corpus.toml`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub tools: Tools,
    #[serde(default)]
    pub check: CheckOpts,
    #[serde(default)]
    pub scout: ScoutOpts,
    #[serde(default, rename = "game")]
    pub games: Vec<Game>,
    /// Checks of the runtimes besides the games (`--suite`, [`crate::j2me_suite`]).
    #[serde(default, rename = "suite")]
    pub suites: Vec<crate::j2me_suite::Suite>,
    /// Measurements of the name guesser (`j2me_audit`).
    #[serde(default, rename = "grade")]
    pub grades: Vec<crate::j2me_audit::Grade>,
}

/// Where Arlecchino's pieces are.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Tools {
    /// The `arlecchino` binary (default: from PATH).
    #[serde(default)]
    pub arlecchino: Option<String>,
    /// midp-rt.jar (with `lib/asm-*.jar` next to it); default: Arlecchino's own search.
    #[serde(default)]
    pub midp_rt: Option<String>,
    /// The `jrt` crate the ports build against (`port-rust --jrt`).
    #[serde(default)]
    pub jrt: Option<String>,
    /// Arlecchino's source tree: `scripts/determinism-gate.sh`,
    /// `assets/port-rust-api.tsv`.
    #[serde(default)]
    pub source: Option<String>,
    /// `CARGO_TARGET_DIR` shared by the ports (the `jrt` dependencies are built once).
    #[serde(default)]
    pub cargo_target: Option<String>,
    /// `ARLECCHINO_HOME` of every Arlecchino run: a branch's own stub and
    /// caches, apart from other checkouts sharing `~/.arlecchino`.
    #[serde(default)]
    pub home: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CheckOpts {
    #[serde(default = "default_check_work")]
    pub work: String,
    /// The limit of one step (a decompile, a build, a port-check), seconds.
    #[serde(default = "default_step_timeout")]
    pub timeout_s: u64,
    /// determinism-gate.sh: runs per game (0 — no gate), ticks, parallel runs.
    #[serde(default = "default_gate_runs")]
    pub gate_runs: u32,
    #[serde(default = "default_gate_ticks")]
    pub gate_ticks: u32,
    #[serde(default = "one")]
    pub gate_par: u32,
}

impl Default for CheckOpts {
    fn default() -> Self {
        CheckOpts {
            work: default_check_work(),
            timeout_s: default_step_timeout(),
            gate_runs: default_gate_runs(),
            gate_ticks: default_gate_ticks(),
            gate_par: 1,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ScoutOpts {
    #[serde(default = "default_scout_work")]
    pub work: String,
    /// Ticks of the robot's run of the original.
    #[serde(default = "default_scout_ticks")]
    pub ticks: u32,
    /// The limit of one step, seconds.
    #[serde(default = "default_step_timeout")]
    pub timeout_s: u64,
    /// Snapshots of the run kept: every this many ticks.
    #[serde(default = "default_snapshot_every")]
    pub snapshot_every: u32,
    /// Games the summary reports on by name (parts of jar names).
    #[serde(default)]
    pub watch: Vec<String>,
}

impl Default for ScoutOpts {
    fn default() -> Self {
        ScoutOpts {
            work: default_scout_work(),
            ticks: default_scout_ticks(),
            timeout_s: default_step_timeout(),
            snapshot_every: default_snapshot_every(),
            watch: Vec::new(),
        }
    }
}

fn default_check_work() -> String {
    "~/build/brighella-j2me/check".into()
}
fn default_scout_work() -> String {
    "~/build/brighella-j2me/scout".into()
}
fn default_step_timeout() -> u64 {
    1200
}
fn default_gate_runs() -> u32 {
    3
}
fn default_gate_ticks() -> u32 {
    400
}
fn default_scout_ticks() -> u32 {
    300
}
fn default_snapshot_every() -> u32 {
    50
}
fn one() -> u32 {
    1
}

/// A game of the corpus.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Game {
    pub name: String,
    pub jar: String,
    /// The output of `arlecchino decompile` (its `merged/` is translated);
    /// default: decompiled into the work folder once.
    #[serde(default)]
    pub decompiled: Option<String>,
    /// A person's name map (`port-rust --names-map`, copied, never changed).
    #[serde(default)]
    pub names_map: Option<String>,
    /// `names-observe` candidates (`port-rust --observed`).
    #[serde(default)]
    pub observed: Option<String>,
    /// The recordings of the game (midp-playthrough files, det-v1).
    #[serde(default)]
    pub playthroughs: Vec<String>,
    /// What the bytecode audits must answer (`j2me_audit`).
    #[serde(default)]
    pub audit: Option<crate::j2me_audit::GameAudit>,
    /// More `port-rust` arguments for both ports (`~/` expanded).
    #[serde(default)]
    pub port_rust_args: Vec<String>,
    /// More `port-check` arguments (`~/` expanded), e.g. `--reference-replay`
    /// for a recording older than the runtime's last change.
    #[serde(default)]
    pub port_check_args: Vec<String>,
    /// The port reads its resources from the whole jar unpacked
    /// (`port-check --res-dir`): a runtime port checked with another jar,
    /// such as an interpreter with the program packed into it.
    #[serde(default)]
    pub res_from_jar: bool,
}

impl Game {
    /// `port_check_args`, `~/` expanded, plus `--res-dir RES` when
    /// `res_from_jar` (the caller unpacks the jar into `res`).
    pub fn check_args(&self, res: &Path) -> Vec<String> {
        let mut v: Vec<String> = self.port_check_args.iter().map(|a| s(&expand(a))).collect();
        if self.res_from_jar {
            v.push("--res-dir".into());
            v.push(s(res));
        }
        v
    }
}

/// Every entry of `jar` into `dir` (emptied first): the port's resources.
pub fn unpack_jar(jar: &Path, dir: &Path) -> Result<usize, String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let f = std::fs::File::open(jar).map_err(|e| format!("{}: {e}", jar.display()))?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("{}: {e}", jar.display()))?;
    let mut n = 0;
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel) = e.enclosed_name() else {
            continue;
        };
        let to = dir.join(rel);
        if e.is_dir() {
            let _ = std::fs::create_dir_all(&to);
            continue;
        }
        if let Some(p) = to.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let mut out = std::fs::File::create(&to).map_err(|e| format!("{}: {e}", to.display()))?;
        std::io::copy(&mut e, &mut out).map_err(|e| e.to_string())?;
        n += 1;
    }
    Ok(n)
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut seen = BTreeSet::new();
        for g in &c.games {
            if g.name.is_empty() || g.jar.is_empty() {
                return Err("every [[game]] needs name and jar".into());
            }
            if !seen.insert(g.name.clone()) {
                return Err(format!("game {} is listed twice", g.name));
            }
        }
        Ok(c)
    }
}

/// `~/…` → the home folder.
pub fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(p),
    }
}

fn default_config() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| expand("~/.config"));
    base.join("brighella/j2me-corpus.toml")
}

// ─────────────────────────────────────────────────────────────────────────────
// Reading the tools' reports
// ─────────────────────────────────────────────────────────────────────────────

/// What `port-rust` left in `<crate>/report.txt`.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PortReport {
    pub methods: usize,
    pub methods_clean: usize,
    pub todo_ai: usize,
    /// "todo_ai by reason": count and reason (`api java.lang.X.y()void`, …).
    pub reasons: Vec<(usize, String)>,
}

impl PortReport {
    /// The platform members the translation lacks: reasons `api <member>`
    /// whose member is not one of the game's own classes.
    pub fn missing_api(&self, own: &BTreeSet<String>) -> Vec<(usize, String)> {
        self.reasons
            .iter()
            .filter_map(|(n, r)| {
                let m = r.strip_prefix("api ")?.trim();
                is_platform_member(m, own).then(|| (*n, m.to_string()))
            })
            .collect()
    }
}

/// `java.lang.String.x()`, `javax.…`, a vendor's `com.nokia.…` — not a class
/// of the game (its classes are in `own`, dotted).
pub fn is_platform_member(member: &str, own: &BTreeSet<String>) -> bool {
    let head = member.split('(').next().unwrap_or(member);
    let class = match head.rsplit_once('.') {
        Some((c, _)) => c,
        None => return false,
    };
    let class = class.split('$').next().unwrap_or(class);
    if own.contains(class) {
        return false;
    }
    PLATFORM_PREFIXES.iter().any(|p| class.starts_with(p))
}

const PLATFORM_PREFIXES: &[&str] = &[
    "java.",
    "javax.",
    "com.nokia.",
    "com.siemens.",
    "com.samsung.",
    "com.motorola.",
    "com.sonyericsson.",
    "com.mascotcapsule.",
    "com.vodafone.",
    "com.sprintpcs.",
    "com.jblend.",
    "com.lge.",
    "mmpp.",
    "org.w3c.",
    "org.xml.",
];

pub fn parse_port_report(text: &str) -> PortReport {
    let mut r = PortReport::default();
    let mut in_reasons = false;
    for line in text.lines() {
        let num_after = |prefix: &str| -> Option<usize> {
            line.strip_prefix(prefix)?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        };
        if let Some(n) = num_after("methods with a body:") {
            r.methods = n;
        } else if let Some(n) = num_after("methods without todo_ai:") {
            r.methods_clean = n;
        } else if let Some(n) = num_after("todo_ai sites:") {
            r.todo_ai = n;
        }
        if line.starts_with("todo_ai by reason") {
            in_reasons = true;
            continue;
        }
        if in_reasons {
            let t = line.trim_start();
            if t.is_empty() || !line.starts_with(' ') {
                in_reasons = false;
                continue;
            }
            if let Some((n, reason)) = t.split_once(char::is_whitespace) {
                if let Ok(n) = n.parse() {
                    r.reasons.push((n, reason.trim().to_string()));
                }
            }
        }
    }
    r
}

/// Compiler errors in a `cargo build` log (the summary lines left out).
pub fn build_errors(log: &str) -> usize {
    log.lines()
        .filter(|l| {
            (l.starts_with("error: ") || l.starts_with("error["))
                && !l.starts_with("error: could not compile")
                && !l.starts_with("error: aborting")
        })
        .count()
}

/// The first compiler error of a build log, for the table.
pub fn first_build_error(log: &str) -> Option<String> {
    log.lines()
        .find(|l| {
            (l.starts_with("error: ") || l.starts_with("error["))
                && !l.starts_with("error: could not compile")
        })
        .map(|l| l.chars().take(160).collect())
}

/// What `port-check` decided (its stdout or `report.txt`).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct CheckVerdict {
    /// `match`, `diverged`, `no_verdict`.
    pub verdict: String,
    pub frames: usize,
    pub tick: Option<usize>,
    /// "expected … got …", or "the port has no more frames (N of M)".
    pub detail: String,
    pub last_key: String,
    pub stopped: String,
    pub pictures: String,
    /// `port-check --self-test`: `OK` (every spoil caught), `BLIND`, or empty
    /// (no self-test in the report — a MATCH that proves nothing).
    pub self_test: String,
}

impl CheckVerdict {
    /// The same verdict, for names-check: MATCH stays MATCH, a divergence
    /// stays at its tick.
    pub fn key(&self) -> String {
        match (self.verdict.as_str(), self.tick) {
            ("diverged", Some(t)) => format!("DIVERGED {t}"),
            ("match", _) => "MATCH".into(),
            _ => "FAILED".into(),
        }
    }
}

pub fn parse_port_check(text: &str) -> CheckVerdict {
    let mut v = CheckVerdict {
        verdict: "no_verdict".into(),
        ..Default::default()
    };
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("MATCH — all ") {
            v.verdict = "match".into();
            v.frames = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = t.strip_prefix("DIVERGED at tick ") {
            v.verdict = "diverged".into();
            let (n, tail) = rest.split_once(' ').unwrap_or((rest, ""));
            v.tick = n.parse().ok();
            v.frames = v.tick.unwrap_or(0);
            v.detail = match tail.split_once("; ") {
                Some((_, d)) => d.to_string(),
                None => tail
                    .split_once(", then ")
                    .map(|(_, d)| d.to_string())
                    .unwrap_or_default(),
            };
        } else if t.starts_with("self-test: OK") {
            v.self_test = "OK".into();
        } else if t.starts_with("self-test: BLIND") {
            v.self_test = "BLIND".into();
        } else if let Some(rest) = t.strip_prefix("the port stopped: ") {
            v.stopped = rest.to_string();
        } else if let Some(rest) = t.strip_prefix("last key before it: ") {
            v.last_key = rest.to_string();
        } else if t == "no key was pressed before it" {
            v.last_key = "—".into();
        } else if t.contains("pixels differ in")
            || t.starts_with("the PNGs are equal")
            || t.starts_with("no reference picture")
            || t.starts_with("no picture:")
        {
            v.pictures = t.to_string();
        }
    }
    v
}

/// One game of `determinism-gate.sh`'s table: `stem runs frames traces verdict`.
pub fn parse_gate(text: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() >= 5 && f[0] != "game" && f[1].parse::<u32>().is_ok() {
            let verdict = f[4..].join(" ");
            if verdict.starts_with("OK")
                || verdict.starts_with("DIVERGED")
                || verdict.starts_with("FAILED")
            {
                m.insert(f[0].to_string(), verdict);
            }
        }
    }
    m
}

// ─────────────────────────────────────────────────────────────────────────────
// The jar: manifest, classes, the platform API it calls
// ─────────────────────────────────────────────────────────────────────────────

/// What the robot reads of a jar without running it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct JarScan {
    pub manifest: BTreeMap<String, String>,
    pub classes: usize,
    pub class_bytes: u64,
    pub resources: usize,
    /// The game's own classes, dotted.
    #[serde(skip)]
    pub own: BTreeSet<String>,
    /// Platform members called (`owner.name(params)ret`, the API table's
    /// form), with the number of call sites.
    pub platform_calls: BTreeMap<String, usize>,
    /// Platform classes referred to at all (also as types, fields, supers).
    pub platform_classes: BTreeSet<String>,
    /// Classes that did not parse.
    pub broken: Vec<String>,
}

/// What a scan says of the game at a glance.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Traits {
    /// M3G (JSR-184), MascotCapsule, JSR-239: a 3D stage the port lacks.
    pub three_d: Vec<String>,
    /// HTTP, sockets, SMS, Bluetooth, push.
    pub network: Vec<String>,
    /// Vendor APIs (Nokia UI, Siemens, Samsung, …).
    pub vendor: Vec<String>,
    /// Other optional packages (media, file, PIM, location, …).
    pub optional: Vec<String>,
}

const TRAIT_TABLE: &[(&str, &str, &str)] = &[
    ("3d", "javax.microedition.m3g.", "M3G"),
    ("3d", "com.mascotcapsule.", "MascotCapsule"),
    ("3d", "javax.microedition.khronos.", "JSR-239"),
    ("3d", "com.nokia.mid.m3d.", "Nokia 3D"),
    ("net", "javax.microedition.io.HttpConnection", "http"),
    ("net", "javax.microedition.io.HttpsConnection", "http"),
    ("net", "javax.microedition.io.SocketConnection", "socket"),
    ("net", "javax.microedition.io.StreamConnection", "stream"),
    (
        "net",
        "javax.microedition.io.DatagramConnection",
        "datagram",
    ),
    ("net", "javax.microedition.io.PushRegistry", "push"),
    ("net", "javax.wireless.messaging.", "sms"),
    ("net", "javax.bluetooth.", "bluetooth"),
    ("vendor", "com.nokia.mid.ui.", "Nokia UI"),
    ("vendor", "com.nokia.mid.sound.", "Nokia sound"),
    ("vendor", "com.siemens.", "Siemens"),
    ("vendor", "com.samsung.", "Samsung"),
    ("vendor", "com.motorola.", "Motorola"),
    ("vendor", "com.sonyericsson.", "Sony Ericsson"),
    ("vendor", "com.vodafone.", "Vodafone"),
    ("vendor", "com.jblend.", "JBlend"),
    ("vendor", "mmpp.", "Motorola mmpp"),
    ("opt", "javax.microedition.media.", "media"),
    ("opt", "javax.microedition.io.file.", "file"),
    ("opt", "javax.microedition.pim.", "pim"),
    ("opt", "javax.microedition.location.", "location"),
    ("opt", "javax.microedition.lcdui.game.", "lcdui.game"),
    ("opt", "javax.microedition.amms.", "amms"),
    ("opt", "javax.microedition.sensor.", "sensor"),
    ("opt", "javax.microedition.content.", "chapi"),
    ("opt", "javax.microedition.xml.", "xml"),
];

impl JarScan {
    pub fn traits(&self) -> Traits {
        let mut t: [BTreeSet<String>; 4] = Default::default();
        for c in &self.platform_classes {
            for (kind, prefix, label) in TRAIT_TABLE {
                if c.starts_with(prefix) {
                    let i = match *kind {
                        "3d" => 0,
                        "net" => 1,
                        "vendor" => 2,
                        _ => 3,
                    };
                    t[i].insert(label.to_string());
                }
            }
        }
        let [a, b, c, d] = t;
        Traits {
            three_d: a.into_iter().collect(),
            network: b.into_iter().collect(),
            vendor: c.into_iter().collect(),
            optional: d.into_iter().collect(),
        }
    }

    /// Platform members the API table has no line for, with their call sites.
    pub fn missing_from(&self, table: &ApiTable) -> Vec<(String, usize)> {
        self.platform_calls
            .iter()
            .filter(|(k, _)| !table.has(k))
            .map(|(k, n)| (k.clone(), *n))
            .collect()
    }
}

/// `port-rust-api.tsv`: one line per API member (`key<TAB>template`) and
/// `type` lines.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApiTable {
    pub members: BTreeSet<String>,
    pub types: BTreeSet<String>,
}

impl ApiTable {
    pub fn parse(text: &str) -> ApiTable {
        let mut t = ApiTable::default();
        for line in text.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let mut f = line.split('\t');
            match f.next() {
                Some("type") => {
                    if let Some(ty) = f.next() {
                        t.types.insert(ty.to_string());
                    }
                }
                Some(k) => {
                    t.members.insert(k.to_string());
                }
                None => {}
            }
        }
        t
    }

    pub fn has(&self, member: &str) -> bool {
        self.members.contains(member)
    }
}

/// A parsed class file: what the scan needs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClassInfo {
    pub name: String,
    pub super_name: Option<String>,
    pub interfaces: Vec<String>,
    /// Declared methods: `name(descriptor)`.
    pub methods: BTreeSet<String>,
    /// Method references: owner, name, descriptor.
    pub calls: Vec<(String, String, String)>,
    /// The string literals of the class (`ldc "…"`).
    pub strings: Vec<String>,
    /// Every class named in the constant pool.
    pub classes: BTreeSet<String>,
    /// The bodies of the declared methods, as far as `jar-info --risk`
    /// needs them: their string constants and calls, in code order.
    pub code: Vec<MethodCode>,
}

/// One method's body: what it pushes and calls, in the order of its code.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MethodCode {
    pub name: String,
    pub desc: String,
    pub ops: Vec<CodeOp>,
    /// The loops of the body: for every backward jump, the first and the
    /// last index in `ops` of what lies between its target and the jump.
    pub loops: Vec<(usize, usize)>,
}

/// An instruction of a method body that names something.
#[derive(Clone, Debug, PartialEq)]
pub enum CodeOp {
    /// `ldc "…"`.
    Str(String),
    /// `invoke*`: owner (dotted), name, descriptor.
    Call(String, String, String),
}

/// The length of the instruction at `pc`, `None` for an unknown opcode or
/// one cut off by the end of the code.
fn insn_len(code: &[u8], pc: usize) -> Option<usize> {
    let op = *code.get(pc)?;
    let int_at = |i: usize| -> Option<i64> {
        code.get(i..i + 4)
            .map(|s| i32::from_be_bytes([s[0], s[1], s[2], s[3]]) as i64)
    };
    let n = match op {
        0x10 | 0x12 | 0x15..=0x19 | 0x36..=0x3a | 0xa9 | 0xbc => 2,
        0x11
        | 0x13
        | 0x14
        | 0x84
        | 0x99..=0xa8
        | 0xb2..=0xb8
        | 0xbb
        | 0xbd
        | 0xc0
        | 0xc1
        | 0xc6
        | 0xc7 => 3,
        0xc5 => 4,
        0xb9 | 0xba | 0xc8 | 0xc9 => 5,
        0xc4 => {
            if *code.get(pc + 1)? == 0x84 {
                6
            } else {
                4
            }
        }
        0xaa | 0xab => {
            // padded to a multiple of four from the start of the code
            let base = pc + 1 + (3 - pc % 4);
            let len = if op == 0xaa {
                let (lo, hi) = (int_at(base + 4)?, int_at(base + 8)?);
                if hi < lo {
                    return None;
                }
                12 + (hi - lo + 1) * 4
            } else {
                let pairs = int_at(base + 4)?;
                if pairs < 0 {
                    return None;
                }
                8 + pairs * 8
            };
            base - pc + usize::try_from(len).ok()?
        }
        0x00..=0x0f
        | 0x1a..=0x35
        | 0x3b..=0x83
        | 0x85..=0x98
        | 0xac..=0xb1
        | 0xbe
        | 0xbf
        | 0xc2
        | 0xc3 => 1,
        _ => return None,
    };
    (pc + n <= code.len()).then_some(n)
}

fn u16_at(b: &[u8], i: usize) -> Result<usize, String> {
    b.get(i..i + 2)
        .map(|s| u16::from_be_bytes([s[0], s[1]]) as usize)
        .ok_or_else(|| "truncated class file".to_string())
}

/// Reads the constant pool, the class's name, super, interfaces and methods.
pub fn parse_class(b: &[u8]) -> Result<ClassInfo, String> {
    if b.len() < 10 || b[0..4] != [0xCA, 0xFE, 0xBA, 0xBE] {
        return Err("not a class file".into());
    }
    let n = u16_at(b, 8)?;
    #[derive(Clone)]
    enum Cp {
        None,
        Utf8(String),
        Class(usize),
        NameType(usize, usize),
        Ref(usize, usize),
        Str(usize),
    }
    let mut cp = vec![Cp::None; n.max(1)];
    let mut i = 10;
    let mut k = 1;
    while k < n {
        let tag = *b.get(i).ok_or("truncated constant pool")?;
        i += 1;
        match tag {
            1 => {
                let len = u16_at(b, i)?;
                let bytes = b.get(i + 2..i + 2 + len).ok_or("truncated utf8")?;
                cp[k] = Cp::Utf8(String::from_utf8_lossy(bytes).into_owned());
                i += 2 + len;
            }
            3 | 4 => i += 4,
            5 | 6 => {
                i += 8;
                k += 1;
            }
            7 => {
                cp[k] = Cp::Class(u16_at(b, i)?);
                i += 2;
            }
            8 => {
                cp[k] = Cp::Str(u16_at(b, i)?);
                i += 2;
            }
            16 | 19 | 20 => i += 2,
            9..=11 => {
                if tag != 9 {
                    cp[k] = Cp::Ref(u16_at(b, i)?, u16_at(b, i + 2)?);
                }
                i += 4;
            }
            12 => {
                cp[k] = Cp::NameType(u16_at(b, i)?, u16_at(b, i + 2)?);
                i += 4;
            }
            15 => i += 3,
            17 | 18 => i += 4,
            t => return Err(format!("unknown constant pool tag {t}")),
        }
        k += 1;
    }
    let utf = |x: usize| match cp.get(x) {
        Some(Cp::Utf8(s)) => s.clone(),
        _ => String::new(),
    };
    let class_name = |x: usize| match cp.get(x) {
        Some(Cp::Class(u)) => utf(*u).replace('/', "."),
        _ => String::new(),
    };
    let mut c = ClassInfo::default();
    for e in &cp {
        match e {
            Cp::Class(u) => {
                let s = utf(*u);
                // array classes name their element type
                let s = s.trim_start_matches('[');
                let s = s
                    .strip_prefix('L')
                    .and_then(|x| x.strip_suffix(';'))
                    .unwrap_or(s);
                if s.len() > 1 {
                    c.classes.insert(s.replace('/', "."));
                }
            }
            Cp::Str(u) => c.strings.push(utf(*u)),
            Cp::Ref(cl, nt) => {
                if let Some(Cp::NameType(nm, ds)) = cp.get(*nt) {
                    c.calls.push((class_name(*cl), utf(*nm), utf(*ds)));
                }
            }
            _ => {}
        }
    }
    // access, this, super, interfaces
    c.name = class_name(u16_at(b, i + 2)?);
    let sup = u16_at(b, i + 4)?;
    c.super_name = (sup != 0).then(|| class_name(sup));
    let ni = u16_at(b, i + 6)?;
    i += 8;
    for _ in 0..ni {
        c.interfaces.push(class_name(u16_at(b, i)?));
        i += 2;
    }
    // the string constants and calls of a Code attribute's bytecode; an
    // unknown opcode ends the walk (what was read so far is kept)
    let body_ops = |code: &[u8]| -> (Vec<CodeOp>, Vec<(usize, usize)>) {
        let mut ops = Vec::new();
        // the pc of every op, and every backward jump: (target, pc)
        let mut op_pc: Vec<usize> = Vec::new();
        let mut back: Vec<(usize, usize)> = Vec::new();
        let mut pc = 0;
        while let Some(n) = insn_len(code, pc) {
            // if*, goto, ifnull, ifnonnull, goto_w (not jsr: a subroutine)
            let offset = match code[pc] {
                0x99..=0xa7 | 0xc6 | 0xc7 => {
                    Some(i64::from(i16::from_be_bytes([code[pc + 1], code[pc + 2]])))
                }
                0xc8 => Some(i64::from(i32::from_be_bytes([
                    code[pc + 1],
                    code[pc + 2],
                    code[pc + 3],
                    code[pc + 4],
                ]))),
                _ => None,
            };
            if let Some(target) = offset
                .filter(|o| *o <= 0)
                .and_then(|o| usize::try_from(pc as i64 + o).ok())
            {
                back.push((target, pc));
            }
            // tableswitch, lookupswitch: the default and every case that
            // jumps back close a loop too
            if matches!(code[pc], 0xaa | 0xab) {
                let base = pc + 1 + (3 - pc % 4);
                let int_at = |i: usize| {
                    code.get(i..i + 4)
                        .map(|s| i64::from(i32::from_be_bytes([s[0], s[1], s[2], s[3]])))
                };
                let mut offsets: Vec<i64> = int_at(base).into_iter().collect();
                if code[pc] == 0xaa {
                    if let (Some(lo), Some(hi)) = (int_at(base + 4), int_at(base + 8)) {
                        for k in 0..usize::try_from(hi - lo + 1).unwrap_or(0) {
                            offsets.extend(int_at(base + 12 + 4 * k));
                        }
                    }
                } else if let Some(pairs) = int_at(base + 4) {
                    for k in 0..usize::try_from(pairs).unwrap_or(0) {
                        offsets.extend(int_at(base + 12 + 8 * k));
                    }
                }
                for o in offsets.into_iter().filter(|o| *o <= 0) {
                    if let Ok(target) = usize::try_from(pc as i64 + o) {
                        back.push((target, pc));
                    }
                }
            }
            let idx = match code[pc] {
                0x12 => Some(code[pc + 1] as usize),
                0x13 | 0xb6..=0xb9 => u16_at(code, pc + 1).ok(),
                _ => None,
            };
            match (code[pc], idx.and_then(|x| cp.get(x))) {
                (0x12 | 0x13, Some(Cp::Str(u))) => ops.push(CodeOp::Str(utf(*u))),
                (0xb6..=0xb9, Some(Cp::Ref(cl, nt))) => {
                    if let Some(Cp::NameType(nm, ds)) = cp.get(*nt) {
                        ops.push(CodeOp::Call(class_name(*cl), utf(*nm), utf(*ds)));
                    }
                }
                _ => {}
            }
            op_pc.resize(ops.len(), pc);
            pc += n;
        }
        // a loop holds the ops from its target up to its jump
        let loops = back
            .into_iter()
            .filter_map(|(target, jump)| {
                let first = op_pc.iter().position(|p| *p >= target)?;
                let last = op_pc.iter().rposition(|p| *p < jump)?;
                (first <= last).then_some((first, last))
            })
            .collect();
        (ops, loops)
    };
    let skip_members = |i: &mut usize,
                        keep: &mut Option<&mut BTreeSet<String>>,
                        bodies: &mut Option<&mut Vec<MethodCode>>|
     -> Result<(), String> {
        let count = u16_at(b, *i)?;
        *i += 2;
        for _ in 0..count {
            let name = utf(u16_at(b, *i + 2)?);
            let desc = utf(u16_at(b, *i + 4)?);
            if let Some(set) = keep.as_deref_mut() {
                set.insert(format!("{name}{desc}"));
            }
            let attrs = u16_at(b, *i + 6)?;
            *i += 8;
            for _ in 0..attrs {
                let len = b
                    .get(*i + 2..*i + 6)
                    .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize)
                    .ok_or("truncated attribute")?;
                if let Some(out) = bodies.as_deref_mut() {
                    // Code: max_stack u2, max_locals u2, code_length u4, code
                    // (a cut-off one is left to the size checks below)
                    let code = b
                        .get(*i + 10..*i + 14)
                        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize)
                        .and_then(|n| b.get(*i + 14..(*i + 14).checked_add(n)?));
                    if let (true, Some(code)) = (utf(u16_at(b, *i)?) == "Code", code) {
                        let (ops, loops) = body_ops(code);
                        out.push(MethodCode {
                            name: name.clone(),
                            desc: desc.clone(),
                            ops,
                            loops,
                        });
                    }
                }
                *i += 6 + len;
            }
        }
        Ok(())
    };
    skip_members(&mut i, &mut None, &mut None)?;
    let mut methods = BTreeSet::new();
    let mut code = Vec::new();
    skip_members(&mut i, &mut Some(&mut methods), &mut Some(&mut code))?;
    c.methods = methods;
    c.code = code;
    Ok(c)
}

/// A JVM descriptor's types in Java's words: `(I[BLjava/lang/String;)V` →
/// `(int,byte[],java.lang.String)void`.
pub fn java_signature(desc: &str) -> String {
    fn one(s: &[u8], i: &mut usize) -> String {
        let mut dims = 0;
        while s.get(*i) == Some(&b'[') {
            dims += 1;
            *i += 1;
        }
        let base = match s.get(*i) {
            Some(b'L') => {
                let start = *i + 1;
                while s.get(*i).is_some_and(|c| *c != b';') {
                    *i += 1;
                }
                String::from_utf8_lossy(&s[start..*i]).replace('/', ".")
            }
            Some(c) => match c {
                b'B' => "byte",
                b'C' => "char",
                b'D' => "double",
                b'F' => "float",
                b'I' => "int",
                b'J' => "long",
                b'S' => "short",
                b'Z' => "boolean",
                b'V' => "void",
                _ => "?",
            }
            .to_string(),
            None => String::new(),
        };
        *i += 1;
        base + &"[]".repeat(dims)
    }
    let s = desc.as_bytes();
    let mut i = 1;
    let mut params = Vec::new();
    while i < s.len() && s[i] != b')' {
        params.push(one(s, &mut i));
    }
    i += 1;
    let ret = one(s, &mut i);
    format!("({}){ret}", params.join(","))
}

/// Builds the platform call list from parsed classes: a call on one of the
/// game's classes that the class does not declare goes up its supers to the
/// platform class it is inherited from (`MyCanvas.repaint()` →
/// `javax.microedition.lcdui.Canvas.repaint()void` as javac sees it).
pub fn platform_calls(classes: &[ClassInfo]) -> (BTreeMap<String, usize>, BTreeSet<String>) {
    let by_name: BTreeMap<&str, &ClassInfo> =
        classes.iter().map(|c| (c.name.as_str(), c)).collect();
    let mut calls = BTreeMap::new();
    let mut referred = BTreeSet::new();
    for c in classes {
        for r in &c.classes {
            if !by_name.contains_key(r.as_str()) {
                referred.insert(r.clone());
            }
        }
        for (owner, name, desc) in &c.calls {
            if !desc.starts_with('(') {
                continue;
            }
            // a constructor's call of its super constructor is translated
            // with the class, not through the API table
            if name == "<init>" && c.super_name.as_deref() == Some(owner.as_str()) {
                continue;
            }
            let mut o = owner.as_str();
            let mut hops = 0;
            while let Some(cl) = by_name.get(o) {
                if cl.methods.contains(&format!("{name}{desc}")) || hops > 32 {
                    o = "";
                    break;
                }
                o = cl.super_name.as_deref().unwrap_or("java.lang.Object");
                hops += 1;
            }
            if o.is_empty() || o.starts_with('[') {
                continue;
            }
            referred.insert(o.to_string());
            *calls
                .entry(format!("{o}.{name}{}", java_signature(desc)))
                .or_insert(0) += 1;
        }
    }
    (calls, referred)
}

pub fn parse_manifest(text: &str) -> BTreeMap<String, String> {
    let mut m: BTreeMap<String, String> = BTreeMap::new();
    let mut last: Option<String> = None;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(cont) = line.strip_prefix(' ') {
            if let Some(k) = &last {
                if let Some(v) = m.get_mut(k) {
                    v.push_str(cont);
                }
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_string();
            m.insert(k.clone(), v.trim().to_string());
            last = Some(k);
        }
    }
    m
}

pub fn scan_jar(path: &Path) -> Result<JarScan, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut s = JarScan::default();
    let mut parsed = Vec::new();
    for i in 0..z.len() {
        let mut e = match z.by_index(i) {
            Ok(e) => e,
            Err(_) => continue,
        };
        if e.is_dir() {
            continue;
        }
        let name = e.name().to_string();
        let mut buf = Vec::new();
        if e.read_to_end(&mut buf).is_err() {
            s.broken.push(name);
            continue;
        }
        if name.eq_ignore_ascii_case("META-INF/MANIFEST.MF") {
            s.manifest = parse_manifest(&String::from_utf8_lossy(&buf));
        } else if name.ends_with(".class") {
            s.classes += 1;
            s.class_bytes += buf.len() as u64;
            match parse_class(&buf) {
                Ok(c) => parsed.push(c),
                Err(_) => s.broken.push(name),
            }
        } else {
            s.resources += 1;
        }
    }
    s.own = parsed.iter().map(|c| c.name.clone()).collect();
    let (calls, referred) = platform_calls(&parsed);
    s.platform_calls = calls
        .into_iter()
        .filter(|(k, _)| is_platform_member(k, &s.own))
        .collect();
    s.platform_classes = referred
        .into_iter()
        .filter(|c| PLATFORM_PREFIXES.iter().any(|p| c.starts_with(p)))
        .collect();
    Ok(s)
}

// ─────────────────────────────────────────────────────────────────────────────
// The robot's keys for a scouting run
// ─────────────────────────────────────────────────────────────────────────────

/// A wall-clock key script for `arlecchino run --headless --inputs`: first
/// the keys that get through title screens and menus (soft keys, FIRE, the
/// digit 5), then keys drawn from a generator seeded by the game's name — the
/// same game always gets the same keys. `[{t_ms, key, action}]`.
pub fn robot_keys(seed_name: &str, duration_ms: u64) -> serde_json::Value {
    let mut seed: u64 = 0xcbf29ce484222325;
    for b in seed_name.bytes() {
        seed = (seed ^ b as u64).wrapping_mul(0x100000001b3);
    }
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    const OPENING: &[&str] = &[
        "FIRE",
        "FIRE",
        "SOFT_LEFT",
        "FIRE",
        "NUM5",
        "FIRE",
        "SOFT_LEFT",
        "FIRE",
    ];
    const KEYS: &[&str] = &[
        "UP",
        "DOWN",
        "LEFT",
        "RIGHT",
        "FIRE",
        "FIRE",
        "NUM5",
        "NUM2",
        "NUM8",
        "NUM4",
        "NUM6",
        "SOFT_LEFT",
    ];
    let mut ev = Vec::new();
    let mut t = 1500u64;
    let mut i = 0usize;
    while t + 300 < duration_ms {
        let key = if i < OPENING.len() {
            OPENING[i]
        } else {
            KEYS[(next() % KEYS.len() as u64) as usize]
        };
        let hold = if matches!(key, "UP" | "DOWN" | "LEFT" | "RIGHT") {
            150 + next() % 450
        } else {
            100
        };
        ev.push(json!({"t_ms": t, "key": key, "action": "press"}));
        ev.push(json!({"t_ms": t + hold, "key": key, "action": "release"}));
        t += hold + 500 + next() % 900;
        i += 1;
    }
    serde_json::Value::Array(ev)
}

// ─────────────────────────────────────────────────────────────────────────────
// Running the tools: a time limit, a process group, no sound
// ─────────────────────────────────────────────────────────────────────────────

/// How a step ended.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct StepEnd {
    pub code: Option<i32>,
    pub timed_out: bool,
    pub secs: f64,
}

impl StepEnd {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
}

/// The ALSA configuration with a null device only.
const ALSA_NULL: &str = "pcm.!default { type null }\npcm.null { type null }\n";

/// Environment for every tool run: no sound device, no audio server.
pub(crate) fn quiet_env(work: &Path) -> Vec<(String, String)> {
    let conf = work.join("alsa-null.conf");
    if !conf.is_file() {
        let _ = std::fs::create_dir_all(work);
        let _ = std::fs::write(&conf, ALSA_NULL);
    }
    vec![
        ("ALSA_CONFIG_PATH".into(), conf.to_string_lossy().into_owned()),
        ("PULSE_SERVER".into(), "unix:/nonexistent".into()),
        ("PIPEWIRE_REMOTE".into(), "/nonexistent".into()),
        ("AUDIODEV".into(), "null".into()),
        ("SDL_AUDIODRIVER".into(), "dummy".into()),
        // a run without the deterministic scheduler would still reach the
        // network: a dead proxy for it
        (
            "JAVA_TOOL_OPTIONS".into(),
            "-Dhttp.proxyHost=127.0.0.1 -Dhttp.proxyPort=9 -Dhttps.proxyHost=127.0.0.1 -Dhttps.proxyPort=9"
                .into(),
        ),
    ]
}

pub(crate) struct Runner {
    pub(crate) env: Vec<(String, String)>,
    pub(crate) timeout: Duration,
}

impl Runner {
    /// Runs `argv` in `cwd` with output to `log`; kills its whole process
    /// group at the time limit.
    pub(crate) fn run(
        &self,
        argv: &[String],
        cwd: Option<&Path>,
        extra: &[(&str, String)],
        log: &Path,
    ) -> StepEnd {
        use std::os::unix::process::CommandExt;
        let t = Instant::now();
        let Ok(logf) = std::fs::File::create(log) else {
            return StepEnd::default();
        };
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(logf.try_clone().map(Stdio::from).unwrap_or(Stdio::null()))
            .stderr(logf)
            .process_group(0);
        if let Some(d) = cwd {
            cmd.current_dir(d);
        }
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::write(log, format!("{}: {e}\n", argv[0]));
                return StepEnd::default();
            }
        };
        loop {
            if let Ok(Some(s)) = child.try_wait() {
                return StepEnd {
                    code: s.code(),
                    timed_out: false,
                    secs: t.elapsed().as_secs_f64(),
                };
            }
            if t.elapsed() > self.timeout {
                // SAFETY: kill(2) on the group the child leads (process_group(0)).
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.wait();
                return StepEnd {
                    code: None,
                    timed_out: true,
                    secs: t.elapsed().as_secs_f64(),
                };
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// The tools, resolved.
pub(crate) struct Kit {
    arlecchino: String,
    midp_rt: Option<String>,
    jrt: Option<String>,
    source: Option<PathBuf>,
    cargo_target: PathBuf,
}

impl Kit {
    fn new(t: &Tools, work: &Path) -> Kit {
        Kit {
            arlecchino: t
                .arlecchino
                .as_deref()
                .map(|p| s(&expand(p)))
                .unwrap_or_else(|| "arlecchino".into()),
            midp_rt: t.midp_rt.as_deref().map(|p| s(&expand(p))),
            jrt: t.jrt.as_deref().map(|p| s(&expand(p))),
            source: t.source.as_deref().map(expand),
            cargo_target: t
                .cargo_target
                .as_deref()
                .map(expand)
                .unwrap_or_else(|| work.join("target")),
        }
    }

    pub(crate) fn arl(&self, args: &[&str]) -> Vec<String> {
        std::iter::once(self.arlecchino.clone())
            .chain(args.iter().map(|a| a.to_string()))
            .collect()
    }

    fn with_rt(&self, mut v: Vec<String>) -> Vec<String> {
        if let Some(m) = &self.midp_rt {
            v.push("--midp-rt".into());
            v.push(m.clone());
        }
        v
    }

    fn api_table(&self) -> Option<ApiTable> {
        let p = self.source.as_ref()?.join("assets/port-rust-api.tsv");
        std::fs::read_to_string(p).ok().map(|t| ApiTable::parse(&t))
    }

    /// `arlecchino decompile JAR -o DIR` unless DIR has a `merged/` already.
    /// `fast` (scouting): four jobs and no round-trip report — the merged
    /// tree is the same, only the coverage report after it is left out.
    fn decompile(&self, r: &Runner, jar: &Path, dir: &Path, fast: bool) -> (bool, StepEnd) {
        if dir.join("merged").is_dir() {
            return (
                true,
                StepEnd {
                    code: Some(0),
                    ..Default::default()
                },
            );
        }
        let _ = std::fs::create_dir_all(dir);
        let log = dir.with_extension("log");
        let mut argv = self.arl(&["decompile", &s(jar), "-o", &s(dir), "--no-metrics", "-j"]);
        if fast {
            argv.push("4".into());
            argv.push("--no-roundtrip".into());
        } else {
            argv.push("2".into());
        }
        let end = r.run(&argv, None, &[], &log);
        (dir.join("merged").is_dir(), end)
    }

    /// `port-rust` into `crate_dir` (`names`: off / auto).
    fn port_rust(
        &self,
        r: &Runner,
        dec: &Path,
        crate_dir: &Path,
        names: &str,
        extra: &[String],
    ) -> (StepEnd, PortReport) {
        let _ = std::fs::remove_dir_all(crate_dir);
        let mut argv = self.arl(&[
            "port-rust",
            &s(dec),
            "--crate-dir",
            &s(crate_dir),
            "--crate-name",
            "port_g",
            "--names",
            names,
        ]);
        if let Some(j) = &self.jrt {
            argv.push("--jrt".into());
            argv.push(j.clone());
        }
        argv.extend(extra.iter().cloned());
        let log = crate_dir.with_extension("port-rust.log");
        let end = r.run(&argv, None, &[], &log);
        let rep = parse_port_report(&read(&crate_dir.join("report.txt")));
        (end, rep)
    }

    /// `cargo build --release` of a port; the `trace` binary is copied to `bin`.
    fn build(
        &self,
        r: &Runner,
        crate_dir: &Path,
        bin: &Path,
        target_name: &str,
    ) -> (bool, usize, Option<String>, StepEnd) {
        let target = self.cargo_target.join(target_name);
        let log = crate_dir.with_extension("build.log");
        let end = r.run(
            &["cargo".into(), "build".into(), "--release".into()],
            Some(crate_dir),
            &[("CARGO_TARGET_DIR", s(&target))],
            &log,
        );
        let text = read(&log);
        let ok = end.ok() && std::fs::copy(target.join("release/trace"), bin).is_ok();
        (ok, build_errors(&text), first_build_error(&text), end)
    }

    #[allow(clippy::too_many_arguments)]
    fn port_check(
        &self,
        r: &Runner,
        jar: &Path,
        play: &Path,
        bin: &Path,
        out: &Path,
        timeout_s: u64,
        extra: &[String],
    ) -> (CheckVerdict, StepEnd) {
        let _ = std::fs::remove_dir_all(out);
        let _ = std::fs::create_dir_all(out);
        let mut argv = self.with_rt(self.arl(&[
            "port-check",
            &s(jar),
            "--playthrough",
            &s(play),
            "--port-bin",
            &s(bin),
            "-o",
            &s(out),
            "--timeout-s",
            &timeout_s.to_string(),
            // every check proves it can fail: the port's output and the
            // reference spoiled in known ways must each diverge as they must
            "--self-test",
        ]));
        argv.extend(extra.iter().cloned());
        let log = out.join("check.log");
        let end = r.run(&argv, None, &[], &log);
        let mut v = parse_port_check(&read(&log));
        if v.verdict == "no_verdict" && v.detail.is_empty() {
            v.detail = last_lines(&read(&log), 2);
        }
        (v, end)
    }
}

fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join(" / ")
        .chars()
        .take(300)
        .collect()
}

/// A file-system-safe name for a jar.
pub fn stem_of(jar: &Path) -> String {
    let st = jar
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    st.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// Scout
// ─────────────────────────────────────────────────────────────────────────────

/// What scouting found out about one jar (`scout.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scout {
    pub jar: String,
    pub stem: String,
    pub midlet_name: String,
    pub vendor: String,
    pub version: String,
    pub profile: String,
    pub classes: usize,
    pub class_kb: u64,
    pub broken_classes: usize,
    pub platform_members: usize,
    /// Platform members the API table lacks (static), with call sites.
    pub not_in_table: Vec<(String, usize)>,
    pub three_d: Vec<String>,
    pub network: Vec<String>,
    pub vendor_api: Vec<String>,
    pub optional: Vec<String>,
    /// Stages: `ok`, `failed`, `timeout`, `skipped`.
    pub decompile: String,
    pub port_rust: String,
    pub methods: usize,
    pub methods_clean: usize,
    pub todo_ai: usize,
    /// `todo_ai` reasons `api <platform member>`: the API the port lacks.
    pub todo_api: Vec<(usize, String)>,
    /// Other `todo_ai` reasons.
    pub todo_other: Vec<(usize, String)>,
    pub build: String,
    pub build_errors: usize,
    pub first_build_error: String,
    /// Why `port-rust` failed (its last exception or error line).
    pub port_rust_note: String,
    pub run: String,
    pub run_ticks: usize,
    pub run_distinct_frames: usize,
    pub run_note: String,
    pub replay: String,
    pub check: String,
    pub check_tick: Option<usize>,
    pub check_detail: String,
    pub snapshots: Vec<String>,
    /// translates / builds-diverges / needs-work / 3d / no-start / unreadable
    pub category: String,
    pub secs: f64,
}

/// The category of a scouted game, for the summary.
pub fn category(s: &Scout) -> &'static str {
    if s.decompile == "unreadable" {
        "unreadable"
    } else if !s.three_d.is_empty() {
        "3d"
    } else if s.check == "match" {
        "translates"
    } else if s.build == "ok" {
        "builds-diverges"
    } else if s.run != "ok" || s.run_distinct_frames <= 1 {
        if s.build == "ok" {
            "builds-diverges"
        } else {
            "no-start"
        }
    } else {
        "needs-work"
    }
}

fn scout_one(
    kit: &Kit,
    opts: &ScoutOpts,
    table: Option<&ApiTable>,
    jar: &Path,
    out_root: &Path,
    full_3d: bool,
) -> Scout {
    let t0 = Instant::now();
    let stem = stem_of(jar);
    let dir = out_root.join(&stem);
    let _ = std::fs::create_dir_all(&dir);
    let r = Runner {
        env: quiet_env(out_root),
        timeout: Duration::from_secs(opts.timeout_s),
    };
    let mut sc = Scout {
        jar: s(jar),
        stem: stem.clone(),
        ..Default::default()
    };
    let scan = match scan_jar(jar) {
        Ok(x) => x,
        Err(e) => {
            sc.decompile = "unreadable".into();
            sc.run_note = e;
            sc.category = category(&sc).into();
            return sc;
        }
    };
    let m = |k: &str| scan.manifest.get(k).cloned().unwrap_or_default();
    sc.midlet_name = m("MIDlet-Name");
    sc.vendor = m("MIDlet-Vendor");
    sc.version = m("MIDlet-Version");
    sc.profile = format!(
        "{} {}",
        m("MicroEdition-Profile"),
        m("MicroEdition-Configuration")
    )
    .trim()
    .to_string();
    sc.classes = scan.classes;
    sc.class_kb = scan.class_bytes / 1024;
    sc.broken_classes = scan.broken.len();
    sc.platform_members = scan.platform_calls.len();
    if let Some(t) = table {
        sc.not_in_table = scan.missing_from(t);
    }
    let tr = scan.traits();
    sc.three_d = tr.three_d;
    sc.network = tr.network;
    sc.vendor_api = tr.vendor;
    sc.optional = tr.optional;
    let _ = std::fs::write(
        dir.join("api.txt"),
        scan.platform_calls
            .iter()
            .map(|(k, n)| {
                let mark = match table {
                    Some(t) if !t.has(k) => " (not in the table)",
                    _ => "",
                };
                format!("{n:6}  {k}{mark}\n")
            })
            .collect::<String>(),
    );
    let skip_rest = !sc.three_d.is_empty() && !full_3d;
    let mark_skipped = |sc: &mut Scout| {
        for f in [
            &mut sc.decompile,
            &mut sc.port_rust,
            &mut sc.build,
            &mut sc.run,
            &mut sc.replay,
            &mut sc.check,
        ] {
            if f.is_empty() {
                *f = "skipped".into();
            }
        }
    };
    if skip_rest {
        sc.run_note = "a 3D stage is needed: only the jar was read".into();
        mark_skipped(&mut sc);
        sc.category = category(&sc).into();
        sc.secs = t0.elapsed().as_secs_f64();
        return sc;
    }

    // 1. The original in midp-rt with the robot's keys: a playthrough.
    let play = dir.join("run.json");
    let _ = std::fs::remove_file(&play);
    let _ = std::fs::remove_dir_all(dir.join("run.work"));
    let duration = (opts.ticks as u64) * 100 + 5000;
    let keys = dir.join("keys.json");
    let _ = std::fs::write(&keys, robot_keys(&stem, duration).to_string());
    let argv = kit.with_rt(kit.arl(&[
        "run",
        &s(jar),
        "--headless",
        "--inputs",
        &s(&keys),
        "--record",
        &s(&play),
        "--record-ticks",
        &opts.ticks.to_string(),
        "--size",
        "240x320",
        "--idle-end-ms",
        "6000",
    ]));
    let end = r.run(&argv, None, &[], &dir.join("run.log"));
    let run_log = read(&dir.join("run.log"));
    let rec: Option<Recording> = read_recording(&play).ok();
    match &rec {
        Some(rc) => {
            sc.run = "ok".into();
            sc.run_ticks = rc.ticks;
            sc.run_distinct_frames = rc.frames.iter().collect::<BTreeSet<_>>().len();
        }
        None => {
            sc.run = if end.timed_out { "timeout" } else { "failed" }.into();
        }
    }
    if let Some(l) = run_log
        .lines()
        .find(|l| l.contains("Exception") || l.contains("Error:") || l.contains("Unable to"))
    {
        sc.run_note = l.trim().chars().take(200).collect();
    }

    // 2. Its replay with frames: the snapshots (and the replay must match).
    if rec.is_some() {
        let rep = dir.join("replay");
        let _ = std::fs::remove_dir_all(&rep);
        let argv = kit.with_rt(kit.arl(&["replay", &s(&play), "--frames", "-o", &s(&rep)]));
        let end = r.run(&argv, None, &[], &dir.join("replay.log"));
        sc.replay = if end.ok() {
            "match"
        } else if end.code == Some(3) {
            "diverged"
        } else {
            "failed"
        }
        .into();
        let frames = rep.join("run-1/frames");
        let snaps = dir.join("snapshots");
        let _ = std::fs::create_dir_all(&snaps);
        let last = sc.run_ticks.saturating_sub(1);
        let every = opts.snapshot_every.max(1) as usize;
        let mut ticks: Vec<usize> = (0..=last).step_by(every).collect();
        if ticks.last() != Some(&last) {
            ticks.push(last);
        }
        for t in ticks {
            let f = crate::playthrough::frame_file(t);
            if std::fs::copy(frames.join(&f), snaps.join(&f)).is_ok() {
                sc.snapshots.push(s(&snaps.join(&f)));
            }
        }
        let _ = std::fs::remove_dir_all(&rep);
    } else {
        sc.replay = "skipped".into();
    }

    // 3. A trial translation and build.
    let dec = dir.join("dec");
    let (ok, end) = kit.decompile(&r, jar, &dec, true);
    sc.decompile = if ok {
        "ok"
    } else if end.timed_out {
        "timeout"
    } else {
        "failed"
    }
    .into();
    if ok {
        let crate_dir = dir.join("port");
        let (end, rep) = kit.port_rust(&r, &dec, &crate_dir, "auto", &[]);
        sc.port_rust = if crate_dir.join("Cargo.toml").is_file() {
            "ok"
        } else if end.timed_out {
            "timeout"
        } else {
            "failed"
        }
        .into();
        if sc.port_rust != "ok" {
            let log = read(&crate_dir.with_extension("port-rust.log"));
            sc.port_rust_note = log
                .lines()
                .rev()
                .find(|l| {
                    l.contains("Exception") || l.starts_with("error") || l.contains("port-rust:")
                })
                .map(|l| l.trim().chars().take(200).collect())
                .unwrap_or_default();
        }
        sc.methods = rep.methods;
        sc.methods_clean = rep.methods_clean;
        sc.todo_ai = rep.todo_ai;
        sc.todo_api = rep.missing_api(&scan.own);
        sc.todo_other = rep
            .reasons
            .iter()
            .filter(|(_, r)| {
                !sc.todo_api
                    .iter()
                    .any(|(_, m)| r.strip_prefix("api ") == Some(m.as_str()))
            })
            .cloned()
            .collect();
        if sc.port_rust == "ok" {
            let bin = dir.join("trace");
            let _ = std::fs::remove_file(&bin);
            let (ok, errors, first, end) = kit.build(&r, &crate_dir, &bin, "scout");
            sc.build = if ok {
                "ok"
            } else if end.timed_out {
                "timeout"
            } else {
                "failed"
            }
            .into();
            sc.build_errors = errors;
            sc.first_build_error = first.unwrap_or_default();
            // 4. The trial port against the robot's run.
            if ok && rec.is_some() {
                let (v, _) = kit.port_check(
                    &r,
                    jar,
                    &play,
                    &bin,
                    &dir.join("check"),
                    opts.timeout_s,
                    &[],
                );
                sc.check = v.verdict.clone();
                sc.check_tick = v.tick;
                sc.check_detail = [v.detail, v.stopped, v.last_key]
                    .into_iter()
                    .filter(|x| !x.is_empty())
                    .collect::<Vec<_>>()
                    .join("; ");
            }
            // keep the verdict and the pictures, not every frame of both sides
            if let Ok(rd) = std::fs::read_dir(dir.join("check")) {
                for e in rd.flatten() {
                    if e.file_name() != "diverged" && e.path().is_dir() {
                        let _ = std::fs::remove_dir_all(e.path());
                    }
                }
            }
            let _ = std::fs::remove_file(&bin);
        }
    }
    let _ = std::fs::remove_dir_all(dir.join("run.work"));
    // the decompiler's engines' trees are large: keep merged/ and the reports
    if let Ok(rd) = std::fs::read_dir(&dec) {
        for e in rd.flatten() {
            let n = e.file_name();
            if e.path().is_dir() && n != "merged" {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    mark_skipped(&mut sc);
    sc.category = category(&sc).into();
    sc.secs = t0.elapsed().as_secs_f64();
    sc
}

/// The construct a port stopped at, from port-check's "the port stopped:
/// untranslated (api X): …" — `api X`, or the whole reason.
pub fn first_stop_of(detail: &str) -> Option<String> {
    let i = detail.find("untranslated (")?;
    let rest = &detail[i + "untranslated (".len()..];
    let end = rest.find("): ").or_else(|| rest.rfind(')'))?;
    Some(rest[..end].to_string())
}

/// The summary of many scouted games, in Markdown.
pub fn scout_summary(scouts: &[Scout], texts: &[Texts]) -> String {
    let story: BTreeMap<&str, String> = texts
        .iter()
        .map(|t| (t.stem.as_str(), marks_cell(t)))
        .collect();
    let mut out = String::new();
    let mut by_cat: BTreeMap<&str, Vec<&Scout>> = BTreeMap::new();
    for s in scouts {
        by_cat.entry(s.category.as_str()).or_default().push(s);
    }
    let _ = writeln!(out, "# j2me-check --scout: {} jars\n", scouts.len());
    let _ = writeln!(out, "| category | jars |\n|---|---|");
    for (c, v) in &by_cat {
        let _ = writeln!(out, "| {c} | {} |", v.len());
    }
    // missing API: in how many games, from the trial translation
    let mut api: BTreeMap<String, (BTreeSet<String>, usize)> = BTreeMap::new();
    let mut table_gap: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for s in scouts {
        for (n, m) in &s.todo_api {
            let e = api.entry(m.clone()).or_default();
            e.0.insert(s.stem.clone());
            e.1 += n;
        }
        for (m, _) in &s.not_in_table {
            table_gap
                .entry(m.clone())
                .or_default()
                .insert(s.stem.clone());
        }
    }
    let mut api: Vec<_> = api.into_iter().collect();
    api.sort_by(|a, b| {
        b.1 .0
            .len()
            .cmp(&a.1 .0.len())
            .then(b.1 .1.cmp(&a.1 .1))
            .then(a.0.cmp(&b.0))
    });
    let _ = writeln!(
        out,
        "\n## API the translation lacks (`todo_ai` reasons `api …`), by the number of games\n"
    );
    let _ = writeln!(out, "| member | games | sites |\n|---|---|---|");
    for (m, (g, n)) in api.iter().take(80) {
        let _ = writeln!(out, "| `{m}` | {} | {n} |", g.len());
    }
    // the same by class
    let mut by_class: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (m, (g, _)) in &api {
        let head = m.split('(').next().unwrap_or(m);
        let class = head.rsplit_once('.').map(|x| x.0).unwrap_or(head);
        by_class
            .entry(class.to_string())
            .or_default()
            .extend(g.iter().cloned());
    }
    let mut by_class: Vec<_> = by_class.into_iter().collect();
    by_class.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    let _ = writeln!(
        out,
        "\n## The same by class\n\n| class | games |\n|---|---|"
    );
    for (c, g) in &by_class {
        let _ = writeln!(out, "| `{c}` | {} |", g.len());
    }
    let mut gap: Vec<_> = table_gap.into_iter().collect();
    gap.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    let _ = writeln!(
        out,
        "\n## Platform members not in the API table (static, from the class files), top 60\n\n| member | games |\n|---|---|"
    );
    for (m, g) in gap.iter().take(60) {
        let _ = writeln!(out, "| `{m}` | {} |", g.len());
    }
    // what stops a trial port first: the untranslated construct it met
    let mut first_stop: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for s in scouts {
        if let Some(m) = first_stop_of(&s.check_detail) {
            first_stop.entry(m).or_default().insert(s.stem.clone());
        }
    }
    let mut fs: Vec<_> = first_stop.into_iter().collect();
    fs.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    let _ = writeln!(
        out,
        "\n## What stops the trial port first (`the port stopped: untranslated …`)\n\n| construct | games |\n|---|---|"
    );
    for (m, g) in &fs {
        let _ = writeln!(
            out,
            "| `{m}` | {} ({}) |",
            g.len(),
            g.iter().cloned().collect::<Vec<_>>().join(", ")
        );
    }
    // what midp-rt lacks to start a game, and why translations failed
    let mut missing_class: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut port_fail: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for s in scouts {
        if let Some(i) = s.run_note.find("NoClassDefFoundError: ") {
            let c = s.run_note[i + 22..]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .replace('/', ".");
            missing_class.entry(c).or_default().insert(s.stem.clone());
        }
        if !s.port_rust_note.is_empty() {
            let key: String = s
                .port_rust_note
                .split(':')
                .next()
                .unwrap_or("")
                .chars()
                .take(90)
                .collect();
            port_fail.entry(key).or_default().insert(s.stem.clone());
        }
    }
    let _ = writeln!(
        out,
        "\n## Classes midp-rt lacks to start the original\n\n| class | games |\n|---|---|"
    );
    for (c, g) in &missing_class {
        let _ = writeln!(
            out,
            "| `{c}` | {} ({}) |",
            g.len(),
            g.iter().cloned().collect::<Vec<_>>().join(", ")
        );
    }
    let _ = writeln!(
        out,
        "\n## Why port-rust failed\n\n| reason | games |\n|---|---|"
    );
    for (c, g) in &port_fail {
        let _ = writeln!(
            out,
            "| `{c}` | {} ({}) |",
            g.len(),
            g.iter().cloned().collect::<Vec<_>>().join(", ")
        );
    }
    let _ = writeln!(
        out,
        "\n## Every jar\n\n| jar | name | classes / KB | category | run (ticks, distinct frames) | port-rust: todo_ai (api) | build | port vs original | 3D | network | vendor | story signs | note |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|"
    );
    for s in scouts {
        let check = match (s.check.as_str(), s.check_tick) {
            ("diverged", Some(t)) => format!("diverged at {t}"),
            (c, _) => c.to_string(),
        };
        let build = if s.build == "failed" {
            format!("failed ({} errors)", s.build_errors)
        } else {
            s.build.clone()
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} / {} | **{}** | {} ({}, {}) | {} ({}) | {} | {} | {} | {} | {} | {} | {} |",
            s.stem,
            s.midlet_name.replace('|', "/"),
            s.classes,
            s.class_kb,
            s.category,
            s.run,
            s.run_ticks,
            s.run_distinct_frames,
            s.todo_ai,
            s.todo_api.iter().map(|x| x.0).sum::<usize>(),
            build,
            check,
            s.three_d.join(","),
            s.network.join(","),
            s.vendor_api.join(","),
            story.get(s.stem.as_str()).cloned().unwrap_or_default(),
            [&s.run_note, &s.port_rust_note, &s.first_build_error]
                .into_iter()
                .find(|x| !x.is_empty())
                .map(|x| x.replace('|', "/"))
                .unwrap_or_default(),
        );
    }
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// The game's texts: signs of a story with choices
// ─────────────────────────────────────────────────────────────────────────────

/// Windows-1251, the high half (0x80 …).
const CP1251_HIGH: [char; 64] = [
    'Ђ', 'Ѓ', '‚', 'ѓ', '„', '…', '†', '‡', '€', '‰', 'Љ', '‹', 'Њ', 'Ќ', 'Ћ', 'Џ', 'ђ', '‘', '’',
    '“', '”', '•', '–', '—', '?', '™', 'љ', '›', 'њ', 'ќ', 'ћ', 'џ', '\u{a0}', 'Ў', 'ў', 'Ј', '¤',
    'Ґ', '¦', '§', 'Ё', '©', 'Є', '«', '¬', '\u{ad}', '®', 'Ї', '°', '±', 'І', 'і', 'ґ', 'µ', '¶',
    '·', 'ё', '№', 'є', '»', 'ј', 'Ѕ', 'ѕ', 'ї',
];

fn cp1251(b: u8) -> char {
    match b {
        0..=0x7f => b as char,
        0x80..=0xbf => CP1251_HIGH[(b - 0x80) as usize],
        _ => char::from_u32(0x410 + (b - 0xc0) as u32).unwrap_or('?'),
    }
}

/// A resource's bytes as text: UTF-8 (also Java's modified UTF-8), UTF-16
/// (big- or little-endian, as `char` arrays and `writeChars` leave it) or
/// Windows-1251 — whichever reads as text.
pub fn decode_text(b: &[u8]) -> String {
    // UTF-16: Cyrillic is 0x04xx, Latin 0x00xx — one byte of each pair is 0x00 or 0x04
    let pairs = b.len() / 2;
    if pairs > 8 {
        let even = b.iter().step_by(2).filter(|x| **x == 0 || **x == 4).count();
        let odd = b
            .iter()
            .skip(1)
            .step_by(2)
            .filter(|x| **x == 0 || **x == 4)
            .count();
        let units = |be: bool| -> String {
            let v: Vec<u16> = b
                .chunks_exact(2)
                .map(|c| {
                    if be {
                        u16::from_be_bytes([c[0], c[1]])
                    } else {
                        u16::from_le_bytes([c[0], c[1]])
                    }
                })
                .collect();
            String::from_utf16_lossy(&v)
        };
        if even * 10 > pairs * 6 && even > odd * 2 {
            return units(true);
        }
        if odd * 10 > pairs * 6 && odd > even * 2 {
            return units(false);
        }
    }
    if let Ok(t) = std::str::from_utf8(b) {
        return t.to_string();
    }
    let lossy = String::from_utf8_lossy(b);
    let bad = lossy.chars().filter(|c| *c == '\u{fffd}').count();
    let multi = lossy
        .chars()
        .filter(|c| (*c as u32) >= 0x80 && *c != '\u{fffd}')
        .count();
    if multi > 4 * bad.max(1) {
        return lossy.into_owned();
    }
    b.iter().map(|x| cp1251(*x)).collect()
}

/// The readable pieces of a text: runs between control characters with at
/// least three letters.
pub fn text_pieces(t: &str) -> Vec<String> {
    t.split(|c: char| (c.is_control() && c != '\t') || c == '\u{fffd}')
        .map(str::trim)
        .filter(|p| p.chars().filter(|c| c.is_alphabetic()).count() >= 3)
        .map(str::to_string)
        .collect()
}

/// A piece of a binary resource that reads as words, not as bytes decoded
/// by chance: mostly letters, spaces and punctuation, with two words of three
/// letters or more in one script each, or one such long word alone.
pub fn looks_like_text(p: &str) -> bool {
    let n = p.chars().count();
    let good = p
        .chars()
        .filter(|c| {
            c.is_alphabetic() || *c == ' ' || ",.!?:;-—«»\"'()".contains(*c) || c.is_ascii_digit()
        })
        .count();
    let words = p
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| {
            w.chars().count() >= 3
                && w.chars().collect::<BTreeSet<_>>().len() >= 3
                && (w.chars().all(|c| c.is_ascii_alphabetic())
                    || w.chars().all(|c| ('\u{400}'..='\u{4ff}').contains(&c)))
        })
        .count();
    good * 10 >= n * 8 && (words >= 2 || (words == 1 && (6..=40).contains(&n) && good == n))
}

/// A sign of a story with choices, and its words (lower case; a word
/// starting with `^` must begin a word).
pub const STORY_MARKS: &[(&str, &str, &[&str])] = &[
    (
        "hero",
        "choice of a hero / character / class / race",
        &[
            "выберите героя",
            "выбор героя",
            "выберите персонажа",
            "выбор персонажа",
            "выберите класс",
            "выбор класса",
            "выберите расу",
            "выбор расы",
            "выберите профессию",
            "выберите себе",
            "создайте героя",
            "создание героя",
            "создание персонажа",
            "имя героя",
            "^create character",
            "^create hero",
            "^create your hero",
            "^choose your hero",
            "^choose hero",
            "^select hero",
            "^select your hero",
            "^choose character",
            "^choose your character",
            "^select character",
            "^select your character",
            "^choose class",
            "^choose a class",
            "^select class",
            "^choose race",
            "^select race",
        ],
    ),
    (
        "heroes",
        "several playable heroes",
        &[
            "играть за ",
            "за кого играть",
            "играбельн",
            "^play as ",
            "^playable",
            "ваши герои",
            "ваших героев",
            "присоединился к отряду",
            "присоединилась к отряду",
            "присоединяется к отряду",
            "к вам присоедин",
            "в ваш отряд",
            "новый персонаж",
            "^joins your party",
            "^joined your party",
            "^your heroes",
            "^your party",
        ],
    ),
    (
        "sides",
        "campaigns for different sides / races",
        &[
            "кампания за",
            "кампании за",
            "кампанию за",
            "за альянс",
            "за орду",
            "за людей",
            "за эльфов",
            "за орков",
            "за нежить",
            "выберите сторону",
            "выбор стороны",
            "на чьей стороне",
            "^choose side",
            "^choose your side",
            "^select side",
            "^campaign for",
            "^human campaign",
            "^orc campaign",
            "^elf campaign",
            "^allied campaign",
            "^axis campaign",
            "кампания союзников",
            "кампания германии",
            "кампания ссср",
        ],
    ),
    (
        "class_change",
        "change of class",
        &[
            "смена класса",
            "сменить класс",
            "смене класса",
            "новый класс",
            "повышение класса",
            "^change class",
            "^class change",
            "^new class",
            "^promotion",
            "^promoted to",
        ],
    ),
    (
        "choices",
        "choices with consequences",
        &[
            "ваш выбор",
            "сделайте выбор",
            "сделать выбор",
            "ваше решение",
            "последстви",
            "^your choice",
            "^make a choice",
            "^choose wisely",
            "^consequence",
            "^your decision",
            "если вы откажетесь",
            "если откажешься",
            "если согласишься",
            "если вы согласитесь",
            "вы предали",
            "предать",
            "^if you refuse",
            "^betray",
        ],
    ),
    (
        "endings",
        "several endings",
        &[
            "концовк",
            "другой конец",
            "плохой конец",
            "хороший конец",
            "^ending",
            "^endings",
            "^good end",
            "^bad end",
            "^secret end",
        ],
    ),
    (
        "unlock",
        "opens after completing the game",
        &[
            "после прохождения",
            "пройдите игру",
            "откроется после",
            "станет доступ",
            "открыт новый",
            "открыта новая",
            "разблокир",
            "^unlocked",
            "^unlock ",
            "^after completing",
            "^complete the game",
            "^new game+",
            "новая игра+",
        ],
    ),
];

/// One sign found in a game's texts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoryMark {
    pub mark: String,
    pub hits: usize,
    /// Up to three quotes: `source: …text…`.
    pub quotes: Vec<String>,
}

fn find_word(hay: &str, needle: &str) -> Option<usize> {
    let (word, n) = match needle.strip_prefix('^') {
        Some(n) => (true, n),
        None => (false, needle),
    };
    let mut from = 0;
    while let Some(i) = hay[from..].find(n) {
        let at = from + i;
        let before = hay[..at].chars().next_back();
        if !word || !before.is_some_and(char::is_alphanumeric) {
            return Some(at);
        }
        from = at + n.len();
    }
    None
}

fn quote_around(piece: &str, at: usize) -> String {
    let chars: Vec<(usize, char)> = piece.char_indices().collect();
    let pos = chars.iter().position(|(i, _)| *i >= at).unwrap_or(0);
    let start = pos.saturating_sub(50);
    let end = (pos + 70).min(chars.len());
    let mut q: String = chars[start..end].iter().map(|(_, c)| *c).collect();
    q = q.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        q = format!("…{q}");
    }
    if end < chars.len() {
        q.push('…');
    }
    q
}

/// The signs in texts `(source, piece)`.
pub fn story_marks(texts: &[(String, String)]) -> Vec<StoryMark> {
    let mut out = Vec::new();
    for (id, _, words) in STORY_MARKS {
        let mut m = StoryMark {
            mark: id.to_string(),
            ..Default::default()
        };
        let mut seen = BTreeSet::new();
        for (src, piece) in texts {
            let low = piece.to_lowercase();
            // quote the text as written when lower-casing kept the offsets
            let shown = if low.len() == piece.len() {
                piece
            } else {
                &low
            };
            for w in *words {
                if let Some(at) = find_word(&low, w) {
                    m.hits += 1;
                    let q = quote_around(shown, at);
                    if m.quotes.len() < 3 && seen.insert(q.clone()) {
                        m.quotes.push(format!("{src}: {q}"));
                    }
                    break;
                }
            }
        }
        if m.hits > 0 {
            out.push(m);
        }
    }
    // several classes named in one text: a choice of class
    let mut m = StoryMark {
        mark: "classes".into(),
        ..Default::default()
    };
    for (src, piece) in texts {
        let low = piece.to_lowercase();
        let named: BTreeSet<&str> = CLASS_WORDS
            .iter()
            .filter(|w| {
                find_word(&low, &format!("^{w}")).is_some_and(|at| {
                    !low[at + w.len()..]
                        .chars()
                        .next()
                        .is_some_and(char::is_alphabetic)
                })
            })
            .copied()
            .collect();
        if named.len() >= 3 {
            m.hits += 1;
            if m.quotes.len() < 3 {
                m.quotes.push(format!("{src}: {}", quote_around(piece, 0)));
            }
        }
    }
    if m.hits > 0 {
        out.push(m);
    }
    out
}

/// Character classes; three named in one text suggest a choice of class.
pub const CLASS_WORDS: &[&str] = &[
    "воин",
    "маг",
    "лучник",
    "жрец",
    "паладин",
    "вор",
    "варвар",
    "клирик",
    "некромант",
    "друид",
    "охотник",
    "рыцарь",
    "колдун",
    "волшебник",
    "разбойник",
    "ассасин",
    "монах",
    "шаман",
    "warrior",
    "mage",
    "archer",
    "priest",
    "paladin",
    "thief",
    "rogue",
    "barbarian",
    "cleric",
    "necromancer",
    "druid",
    "hunter",
    "knight",
    "wizard",
    "sorcerer",
    "assassin",
    "monk",
    "shaman",
];

/// Every text of a jar: the string literals of its classes and its
/// resources (images and sounds left out), in readable pieces.
pub fn jar_texts(path: &Path) -> Result<Vec<(String, String)>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    const SKIP: &[&str] = &[
        ".png", ".gif", ".jpg", ".jpeg", ".bmp", ".mid", ".midi", ".wav", ".amr", ".mp3", ".mmf",
        ".ott", ".aac", ".m4a", ".3gp", ".mp4", ".m3g", ".mbac", ".mtra", ".bac",
    ];
    for i in 0..z.len() {
        let Ok(mut e) = z.by_index(i) else { continue };
        if e.is_dir() {
            continue;
        }
        let name = e.name().to_string();
        let low = name.to_lowercase();
        if SKIP.iter().any(|x| low.ends_with(x))
            || low.starts_with("meta-inf/") && !low.ends_with(".mf")
        {
            continue;
        }
        let mut buf = Vec::new();
        if e.read_to_end(&mut buf).is_err() || buf.len() > 4 << 20 {
            continue;
        }
        if low.ends_with(".class") {
            if let Ok(c) = parse_class(&buf) {
                for st in c.strings {
                    for p in text_pieces(&st) {
                        out.push((name.clone(), p));
                    }
                }
            }
        } else {
            for p in text_pieces(&decode_text(&buf)) {
                if looks_like_text(&p) {
                    out.push((name.clone(), p));
                }
            }
        }
    }
    Ok(out)
}

/// What the text pass found in one jar (`texts.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Texts {
    pub jar: String,
    pub stem: String,
    pub pieces: usize,
    /// Pieces with Cyrillic letters.
    pub cyrillic: usize,
    pub marks: Vec<StoryMark>,
}

pub fn texts_of(jar: &Path) -> Texts {
    let mut t = Texts {
        jar: s(jar),
        stem: stem_of(jar),
        ..Default::default()
    };
    if let Ok(texts) = jar_texts(jar) {
        t.pieces = texts.len();
        t.cyrillic = texts
            .iter()
            .filter(|(_, p)| p.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c)))
            .count();
        t.marks = story_marks(&texts);
    }
    t
}

/// The signs of a game in a word list for the table.
pub fn marks_cell(t: &Texts) -> String {
    t.marks
        .iter()
        .map(|m| format!("{} {}", m.mark, m.hits))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The text section of the summary: candidates by the number of signs.
pub fn texts_summary(texts: &[Texts], watch: &[&str]) -> String {
    let mut out = String::new();
    let label = |id: &str| {
        STORY_MARKS
            .iter()
            .find(|m| m.0 == id)
            .map(|m| m.1)
            .unwrap_or(if id == "classes" {
                "three classes named in one text"
            } else {
                ""
            })
    };
    let _ = writeln!(
        out,
        "\n## Story signs in the games' texts\n\nSigns: {}.\n",
        STORY_MARKS
            .iter()
            .map(|m| format!("`{}` — {}", m.0, m.1))
            .chain(std::iter::once(
                "`classes` — three classes named in one text".to_string()
            ))
            .collect::<Vec<_>>()
            .join("; ")
    );
    let mut ranked: Vec<&Texts> = texts.iter().filter(|t| !t.marks.is_empty()).collect();
    ranked.sort_by(|a, b| {
        b.marks
            .len()
            .cmp(&a.marks.len())
            .then(
                b.marks
                    .iter()
                    .map(|m| m.hits)
                    .sum::<usize>()
                    .cmp(&a.marks.iter().map(|m| m.hits).sum::<usize>()),
            )
            .then(a.stem.cmp(&b.stem))
    });
    let _ = writeln!(out, "### Top candidates\n");
    for t in ranked.iter().take(25) {
        let _ = writeln!(out, "**{}** — {}", t.stem, marks_cell(t));
        for m in &t.marks {
            for q in &m.quotes {
                let _ = writeln!(
                    out,
                    "- {} ({}): «{}»",
                    m.mark,
                    label(&m.mark),
                    q.replace('|', "/")
                );
            }
        }
        let _ = writeln!(out);
    }
    let _ = writeln!(
        out,
        "### Games asked about\n\n| game | texts (Cyrillic) | signs |\n|---|---|---|"
    );
    for w in watch {
        let wl = w.to_lowercase();
        for t in texts.iter().filter(|t| t.stem.to_lowercase().contains(&wl)) {
            let _ = writeln!(
                out,
                "| {} | {} ({}) | {} |",
                t.stem,
                t.pieces,
                t.cyrillic,
                cell(&marks_cell(t))
            );
        }
    }
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// Check of a corpus
// ─────────────────────────────────────────────────────────────────────────────

/// One recording of a game, checked.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RecordingResult {
    pub game: String,
    pub playthrough: String,
    pub version: i64,
    pub ticks: usize,
    pub events: usize,
    pub pointer_events: usize,
    pub schedule: String,
    pub todo_ai: usize,
    /// With readable names (the port's verdict).
    pub check: CheckVerdict,
    /// Without names (`--names off`).
    pub check_off: CheckVerdict,
    /// names-check: `OK` / `CHANGED` / `-`.
    pub names: String,
    /// determinism-gate of the game's jar.
    pub gate: String,
    pub verdict: String,
    pub pictures_dir: String,
}

/// 0 — every recording matched; 3 — one diverged; 4 — none diverged but a
/// check could not fail (its self-test was blind); 1 — none diverged but one
/// had no verdict (or nothing was checked).
pub fn check_exit_code(results: &[RecordingResult]) -> i32 {
    if results.iter().any(|r| r.verdict == "diverged") {
        3
    } else if results.iter().any(|r| r.verdict == "blind") {
        4
    } else if results.is_empty() || results.iter().any(|r| r.verdict != "match") {
        1
    } else {
        0
    }
}

/// The verdict of a recording: the port's, made worse by names-check and the
/// gate (readable names that change a verdict, or an original that does not
/// replay the same, is no MATCH).
pub fn combined_verdict(check: &CheckVerdict, names: &str, gate: &str) -> String {
    match check.verdict.as_str() {
        "match" if names == "CHANGED" => "diverged".into(),
        // a MATCH of a check that was not shown to fail proves nothing
        "match" if check.self_test != "OK" => "blind".into(),
        "match" if gate.starts_with("DIVERGED") || gate.starts_with("FAILED") => {
            "no_verdict".into()
        }
        v => v.into(),
    }
}

/// The port's verdict with its self-test: `MATCH ✓` (the check was shown to
/// fail on spoiled input), `MATCH (self-test BLIND)`.
fn with_self_test(c: &CheckVerdict) -> String {
    match c.self_test.as_str() {
        "OK" => format!("{} ✓", c.key()),
        "" if c.verdict == "match" => format!("{} (no self-test)", c.key()),
        "" => c.key(),
        st => format!("{} (self-test {st})", c.key()),
    }
}

fn cell(s: &str) -> String {
    let s = s.replace('|', "/").replace('\n', " ");
    if s.is_empty() {
        "—".into()
    } else {
        s
    }
}

pub fn check_markdown(results: &[RecordingResult], header: &str) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "# j2me-check\n\n{header}\n");
    let _ = writeln!(
        s,
        "| game | recording | v | ticks | events | todo_ai | port (names) | port (no names) | names-check | determinism-gate | verdict | first divergence |\n|---|---|---|---|---|---|---|---|---|---|---|---|"
    );
    for r in results {
        let div = match r.check.verdict.as_str() {
            "diverged" => format!(
                "tick {} — {}; last key: {}; {}",
                r.check.tick.unwrap_or(0),
                r.check.detail,
                r.check.last_key,
                if r.check.pictures.is_empty() {
                    r.check.stopped.clone()
                } else {
                    r.check.pictures.clone()
                }
            ),
            "no_verdict" => r.check.detail.clone(),
            _ => String::new(),
        };
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {}{} | {} | {} | {} | {} | {} | **{}** | {} |",
            cell(&r.game),
            cell(&r.playthrough),
            r.version,
            r.ticks,
            r.events,
            if r.pointer_events > 0 {
                format!(" ({} pointer)", r.pointer_events)
            } else {
                String::new()
            },
            r.todo_ai,
            with_self_test(&r.check),
            with_self_test(&r.check_off),
            cell(&r.names),
            cell(&r.gate),
            r.verdict,
            cell(&div)
        );
    }
    s
}

fn check_corpus(
    cfg: &Config,
    only: &[String],
    no_gate: bool,
    no_names: bool,
) -> Result<i32, String> {
    let work = expand(&cfg.check.work);
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let kit = Kit::new(&cfg.tools, &work);
    let mut env = quiet_env(&work);
    if let Some(h) = &cfg.tools.home {
        env.push(("ARLECCHINO_HOME".into(), s(&expand(h))));
    }
    let r = Runner {
        env,
        timeout: Duration::from_secs(cfg.check.timeout_s),
    };
    let games: Vec<&Game> = cfg
        .games
        .iter()
        .filter(|g| only.is_empty() || only.contains(&g.name))
        .collect();
    if games.is_empty() {
        return Err("no games to check (the corpus has no [[game]], or --game names none)".into());
    }

    // determinism-gate.sh on the jars of the corpus (a folder of links).
    let mut gate: BTreeMap<String, String> = BTreeMap::new();
    let mut gate_note = "not run (--no-gate or gate_runs = 0)".to_string();
    if !no_gate && cfg.check.gate_runs >= 2 {
        match kit
            .source
            .as_ref()
            .map(|d| d.join("scripts/determinism-gate.sh"))
        {
            Some(script) if script.is_file() => {
                let corpus = work.join("gate-corpus");
                let _ = std::fs::remove_dir_all(&corpus);
                let _ = std::fs::create_dir_all(&corpus);
                let mut stems = BTreeMap::new();
                for g in &games {
                    let jar = expand(&g.jar);
                    let ext = jar
                        .extension()
                        .map(|e| e.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    let link = corpus.join(format!("{}.{ext}", g.name));
                    if stems.insert(g.name.clone(), ()).is_none() {
                        let _ = std::os::unix::fs::symlink(&jar, &link);
                    }
                }
                let mut extra = vec![
                    ("RUNS", cfg.check.gate_runs.to_string()),
                    ("TICKS", cfg.check.gate_ticks.to_string()),
                    ("PAR", cfg.check.gate_par.to_string()),
                    ("WORK", s(&work.join("gate-work"))),
                    ("KEEP", "0".into()),
                ];
                if let Some(m) = &kit.midp_rt {
                    extra.push(("MIDP_RT", m.clone()));
                }
                let _ = std::fs::remove_dir_all(work.join("gate-work"));
                let log = work.join("determinism-gate.log");
                let end = r.run(&["bash".into(), s(&script), s(&corpus)], None, &extra, &log);
                gate = parse_gate(&read(&log));
                gate_note = format!(
                    "{} runs × {} ticks per jar, exit {:?}{}; log {}",
                    cfg.check.gate_runs,
                    cfg.check.gate_ticks,
                    end.code,
                    if end.timed_out { " (time limit)" } else { "" },
                    log.display()
                );
                println!("determinism-gate: {gate_note}");
            }
            _ => gate_note = "not run: [tools] source has no scripts/determinism-gate.sh".into(),
        }
    }

    let mut results = Vec::new();
    for g in &games {
        let jar = expand(&g.jar);
        let gdir = work.join(&g.name);
        let _ = std::fs::create_dir_all(&gdir);
        let dec = match &g.decompiled {
            Some(d) => expand(d),
            None => gdir.join("dec"),
        };
        let (ok, _) = kit.decompile(&r, &jar, &dec, false);
        let fail_all = |why: String, results: &mut Vec<RecordingResult>| {
            for p in &g.playthroughs {
                results.push(RecordingResult {
                    game: g.name.clone(),
                    playthrough: p.clone(),
                    check: CheckVerdict {
                        verdict: "no_verdict".into(),
                        detail: why.clone(),
                        ..Default::default()
                    },
                    verdict: "no_verdict".into(),
                    ..Default::default()
                });
            }
        };
        if !ok {
            fail_all(
                format!("no decompiled tree in {}", dec.display()),
                &mut results,
            );
            continue;
        }
        // port-rust and the build, with names and (for names-check) without
        let modes: &[&str] = if no_names {
            &["auto"]
        } else {
            &["auto", "off"]
        };
        let mut bins: BTreeMap<&str, Result<(PathBuf, PortReport), String>> = BTreeMap::new();
        for mode in modes {
            let mdir = gdir.join(mode);
            let _ = std::fs::create_dir_all(&mdir);
            let mut extra: Vec<String> = g.port_rust_args.iter().map(|a| s(&expand(a))).collect();
            if *mode == "auto" {
                if let Some(o) = &g.observed {
                    extra.push("--observed".to_string());
                    extra.push(s(&expand(o)));
                }
                if let Some(nm) = &g.names_map {
                    let copy = mdir.join("names.map");
                    let _ = std::fs::copy(expand(nm), &copy);
                    extra.push("--names-map".to_string());
                    extra.push(s(&copy));
                }
            }
            // as Arlecchino's names-check: the readable port is also the tidy
            // one with readable numbers; the plain one is neither
            let on = if *mode == "auto" { "on" } else { "off" };
            for f in ["--readable", "--tidy"] {
                extra.push(f.to_string());
                extra.push(on.to_string());
            }
            let crate_dir = mdir.join("port");
            let (end, rep) = kit.port_rust(&r, &dec, &crate_dir, mode, &extra);
            if !crate_dir.join("Cargo.toml").is_file() {
                bins.insert(
                    mode,
                    Err(format!(
                        "port-rust --names {mode} failed (exit {:?})",
                        end.code
                    )),
                );
                continue;
            }
            let bin = mdir.join("trace");
            let _ = std::fs::remove_file(&bin);
            let (ok, errors, first, _) = kit.build(&r, &crate_dir, &bin, &format!("check-{mode}"));
            println!(
                "{}: port --names {mode}: {} todo_ai, build {}",
                g.name,
                rep.todo_ai,
                if ok {
                    "ok".to_string()
                } else {
                    format!("failed, {errors} errors")
                }
            );
            bins.insert(
                mode,
                if ok {
                    Ok((bin, rep))
                } else {
                    Err(format!(
                        "the port does not build ({errors} errors): {}",
                        first.unwrap_or_default()
                    ))
                },
            );
        }
        let res = gdir.join("res");
        if g.res_from_jar {
            if let Err(e) = unpack_jar(&expand(&g.jar), &res) {
                eprintln!("j2me-check: {}: the jar is not unpacked: {e}", g.name);
            }
        }
        let check_args = g.check_args(&res);
        for (i, p) in g.playthroughs.iter().enumerate() {
            let play = expand(p);
            let rec = read_recording(&play);
            let label = play
                .file_stem()
                .map(|x| x.to_string_lossy().into_owned())
                .unwrap_or_else(|| format!("{i}"));
            let mut res = RecordingResult {
                game: g.name.clone(),
                playthrough: label.clone(),
                gate: gate.get(&g.name).cloned().unwrap_or_else(|| "—".into()),
                ..Default::default()
            };
            match &rec {
                Ok(rc) => {
                    res.version = rc.version;
                    res.ticks = rc.ticks;
                    res.events = rc.events;
                    res.pointer_events = rc.pointer_events;
                    res.schedule = rc.schedule();
                }
                Err(e) => {
                    res.check = CheckVerdict {
                        verdict: "no_verdict".into(),
                        detail: format!("the robot cannot read the recording: {e}"),
                        ..Default::default()
                    };
                    res.verdict = "no_verdict".into();
                    results.push(res);
                    continue;
                }
            }
            for mode in modes {
                let v = match bins.get(mode) {
                    Some(Ok((bin, rep))) => {
                        if *mode == "auto" {
                            res.todo_ai = rep.todo_ai;
                        }
                        let out = gdir.join(mode).join(format!("check-{label}"));
                        let (v, _) = kit.port_check(
                            &r,
                            &jar,
                            &play,
                            bin,
                            &out,
                            cfg.check.timeout_s,
                            &check_args,
                        );
                        if *mode == "auto" && v.verdict == "diverged" {
                            res.pictures_dir = s(&out.join("diverged"));
                        }
                        v
                    }
                    Some(Err(e)) => CheckVerdict {
                        verdict: "no_verdict".into(),
                        detail: e.clone(),
                        ..Default::default()
                    },
                    None => CheckVerdict::default(),
                };
                if *mode == "auto" {
                    res.check = v;
                } else {
                    res.check_off = v;
                }
            }
            res.names = if no_names {
                "-".into()
            } else if res.check.key() == res.check_off.key() {
                "OK".into()
            } else {
                "CHANGED".into()
            };
            res.verdict = combined_verdict(&res.check, &res.names, &res.gate);
            println!(
                "{} / {}: {} ({} ticks){}",
                res.game,
                res.playthrough,
                res.verdict,
                res.ticks,
                match res.check.tick {
                    Some(t) => format!(", first divergence at tick {t}"),
                    None => String::new(),
                }
            );
            results.push(res);
        }
    }
    let code = check_exit_code(&results);
    let header = format!(
        "Arlecchino: `{}`; midp-rt: `{}`; determinism-gate: {gate_note}.",
        kit.arlecchino,
        kit.midp_rt.as_deref().unwrap_or("(Arlecchino's search)")
    );
    let md = check_markdown(&results, &header);
    let md_path = work.join("report.md");
    let json_path = work.join("report.json");
    std::fs::write(&md_path, &md).map_err(|e| format!("{}: {e}", md_path.display()))?;
    let report = json!({
        "format": "brighella-j2me-check",
        "version": 1,
        "exit_code": code,
        "gate": gate_note,
        "results": results,
    });
    std::fs::write(
        &json_path,
        serde_json::to_string_pretty(&report).unwrap_or_default() + "\n",
    )
    .map_err(|e| format!("{}: {e}", json_path.display()))?;
    println!("report: {} , {}", md_path.display(), json_path.display());
    Ok(code)
}

// ─────────────────────────────────────────────────────────────────────────────
// Command line
// ─────────────────────────────────────────────────────────────────────────────

pub const USAGE: &str = "\
usage: <robot> j2me-check [--config FILE] [--game NAME]… [--no-gate] [--no-names]
       <robot> j2me-check [--config FILE] [--game NAME]… --audits
       <robot> j2me-check [--config FILE] --scout JAR… [--out DIR] [--full-3d]
       <robot> j2me-check [--config FILE] --scout-catalog CATALOG.tsv --jar-dir DIR [--out DIR]
       <robot> j2me-check [--config FILE] --texts (--scout JAR… | --scout-catalog … --jar-dir DIR) [--out DIR]
       <robot> j2me-check [--config FILE] --scout-summary DIR
       <robot> j2me-check [--config FILE] --suite [NAME…] [--out DIR] [--update-recordings]";

struct Opts {
    config: PathBuf,
    games: Vec<String>,
    no_gate: bool,
    no_names: bool,
    scout: Vec<PathBuf>,
    catalog: Option<PathBuf>,
    jar_dir: Option<PathBuf>,
    out: Option<PathBuf>,
    summary: Option<PathBuf>,
    full_3d: bool,
    texts: bool,
    suite: bool,
    suites: Vec<String>,
    /// `--suite --update-recordings`: a replay-list recording that no longer
    /// replays is recorded again (see `j2me_suite`).
    update_recordings: bool,
    audits: bool,
}

fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        config: default_config(),
        games: Vec::new(),
        no_gate: false,
        no_names: false,
        scout: Vec::new(),
        catalog: None,
        jar_dir: None,
        out: None,
        summary: None,
        full_3d: false,
        texts: false,
        suite: false,
        suites: Vec::new(),
        update_recordings: false,
        audits: false,
    };
    let mut it = args.iter().peekable();
    let mut scouting = false;
    while let Some(a) = it.next() {
        let mut value = |k: &str| it.next().cloned().ok_or(format!("{k}: needs a value"));
        match a.as_str() {
            "--config" => o.config = expand(&value(a)?),
            "--game" => o.games.push(value(a)?),
            "--no-gate" => o.no_gate = true,
            "--no-names" => o.no_names = true,
            "--full-3d" => o.full_3d = true,
            "--texts" => o.texts = true,
            "--audits" => o.audits = true,
            "--scout" => scouting = true,
            "--suite" => o.suite = true,
            "--update-recordings" => o.update_recordings = true,
            "--scout-catalog" => o.catalog = Some(expand(&value(a)?)),
            "--jar-dir" => o.jar_dir = Some(expand(&value(a)?)),
            "--scout-summary" => o.summary = Some(expand(&value(a)?)),
            "-o" | "--out" => o.out = Some(expand(&value(a)?)),
            "-h" | "--help" => return Err(String::new()),
            x if scouting && !x.starts_with("--") => o.scout.push(expand(x)),
            x if o.suite && !x.starts_with("--") => o.suites.push(x.to_string()),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if scouting && o.scout.is_empty() {
        return Err("--scout: give one or more jars".into());
    }
    if o.update_recordings && !o.suite {
        return Err("--update-recordings goes with --suite".into());
    }
    if o.catalog.is_some() != o.jar_dir.is_some() {
        return Err("--scout-catalog needs --jar-dir (and the other way round)".into());
    }
    Ok(o)
}

/// `<robot> j2me-check …`: 0 — every recording matched (scouting: done);
/// 1 — no verdict; 2 — bad arguments; 3 — a divergence.
pub fn main(args: &[String]) -> i32 {
    let o = match parse_opts(args) {
        Ok(o) => o,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("j2me-check: {e}");
            }
            eprintln!("{USAGE}");
            return 2;
        }
    };
    match run(&o) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("j2me-check: {e}");
            1
        }
    }
}

fn load_config(o: &Opts, required: bool) -> Result<Config, String> {
    match std::fs::read_to_string(&o.config) {
        Ok(t) => Config::parse(&t).map_err(|e| format!("{}: {e}", o.config.display())),
        Err(_) if !required => Ok(Config::default()),
        Err(e) => Err(format!("{}: {e}", o.config.display())),
    }
}

/// The jars a catalog lists (first column), present in `dir`; `.sis`, `.sisx`
/// and `.zip` are not J2ME jars and are left out.
pub fn catalog_jars(text: &str, dir: &Path) -> Vec<PathBuf> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| l.split('\t').next())
        .filter(|f| {
            let low = f.to_lowercase();
            low.ends_with(".jar")
        })
        .map(|f| dir.join(f))
        .collect()
}

/// The audits of the games that say what they must answer, and the name
/// grades (`j2me_audit`): `audits.md`, `audits.json` in the check's work
/// folder. With `--game`, the grades run only when one of them is named.
fn audit_corpus(cfg: &Config, only: &[String]) -> Result<i32, String> {
    use crate::j2me_audit::*;
    let games: Vec<&Game> = cfg
        .games
        .iter()
        .filter(|g| g.audit.is_some() && (only.is_empty() || only.contains(&g.name)))
        .collect();
    let grades: Vec<&Grade> = cfg
        .grades
        .iter()
        .filter(|g| only.is_empty() || only.contains(&g.name))
        .collect();
    if games.is_empty() && grades.is_empty() {
        return Ok(0);
    }
    let work = expand(&cfg.check.work).join("audits");
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let kit = Kit::new(&cfg.tools, &work);
    let r = Runner {
        env: quiet_env(&work),
        timeout: Duration::from_secs(cfg.check.timeout_s),
    };
    let mut rows = Vec::new();
    let mut row =
        |game: &str, audit: &str, verdict: &str, expected: String, got: String, log: &Path| {
            let a = AuditRow {
                game: game.into(),
                audit: audit.into(),
                verdict: verdict.into(),
                expected,
                got,
                log: s(log),
            };
            println!(
                "{} / {}: {} (expected {}, got {})",
                a.game, a.audit, a.verdict, a.expected, a.got
            );
            rows.push(a);
        };
    for g in games {
        let Some(au) = &g.audit else { continue };
        let jar = s(&expand(&g.jar));
        let gdir = work.join(&g.name);
        let _ = std::fs::create_dir_all(&gdir);
        if let Some(want) = &au.float {
            let json = gdir.join("float.json");
            let log = gdir.join("float.log");
            let _ = std::fs::remove_file(&json);
            r.run(
                &kit.arl(&["float-audit", &jar, "--json", &s(&json)]),
                None,
                &[],
                &log,
            );
            let got = float_verdict(&read(&json));
            let v = compare(want, got.as_deref());
            row(
                &g.name,
                "float",
                v,
                want.clone(),
                got.unwrap_or_default(),
                &log,
            );
            // the port the check made (readable names): no f32/f64 where the
            // original has none, and the self-test must see every spoil
            let port = expand(&cfg.check.work).join(&g.name).join("auto/port");
            if port.join("Cargo.toml").is_file() {
                let log = gdir.join("float-port.log");
                let end = r.run(
                    &kit.arl(&["float-audit", &jar, "--port", &s(&port), "--self-test"]),
                    None,
                    &[],
                    &log,
                );
                let line = float_port_line(&read(&log));
                let v = match (line, end.code) {
                    (Some((_, _, b)), _) if b > 0 => "blind",
                    (_, Some(4)) => "blind",
                    (Some((0, _, 0)), Some(0)) => "ok",
                    (Some((n, _, _)), _) if n > 0 => "changed",
                    _ => "error",
                };
                let got = line
                    .map(|(n, c, b)| format!("{n} f32/f64 lines; self-test {c} caught, {b} blind"))
                    .unwrap_or_default();
                row(
                    &g.name,
                    "float-port",
                    v,
                    "0 f32/f64 lines, 0 blind".into(),
                    got,
                    &log,
                );
            }
        }
        if let Some(want) = &au.run_flags {
            let json = gdir.join("device.json");
            let log = gdir.join("device.log");
            let _ = std::fs::remove_file(&json);
            r.run(
                &kit.arl(&["device-audit", &jar, "--json", &s(&json)]),
                None,
                &[],
                &log,
            );
            let got = device_flags(&read(&json)).map(|f| f.join(" "));
            let want = want.join(" ");
            let v = compare(&want, got.as_deref());
            row(&g.name, "device", v, want, got.unwrap_or_default(), &log);
        }
        if !au.variants.is_empty() {
            let json = gdir.join("variants.json");
            let log = gdir.join("variants.log");
            let _ = std::fs::remove_file(&json);
            let mut argv = kit.arl(&["variants", &jar]);
            argv.extend(au.variants.iter().map(|v| s(&expand(v))));
            argv.extend([
                "--json".to_string(),
                s(&json),
                "--tsv".into(),
                s(&gdir.join("variants.tsv")),
            ]);
            let end = r.run(&argv, None, &[], &log);
            let same = variants_same(&read(&json));
            let v = match (end.code, same, au.variants_min_same) {
                (Some(0), Some(n), Some(m)) if n < m => "changed",
                (Some(0), Some(_), _) => "ok",
                _ => "error",
            };
            row(
                &g.name,
                "variants",
                v,
                au.variants_min_same
                    .map(|m| format!(">= {m} the same"))
                    .unwrap_or_default(),
                same.map(|n| format!("{n} the same")).unwrap_or_default(),
                &log,
            );
            let slog = gdir.join("variants-self-test.log");
            let mut st = kit.arl(&["variants", &jar]);
            st.push("--self-test".into());
            let end = r.run(&st, None, &[], &slog);
            row(
                &g.name,
                "variants-self-test",
                self_test_verdict(end.code),
                "every spoil caught".into(),
                format!("exit {:?}", end.code),
                &slog,
            );
        }
        // the self-tests of the two others prove they can still fail
        if au.float.is_some() || au.run_flags.is_some() {
            for tool in ["float-audit", "device-audit"] {
                if tool == "float-audit" && au.float.is_none()
                    || tool == "device-audit" && au.run_flags.is_none()
                {
                    continue;
                }
                let log = gdir.join(format!("{tool}-self-test.log"));
                let end = r.run(&kit.arl(&[tool, &jar, "--self-test"]), None, &[], &log);
                row(
                    &g.name,
                    &format!("{tool}-self-test"),
                    self_test_verdict(end.code),
                    "every spoil caught".into(),
                    format!("exit {:?}", end.code),
                    &log,
                );
            }
        }
    }
    for g in grades {
        let log = work.join(format!("grade-{}.log", g.name));
        let argv: Vec<String> = g
            .cmd
            .iter()
            .map(|a| {
                if a.starts_with('~') {
                    s(&expand(a))
                } else {
                    a.clone()
                }
            })
            .collect();
        if argv.is_empty() {
            row(
                &g.name,
                "grade",
                "error",
                String::new(),
                "empty cmd".into(),
                &log,
            );
            continue;
        }
        r.run(&argv, None, &[], &log);
        let (v, got) = grade_verdict(g, grade_line(&read(&log)));
        let want = [
            g.min_right.map(|m| format!("right >= {m}")),
            g.max_wrong.map(|m| format!("wrong <= {m}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
        row(&g.name, "grade", &v, want, got, &log);
    }
    let code = audit_exit_code(&rows);
    let md = work.join("audits.md");
    std::fs::write(&md, audit_markdown(&rows)).map_err(|e| format!("{}: {e}", md.display()))?;
    let js = work.join("audits.json");
    let report =
        json!({"format": "brighella-j2me-audits", "version": 1, "exit_code": code, "rows": rows});
    std::fs::write(
        &js,
        serde_json::to_string_pretty(&report).unwrap_or_default() + "\n",
    )
    .map_err(|e| format!("{}: {e}", js.display()))?;
    println!("audits: {} , {}", md.display(), js.display());
    Ok(code)
}

fn run(o: &Opts) -> Result<i32, String> {
    if o.suite {
        let cfg = load_config(o, true)?;
        return crate::j2me_suite::run(&cfg, &o.suites, o.out.as_deref(), o.update_recordings);
    }
    if let Some(dir) = &o.summary {
        let mut scouts = Vec::new();
        let mut rd: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .flatten()
            .collect();
        rd.sort_by_key(|e| e.file_name());
        for e in rd {
            let p = e.path().join("scout.json");
            if let Ok(t) = std::fs::read_to_string(&p) {
                match serde_json::from_str::<Scout>(&t) {
                    Ok(sc) => scouts.push(sc),
                    Err(err) => eprintln!("{}: {err}", p.display()),
                }
            }
        }
        let mut texts = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            let mut rd: Vec<_> = rd.flatten().collect();
            rd.sort_by_key(|e| e.file_name());
            for e in rd {
                if let Ok(t) = std::fs::read_to_string(e.path().join("texts.json")) {
                    if let Ok(t) = serde_json::from_str::<Texts>(&t) {
                        texts.push(t);
                    }
                }
            }
        }
        let cfg = load_config(o, false)?;
        let mut md = scout_summary(&scouts, &texts);
        if !texts.is_empty() {
            let watch: Vec<&str> = cfg.scout.watch.iter().map(String::as_str).collect();
            md.push_str(&texts_summary(&texts, &watch));
        }
        let path = dir.join("summary.md");
        std::fs::write(&path, &md).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("{} jars; summary: {}", scouts.len(), path.display());
        return Ok(0);
    }
    if !o.scout.is_empty() || o.catalog.is_some() {
        let cfg = load_config(o, false)?;
        let out = o.out.clone().unwrap_or_else(|| expand(&cfg.scout.work));
        std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
        let kit = Kit::new(&cfg.tools, &out);
        let table = kit.api_table();
        let mut jars = o.scout.clone();
        if let (Some(c), Some(d)) = (&o.catalog, &o.jar_dir) {
            let text = std::fs::read_to_string(c).map_err(|e| format!("{}: {e}", c.display()))?;
            jars.extend(catalog_jars(&text, d));
        }
        if o.texts {
            for jar in &jars {
                let t = texts_of(jar);
                let d = out.join(&t.stem);
                let _ = std::fs::create_dir_all(&d);
                let _ = std::fs::write(
                    d.join("texts.json"),
                    serde_json::to_string_pretty(&t).unwrap_or_default() + "\n",
                );
                if let Ok(all) = jar_texts(jar) {
                    let dump: String = all.iter().map(|(src, p)| format!("{src}\t{p}\n")).collect();
                    let _ = std::fs::write(d.join("texts.txt"), dump);
                }
                println!(
                    "{}: {} pieces ({} Cyrillic); {}",
                    t.stem,
                    t.pieces,
                    t.cyrillic,
                    marks_cell(&t)
                );
            }
            return Ok(0);
        }
        for jar in &jars {
            let sc = scout_one(&kit, &cfg.scout, table.as_ref(), jar, &out, o.full_3d);
            let p = out.join(&sc.stem).join("scout.json");
            let _ = std::fs::write(
                &p,
                serde_json::to_string_pretty(&sc).unwrap_or_default() + "\n",
            );
            println!(
                "{}: {} — run {} ({} ticks, {} distinct frames), todo_ai {} ({} api), build {}, port {}{} [{:.0} s]",
                sc.stem,
                sc.category,
                sc.run,
                sc.run_ticks,
                sc.run_distinct_frames,
                sc.todo_ai,
                sc.todo_api.iter().map(|x| x.0).sum::<usize>(),
                sc.build,
                sc.check,
                sc.check_tick.map(|t| format!(" at {t}")).unwrap_or_default(),
                sc.secs
            );
        }
        return Ok(0);
    }
    let cfg = load_config(o, true)?;
    if o.audits {
        return audit_corpus(&cfg, &o.games);
    }
    let code = check_corpus(&cfg, &o.games, o.no_gate, o.no_names)?;
    let audits = audit_corpus(&cfg, &o.games)?;
    Ok(code.max(audits))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_rust_report_gives_todo_ai_and_the_missing_api() {
        let text = "methods with a body: 487\nmethods without todo_ai: 483 (99.2 %)\nstatements: 12384\ntodo_ai sites: 9\n\nname map: 417 entries applied\n\ntodo_ai by reason:\n      2  api HG.NamelessClass_1.<init>()void\n      2  receiver of an untranslated type\n      1  api javax.microedition.midlet.MIDlet.platformRequest(java.lang.String)boolean\n      3  api java.lang.StringBuffer.setCharAt(int,char)void\n\nplatform API used (translated): 133 distinct\n      3  java.io.ByteArrayInputStream.<init>(byte[])void\n";
        let r = parse_port_report(text);
        assert_eq!((r.methods, r.methods_clean, r.todo_ai), (487, 483, 9));
        assert_eq!(r.reasons.len(), 4);
        assert_eq!(r.reasons[1], (2, "receiver of an untranslated type".into()));
        let own: BTreeSet<String> = ["HG".to_string()].into();
        assert_eq!(
            r.missing_api(&own),
            vec![
                (
                    1,
                    "javax.microedition.midlet.MIDlet.platformRequest(java.lang.String)boolean"
                        .into()
                ),
                (3, "java.lang.StringBuffer.setCharAt(int,char)void".into())
            ]
        );
    }

    #[test]
    fn port_check_verdicts_are_read() {
        let m = parse_port_check("== arlecchino port-check … ==\n   reference: the frame hashes\n   MATCH — all 403 frames of the port are the original's\n");
        assert_eq!(
            (m.verdict.as_str(), m.frames, m.key()),
            ("match", 403, "MATCH".into())
        );
        assert_eq!(m.self_test, "", "no self-test in this report");
        let st = parse_port_check("   MATCH — all 9 frames of the port are the original's\n   self-test pixel        ...: caught — DIVERGED at tick 4\n   self-test: OK — 9 spoil(s) caught, 1 not applicable to this recording\n");
        assert_eq!(st.self_test, "OK");
        let bl = parse_port_check("   MATCH — all 9 frames\n   self-test: BLIND — 1 spoil(s) passed unnoticed or broke (8 caught, 0 not applicable)\n");
        assert_eq!(bl.self_test, "BLIND");
        let d = parse_port_check(
            "   DIVERGED at tick 533 — frames 0 … 532 match; expected 0210b925fab932db got db1999518d7e702e\n   last key before it: tick 521 RIGHT press (12 ticks earlier)\n   366 pixels differ in [45,225]-[183,230]; pictures: out/diverged\n",
        );
        assert_eq!(d.verdict, "diverged");
        assert_eq!(d.tick, Some(533));
        assert_eq!(d.detail, "expected 0210b925fab932db got db1999518d7e702e");
        assert_eq!(d.last_key, "tick 521 RIGHT press (12 ticks earlier)");
        assert!(d.pictures.starts_with("366 pixels differ"));
        assert_eq!(d.key(), "DIVERGED 533");
        let e = parse_port_check(
            "   DIVERGED at tick 40 — frames 0 … 39 match, then the port has no more frames (40 of 300)\n   the port stopped: todo_ai: api X\n   no key was pressed before it\n",
        );
        assert_eq!(e.detail, "the port has no more frames (40 of 300)");
        assert_eq!(e.stopped, "todo_ai: api X");
        assert_eq!(e.last_key, "—");
        let n = parse_port_check("the port gave no frame hashes\n");
        assert_eq!(
            (n.verdict.as_str(), n.key()),
            ("no_verdict", "FAILED".into())
        );
    }

    #[test]
    fn build_errors_are_counted_without_the_summary_lines() {
        let log = "error[E0282]: type annotations needed\n --> src/a.rs\nerror: expected `;`\nerror: could not compile `port-g` (lib) due to 2 previous errors\n";
        assert_eq!(build_errors(log), 2);
        assert_eq!(
            first_build_error(log).unwrap(),
            "error[E0282]: type annotations needed"
        );
    }

    #[test]
    fn the_gate_table_is_read() {
        let t = "2 jar(s) x 3 run(s)\ngame                                    runs  frames  traces  verdict\nflitzer                                    3       1       1  OK\nliftboy                                    3       2       1  DIVERGED (first differing frame: 46)\n\n2 game(s) checked, 1 not deterministic or failed\n";
        let g = parse_gate(t);
        assert_eq!(g.get("flitzer").map(String::as_str), Some("OK"));
        assert_eq!(
            g.get("liftboy").map(String::as_str),
            Some("DIVERGED (first differing frame: 46)")
        );
        assert_eq!(g.len(), 2);
    }

    #[test]
    fn a_descriptor_reads_as_the_api_tables_signature() {
        assert_eq!(java_signature("()V"), "()void");
        assert_eq!(
            java_signature("(I[BLjava/lang/String;[[J)Ljava/lang/Object;"),
            "(int,byte[],java.lang.String,long[][])java.lang.Object"
        );
    }

    /// A minimal class file: `Game extends javax.microedition.lcdui.Canvas`,
    /// declaring `paint`, calling `repaint` on itself and `String.length`.
    fn class_file() -> Vec<u8> {
        let mut cp: Vec<Vec<u8>> = Vec::new();
        let utf = |s: &str| {
            let mut v = vec![1u8];
            v.extend((s.len() as u16).to_be_bytes());
            v.extend(s.as_bytes());
            v
        };
        let two = |tag: u8, a: u16, b: u16| {
            let mut v = vec![tag];
            v.extend(a.to_be_bytes());
            v.extend(b.to_be_bytes());
            v
        };
        let one = |tag: u8, a: u16| {
            let mut v = vec![tag];
            v.extend(a.to_be_bytes());
            v
        };
        cp.push(utf("Game")); // 1
        cp.push(one(7, 1)); // 2 class Game
        cp.push(utf("javax/microedition/lcdui/Canvas")); // 3
        cp.push(one(7, 3)); // 4
        cp.push(utf("repaint")); // 5
        cp.push(utf("()V")); // 6
        cp.push(two(12, 5, 6)); // 7 nt
        cp.push(two(10, 2, 7)); // 8 Game.repaint()V
        cp.push(utf("java/lang/String")); // 9
        cp.push(one(7, 9)); // 10
        cp.push(utf("length")); // 11
        cp.push(utf("()I")); // 12
        cp.push(two(12, 11, 12)); // 13
        cp.push(two(10, 10, 13)); // 14 String.length()I
        cp.push(utf("paint")); // 15
        cp.push(utf("(Ljavax/microedition/lcdui/Graphics;)V")); // 16
        cp.push(two(12, 15, 16)); // 17
        cp.push(two(10, 2, 17)); // 18 Game.paint (declared)
        let mut b = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 49];
        b.extend(((cp.len() + 1) as u16).to_be_bytes());
        for e in &cp {
            b.extend(e);
        }
        b.extend([0, 0x21]); // access
        b.extend(2u16.to_be_bytes()); // this
        b.extend(4u16.to_be_bytes()); // super
        b.extend(0u16.to_be_bytes()); // interfaces
        b.extend(0u16.to_be_bytes()); // fields
        b.extend(1u16.to_be_bytes()); // methods
        b.extend([0, 1]);
        b.extend(15u16.to_be_bytes());
        b.extend(16u16.to_be_bytes());
        b.extend(0u16.to_be_bytes()); // attributes
        b.extend(0u16.to_be_bytes()); // class attributes
        b
    }

    #[test]
    fn a_class_file_gives_the_platform_members_it_calls() {
        let c = parse_class(&class_file()).unwrap();
        assert_eq!(c.name, "Game");
        assert_eq!(
            c.super_name.as_deref(),
            Some("javax.microedition.lcdui.Canvas")
        );
        assert!(c
            .methods
            .contains("paint(Ljavax/microedition/lcdui/Graphics;)V"));
        let (calls, referred) = platform_calls(&[c]);
        let keys: Vec<&String> = calls.keys().collect();
        assert_eq!(
            keys,
            vec![
                "java.lang.String.length()int",
                // inherited: named by the platform class
                "javax.microedition.lcdui.Canvas.repaint()void"
            ]
        );
        assert!(referred.contains("javax.microedition.lcdui.Canvas"));
        assert!(parse_class(b"nope").is_err());
    }

    #[test]
    fn traits_and_the_api_table() {
        let mut s = JarScan::default();
        for c in [
            "javax.microedition.m3g.Graphics3D",
            "javax.microedition.io.HttpConnection",
            "com.nokia.mid.ui.FullCanvas",
            "javax.microedition.media.Player",
            "javax.bluetooth.LocalDevice",
        ] {
            s.platform_classes.insert(c.into());
        }
        s.platform_calls
            .insert("java.lang.String.length()int".into(), 3);
        s.platform_calls
            .insert("java.lang.String.intern()java.lang.String".into(), 1);
        let t = s.traits();
        assert_eq!(t.three_d, vec!["M3G"]);
        assert_eq!(t.network, vec!["bluetooth", "http"]);
        assert_eq!(t.vendor, vec!["Nokia UI"]);
        assert_eq!(t.optional, vec!["media"]);
        let table = ApiTable::parse("# head\ntype\tjava.lang.String\tjrt::JStr\njava.lang.String.length()int\t{r}.length()\n");
        assert!(table.types.contains("java.lang.String"));
        assert_eq!(
            s.missing_from(&table),
            vec![("java.lang.String.intern()java.lang.String".to_string(), 1)]
        );
    }

    #[test]
    fn the_manifest_continues_lines() {
        let m = parse_manifest("Manifest-Version: 1.0\r\nMIDlet-Name: A Long\r\n  Name\r\nMIDlet-1: G, /i.png, Main\r\n");
        assert_eq!(
            m.get("MIDlet-Name").map(String::as_str),
            Some("A Long Name")
        );
        assert_eq!(
            m.get("MIDlet-1").map(String::as_str),
            Some("G, /i.png, Main")
        );
    }

    #[test]
    fn the_robot_keys_are_the_same_for_a_game_and_go_up_in_time() {
        let a = robot_keys("game-a", 30000);
        assert_eq!(a, robot_keys("game-a", 30000));
        assert_ne!(a, robot_keys("game-b", 30000));
        let ev = a.as_array().unwrap();
        assert_eq!(ev[0]["key"], "FIRE");
        let mut last = 0;
        for e in ev {
            let t = e["t_ms"].as_u64().unwrap();
            assert!(t >= last && t < 30000);
            last = t;
        }
        // every press has its release
        assert_eq!(
            ev.iter().filter(|e| e["action"] == "press").count() * 2,
            ev.len()
        );
    }

    #[test]
    fn the_config_is_read_and_checked() {
        let c = Config::parse(
            r#"
            [tools]
            arlecchino = "~/arl/arlecchino"
            [check]
            gate_runs = 0
            [[game]]
            name = "lift"
            jar = "~/J2ME/Lift.jar"
            playthroughs = ["~/play/lift.json"]
            "#,
        )
        .unwrap();
        assert_eq!(c.games.len(), 1);
        assert_eq!(c.check.gate_runs, 0);
        assert_eq!(c.scout.ticks, 300);
        assert!(Config::parse(
            "[[game]]\nname = \"a\"\njar = \"x\"\n[[game]]\nname = \"a\"\njar = \"y\"\n"
        )
        .is_err());
        assert!(Config::parse("[[game]]\nname = \"a\"\n").is_err());
        assert!(Config::parse("unknown = 1\n").is_err());
    }

    #[test]
    fn a_game_carries_its_own_port_arguments_and_resources() {
        let c = Config::parse(
            r#"
            [tools]
            home = "~/build/branch-home"
            [[game]]
            name = "interp"
            jar = "~/progs/Program.jar"
            decompiled = "~/build/interp/dec"
            port_rust_args = ["--crate-name", "interp"]
            port_check_args = ["--reference-replay", "--fps", "~/x"]
            res_from_jar = true
            playthroughs = ["~/play/p.json"]
            "#,
        )
        .unwrap();
        assert_eq!(c.tools.home.as_deref(), Some("~/build/branch-home"));
        let g = &c.games[0];
        assert_eq!(g.port_rust_args, ["--crate-name", "interp"]);
        let a = g.check_args(Path::new("/w/interp/res"));
        assert_eq!(a[0], "--reference-replay");
        assert!(!a[2].starts_with("~/"), "{a:?}");
        assert_eq!(&a[3..], ["--res-dir", "/w/interp/res"]);
        // a game without them gives nothing more
        let plain = Game::default();
        assert!(plain.check_args(Path::new("/r")).is_empty());

        // the jar is unpacked whole, folders included
        let tmp = std::env::temp_dir().join(format!("brighella-unpack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let jar = tmp.join("p.jar");
        {
            let f = std::fs::File::create(&jar).unwrap();
            let mut w = zip::ZipWriter::new(f);
            let o = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            w.start_file("META-INF/MANIFEST.MF", o).unwrap();
            std::io::Write::write_all(&mut w, b"Manifest-Version: 1.0\n").unwrap();
            w.start_file("Autorun.bas", o).unwrap();
            std::io::Write::write_all(&mut w, b"MB").unwrap();
            w.finish().unwrap();
        }
        let res = tmp.join("res");
        std::fs::create_dir_all(res.join("stale")).unwrap();
        assert_eq!(unpack_jar(&jar, &res).unwrap(), 2);
        assert_eq!(std::fs::read(res.join("Autorun.bas")).unwrap(), b"MB");
        assert!(res.join("META-INF/MANIFEST.MF").is_file());
        assert!(!res.join("stale").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn verdicts_combine_and_give_the_exit_code() {
        let m = CheckVerdict {
            verdict: "match".into(),
            self_test: "OK".into(),
            ..Default::default()
        };
        assert_eq!(combined_verdict(&m, "OK", "OK"), "match");
        // a match whose check was not shown to fail
        for st in ["", "BLIND"] {
            let b = CheckVerdict {
                self_test: st.into(),
                ..m.clone()
            };
            assert_eq!(combined_verdict(&b, "OK", "OK"), "blind");
            assert!(with_self_test(&b).starts_with("MATCH ("));
        }
        assert_eq!(with_self_test(&m), "MATCH ✓");
        assert_eq!(combined_verdict(&m, "CHANGED", "OK"), "diverged");
        assert_eq!(
            combined_verdict(&m, "OK", "DIVERGED (first differing frame: 3)"),
            "no_verdict"
        );
        let r = |v: &str| RecordingResult {
            verdict: v.into(),
            ..Default::default()
        };
        assert_eq!(check_exit_code(&[r("match"), r("match")]), 0);
        assert_eq!(check_exit_code(&[r("match"), r("no_verdict")]), 1);
        assert_eq!(check_exit_code(&[r("no_verdict"), r("diverged")]), 3);
        assert_eq!(check_exit_code(&[r("match"), r("blind")]), 4);
        assert_eq!(check_exit_code(&[r("blind"), r("diverged")]), 3);
        assert_eq!(check_exit_code(&[]), 1);
    }

    #[test]
    fn a_catalog_lists_only_jars() {
        let j = catalog_jars(
            "A.jar\tA\nB.JAR\tB\nC.sisx\tC\nD.zip\t\n# x.jar\n",
            Path::new("/d"),
        );
        assert_eq!(
            j,
            vec![PathBuf::from("/d/A.jar"), PathBuf::from("/d/B.JAR")]
        );
    }

    #[test]
    fn categories_of_scouted_games() {
        let mut s = Scout {
            three_d: vec!["M3G".into()],
            ..Default::default()
        };
        assert_eq!(category(&s), "3d");
        s.three_d.clear();
        s.check = "match".into();
        assert_eq!(category(&s), "translates");
        s.check = "diverged".into();
        s.build = "ok".into();
        assert_eq!(category(&s), "builds-diverges");
        s.build = "failed".into();
        s.run = "ok".into();
        s.run_distinct_frames = 30;
        assert_eq!(category(&s), "needs-work");
        s.run = "failed".into();
        assert_eq!(category(&s), "no-start");
    }

    #[test]
    fn texts_are_decoded_in_their_encoding() {
        assert_eq!(decode_text("Выберите героя".as_bytes()), "Выберите героя");
        // Windows-1251
        let cp: Vec<u8> = vec![
            0xc2, 0xfb, 0xe1, 0xee, 0xf0, 0x20, 0xea, 0xeb, 0xe0, 0xf1, 0xf1, 0xe0, 0xa8,
        ];
        assert_eq!(decode_text(&cp), "Выбор классаЁ");
        // UTF-16, both byte orders
        let be: Vec<u8> = "Новая игра+ unlocked"
            .encode_utf16()
            .flat_map(|u| u.to_be_bytes())
            .collect();
        assert_eq!(decode_text(&be), "Новая игра+ unlocked");
        let le: Vec<u8> = "Концовка номер два"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        assert_eq!(decode_text(&le), "Концовка номер два");
        assert_eq!(
            text_pieces("\u{1}\u{3}Новая игра\u{0}ab\u{0}\u{5}Play as Bob"),
            vec!["Новая игра".to_string(), "Play as Bob".to_string()]
        );
    }

    #[test]
    fn story_signs_are_found_with_quotes() {
        let t = |s: &str| ("c1".to_string(), s.to_string());
        let marks = story_marks(&[
            t("Выберите героя: воин или маг"),
            t("Кампания за орков откроется после прохождения кампании за людей"),
            t("Pending ending of the line"),
            t("Sending data"),
            t("Воин, маг или лучник?"),
            t("Магазин, воин и лучник"),
        ]);
        let ids: Vec<&str> = marks.iter().map(|m| m.mark.as_str()).collect();
        assert_eq!(ids, vec!["hero", "sides", "endings", "unlock", "classes"]);
        // "магазин" is not "маг": only the first text names three classes
        assert_eq!(marks[4].hits, 1);
        assert_eq!(marks[0].quotes, vec!["c1: Выберите героя: воин или маг"]);
        // "Pending" is not an ending; "ending" as a word is
        assert_eq!(marks[2].hits, 1);
        let tx = Texts {
            stem: "game".into(),
            marks: marks.clone(),
            ..Default::default()
        };
        assert_eq!(
            marks_cell(&tx),
            "hero 1, sides 1, endings 1, unlock 1, classes 1"
        );
        let md = texts_summary(&[tx], &["GAM"]);
        assert!(md.contains("**game** — hero 1"), "{md}");
        assert!(
            md.contains("| game | 0 (0) | hero 1, sides 1, endings 1, unlock 1, classes 1 |"),
            "{md}"
        );
    }

    #[test]
    fn the_construct_a_port_stopped_at_is_found() {
        assert_eq!(
            first_stop_of("the port has no more frames (0 of 300); untranslated (api java.lang.Thread.setPriority(int)void): Thread.currentThread().setPriority(1); —"),
            Some("api java.lang.Thread.setPriority(int)void".into())
        );
        assert_eq!(first_stop_of("expected a got b"), None);
    }

    #[test]
    fn the_summary_counts_missing_api_by_games() {
        let a = Scout {
            stem: "a".into(),
            category: "needs-work".into(),
            todo_api: vec![(3, "javax.microedition.lcdui.Graphics.drawX()void".into())],
            ..Default::default()
        };
        let b = Scout {
            stem: "b".into(),
            category: "translates".into(),
            todo_api: vec![
                (1, "javax.microedition.lcdui.Graphics.drawX()void".into()),
                (1, "java.lang.Y.z()void".into()),
            ],
            ..Default::default()
        };
        let md = scout_summary(&[a, b], &[]);
        assert!(
            md.contains("| `javax.microedition.lcdui.Graphics.drawX()void` | 2 | 4 |"),
            "{md}"
        );
        assert!(
            md.contains("| `javax.microedition.lcdui.Graphics` | 2 |"),
            "{md}"
        );
        assert!(md.contains("| translates | 1 |"));
    }
}
