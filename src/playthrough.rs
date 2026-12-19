//! Playthroughs: record a run of a game, replay it, and check that the replay
//! shows the same frames.
//!
//! A playthrough is a file the game's runtime writes: the keys of the run,
//! each with the number of the LOGICAL tick (frame) it reached the game on,
//! and the hash of every frame the run showed (the `midp-playthrough` format,
//! versions 1 … 6 — see `docs/robot.md`, "Playthroughs"). The robot does not know
//! how a runtime records or replays; the application tells it through
//! [`Runtime`] (its [`crate::App::playthrough_runtime`] hook, or a facts file
//! given with `--runtime`). What the robot does itself:
//!
//! * `record`: raises its own X display (Xvfb, and a window manager when one
//!   is installed, so the window takes the keyboard focus), starts the
//!   runtime's recording window there, waits for it, presses keys from a
//!   robot script at their wall-clock moments with XTest — as a person would
//!   — and stops the recording (SIGTERM to the runtime's process group);
//! * `replay`: runs the runtime's headless replay N times, each into a hashes
//!   file, and compares every run with the recording itself: "match" or the
//!   first tick whose frame differs;
//! * `compare`: the same comparison of a playthrough and any hashes file
//!   (another runtime — a port of the game — writes the same form). With the
//!   frames of both sides (`frame_NNNN.png` folders) it also saves the first
//!   differing frame of each and a picture of the differing pixels, and it names
//!   the last key before that tick — where a person starts looking.
//!
//! The comparison and the file reading are pure functions with tests here;
//! the display, the window and the processes are the outer shell.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

/// The `format` of a playthrough (and of a hashes file).
pub const FORMAT: &str = "midp-playthrough";

/// The newest version of the format the robot reads: 3 adds `env` (what the
/// game saw of the machine, `microedition.locale`), 4 `env` "text" (the glyph
/// set text was drawn from), 5 pointer events (`"key": "POINTER"` with `x`,
/// `y`), 6 `rms` (the file record store and the stores the run started with).
pub const VERSION: i64 = 6;

/// The key name of a pointer event (version 5).
pub const POINTER: &str = "POINTER";

// ─────────────────────────────────────────────────────────────────────────────
// Facts: how the application records and replays
// ─────────────────────────────────────────────────────────────────────────────

/// How the application's runtime records and replays a playthrough. Command
/// lines take placeholders: `{game}` (the game file), `{file}` (the
/// playthrough), `{ticks}` (the tick limit of a recording, `0` — none),
/// `{hashes}` (where a replay writes its frame hashes), `{dir}` (a folder of
/// the replay's own), `{facts_dir}` (the folder of the facts file).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    /// Shown in reports ("Arlecchino midp-rt").
    #[serde(default)]
    pub name: String,
    /// Starts the recording window; it writes `{file}` when it gets SIGTERM.
    pub record: Vec<String>,
    /// One headless replay of `{file}`, writing `{hashes}`.
    pub replay: Vec<String>,
    /// The window's name (a regular expression for `xdotool search --name`).
    pub window_name: String,
    /// The robot script's key names → X keysyms the window takes for them.
    #[serde(default)]
    pub keys: BTreeMap<String, String>,
    /// Where the game's screen (0,0 of a pointer event) is in the window.
    #[serde(default)]
    pub screen_origin: [i64; 2],
    /// The folder of the facts file (set when read from one).
    #[serde(skip)]
    pub facts_dir: PathBuf,
}

impl Runtime {
    pub fn from_toml(text: &str, facts_dir: &Path) -> Result<Runtime, String> {
        let mut r: Runtime = toml::from_str(text).map_err(|e| e.to_string())?;
        if r.record.is_empty() || r.replay.is_empty() || r.window_name.is_empty() {
            return Err("record, replay and window_name are required".into());
        }
        r.facts_dir = facts_dir.to_path_buf();
        Ok(r)
    }

    pub fn read(path: &Path) -> Result<Runtime, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let dir = path.parent().unwrap_or(Path::new("."));
        Runtime::from_toml(&text, &absolute(dir)).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The X keysym of a script key name (a name the table lacks is taken
    /// as a keysym itself).
    pub fn keysym<'a>(&'a self, key: &'a str) -> &'a str {
        self.keys.get(key).map(String::as_str).unwrap_or(key)
    }
}

fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    }
}

/// Fills the placeholders of a command line.
pub fn fill(argv: &[String], vars: &[(&str, String)]) -> Vec<String> {
    argv.iter()
        .map(|a| {
            let mut s = a.clone();
            for (k, v) in vars {
                s = s.replace(&format!("{{{k}}}"), v);
            }
            s
        })
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// The robot script of a recording
// ─────────────────────────────────────────────────────────────────────────────

/// What the robot plays: keys at moments of wall time from the window's
/// appearance, then the end of the recording.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Script {
    /// The game file (a `--game` given on the command line wins).
    #[serde(default)]
    pub game: Option<String>,
    /// When the recording ends, ms after the window appeared.
    pub end_ms: u64,
    /// The runtime's tick limit (`{ticks}`), 0 — none.
    #[serde(default)]
    pub ticks: u64,
    #[serde(default)]
    pub press: Vec<Press>,
}

/// One key press: down at `at_ms`, up `hold_ms` later.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Press {
    pub at_ms: u64,
    pub key: String,
    #[serde(default = "default_hold")]
    pub hold_ms: u64,
    /// Press the same key this many times, `every_ms` apart.
    #[serde(default = "one")]
    pub times: u32,
    #[serde(default)]
    pub every_ms: u64,
    /// `key = "POINTER"`: a touch of the game's screen at this point
    /// (display pixels of the game, 0,0 at its top left; the facts'
    /// `screen_origin` places it in the window).
    #[serde(default)]
    pub x: Option<i64>,
    #[serde(default)]
    pub y: Option<i64>,
    /// A drag: the pointer moves from `x`,`y` to here while held.
    #[serde(default)]
    pub to: Option<[i64; 2]>,
}

fn default_hold() -> u64 {
    120
}
fn one() -> u32 {
    1
}

/// A key going down or up at a moment of the script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyMove {
    pub at_ms: u64,
    pub key: String,
    pub down: bool,
    /// A pointer move: where the pointer is (with `down` — pressed there,
    /// `drag` — moved there while held, else released there).
    pub point: Option<(i64, i64)>,
    pub drag: bool,
}

/// Steps of a drag between its press and its release.
const DRAG_STEPS: u64 = 4;

impl Script {
    pub fn parse(text: &str) -> Result<Script, String> {
        let s: Script = toml::from_str(text).map_err(|e| e.to_string())?;
        for p in &s.press {
            let pointer = p.key == POINTER;
            if pointer != (p.x.is_some() && p.y.is_some()) || (!pointer && p.to.is_some()) {
                return Err(format!(
                    "press {} at {} ms: x and y (and `to`) belong to key = \"POINTER\", which needs both",
                    p.key, p.at_ms
                ));
            }
            if p.times > 1 && p.every_ms <= p.hold_ms {
                return Err(format!(
                    "press {} at {} ms: every_ms must be longer than hold_ms",
                    p.key, p.at_ms
                ));
            }
        }
        if let Some(last) = s.moves().last() {
            if last.at_ms >= s.end_ms {
                return Err(format!(
                    "end_ms {} comes before the last key moves ({} ms)",
                    s.end_ms, last.at_ms
                ));
            }
        }
        Ok(s)
    }

    /// Every key move in time order (a release before a press at one moment).
    pub fn moves(&self) -> Vec<KeyMove> {
        let mut v = Vec::new();
        for p in &self.press {
            for i in 0..p.times.max(1) as u64 {
                let at = p.at_ms + i * p.every_ms;
                let start = p.x.zip(p.y);
                let end = p.to.map(|[x, y]| (x, y)).or(start);
                v.push(KeyMove {
                    at_ms: at,
                    key: p.key.clone(),
                    down: true,
                    point: start,
                    drag: false,
                });
                if let (Some((x0, y0)), Some(_)) = (start, p.to) {
                    let (x1, y1) = end.unwrap_or((x0, y0));
                    for k in 1..DRAG_STEPS {
                        v.push(KeyMove {
                            at_ms: at + p.hold_ms * k / DRAG_STEPS,
                            key: p.key.clone(),
                            down: true,
                            point: Some((
                                x0 + (x1 - x0) * k as i64 / DRAG_STEPS as i64,
                                y0 + (y1 - y0) * k as i64 / DRAG_STEPS as i64,
                            )),
                            drag: true,
                        });
                    }
                }
                v.push(KeyMove {
                    at_ms: at + p.hold_ms,
                    key: p.key.clone(),
                    down: false,
                    point: end,
                    drag: false,
                });
            }
        }
        v.sort_by_key(|m| (m.at_ms, m.down));
        v
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The file and the comparison
// ─────────────────────────────────────────────────────────────────────────────

/// What the robot reads of a playthrough or a hashes file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recording {
    /// The version of the file (1 … [`VERSION`]).
    pub version: i64,
    /// What wrote it (`recorded_by`: "midp-rt window", "jrt port replay", …).
    pub recorded_by: String,
    pub jar: String,
    /// The runtime's scheduler rules (`det-v1`, `none`; empty in a version 1
    /// file, which predates the field).
    pub scheduler: String,
    /// `env` "microedition.locale" of a version 3 file (empty before: the
    /// runtime's default then).
    pub locale: String,
    /// `env` "text" of a version 4+ file: the glyph set text was drawn from
    /// (`midp-glyphs-1/<16 hex digits>`; empty before — the host's fonts).
    pub text: String,
    /// `rms` of a version 6 file: the run used the file record store and
    /// started with these stores (`None`: the memory store, as before).
    pub rms: Option<Rms>,
    pub ticks: usize,
    pub events: usize,
    pub nudges: usize,
    /// Of `events`: the pointer events (version 5).
    pub pointer_events: usize,
    /// The key and pointer events (nudges left out), in file order.
    pub keys: Vec<KeyEvent>,
    pub meta: BTreeMap<String, String>,
    /// The hash of every frame 0 … ticks-1 (empty: the file has none).
    pub frames: Vec<String>,
}

/// A recorded key: the tick it reached the game on, the key's name (or code)
/// and `press` / `release` / `tap`. A pointer event (version 5) has the key
/// [`POINTER`], the action `press` / `drag` / `release` and its point.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyEvent {
    pub tick: usize,
    pub key: String,
    pub action: String,
    /// The point of a pointer event (display pixels, 0,0 at the top left).
    pub point: Option<(i64, i64)>,
}

impl KeyEvent {
    /// "FIRE press", "POINTER drag at 120,48".
    pub fn describe(&self) -> String {
        match self.point {
            Some((x, y)) => format!("{} {} at {x},{y}", self.key, self.action),
            None => format!("{} {}", self.key, self.action),
        }
    }
}

/// The record stores of a version 6 file (`rms`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rms {
    /// midp-rt's record store manager (`file`).
    pub manager: String,
    /// The stores the run started with: name and number of records.
    pub stores: Vec<(String, usize)>,
}

/// The last key on or before tick `k`.
pub fn last_key_before(keys: &[KeyEvent], k: usize) -> Option<&KeyEvent> {
    keys.iter().filter(|e| e.tick <= k).max_by_key(|e| e.tick)
}

impl Recording {
    /// How the runtime scheduled the run, for the report: its scheduler rules,
    /// and the ticks it asked for itself ("nudges") when there are any.
    pub fn schedule(&self) -> String {
        let s = if self.scheduler.is_empty() {
            "scheduler -".to_string()
        } else {
            format!("scheduler {}", self.scheduler)
        };
        let s = if self.locale.is_empty() {
            s
        } else {
            format!("{s}, locale {}", self.locale)
        };
        let s = if self.text.is_empty() {
            s
        } else {
            format!("{s}, text {}", self.text)
        };
        let s = match &self.rms {
            Some(r) => format!(
                "{s}, rms {} ({} stores at the start)",
                if r.manager.is_empty() {
                    "-"
                } else {
                    &r.manager
                },
                r.stores.len()
            ),
            None => s,
        };
        let s = if self.pointer_events > 0 {
            format!("{s}, {} pointer events", self.pointer_events)
        } else {
            s
        };
        if self.nudges > 0 {
            format!("{s}, {} nudges", self.nudges)
        } else {
            s
        }
    }
}

/// Run-length frames `[{tick, sha256}]` → one hash per tick.
pub fn expand_frames(items: &[Value], ticks: usize) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur: Option<String> = None;
    let mut prev: i64 = -1;
    for (i, f) in items.iter().enumerate() {
        let tick = f
            .get("tick")
            .and_then(Value::as_i64)
            .ok_or(format!("frame {i}: no integer tick"))?;
        let sha = f
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or(format!("frame {i}: no sha256"))?;
        if tick <= prev || (i == 0 && tick != 0) {
            return Err(format!(
                "frames must start at tick 0 and go up (frame {i}, tick {tick})"
            ));
        }
        while out.len() < (tick as usize).min(ticks) {
            out.push(cur.clone().unwrap_or_default());
        }
        cur = Some(sha.to_string());
        prev = tick;
    }
    if let Some(c) = cur {
        out.resize(ticks, c);
    }
    Ok(out)
}

pub fn parse_recording(text: &str) -> Result<Recording, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    if v.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err(format!(
            "not a playthrough (\"format\" is not \"{FORMAT}\")"
        ));
    }
    let version = v
        .get("version")
        .and_then(Value::as_i64)
        .ok_or("no \"version\"")?;
    if version > VERSION {
        return Err(format!(
            "version {version} is newer than the robot reads ({VERSION})"
        ));
    }
    if version < 1 {
        return Err(format!("version {version}: no such version"));
    }
    let ticks = v.get("ticks").and_then(Value::as_u64).unwrap_or(0) as usize;
    let events = v
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let nudges = events
        .iter()
        .filter(|e| e.get("action").and_then(Value::as_str) == Some("nudge"))
        .count();
    let meta = v
        .get("meta")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, x)| {
                    (
                        k.clone(),
                        x.as_str().map(str::to_string).unwrap_or(x.to_string()),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let frames = match v.get("frames").and_then(Value::as_array) {
        Some(a) => expand_frames(a, ticks)?,
        None => Vec::new(),
    };
    let scheduler = v
        .get("scheduler")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let locale = v
        .get("env")
        .filter(|_| version >= 3)
        .and_then(|e| e.get("microedition.locale"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let text = v
        .get("env")
        .filter(|_| version >= 4)
        .and_then(|e| e.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let rms = match v.get("rms").filter(|_| version >= 6) {
        None | Some(Value::Null) => None,
        Some(r) => Some(parse_rms(r)?),
    };
    let mut keys = Vec::new();
    for (i, e) in events.iter().enumerate() {
        let action = e
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("press")
            .to_string();
        if action == "nudge" {
            continue;
        }
        let key = match e.get("key") {
            Some(Value::String(k)) => k.clone(),
            Some(k) => k.to_string(),
            None => String::new(),
        };
        let point = if key == POINTER {
            if version < 5 {
                return Err(format!(
                    "event {i}: a pointer event in a version {version} file (they came with version 5)"
                ));
            }
            match (
                e.get("x").and_then(Value::as_i64),
                e.get("y").and_then(Value::as_i64),
            ) {
                (Some(x), Some(y)) => Some((x, y)),
                _ => {
                    return Err(format!(
                        "event {i}: a pointer event without integer x and y"
                    ))
                }
            }
        } else {
            None
        };
        keys.push(KeyEvent {
            tick: e.get("tick").and_then(Value::as_u64).unwrap_or(0) as usize,
            key,
            action,
            point,
        });
    }
    let pointer_events = keys.iter().filter(|k| k.point.is_some()).count();
    Ok(Recording {
        version,
        recorded_by: v
            .get("recorded_by")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        scheduler,
        locale,
        text,
        rms,
        pointer_events,
        jar: v
            .get("jar")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        ticks,
        events: events.len() - nudges,
        keys,
        nudges,
        meta,
        frames,
    })
}

/// `rms` of a version 6 file: `{"manager": "file", "stores": [{"name": …,
/// "records": [{"id": 1, "data": "<base64>"}]}]}`.
fn parse_rms(r: &Value) -> Result<Rms, String> {
    let o = r.as_object().ok_or("\"rms\" is not an object")?;
    let mut stores = Vec::new();
    for (i, st) in o
        .get("stores")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        let name = st
            .get("name")
            .and_then(Value::as_str)
            .ok_or(format!("rms store {i}: no name"))?;
        let records = st
            .get("records")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        stores.push((name.to_string(), records));
    }
    Ok(Rms {
        manager: o
            .get("manager")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        stores,
    })
}

pub fn read_recording(path: &Path) -> Result<Recording, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_recording(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// How a run compares with the recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every recorded frame, in order.
    Match { frames: usize },
    /// Frame `tick` is the first that differs; `got` is empty when the run
    /// ended before it.
    Diverged {
        tick: usize,
        expected: String,
        got: String,
    },
}

/// Compares the frames of a run with the recorded ones, tick by tick. A run
/// with more frames than the recording matches when the recorded ones do
/// (the recording ended there).
pub fn compare(recorded: &[String], run: &[String]) -> Outcome {
    for (i, want) in recorded.iter().enumerate() {
        match run.get(i) {
            Some(got) if got == want => {}
            got => {
                return Outcome::Diverged {
                    tick: i,
                    expected: want.clone(),
                    got: got.cloned().unwrap_or_default(),
                }
            }
        }
    }
    Outcome::Match {
        frames: recorded.len(),
    }
}

/// The name of frame `tick` in a frames folder (midp-rt's and jrt's
/// `--frames-dir`: frame i is the screen after tick i).
pub fn frame_file(tick: usize) -> String {
    format!("frame_{tick:04}.png")
}

/// Saves frame `tick` of both sides into `out` (`tick_NNNN_recorded.png`,
/// `tick_NNNN_run.png`) and the pixels that differ (`tick_NNNN_diff.png`: the
/// recorded frame greyed, differing pixels red). Bit for bit: any change of a
/// channel counts. Returns the line for the report.
pub fn divergence_pictures(
    tick: usize,
    recorded_frames: &Path,
    run_frames: &Path,
    out: &Path,
) -> Result<String, String> {
    pair_pictures(
        tick,
        &recorded_frames.join(frame_file(tick)),
        &run_frames.join(frame_file(tick)),
        out,
        ("recorded", "run"),
    )
}

/// The pictures of one differing frame: `recorded` and `run` (picture files
/// of the same size) are saved into `out` as `tick_NNNN_<label>.png`, with
/// `tick_NNNN_diff.png` — the recorded frame greyed, the differing pixels
/// red. Bit for bit. Returns the line for the report. Shared by the
/// `midp-playthrough` comparison and the Palm one ([`crate::palm`]).
pub fn pair_pictures(
    tick: usize,
    recorded: &Path,
    run: &Path,
    out: &Path,
    labels: (&str, &str),
) -> Result<String, String> {
    use crate::visual_compare as vc;
    let rec = vc::load(recorded)?;
    let run = vc::load(run)?;
    let p = vc::Params {
        pixel_threshold: 0,
        tolerance: 0.0,
        mask: Vec::new(),
    };
    let v = vc::compare(&run, &rec, &p);
    vc::save(&rec, &out.join(format!("tick_{tick:04}_{}.png", labels.0)))?;
    vc::save(&run, &out.join(format!("tick_{tick:04}_{}.png", labels.1)))?;
    vc::save(&v.diff, &out.join(format!("tick_{tick:04}_diff.png")))?;
    let at = match v.bbox {
        Some(b) => format!(" in {}x{} at {},{}", b.w, b.h, b.x, b.y),
        None => String::new(),
    };
    Ok(format!(
        "frame {tick}: {} of {} pixels differ{at}; pictures in {}",
        v.differing,
        v.compared,
        out.display()
    ))
}

fn short(h: &str) -> &str {
    &h[..h.len().min(16)]
}

/// One line of a report about a run.
pub fn outcome_line(run: usize, o: &Outcome) -> String {
    match o {
        Outcome::Match { frames } => format!("run {run}: match — all {frames} frames"),
        Outcome::Diverged {
            tick,
            expected,
            got,
        } if got.is_empty() => format!(
            "run {run}: diverged at tick {tick} — the run ended before it (expected {})",
            short(expected)
        ),
        Outcome::Diverged {
            tick,
            expected,
            got,
        } => format!(
            "run {run}: diverged at tick {tick} — expected {} got {}",
            short(expected),
            short(got)
        ),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Command line
// ─────────────────────────────────────────────────────────────────────────────

pub const USAGE: &str = "\
usage: <robot> playthrough record --script FILE --out PLAYTHROUGH [--game FILE] [--runtime FACTS] [--log-dir DIR]
       <robot> playthrough replay PLAYTHROUGH [--times N] [--out DIR] [--runtime FACTS]
       <robot> playthrough compare PLAYTHROUGH HASHES [--frames-recorded DIR --frames-run DIR [--out DIR]]";

/// `<robot> playthrough …`: returns the exit code (0 — done / every run
/// matched; 1 — the runtime or the display failed; 2 — bad arguments; 3 — a
/// run diverged).
pub fn main(args: &[String]) -> i32 {
    match run_cli(args) {
        Ok(code) => code,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("playthrough: {e}");
            }
            eprintln!("{USAGE}");
            2
        }
    }
}

struct Opts {
    positional: Vec<String>,
    named: BTreeMap<String, String>,
}

fn opts(args: &[String], known: &[&str]) -> Result<Opts, String> {
    let mut o = Opts {
        positional: Vec::new(),
        named: BTreeMap::new(),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(k) = a.strip_prefix("--") {
            let (k, inline) = match k.split_once('=') {
                Some((k, v)) => (k, Some(v.to_string())),
                None => (k, None),
            };
            if !known.contains(&k) {
                return Err(format!("unknown option --{k}"));
            }
            let v = inline
                .or_else(|| it.next().cloned())
                .ok_or(format!("--{k}: needs a value"))?;
            o.named.insert(k.to_string(), v);
        } else {
            o.positional.push(a.clone());
        }
    }
    Ok(o)
}

fn runtime(o: &Opts) -> Result<Runtime, String> {
    match o.named.get("runtime") {
        Some(p) => Runtime::read(Path::new(p)),
        None => crate::app::app().playthrough_runtime().ok_or(
            "this application gives no playthrough runtime: pass --runtime FACTS.toml".into(),
        ),
    }
}

fn run_cli(args: &[String]) -> Result<i32, String> {
    let Some((cmd, rest)) = args.split_first() else {
        return Err(String::new());
    };
    match cmd.as_str() {
        "record" => {
            let o = opts(rest, &["script", "out", "game", "runtime", "log-dir"])?;
            let rt = runtime(&o)?;
            let script_path = o
                .named
                .get("script")
                .ok_or("record: --script is required")?;
            let script = Script::parse(
                &std::fs::read_to_string(script_path).map_err(|e| format!("{script_path}: {e}"))?,
            )
            .map_err(|e| format!("{script_path}: {e}"))?;
            let out = absolute(Path::new(
                o.named.get("out").ok_or("record: --out is required")?,
            ));
            let game = o
                .named
                .get("game")
                .cloned()
                .or(script.game.clone())
                .ok_or("record: no game (--game, or `game` in the script)")?;
            let game = expand_home(&game);
            let log_dir = o
                .named
                .get("log-dir")
                .map(PathBuf::from)
                .unwrap_or_else(|| out.with_extension("robot"));
            record(&rt, &script, &game, &out, &log_dir)
        }
        "replay" => {
            let o = opts(rest, &["times", "out", "runtime"])?;
            let rt = runtime(&o)?;
            let [file] = o.positional.as_slice() else {
                return Err("replay: one playthrough file".into());
            };
            let file = absolute(Path::new(file));
            let times: usize = o
                .named
                .get("times")
                .map(|t| t.parse().map_err(|_| "--times: a number"))
                .transpose()?
                .unwrap_or(1);
            let out = o
                .named
                .get("out")
                .map(|d| absolute(Path::new(d)))
                .unwrap_or_else(|| file.with_extension("replays"));
            replay(&rt, &file, times.max(1), &out)
        }
        "compare" => {
            let o = opts(rest, &["frames-recorded", "frames-run", "out"])?;
            let [file, hashes] = o.positional.as_slice() else {
                return Err("compare: a playthrough and a hashes file".into());
            };
            let rec = read_recording(Path::new(file))?;
            let run = read_recording(Path::new(hashes))?;
            let out = compare(&rec.frames, &run.frames);
            println!("{}", outcome_line(1, &out));
            let Outcome::Diverged { tick, got, .. } = &out else {
                return Ok(0);
            };
            if let Some(why) = run.meta.get("stopped") {
                println!("  the run stopped: {}", why.lines().next().unwrap_or(""));
            }
            match last_key_before(&rec.keys, *tick) {
                Some(k) => println!(
                    "  last key before it: tick {} {} ({} ticks earlier)",
                    k.tick,
                    k.describe(),
                    tick - k.tick
                ),
                None => println!("  no key was pressed before it"),
            }
            match (o.named.get("frames-recorded"), o.named.get("frames-run")) {
                (Some(a), Some(b)) if !got.is_empty() => {
                    let dir = o
                        .named
                        .get("out")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| Path::new(hashes).with_extension("diverged"));
                    match divergence_pictures(*tick, Path::new(a), Path::new(b), &dir) {
                        Ok(line) => println!("  {line}"),
                        Err(e) => println!("  no pictures: {e}"),
                    }
                }
                (None, None) => {}
                (Some(_), Some(_)) => {}
                _ => return Err("compare: give both --frames-recorded and --frames-run".into()),
            }
            Ok(3)
        }
        "-h" | "--help" => Err(String::new()),
        other => Err(format!("unknown playthrough command {other}")),
    }
}

fn expand_home(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => absolute(Path::new(p)),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Replay
// ─────────────────────────────────────────────────────────────────────────────

fn replay(rt: &Runtime, file: &Path, times: usize, out: &Path) -> Result<i32, String> {
    let rec = read_recording(file)?;
    if rec.frames.is_empty() {
        return Err(format!(
            "{}: the playthrough has no frame hashes",
            file.display()
        ));
    }
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut report = String::new();
    let _ = writeln!(
        report,
        "playthrough {} ({}): {} ticks, {} key events, {}; runtime {}",
        file.display(),
        rec.jar,
        rec.ticks,
        rec.events,
        rec.schedule(),
        if rt.name.is_empty() { "-" } else { &rt.name }
    );
    let mut failed = 0;
    let mut diverged = 0;
    let mut sequences: Vec<Vec<String>> = Vec::new();
    for k in 1..=times {
        let dir = out.join(format!("run-{k}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let hashes = dir.join("hashes.json");
        let argv = fill(
            &rt.replay,
            &[
                ("file", file.to_string_lossy().into_owned()),
                ("hashes", hashes.to_string_lossy().into_owned()),
                ("dir", dir.to_string_lossy().into_owned()),
                ("facts_dir", rt.facts_dir.to_string_lossy().into_owned()),
            ],
        );
        let log = std::fs::File::create(dir.join("runtime.log")).map_err(|e| e.to_string())?;
        let status = Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .status()
            .map_err(|e| format!("{}: {e}", argv[0]))?;
        let line = match read_recording(&hashes) {
            Ok(run) => {
                let o = compare(&rec.frames, &run.frames);
                if !matches!(o, Outcome::Match { .. }) {
                    diverged += 1;
                }
                sequences.push(run.frames);
                outcome_line(k, &o)
            }
            Err(e) => {
                failed += 1;
                format!(
                    "run {k}: no frame hashes (runtime exit {:?}): {e}",
                    status.code()
                )
            }
        };
        println!("{line}");
        let _ = writeln!(report, "{line}");
    }
    sequences.sort();
    sequences.dedup();
    let summary = format!(
        "summary: {} match, {diverged} diverged, {failed} failed; {} distinct frame sequence(s)",
        times - diverged - failed,
        sequences.len()
    );
    println!("{summary}");
    let _ = writeln!(report, "{summary}");
    let _ = std::fs::write(out.join("report.txt"), report);
    Ok(if failed > 0 {
        1
    } else if diverged > 0 {
        3
    } else {
        0
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// Record: an X display of the robot's own, keys by XTest
// ─────────────────────────────────────────────────────────────────────────────

/// Window managers tried on the display, in order: one gives the window the
/// keyboard focus (without one a Java window does not take XTest keys).
const WINDOW_MANAGERS: &[&[&str]] = &[
    &["openbox", "--config-file", "/dev/null"],
    &["marco", "--no-composite", "--replace"],
    &["xfwm4", "--compositor=off"],
    &["metacity", "--replace"],
];

fn in_path(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

struct Display {
    num: u32,
    xvfb: Child,
    wm: Option<Child>,
}

impl Drop for Display {
    fn drop(&mut self) {
        if let Some(w) = &mut self.wm {
            let _ = w.kill();
            let _ = w.wait();
        }
        let _ = self.xvfb.kill();
        let _ = self.xvfb.wait();
    }
}

impl Display {
    fn name(&self) -> String {
        format!(":{}", self.num)
    }

    fn start(logs: &Path, notes: &mut Vec<String>) -> Result<Display, String> {
        if !in_path("Xvfb") || !in_path("xdotool") {
            return Err("record needs Xvfb and xdotool".into());
        }
        let num = (140..240)
            .find(|n| {
                !Path::new(&format!("/tmp/.X11-unix/X{n}")).exists()
                    && !Path::new(&format!("/tmp/.X{n}-lock")).exists()
            })
            .ok_or("no free X display number")?;
        let log = std::fs::File::create(logs.join("xvfb.log")).map_err(|e| e.to_string())?;
        let xvfb = Command::new("Xvfb")
            .args([
                &format!(":{num}"),
                "-screen",
                "0",
                "1024x768x24",
                "-nolisten",
                "tcp",
            ])
            .args(crate::robot::xvfb_crtc_args((1024, 768)))
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .spawn()
            .map_err(|e| format!("Xvfb: {e}"))?;
        let mut d = Display {
            num,
            xvfb,
            wm: None,
        };
        let t = Instant::now();
        while !Path::new(&format!("/tmp/.X11-unix/X{num}")).exists() {
            if t.elapsed() > Duration::from_secs(10) {
                return Err("Xvfb did not create its socket in 10 s".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        for wm in WINDOW_MANAGERS {
            if !in_path(wm[0]) {
                continue;
            }
            let log = std::fs::File::create(logs.join("wm.log")).map_err(|e| e.to_string())?;
            if let Ok(c) = Command::new(wm[0])
                .args(&wm[1..])
                .env("DISPLAY", d.name())
                .stdin(Stdio::null())
                .stdout(log.try_clone().map_err(|e| e.to_string())?)
                .stderr(log)
                .spawn()
            {
                notes.push(format!("window manager: {}", wm[0]));
                d.wm = Some(c);
                std::thread::sleep(Duration::from_millis(500));
                break;
            }
        }
        if d.wm.is_none() {
            notes.push("no window manager found: the window may not take the keys".into());
        }
        Ok(d)
    }

    fn xdotool(&self, args: &[&str]) -> Result<String, String> {
        let out = Command::new("xdotool")
            .args(args)
            .env("DISPLAY", self.name())
            .output()
            .map_err(|e| format!("xdotool: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "xdotool {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

fn signal_group(child: &Child, sig: i32) {
    // SAFETY: kill(2) on the process group the child leads (spawned with
    // process_group(0)); no memory is touched.
    unsafe {
        libc::kill(-(child.id() as i32), sig);
    }
}

fn record(
    rt: &Runtime,
    script: &Script,
    game: &Path,
    out: &Path,
    logs: &Path,
) -> Result<i32, String> {
    use std::os::unix::process::CommandExt;
    std::fs::create_dir_all(logs).map_err(|e| format!("{}: {e}", logs.display()))?;
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let _ = std::fs::remove_file(out);
    let mut journal = String::new();
    let mut notes = Vec::new();
    let display = Display::start(logs, &mut notes).map_err(|e| {
        eprintln!("playthrough: {e}");
        e
    });
    let display = match display {
        Ok(d) => d,
        Err(_) => return Ok(1),
    };
    for n in &notes {
        let _ = writeln!(journal, "{n}");
    }
    let argv = fill(
        &rt.record,
        &[
            ("game", game.to_string_lossy().into_owned()),
            ("file", out.to_string_lossy().into_owned()),
            ("ticks", script.ticks.to_string()),
            ("facts_dir", rt.facts_dir.to_string_lossy().into_owned()),
        ],
    );
    let _ = writeln!(journal, "start: {}", argv.join(" "));
    let log = std::fs::File::create(logs.join("runtime.log")).map_err(|e| e.to_string())?;
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .env("DISPLAY", display.name())
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .process_group(0)
        .spawn()
        .map_err(|e| format!("{}: {e}", argv[0]))?;

    let result = drive(rt, script, &display, &mut child, &mut journal);
    // The end of the recording: the runtime writes the file on SIGTERM.
    signal_group(&child, libc::SIGTERM);
    let t = Instant::now();
    let mut done = false;
    while t.elapsed() < Duration::from_secs(30) {
        if let Ok(Some(_)) = child.try_wait() {
            done = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !done {
        let _ = writeln!(journal, "the runtime did not stop in 30 s: killed");
        signal_group(&child, libc::SIGKILL);
        let _ = child.wait();
    }
    drop(display);
    let code = match (result, read_recording(out)) {
        (Err(e), _) => {
            let _ = writeln!(journal, "FAILED: {e}");
            eprintln!("playthrough: {e}");
            1
        }
        (Ok(()), Err(e)) => {
            let _ = writeln!(journal, "FAILED: no playthrough: {e}");
            eprintln!("playthrough: no playthrough written: {e}");
            1
        }
        (Ok(()), Ok(rec)) => {
            let distinct: std::collections::BTreeSet<&String> = rec.frames.iter().collect();
            let line = format!(
                "recorded {}: {} ticks, {} key events, {}, {} distinct frames",
                out.display(),
                rec.ticks,
                rec.events,
                rec.schedule(),
                distinct.len()
            );
            println!("{line}");
            let _ = writeln!(journal, "{line}");
            0
        }
    };
    let _ = std::fs::write(logs.join("journal.txt"), journal);
    Ok(code)
}

/// Waits for the window, gives it the focus, plays the script's keys.
fn drive(
    rt: &Runtime,
    script: &Script,
    display: &Display,
    child: &mut Child,
    journal: &mut String,
) -> Result<(), String> {
    let t = Instant::now();
    let window = loop {
        if let Ok(Some(s)) = child.try_wait() {
            return Err(format!(
                "the runtime exited before its window appeared ({s})"
            ));
        }
        if let Ok(ids) = display.xdotool(&["search", "--name", &rt.window_name]) {
            if let Some(id) = ids.lines().next() {
                break id.trim().to_string();
            }
        }
        if t.elapsed() > Duration::from_secs(90) {
            return Err(format!("no window named /{}/ in 90 s", rt.window_name));
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let _ = writeln!(
        journal,
        "window {window} after {:.1} s",
        t.elapsed().as_secs_f64()
    );
    if display
        .xdotool(&["windowactivate", "--sync", &window])
        .is_err()
    {
        display.xdotool(&["windowfocus", "--sync", &window])?;
    }
    let start = Instant::now();
    for m in script.moves() {
        let at = Duration::from_millis(m.at_ms);
        if let Some(wait) = at.checked_sub(start.elapsed()) {
            std::thread::sleep(wait);
        }
        if let Ok(Some(s)) = child.try_wait() {
            return Err(format!("the runtime exited during the script ({s})"));
        }
        if let Some((x, y)) = m.point {
            let (wx, wy) = (x + rt.screen_origin[0], y + rt.screen_origin[1]);
            let (xs, ys) = (wx.to_string(), wy.to_string());
            let mut args = vec!["mousemove", "--window", window.as_str(), &xs, &ys];
            if !m.drag {
                args.push(if m.down { "mousedown" } else { "mouseup" });
                args.push("1");
            }
            display.xdotool(&args)?;
            let _ = writeln!(
                journal,
                "{:>7} ms  {} POINTER at {x},{y} (window {wx},{wy})",
                start.elapsed().as_millis(),
                if m.drag {
                    "drag"
                } else if m.down {
                    "down"
                } else {
                    "up  "
                },
            );
            continue;
        }
        let sym = rt.keysym(&m.key);
        display.xdotool(&[if m.down { "keydown" } else { "keyup" }, sym])?;
        let _ = writeln!(
            journal,
            "{:>7} ms  {} {} ({sym})",
            start.elapsed().as_millis(),
            if m.down { "down" } else { "up  " },
            m.key
        );
    }
    if let Some(wait) = Duration::from_millis(script.end_ms).checked_sub(start.elapsed()) {
        // a runtime with a tick limit may end the recording by itself
        let t = Instant::now();
        while t.elapsed() < wait {
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let _ = writeln!(journal, "end at {} ms", start.elapsed().as_millis());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"{
      "format": "midp-playthrough", "version": 2, "jar": "Game.jar",
      "scheduler": "none", "meta": {"clock": "fixed"}, "ticks": 5,
      "events": [{"tick": 1, "action": "nudge"}, {"tick": 1, "key": "FIRE", "action": "press"}],
      "frames": [{"tick": 0, "sha256": "a"}, {"tick": 2, "sha256": "b"}]
    }"#;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn a_recording_is_read_with_its_frames_expanded() {
        let r = parse_recording(DOC).unwrap();
        assert_eq!(r.jar, "Game.jar");
        assert_eq!(r.ticks, 5);
        assert_eq!((r.events, r.nudges), (1, 1));
        assert_eq!(r.scheduler, "none");
        assert_eq!(r.schedule(), "scheduler none, 1 nudges");
        let det = parse_recording(&DOC.replace("\"none\"", "\"det-v1\"")).unwrap();
        assert_eq!(det.scheduler, "det-v1");
        assert_eq!(r.frames, v(&["a", "a", "b", "b", "b"]));
        assert_eq!(r.meta.get("clock").map(String::as_str), Some("fixed"));
        assert_eq!(r.locale, "");
        // version 3: the locale the game saw
        let v3 = DOC.replace("\"version\": 2", "\"version\": 3").replace(
            "\"none\"",
            "\"det-v1\", \"env\": {\"microedition.locale\": \"ru-RU\"}",
        );
        let r3 = parse_recording(&v3).unwrap();
        assert_eq!(r3.locale, "ru-RU");
        assert_eq!(r3.schedule(), "scheduler det-v1, locale ru-RU, 1 nudges");
    }

    /// A version 4 file of midp-rt (no pointer events, no `rms`).
    const V4: &str = r#"{
      "format": "midp-playthrough", "version": 4, "recorded_by": "midp-rt window",
      "jar": "Game.jar", "scheduler": "det-v1",
      "time": {"epoch_ms": 1199145600000, "clock_read_us": 1, "yield_us": 1000, "idle_tick_ms": 100},
      "env": {"microedition.locale": "en-US", "text": "midp-glyphs-1/0123456789abcdef"},
      "ticks": 4, "some_key_of_a_newer_runtime": true,
      "events": [{"tick": 1, "key": "FIRE", "action": "press"}, {"tick": 2, "key": -6, "action": "release"}],
      "frames": [{"tick": 0, "sha256": "a"}, {"tick": 3, "sha256": "b"}]
    }"#;

    #[test]
    fn version_4_keeps_the_glyph_set_and_ignores_unknown_keys() {
        let r = parse_recording(V4).unwrap();
        assert_eq!(r.version, 4);
        assert_eq!(r.recorded_by, "midp-rt window");
        assert_eq!(r.text, "midp-glyphs-1/0123456789abcdef");
        assert_eq!(r.rms, None);
        assert_eq!(r.pointer_events, 0);
        assert_eq!(r.keys[1].key, "-6"); // a raw key code
        assert_eq!(
            r.schedule(),
            "scheduler det-v1, locale en-US, text midp-glyphs-1/0123456789abcdef"
        );
        assert_eq!(r.frames, v(&["a", "a", "a", "b"]));
        // a version 3 file has no glyph set even if it says one
        let r3 = parse_recording(&V4.replace("\"version\": 4", "\"version\": 3")).unwrap();
        assert_eq!(r3.text, "");
    }

    #[test]
    fn version_5_reads_pointer_events_with_their_point() {
        let v5 = V4.replace("\"version\": 4", "\"version\": 5").replace(
            r#"{"tick": 2, "key": -6, "action": "release"}"#,
            r#"{"tick": 2, "key": "POINTER", "action": "press", "x": 120, "y": 48},
               {"tick": 3, "key": "POINTER", "action": "drag", "x": 121, "y": 60},
               {"tick": 3, "key": "POINTER", "action": "release", "x": 121, "y": 60}"#,
        );
        let r = parse_recording(&v5).unwrap();
        assert_eq!((r.events, r.pointer_events), (4, 3));
        assert_eq!(r.keys[2].point, Some((121, 60)));
        assert_eq!(r.keys[2].describe(), "POINTER drag at 121,60");
        assert_eq!(r.keys[0].describe(), "FIRE press");
        assert!(
            r.schedule().ends_with(", 3 pointer events"),
            "{}",
            r.schedule()
        );
        assert_eq!(
            // the last of the tick's events, in file order
            last_key_before(&r.keys, 3).map(KeyEvent::describe),
            Some("POINTER release at 121,60".into())
        );
        // the point is required, and pointer events came with version 5
        let no_point = v5.replace(r#", "x": 120, "y": 48"#, "");
        assert!(parse_recording(&no_point)
            .unwrap_err()
            .contains("without integer x and y"));
        let in_v4 = v5.replace("\"version\": 5", "\"version\": 4");
        assert!(parse_recording(&in_v4).unwrap_err().contains("version 5"));
    }

    #[test]
    fn version_6_names_the_record_stores_the_run_started_with() {
        let v6 = V4.replace("\"version\": 4", "\"version\": 6").replace(
            "\"ticks\": 4,",
            r#""ticks": 4, "rms": {"manager": "file", "stores": [
                {"name": "SAVE", "version": 3, "last_modified": 1199145600000,
                 "records": [{"id": 1, "data": "AAE="}, {"id": 2, "data": ""}]},
                {"name": "OPTIONS", "records": []}]},"#,
        );
        let r = parse_recording(&v6).unwrap();
        assert_eq!(
            r.rms,
            Some(Rms {
                manager: "file".into(),
                stores: vec![("SAVE".into(), 2), ("OPTIONS".into(), 0)]
            })
        );
        assert!(
            r.schedule().ends_with(", rms file (2 stores at the start)"),
            "{}",
            r.schedule()
        );
        // a store without a name is a broken file
        assert!(parse_recording(&v6.replace(r#""name": "OPTIONS", "#, "")).is_err());
        // `rms` null (or absent) — the memory store
        let null = V4
            .replace("\"version\": 4", "\"version\": 6")
            .replace("\"ticks\": 4,", "\"ticks\": 4, \"rms\": null,");
        assert_eq!(parse_recording(&null).unwrap().rms, None);
        // version 7 is not read yet
        assert!(parse_recording(&V4.replace("\"version\": 4", "\"version\": 7")).is_err());
        assert!(parse_recording(&V4.replace("\"version\": 4", "\"version\": 0")).is_err());
    }

    #[test]
    fn the_keys_are_read_and_the_last_one_before_a_tick_is_found() {
        let r = parse_recording(DOC).unwrap();
        assert_eq!(
            r.keys,
            vec![KeyEvent {
                tick: 1,
                key: "FIRE".into(),
                action: "press".into(),
                point: None,
            }]
        );
        assert_eq!(last_key_before(&r.keys, 0), None);
        assert_eq!(last_key_before(&r.keys, 4).map(|k| k.tick), Some(1));
    }

    #[test]
    fn the_first_differing_frame_is_saved_with_its_difference() {
        use crate::visual_compare as vc;
        let dir = std::env::temp_dir().join(format!("brighella-pt-pics-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pic = |px: [u8; 4]| vc::Rgba {
            width: 4,
            height: 3,
            data: px.repeat(12),
        };
        let mut run = pic([0, 0, 0, 255]);
        run.data[4 * 5..4 * 5 + 4].copy_from_slice(&[255, 255, 255, 255]); // pixel (1, 1)
        vc::save(&pic([0, 0, 0, 255]), &dir.join("rec").join(frame_file(7))).unwrap();
        vc::save(&run, &dir.join("run").join(frame_file(7))).unwrap();
        let line =
            divergence_pictures(7, &dir.join("rec"), &dir.join("run"), &dir.join("out")).unwrap();
        assert!(
            line.contains("1 of 12 pixels differ in 1x1 at 1,1"),
            "{line}"
        );
        for f in ["recorded", "run", "diff"] {
            assert!(dir.join("out").join(format!("tick_0007_{f}.png")).is_file());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn another_format_or_a_newer_version_is_refused() {
        assert!(parse_recording(&DOC.replace("midp-playthrough", "x")).is_err());
        assert!(parse_recording(&DOC.replace("\"version\": 2", "\"version\": 9")).is_err());
        assert!(parse_recording("[]").is_err());
    }

    #[test]
    fn frames_start_at_tick_zero_and_go_up() {
        let a: Vec<Value> = serde_json::from_str(r#"[{"tick": 2, "sha256": "a"}]"#).unwrap();
        assert!(expand_frames(&a, 3).is_err());
        let b: Vec<Value> =
            serde_json::from_str(r#"[{"tick": 0, "sha256": "a"}, {"tick": 0, "sha256": "b"}]"#)
                .unwrap();
        assert!(expand_frames(&b, 3).is_err());
        let c: Vec<Value> =
            serde_json::from_str(r#"[{"tick": 0, "sha256": "a"}, {"tick": 9, "sha256": "b"}]"#)
                .unwrap();
        assert_eq!(expand_frames(&c, 3).unwrap(), v(&["a", "a", "a"]));
    }

    #[test]
    fn the_comparison_names_the_first_tick_that_differs() {
        let rec = v(&["a", "a", "b", "c"]);
        assert_eq!(compare(&rec, &rec), Outcome::Match { frames: 4 });
        assert_eq!(
            compare(&rec, &v(&["a", "a", "x", "c"])),
            Outcome::Diverged {
                tick: 2,
                expected: "b".into(),
                got: "x".into()
            }
        );
        // a run that ended early diverges where it stopped
        assert_eq!(
            compare(&rec, &v(&["a", "a"])),
            Outcome::Diverged {
                tick: 2,
                expected: "b".into(),
                got: String::new()
            }
        );
        // a longer run matches on the recorded frames
        assert_eq!(
            compare(&rec, &v(&["a", "a", "b", "c", "d"])),
            Outcome::Match { frames: 4 }
        );
        assert!(outcome_line(2, &compare(&rec, &v(&["a"]))).contains("ended before it"));
    }

    #[test]
    fn a_script_becomes_key_moves_in_time_order() {
        let s = Script::parse(
            r#"
            end_ms = 5000
            [[press]]
            at_ms = 1000
            key = "FIRE"
            [[press]]
            at_ms = 2000
            key = "RIGHT"
            hold_ms = 300
            times = 2
            every_ms = 500
            "#,
        )
        .unwrap();
        let moves = s.moves();
        let m: Vec<(u64, &str, bool)> = moves
            .iter()
            .map(|m| (m.at_ms, m.key.as_str(), m.down))
            .collect();
        assert_eq!(
            m,
            vec![
                (1000, "FIRE", true),
                (1120, "FIRE", false),
                (2000, "RIGHT", true),
                (2300, "RIGHT", false),
                (2500, "RIGHT", true),
                (2800, "RIGHT", false)
            ]
        );
    }

    #[test]
    fn a_pointer_press_and_a_drag_become_pointer_moves() {
        let s = Script::parse(
            r#"
            end_ms = 5000
            [[press]]
            at_ms = 1000
            key = "POINTER"
            x = 10
            y = 20
            [[press]]
            at_ms = 2000
            key = "POINTER"
            x = 0
            y = 0
            to = [40, 80]
            hold_ms = 400
            "#,
        )
        .unwrap();
        type Move = (u64, Option<(i64, i64)>, bool, bool);
        let m: Vec<Move> = s
            .moves()
            .iter()
            .map(|m| (m.at_ms, m.point, m.down, m.drag))
            .collect();
        assert_eq!(
            m,
            vec![
                (1000, Some((10, 20)), true, false),
                (1120, Some((10, 20)), false, false),
                (2000, Some((0, 0)), true, false),
                (2100, Some((10, 20)), true, true),
                (2200, Some((20, 40)), true, true),
                (2300, Some((30, 60)), true, true),
                (2400, Some((40, 80)), false, false),
            ]
        );
        // a point without POINTER, or POINTER without a point, is refused
        assert!(Script::parse(
            "end_ms = 900\n[[press]]\nat_ms = 1\nkey = \"FIRE\"\nx = 1\ny = 1\n"
        )
        .is_err());
        assert!(
            Script::parse("end_ms = 900\n[[press]]\nat_ms = 1\nkey = \"POINTER\"\nx = 1\n")
                .is_err()
        );
    }

    #[test]
    fn a_script_that_ends_too_early_or_overlaps_its_repeats_is_refused() {
        assert!(Script::parse("end_ms = 100\n[[press]]\nat_ms = 50\nkey = \"UP\"\n").is_err());
        assert!(Script::parse(
            "end_ms = 9000\n[[press]]\nat_ms = 0\nkey = \"UP\"\ntimes = 3\nevery_ms = 100\n"
        )
        .is_err());
        assert!(Script::parse("end_ms = 9000\nunknown = 1\n").is_err());
    }

    #[test]
    fn facts_are_read_and_placeholders_filled() {
        let rt = Runtime::from_toml(
            r#"
            name = "midp-rt"
            window_name = "^MicroEmulator$"
            record = ["{facts_dir}/arl", "run", "{game}", "--record", "{file}"]
            replay = ["arl", "replay", "{file}", "--hashes-out", "{hashes}"]
            [keys]
            FIRE = "Return"
            "#,
            Path::new("/facts"),
        )
        .unwrap();
        assert_eq!(rt.keysym("FIRE"), "Return");
        assert_eq!(rt.keysym("Up"), "Up");
        assert_eq!(
            fill(
                &rt.record,
                &[
                    ("game", "/g.jar".into()),
                    ("file", "/p.json".into()),
                    ("facts_dir", rt.facts_dir.to_string_lossy().into_owned())
                ]
            ),
            v(&["/facts/arl", "run", "/g.jar", "--record", "/p.json"])
        );
        assert!(Runtime::from_toml(
            "record = []\nreplay = []\nwindow_name = \"\"",
            Path::new("/")
        )
        .is_err());
    }

    #[test]
    fn replay_runs_the_runtime_and_compares_each_run_itself() {
        let dir = std::env::temp_dir().join(format!("brighella-pt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("play.json");
        std::fs::write(&file, DOC).unwrap();
        // a "runtime" that writes the recorded frames back, but tick 2 changed
        let other = dir.join("other.json");
        std::fs::write(
            &other,
            DOC.replace("\"sha256\": \"b\"", "\"sha256\": \"x\""),
        )
        .unwrap();
        let rt = |src: &Path| Runtime {
            name: "fake".into(),
            record: v(&["true"]),
            replay: vec![
                "sh".into(),
                "-c".into(),
                "cp \"$0\" \"$1\"".into(),
                src.to_string_lossy().into_owned(),
                "{hashes}".into(),
            ],
            window_name: "x".into(),
            keys: BTreeMap::new(),
            screen_origin: [0, 0],
            facts_dir: dir.clone(),
        };
        assert_eq!(replay(&rt(&file), &file, 2, &dir.join("same")), Ok(0));
        let report = std::fs::read_to_string(dir.join("same/report.txt")).unwrap();
        assert!(report.contains("run 2: match — all 5 frames"), "{report}");
        assert!(
            report.contains("2 match, 0 diverged, 0 failed; 1 distinct"),
            "{report}"
        );
        assert_eq!(replay(&rt(&other), &file, 1, &dir.join("other")), Ok(3));
        let report = std::fs::read_to_string(dir.join("other/report.txt")).unwrap();
        assert!(report.contains("run 1: diverged at tick 2"), "{report}");
        // a runtime that writes nothing is a failed run
        assert_eq!(
            replay(&rt(&dir.join("missing.json")), &file, 1, &dir.join("none")),
            Ok(1)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
