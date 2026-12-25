//! Palm OS playthroughs and the check of a port against them (`edge-check`).
//!
//! A Palm game is recorded in a deterministic emulator (cp-uarm
//! `--deterministic`): the `palm-playthrough` file (version 1) keeps every
//! input command with the frame it reached the machine on and the hash of
//! every frame that changed; next to it a **timeline** (`*.timeline.jsonl`)
//! keeps the game's state vector per frame — the hero, the map, the talk —
//! and the events of the game's own developer journal (`HostTraceOutputTL`),
//! its random draws and the watched globals. A port of the game does not
//! show the same screen (another camera, another resolution), so it is
//! compared by MEANING: what each tap of the original meant (its journal says
//! so — "Go Toward Target. 10 9", "Talk to Jyn, barkeep?") is given to the
//! port as a semantic action, the port writes a timeline of the same form,
//! and the two are compared step by step. When the port can also draw the
//! original's screen (320×320) and writes frame hashes in the emulator's
//! form, the frames are compared too.
//!
//! ```text
//! <robot> edge-check [--etalons DIR] [--port-bin PATH] [--frames] [-o OUT]
//!     [--keys K1,K2] [--orig-frames DIR] [--fresh] [--window N]
//! ```
//!
//! The reading of the files, the extraction of the actions and the
//! comparisons are pure functions with tests here; running the port is the
//! outer shell. The layout of the files: `docs/robot.md`, "Palm playthroughs
//! and a port: `edge-check`".

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;
use serde_json::{json, Value};

use crate::playthrough::{compare as compare_frames, expand_frames, pair_pictures, Outcome};

/// The `format` of a Palm playthrough.
pub const FORMAT: &str = "palm-playthrough";
/// The `format` of the frame hashes a replay (or a port) writes alone.
pub const HASHES_FORMAT: &str = "palm-playthrough-hashes";
/// The newest version of both the robot reads.
pub const VERSION: i64 = 1;

/// The stats of the hero as the timeline names them; the actions carry them
/// raw (the screen shows them [`STAT_DISPLAY_BIAS`] higher).
pub const STATS: [&str; 6] = ["str", "int", "wis", "dex", "vit", "cha"];
/// How much higher the screen (and the timeline) shows a stat than the
/// nibble the player picked.
pub const STAT_DISPLAY_BIAS: i64 = 3;

/// The rows of a talk's answers on the original screen (y of each row's
/// middle) and how far from the middle a tap still picks it.
pub const ANSWER_ROWS: [i64; 3] = [256, 278, 300];
pub const ANSWER_HALF: i64 = 11;

/// The state compared by default: map, tile, hit points, mana, gold,
/// experience, level, class, stats, name.
pub const DEFAULT_KEYS: &str = "map_id,hero.tile_x,hero.tile_y,hero.hp,hero.max_hp,\
hero.mana,hero.max_mana,hero.gold,hero.xp,hero.level,hero.combat_class,hero.str,\
hero.int,hero.wis,hero.dex,hero.vit,hero.cha,hero.name";

/// Fields compared as soon as BOTH timelines have them (the inventory and
/// the quests are not decoded from the original's memory yet).
pub const LATER_KEYS: [&str; 3] = ["inventory", "quests", "flags"];

/// Lines of the original's journal that are noise for a person (the storage
/// manager counting free bytes, the cache).
const JOURNAL_NOISE: [&str; 3] = ["NVFS:", "Flush", "Flushing Cache"];

// ─────────────────────────────────────────────────────────────────────────────
// Files
// ─────────────────────────────────────────────────────────────────────────────

/// A `palm-playthrough` (or a `palm-playthrough-hashes` file, which has no
/// events).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PalmPlaythrough {
    pub format: String,
    pub device: String,
    pub ticks: usize,
    pub screen: (u32, u32),
    pub events: Vec<PalmEvent>,
    pub meta: BTreeMap<String, String>,
    /// The hash of every frame 0 … ticks-1 (empty: the file has none).
    pub frames: Vec<String>,
}

/// An input command of the emulator, in words, with its frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PalmEvent {
    pub tick: u64,
    pub cmd: Vec<String>,
}

impl PalmEvent {
    /// `pen X Y` (pen down) → (x, y).
    pub fn pen_down(&self) -> Option<(i64, i64)> {
        match self.cmd.as_slice() {
            [p, x, y, ..] if p == "pen" => Some((x.parse().ok()?, y.parse().ok()?)),
            _ => None,
        }
    }
}

pub fn parse_playthrough(text: &str) -> Result<PalmPlaythrough, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let format = v.get("format").and_then(Value::as_str).unwrap_or_default();
    if format != FORMAT && format != HASHES_FORMAT {
        return Err(format!(
            "not a Palm playthrough (\"format\" is not \"{FORMAT}\" or \"{HASHES_FORMAT}\")"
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
    let ticks = v.get("ticks").and_then(Value::as_u64).unwrap_or(0) as usize;
    let mut events = Vec::new();
    for (i, e) in v
        .get("events")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let tick = e
            .get("tick")
            .and_then(Value::as_u64)
            .ok_or(format!("event {i}: no tick"))?;
        let cmd = e
            .get("cmd")
            .and_then(Value::as_array)
            .ok_or(format!("event {i}: no cmd"))?
            .iter()
            .map(|c| c.as_str().map(str::to_string).unwrap_or(c.to_string()))
            .collect();
        events.push(PalmEvent { tick, cmd });
    }
    let frames = match v.get("frames").and_then(Value::as_array) {
        // `first_tick`: a port that draws from the launch of the game on
        // (EDGE `edge-replay --original`: 890) — the ticks before it are
        // not drawn (an empty hash), and the comparison starts there.
        Some(a)
            if v.get("first_tick")
                .and_then(Value::as_u64)
                .is_some_and(|t| t > 0) =>
        {
            let mut items = vec![json!({"tick": 0, "sha256": ""})];
            items.extend(
                a.iter()
                    .filter(|f| f.get("tick").and_then(Value::as_u64) != Some(0))
                    .cloned(),
            );
            expand_frames(&items, ticks)?
        }
        Some(a) => expand_frames(a, ticks)?,
        None => Vec::new(),
    };
    let dim = |k: &str| {
        v.get("screen")
            .and_then(|s| s.get(k))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32
    };
    Ok(PalmPlaythrough {
        format: format.to_string(),
        device: v
            .get("device")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        ticks,
        screen: (dim("width"), dim("height")),
        events,
        meta: v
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
            .unwrap_or_default(),
        frames,
    })
}

pub fn read_playthrough(path: &Path) -> Result<PalmPlaythrough, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_playthrough(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// A timeline: one JSON object per line, each with an integer `tick`.
pub fn parse_timeline(text: &str) -> Result<Vec<Value>, String> {
    let mut rows = Vec::new();
    for (no, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(line).map_err(|e| format!("line {}: {e}", no + 1))?;
        if v.get("tick").and_then(Value::as_u64).is_none() {
            return Err(format!("line {}: no integer tick", no + 1));
        }
        rows.push(v);
    }
    Ok(rows)
}

pub fn read_timeline(path: &Path) -> Result<Vec<Value>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_timeline(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// A journal line printed inside a world tick: after the tick marker, before
/// the NPC half — and the hero's step comes first in the tick body, so in the
/// marker's frame or the next one. While a talk is open the tick has no NPC
/// half, and a tap that closes the talk prints «Go Toward» frames after the
/// last marker (EDGE autoplay etalons, frame 7972: tick 7969, tap 7969..7973).
fn in_tick_body(prev_marker: Option<&str>, marker_tick: u64, tick: u64) -> bool {
    prev_marker == Some("game_tick") && tick.saturating_sub(marker_tick) <= 1
}

fn tick_of(row: &Value) -> u64 {
    row.get("tick").and_then(Value::as_u64).unwrap_or(0)
}

fn events_of(row: &Value) -> impl Iterator<Item = &Value> {
    row.get("events")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn trace_text(ev: &Value) -> Option<&str> {
    (ev.get("kind").and_then(Value::as_str) == Some("trace"))
        .then(|| ev.get("text").and_then(Value::as_str))
        .flatten()
}

/// `a.b.c` of a row (absent → null).
pub fn pick(row: &Value, key: &str) -> Value {
    let mut v = row;
    for part in key.split('.') {
        match v.get(part) {
            Some(x) => v = x,
            None => return Value::Null,
        }
    }
    v.clone()
}

/// Frames after the map's first row in which the hero takes the HP and mana
/// of the character sheet.
const NEW_GAME_SETTLE: u64 = 3;

/// Height of the world view: a tap below it is on the HUD.
const FIELD_H: i64 = 240;

/// "Loading World Bitmaps" this many frames after "Teleport Hero!" belongs
/// to the teleport; later it is a reload of the world's pictures.
const RELOAD_AFTER_TELEPORT: u64 = 200;

/// The hero turned or began a step within `window` frames after `tick`
/// (facing, state or tile changed).
fn hero_reacted(rows: &[Value], tick: u64, window: u64) -> bool {
    let key = |r: &Value| {
        let h = r.get("hero")?;
        Some((
            h.get("facing").cloned(),
            h.get("state").cloned(),
            h.get("tile_x").cloned(),
            h.get("tile_y").cloned(),
        ))
    };
    let mut before = None;
    for r in rows {
        let t = tick_of(r);
        if t > tick + window {
            break;
        }
        let Some(k) = key(r) else { continue };
        if t <= tick {
            before = Some(k);
        } else if before.as_ref().is_some_and(|b| *b != k) {
            return true;
        }
    }
    false
}

fn map_started(row: &Value) -> bool {
    row.get("map_id")
        .and_then(Value::as_i64)
        .is_some_and(|m| m != 0)
}

// ─────────────────────────────────────────────────────────────────────────────
// Semantic actions (the port's input)
// ─────────────────────────────────────────────────────────────────────────────

/// A number's digits without its minus.
fn unsigned(s: &str) -> &str {
    s.strip_prefix('-').unwrap_or(s)
}

/// "Go Toward Target. X Y" at the start of a journal line.
fn go_toward(text: &str) -> Option<(i64, i64)> {
    let rest = text.strip_prefix("Go Toward Target. ")?;
    let mut it = rest.split(' ');
    let x = it.next()?;
    let y = it.next()?;
    // A tap past the map's edge aims at a tile beyond it: "-1 11" (EDGE
    // autoplay etalons, frame 12175 — the step onto the next map).
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    // The original's pattern takes the leading digits of the second word.
    let sign = if y.starts_with('-') { "-" } else { "" };
    let y_digits: String = unsigned(y)
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if !digits(unsigned(x)) || y_digits.is_empty() {
        return None;
    }
    Some((x.parse().ok()?, format!("{sign}{y_digits}").parse().ok()?))
}

/// "Talk to NAME?" — the whole journal line.
fn talk_to(text: &str) -> Option<&str> {
    text.strip_prefix("Talk to ")?
        .strip_suffix('?')
        .filter(|n| !n.is_empty())
}

/// The original's timeline (and its playthrough, for the taps) → the
/// semantic actions by frame, the input of the port's replay
/// (`edge-replay ACTIONS.jsonl`). The same rules as `emulator/playthrough.py
/// semantics` of the EDGE port:
///
/// * `new_game` — the first frame the hero stands on a map: name, class
///   (`combat_class`), raw stats (shown minus [`STAT_DISPLAY_BIAS`]);
/// * `go_toward X Y`, `talk NAME` — lines of the journal;
/// * `open_door` — "Unlocked?..." (`code7+0x2eba`): the hero opens the door
///   in front of them (a tap on the neighbouring tile behind it).
/// * `game_tick N` — a world tick of the original (`game_tick` events of its
///   timeline, from `cp-uarm --trace-pc`), in order with the other actions of
///   the frame;
/// * `choose INDEX` — a tap on a row of answers while a talk is open (opened
///   by the tap whose `window` frames hold a `talk`, kept open while an
///   answer is followed by "...Load Speech" within `window` frames);
/// * `key K` — "DoButton!" of the journal after an arrow key went down
///   (the last `key K down` of the playthrough within `window` frames): the
///   hero's diagonal step (`code3+0x4380` and its neighbours);
/// * `reload_world` — "Loading World Bitmaps" with no teleport within
///   [`RELOAD_AFTER_TELEPORT`] frames, after the world ran: the world's
///   pictures again (DONE of the doll after a change of armour) — the UI
///   decides that, the port takes it as input;
/// * `field_tap X Y` — a tap on the world view (y < [`FIELD_H`]) with no
///   action, after which the hero turned or began a step (`code3+0x3526`:
///   no path to the tile); its frame is the pen's release, before the world
///   tick of that frame (the game takes the pen late);
/// * `unmapped_tap X Y` — a tap with no action within `window` frames: the
///   port skips it, the list shows what is not translated.
pub fn extract_semantics(
    rows: &[Value],
    play: Option<&PalmPlaythrough>,
    window: u64,
) -> Vec<Value> {
    let mut actions: Vec<Value> = Vec::new();
    let mut started = false;
    // For every `game_tick` event in stream order: is the next tick marker an
    // `npc_tick`? (A tick body may run on into the next frame's row.)
    let markers: Vec<&str> = rows
        .iter()
        .flat_map(events_of)
        .filter_map(|e| e.get("kind").and_then(Value::as_str))
        .filter(|k| *k == "game_tick" || *k == "npc_tick")
        .collect();
    let worlds: Vec<bool> = markers
        .iter()
        .enumerate()
        .filter(|(_, k)| **k == "game_tick")
        .map(|(i, _)| markers.get(i + 1) == Some(&"npc_tick"))
        .collect();
    let mut game_ticks = 0usize;
    let mut prev_marker: Option<&str> = None;
    // the frame of the last tick marker
    let mut marker_tick: u64 = 0;
    // Arrow keys of the playthrough: the frame it went down and the key.
    let keys: Vec<(u64, String)> = play
        .map(|p| {
            p.events
                .iter()
                .filter_map(|e| match e.cmd.as_slice() {
                    [k, key, d, ..] if k == "key" && d == "down" => Some((e.tick, key.clone())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let mut last_teleport: Option<u64> = None;
    let mut ticked = false;
    // field taps go before the world tick of their frame
    let mut before_tick: Vec<usize> = Vec::new();
    for row in rows {
        let tick = tick_of(row);
        if !started && map_started(row) {
            started = true;
            let hero = row.get("hero").cloned().unwrap_or(json!({}));
            let stats: Vec<Value> = STATS
                .iter()
                .map(|k| {
                    json!(hero.get(*k).and_then(Value::as_i64).unwrap_or(0) - STAT_DISPLAY_BIAS)
                })
                .collect();
            // HP and mana as spent on the character sheet (its ± buttons
            // move +8/+0x3c, code2+0x1a60) reach the hero with the map load,
            // a frame after the map's first row: take them a few frames on.
            let settled = rows
                .iter()
                .filter(|r| (tick..=tick + NEW_GAME_SETTLE).contains(&tick_of(r)))
                .filter_map(|r| r.get("hero"))
                .next_back()
                .cloned()
                .unwrap_or_else(|| hero.clone());
            actions.push(json!({
                "tick": tick, "act": "new_game",
                "name": hero.get("name").cloned().unwrap_or(json!("")),
                "class_id": hero.get("combat_class").cloned().unwrap_or(Value::Null),
                "stats": stats,
                "hp": settled.get("max_hp").cloned().unwrap_or(Value::Null),
                "mana": settled.get("max_mana").cloned().unwrap_or(Value::Null),
            }));
        }
        if !started {
            game_ticks += events_of(row)
                .filter(|e| e.get("kind").and_then(Value::as_str) == Some("game_tick"))
                .count();
            continue;
        }
        for ev in events_of(row) {
            let kind = ev.get("kind").and_then(Value::as_str);
            if matches!(kind, Some("game_tick") | Some("npc_tick")) {
                prev_marker = kind;
                marker_tick = tick;
            }
            if kind == Some("game_tick") {
                // The game's own clock: one world tick of the original. It
                // runs at the speed of the emulated CPU, so the port cannot
                // derive it and takes it as input, in order with the rest.
                // `world`: whether the NPC half of that tick ran (an
                // `npc_tick` event follows before the next tick; it has a
                // counter of its own) — it does not while a conversation
                // form is open, and when that form closes is a matter of the
                // UI, not of the world rules.
                let n = ev.get("n").cloned().unwrap_or(Value::Null);
                let world = worlds.get(game_ticks).copied().unwrap_or(false);
                game_ticks += 1;
                actions.push(json!({"tick": tick, "act": "game_tick", "n": n, "world": world}));
                ticked = true;
                continue;
            }
            let Some(text) = trace_text(ev) else { continue };
            if let Some((x, y)) = go_toward(text) {
                // `in_tick`: printed by the hero's step inside a world tick
                // (after the tick marker, before the NPC half), not by a tap —
                // the port walks there by ticks on its own.
                let in_tick = in_tick_body(prev_marker, marker_tick, tick);
                actions.push(
                    json!({"tick": tick, "act": "go_toward", "x": x, "y": y, "in_tick": in_tick}),
                );
            }
            if text.starts_with("DoButton!") {
                // `code1+0xf36`: the arrow's handler runs in this frame,
                // before the world tick
                let key = keys
                    .iter()
                    .rev()
                    .find(|(t, _)| *t <= tick && tick <= t + window)
                    .map(|(_, k)| k.clone());
                if let Some(key) = key {
                    actions.push(json!({"tick": tick, "act": "key", "key": key}));
                }
            }
            if let Some(name) = talk_to(text) {
                actions.push(json!({"tick": tick, "act": "talk", "name": name}));
            }
            if text.starts_with("Teleport Hero!") {
                last_teleport = Some(tick);
            }
            if text.starts_with("Loading World Bitmaps")
                && ticked
                && last_teleport.is_none_or(|t| tick.saturating_sub(t) > RELOAD_AFTER_TELEPORT)
            {
                actions.push(json!({"tick": tick, "act": "reload_world"}));
            }
            // `code7+0x2eba`: the key check before a step opens a door.
            if text.starts_with("Unlocked?") {
                let in_tick = in_tick_body(prev_marker, marker_tick, tick);
                actions.push(json!({"tick": tick, "act": "open_door", "in_tick": in_tick}));
            }
        }
    }
    if let Some(play) = play {
        let start = actions
            .iter()
            .find(|a| a["act"] == "new_game")
            .and_then(|a| a["tick"].as_u64());
        let speech: Vec<u64> = rows
            .iter()
            .flat_map(|r| {
                events_of(r)
                    .filter(|e| trace_text(e) == Some("...Load Speech"))
                    .map(move |_| tick_of(r))
            })
            .collect();
        let talks: Vec<u64> = actions
            .iter()
            .filter(|a| a["act"] == "talk")
            .filter_map(|a| a["tick"].as_u64())
            .collect();
        let mut in_talk = false;
        for ev in &play.events {
            let (Some(start), Some((x, y))) = (start, ev.pen_down()) else {
                continue;
            };
            let tick = ev.tick;
            if tick < start {
                continue;
            }
            if talks.iter().any(|&t| tick <= t && t <= tick + window) {
                in_talk = true; // this tap opened the talk: it is the `talk`
                continue;
            }
            let row = ANSWER_ROWS
                .iter()
                .position(|r| (y - r).abs() <= ANSWER_HALF);
            if let (true, Some(index)) = (in_talk, row) {
                actions
                    .push(json!({"tick": tick, "act": "choose", "index": index, "x": x, "y": y}));
                in_talk = speech.iter().any(|&t| tick < t && t <= tick + window);
                continue;
            }
            in_talk = false;
            let meant = actions.iter().any(|a| {
                a["act"] != "game_tick"
                    && a["tick"]
                        .as_u64()
                        .is_some_and(|t| tick <= t && t <= tick + window)
            });
            if !meant {
                if y < FIELD_H && hero_reacted(rows, tick, window) {
                    let up = play
                        .events
                        .iter()
                        .find(|e| {
                            e.tick >= tick
                                && matches!(e.cmd.as_slice(), [p, u, ..] if p == "pen" && u == "up")
                        })
                        .map_or(tick, |e| e.tick);
                    before_tick.push(actions.len());
                    actions.push(json!({"tick": up, "act": "field_tap", "x": x, "y": y}));
                } else {
                    actions.push(json!({"tick": tick, "act": "unmapped_tap", "x": x, "y": y}));
                }
            }
        }
    }
    let mut keyed: Vec<(u64, bool, Value)> = actions
        .into_iter()
        .enumerate()
        .map(|(i, a)| {
            (
                a["tick"].as_u64().unwrap_or(0),
                !before_tick.contains(&i),
                a,
            )
        })
        .collect();
    keyed.sort_by_key(|(t, after, _)| (*t, *after));
    keyed.into_iter().map(|(_, _, a)| a).collect()
}

pub fn parse_actions(text: &str) -> Result<Vec<Value>, String> {
    parse_timeline(text)
}

pub fn actions_text(actions: &[Value]) -> String {
    let mut s = String::new();
    for a in actions {
        s.push_str(&a.to_string());
        s.push('\n');
    }
    s
}

// ─────────────────────────────────────────────────────────────────────────────
// State steps
// ─────────────────────────────────────────────────────────────────────────────

/// One semantic step: the frame the state changed on and the state.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub tick: u64,
    pub state: BTreeMap<String, Value>,
}

/// The changes of the semantic state, without repeats. Rows before the game
/// (`map_id` 0 or absent — the title, the hero's creation) are left out: the
/// port has none. `rand_draws` is the count of random draws: a field of the
/// port's rows, counted from the `rand_call` events in the original's.
pub fn semantic_steps(rows: &[Value], keys: &[String]) -> Vec<Step> {
    let mut steps: Vec<Step> = Vec::new();
    let mut draws = 0u64;
    for row in rows {
        draws = match row.get("rand_draws").and_then(Value::as_u64) {
            Some(d) => d,
            None => {
                draws
                    + events_of(row)
                        .filter(|e| e.get("kind").and_then(Value::as_str) == Some("rand_call"))
                        .count() as u64
            }
        };
        if !map_started(row) {
            continue;
        }
        let state: BTreeMap<String, Value> = keys
            .iter()
            .map(|k| {
                let v = if k == "rand_draws" {
                    json!(draws)
                } else {
                    pick(row, k)
                };
                (k.clone(), v)
            })
            .collect();
        if steps.last().map(|s| &s.state) != Some(&state) {
            steps.push(Step {
                tick: tick_of(row),
                state,
            });
        }
    }
    steps
}

/// The random draws of a whole timeline (see [`semantic_steps`]).
pub fn total_draws(rows: &[Value]) -> u64 {
    let mut draws = 0u64;
    for row in rows {
        draws = match row.get("rand_draws").and_then(Value::as_u64) {
            Some(d) => d,
            None => {
                draws
                    + events_of(row)
                        .filter(|e| e.get("kind").and_then(Value::as_str) == Some("rand_call"))
                        .count() as u64
            }
        };
    }
    draws
}

/// The first frame of the original with a random draw.
pub fn first_draw(rows: &[Value]) -> Option<u64> {
    rows.iter()
        .find(|r| {
            r.get("rand_draws")
                .and_then(Value::as_u64)
                .is_some_and(|d| d > 0)
                || events_of(r).any(|e| e.get("kind").and_then(Value::as_str) == Some("rand_call"))
        })
        .map(tick_of)
}

/// A field that differs: its value at the original and at the port.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldDiff {
    pub field: String,
    pub original: Value,
    pub port: Value,
}

/// How two sequences compare.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum StepVerdict {
    /// Every step of both, in order.
    Match { steps: usize },
    /// Step `index` differs. `original_tick` / `port_tick`: the frames of the
    /// step on each side (absent: that side has no such step). `fields`: what
    /// differs — at both sides, or, when one side has no step, the change
    /// the other side made (`original` before, `port` after — or the
    /// reverse; see `missing_at`).
    Diverged {
        index: usize,
        original_tick: Option<u64>,
        port_tick: Option<u64>,
        /// "port" or "original": the side that has no step `index`.
        missing_at: Option<String>,
        fields: Vec<FieldDiff>,
    },
}

/// Compares the semantic steps of the original and of the port.
pub fn compare_steps(orig: &[Step], port: &[Step]) -> StepVerdict {
    for i in 0..orig.len().max(port.len()) {
        match (orig.get(i), port.get(i)) {
            (Some(a), Some(b)) if a.state == b.state => {}
            (Some(a), Some(b)) => {
                let fields = a
                    .state
                    .iter()
                    .filter(|(k, v)| b.state.get(*k) != Some(*v))
                    .map(|(k, v)| FieldDiff {
                        field: k.clone(),
                        original: v.clone(),
                        port: b.state.get(k).cloned().unwrap_or(Value::Null),
                    })
                    .collect();
                return StepVerdict::Diverged {
                    index: i,
                    original_tick: Some(a.tick),
                    port_tick: Some(b.tick),
                    missing_at: None,
                    fields,
                };
            }
            (one, other) => {
                let (side, seq, missing) = match (one, other) {
                    (Some(_), None) => (one.unwrap(), orig, "port"),
                    _ => (other.unwrap(), port, "original"),
                };
                let prev = if i > 0 { Some(&seq[i - 1].state) } else { None };
                // The change the side with the step made: before → after.
                let fields = side
                    .state
                    .iter()
                    .filter(|(k, v)| prev.and_then(|p| p.get(*k)) != Some(*v))
                    .map(|(k, v)| {
                        let before = prev.and_then(|p| p.get(k)).cloned().unwrap_or(Value::Null);
                        if missing == "port" {
                            // original: before → after; the port stayed at "before".
                            FieldDiff {
                                field: k.clone(),
                                original: v.clone(),
                                port: before,
                            }
                        } else {
                            FieldDiff {
                                field: k.clone(),
                                original: before,
                                port: v.clone(),
                            }
                        }
                    })
                    .collect();
                return StepVerdict::Diverged {
                    index: i,
                    original_tick: (missing == "port").then_some(side.tick),
                    port_tick: (missing == "original").then_some(side.tick),
                    missing_at: Some(missing.into()),
                    fields,
                };
            }
        }
    }
    StepVerdict::Match { steps: orig.len() }
}

// ─────────────────────────────────────────────────────────────────────────────
// Semantic events
// ─────────────────────────────────────────────────────────────────────────────

/// A semantic event: its frame and a token both sides write the same way
/// (`map 1`, `talk Jyn, barkeep`, `item +5`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SemEvent {
    pub tick: u64,
    pub event: String,
}

/// "Added Item #N (…)" of the original's journal.
fn added_item(text: &str) -> Option<i64> {
    let rest = text.strip_prefix("Added Item #")?;
    let n: String = rest.chars().take_while(char::is_ascii_digit).collect();
    n.parse().ok()
}

/// "Name(N)" of the port's world events (`ItemGained(5)`).
fn port_call(text: &str, name: &str) -> Option<i64> {
    text.strip_prefix(name)?
        .strip_prefix('(')?
        .strip_suffix(')')?
        .trim()
        .parse()
        .ok()
}

/// The semantic events of a timeline, the original's or the port's (told
/// apart by the event kinds: the original writes `trace` lines of its
/// journal, the port `port` lines):
///
/// * `map N` — the map changed (from the state: same rule on both sides);
/// * `talk NAME` — a talk opened (original: "Talk to NAME?"; port: "talk
///   NAME: Talking…"; a port's talk that did not open is `talk NAME —
///   failed: …`, and differs);
/// * `item +N` / `item -N` — an item came / went (original: "Added Item #N",
///   or its inventory `gear` — a script's gift, a purchase, a sale print
///   nothing; port: `ItemGained(N)` / `ItemLost(N)`).
pub fn semantic_events(rows: &[Value]) -> Vec<SemEvent> {
    let mut out = Vec::new();
    let mut map: Option<i64> = None;
    let mut gear = GearWatch::default();
    for row in rows {
        let tick = tick_of(row);
        gear.row(row, tick);
        if map_started(row) {
            let m = row.get("map_id").and_then(Value::as_i64);
            if m != map {
                out.push(SemEvent {
                    tick,
                    event: format!("map {}", m.unwrap_or(0)),
                });
                map = m;
            }
        }
        for ev in events_of(row) {
            let kind = ev.get("kind").and_then(Value::as_str).unwrap_or_default();
            let text = ev.get("text").and_then(Value::as_str).unwrap_or_default();
            let token = match kind {
                "trace" => talk_to(text)
                    .map(|n| format!("talk {n}"))
                    .or_else(|| added_item(text).map(|n| format!("item +{n}"))),
                "port" => {
                    if let Some(rest) = text.strip_prefix("talk ") {
                        rest.split_once(": ").map(|(name, how)| {
                            if how.starts_with("Talking") {
                                format!("talk {name}")
                            } else {
                                format!("talk {name} — failed: {how}")
                            }
                        })
                    } else {
                        port_call(text, "ItemGained")
                            .map(|n| format!("item +{n}"))
                            .or_else(|| port_call(text, "ItemLost").map(|n| format!("item -{n}")))
                    }
                }
                _ => None,
            };
            if let Some(event) = token {
                out.push(SemEvent { tick, event });
            }
        }
    }
    // the inventory's changes, but not those the journal already named
    for g in gear.events {
        let named = out
            .iter()
            .any(|e| e.event == g.event && e.tick.abs_diff(g.tick) <= GEAR_SETTLE * 20);
        if !named {
            out.push(g);
        }
    }
    out.sort_by_key(|e| e.tick);
    out
}

/// Frames an inventory has to stay as it is to count: while a map loads the
/// original's `gear` reads empty for a frame or two (EDGE: 10746..10748).
const GEAR_SETTLE: u64 = 3;

/// `item ±N` from the inventory (`gear`: `[{id, qty}]`) of the original's
/// rows: the item ids that came or went, once the new inventory has held for
/// [`GEAR_SETTLE`] frames.
#[derive(Default)]
struct GearWatch {
    stable: Option<Vec<i64>>,
    pending: Option<(u64, Vec<i64>)>,
    events: Vec<SemEvent>,
}

impl GearWatch {
    fn row(&mut self, row: &Value, tick: u64) {
        let Some(list) = row.get("gear").and_then(Value::as_array) else {
            return;
        };
        let mut ids: Vec<i64> = list
            .iter()
            .filter_map(|g| g.get("id").and_then(Value::as_i64))
            .collect();
        ids.sort_unstable();
        let Some(stable) = &self.stable else {
            self.stable = Some(ids);
            return;
        };
        if *stable == ids {
            self.pending = None;
            return;
        }
        match &self.pending {
            Some((since, p)) if *p == ids => {
                if tick - since >= GEAR_SETTLE {
                    let since = *since;
                    self.changed(since, ids);
                }
            }
            _ => self.pending = Some((tick, ids)),
        }
    }

    fn changed(&mut self, tick: u64, ids: Vec<i64>) {
        let old = self.stable.take().unwrap_or_default();
        let mut gone = old.clone();
        for id in &ids {
            if let Some(i) = gone.iter().position(|g| g == id) {
                gone.remove(i);
            } else {
                self.events.push(SemEvent {
                    tick,
                    event: format!("item +{id}"),
                });
            }
        }
        for id in gone {
            self.events.push(SemEvent {
                tick,
                event: format!("item -{id}"),
            });
        }
        self.stable = Some(ids);
        self.pending = None;
    }
}

/// How the event sequences compare.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum EventVerdict {
    Match {
        events: usize,
    },
    Diverged {
        index: usize,
        original: Option<SemEvent>,
        port: Option<SemEvent>,
    },
}

pub fn compare_events(orig: &[SemEvent], port: &[SemEvent]) -> EventVerdict {
    for i in 0..orig.len().max(port.len()) {
        let (a, b) = (orig.get(i), port.get(i));
        if a.map(|e| &e.event) != b.map(|e| &e.event) {
            return EventVerdict::Diverged {
                index: i,
                original: a.cloned(),
                port: b.cloned(),
            };
        }
    }
    EventVerdict::Match { events: orig.len() }
}

/// The last `n` lines of the original's journal on or before frame `tick`
/// (noise left out), as "frame text"; a line repeated in a row is one entry,
/// "first frame text (×N, to last frame)".
pub fn journal_before(rows: &[Value], tick: u64, n: usize) -> Vec<String> {
    let mut groups: Vec<(u64, u64, String, usize)> = Vec::new();
    for row in rows {
        let t = tick_of(row);
        if t > tick {
            break;
        }
        for ev in events_of(row) {
            let Some(text) = trace_text(ev) else { continue };
            if JOURNAL_NOISE.iter().any(|p| text.starts_with(p)) {
                continue;
            }
            match groups.last_mut() {
                Some(g) if g.2 == text => {
                    g.1 = t;
                    g.3 += 1;
                }
                _ => groups.push((t, t, text.to_string(), 1)),
            }
        }
    }
    let skip = groups.len().saturating_sub(n);
    groups[skip..]
        .iter()
        .map(|(first, last, text, count)| {
            if *count == 1 {
                format!("{first} {text}")
            } else {
                format!("{first} {text} (×{count}, to {last})")
            }
        })
        .collect()
}

/// The keys to compare: `keys`, and each of [`LATER_KEYS`] that both
/// timelines have in some row.
pub fn effective_keys(keys: &str, orig: &[Value], port: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = keys
        .split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_string)
        .collect();
    for k in LATER_KEYS {
        let has = |rows: &[Value]| rows.iter().any(|r| !pick(r, k).is_null());
        if !out.iter().any(|x| x == k) && has(orig) && has(port) {
            out.push(k.to_string());
        }
    }
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// One etalon
// ─────────────────────────────────────────────────────────────────────────────

/// An etalon: a recorded run of the original (`NAME.json`) with its timeline
/// (`NAME.timeline.jsonl`) next to it.
#[derive(Clone, Debug, PartialEq)]
pub struct Etalon {
    pub name: String,
    pub playthrough: PathBuf,
    pub timeline: PathBuf,
}

/// The etalons of a folder, by name.
pub fn find_etalons(dir: &Path) -> Result<Vec<Etalon>, String> {
    let mut out = Vec::new();
    let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(file) = p.file_name().and_then(|f| f.to_str()) else {
            continue;
        };
        let Some(name) = file.strip_suffix(".json") else {
            continue;
        };
        if name.contains('.') {
            continue; // NAME.hashes.json and the like
        }
        let timeline = dir.join(format!("{name}.timeline.jsonl"));
        if !timeline.is_file() {
            continue;
        }
        let head = std::fs::read_to_string(&p).unwrap_or_default();
        if !head.contains(&format!("\"{FORMAT}\"")) {
            continue;
        }
        out.push(Etalon {
            name: name.to_string(),
            playthrough: p,
            timeline,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// The frames of the original against the port's.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct FramesResult {
    /// "match", "diverged", or "no_verdict" (why: `note`).
    pub verdict: String,
    pub frames: usize,
    pub tick: Option<usize>,
    pub original: Option<String>,
    pub port: Option<String>,
    pub pictures: Option<String>,
    pub note: Option<String>,
}

/// What `edge-check` found for one etalon.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct EtalonResult {
    pub name: String,
    /// "match", "diverged", "no_verdict".
    pub verdict: String,
    pub error: Option<String>,
    pub ticks: usize,
    pub actions: usize,
    pub unmapped_taps: usize,
    /// "cache" or "extracted".
    pub actions_source: String,
    pub keys: Vec<String>,
    pub original_steps: usize,
    pub port_steps: usize,
    pub matched_steps: usize,
    /// The original's frame of the last step that matched.
    pub matched_until_tick: Option<u64>,
    pub state: Option<StepVerdict>,
    pub events: Option<EventVerdict>,
    pub original_events: Vec<SemEvent>,
    pub port_events: Vec<SemEvent>,
    pub frames: Option<FramesResult>,
    pub original_draws: u64,
    pub port_draws: u64,
    pub original_first_draw: Option<u64>,
    /// The original's journal before the first divergence (state or events).
    pub journal_before: Vec<String>,
    /// The frame of the original the journal is cut at.
    pub journal_tick: Option<u64>,
}

/// Compares the original's timeline with the port's: the pure part of one
/// etalon (no files, no processes). `frames` is filled by the caller.
pub fn check_timelines(name: &str, orig: &[Value], port: &[Value], keys: &str) -> EtalonResult {
    let keys = effective_keys(keys, orig, port);
    let so = semantic_steps(orig, &keys);
    let sp = semantic_steps(port, &keys);
    let state = compare_steps(&so, &sp);
    let eo = semantic_events(orig);
    let ep = semantic_events(port);
    let events = compare_events(&eo, &ep);
    let matched = match &state {
        StepVerdict::Match { steps } => *steps,
        StepVerdict::Diverged { index, .. } => *index,
    };
    // Where to cut the journal: the earlier divergence of the original's.
    let mut cut: Option<u64> = None;
    if let StepVerdict::Diverged {
        index,
        original_tick,
        ..
    } = &state
    {
        cut = original_tick
            .or_else(|| so.get(*index).map(|s| s.tick))
            .or_else(|| {
                // The original has no such step: the end of its last one is the place.
                so.last().map(|s| s.tick)
            });
    }
    if let EventVerdict::Diverged {
        original: Some(e), ..
    } = &events
    {
        cut = Some(cut.map_or(e.tick, |c| c.min(e.tick)));
    }
    let diverged = !matches!(state, StepVerdict::Match { .. })
        || !matches!(events, EventVerdict::Match { .. });
    EtalonResult {
        name: name.to_string(),
        verdict: if diverged { "diverged" } else { "match" }.into(),
        keys,
        original_steps: so.len(),
        port_steps: sp.len(),
        matched_steps: matched,
        matched_until_tick: matched
            .checked_sub(1)
            .and_then(|i| so.get(i))
            .map(|s| s.tick),
        state: Some(state),
        events: Some(events),
        original_events: eo,
        port_events: ep,
        original_draws: total_draws(orig),
        port_draws: total_draws(port),
        original_first_draw: first_draw(orig),
        journal_before: cut.map(|t| journal_before(orig, t, 5)).unwrap_or_default(),
        journal_tick: cut,
        ..Default::default()
    }
}

/// The frames of the original against the port's hashes.
pub fn check_frames(orig: &[String], port: &[String]) -> FramesResult {
    if orig.is_empty() {
        return FramesResult {
            verdict: "no_verdict".into(),
            note: Some("the etalon has no frame hashes".into()),
            ..Default::default()
        };
    }
    // ticks the port does not draw (before its `first_tick`) are left out
    let first = port
        .iter()
        .position(|h| !h.is_empty())
        .unwrap_or(0)
        .min(orig.len());
    match compare_frames(&orig[first..], port.get(first..).unwrap_or(&[])) {
        Outcome::Match { frames } => FramesResult {
            verdict: "match".into(),
            frames,
            note: (first > 0).then(|| format!("from tick {first} (the port draws from there)")),
            ..Default::default()
        },
        Outcome::Diverged {
            tick,
            expected,
            got,
        } => FramesResult {
            verdict: "diverged".into(),
            frames: orig.len(),
            tick: Some(first + tick),
            original: Some(expected),
            port: (!got.is_empty()).then_some(got),
            note: None,
            pictures: None,
        },
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Report
// ─────────────────────────────────────────────────────────────────────────────

fn val(v: &Value) -> String {
    match v {
        Value::String(s) => format!("\"{s}\""),
        other => other.to_string(),
    }
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

/// "what" of the first divergence, in words.
pub fn divergence_text(r: &EtalonResult) -> String {
    if let Some(e) = &r.error {
        return format!("no verdict: {e}");
    }
    let mut parts = Vec::new();
    if let Some(StepVerdict::Diverged {
        index,
        original_tick,
        port_tick,
        missing_at,
        fields,
    }) = &r.state
    {
        let at = match (original_tick, port_tick) {
            (Some(a), Some(b)) => format!("original frame {a}, port frame {b}"),
            (Some(a), None) => format!("original frame {a}"),
            (None, Some(b)) => format!("port frame {b}"),
            (None, None) => String::new(),
        };
        let what: Vec<String> = match missing_at.as_deref() {
            Some("port") => fields
                .iter()
                .map(|f| format!("{} {} -> {}", f.field, val(&f.port), val(&f.original)))
                .collect(),
            Some(_) => fields
                .iter()
                .map(|f| format!("{} {} -> {}", f.field, val(&f.original), val(&f.port)))
                .collect(),
            None => fields
                .iter()
                .map(|f| {
                    format!(
                        "{}: original {}, port {}",
                        f.field,
                        val(&f.original),
                        val(&f.port)
                    )
                })
                .collect(),
        };
        let head = match missing_at.as_deref() {
            Some("port") => "the port has no such step; the original changed",
            Some(_) => "the original has no such step; the port changed",
            None => "differs",
        };
        parts.push(format!(
            "state step {index} ({at}): {head} {}",
            what.join(", ")
        ));
    }
    if let Some(EventVerdict::Diverged {
        index,
        original,
        port,
    }) = &r.events
    {
        let side = |e: &Option<SemEvent>| match e {
            Some(e) => format!("`{}` (frame {})", e.event, e.tick),
            None => "none".to_string(),
        };
        parts.push(format!(
            "event {index}: original {}, port {}",
            side(original),
            side(port)
        ));
    }
    if let Some(f) = &r.frames {
        match f.verdict.as_str() {
            "diverged" => parts.push(format!(
                "frame {}: original {} port {}",
                f.tick.unwrap_or(0),
                f.original.as_deref().map_or("-", |h| &h[..h.len().min(12)]),
                f.port
                    .as_deref()
                    .map_or("(run ended)", |h| &h[..h.len().min(12)])
            )),
            "no_verdict" => parts.push(format!(
                "frames: no verdict ({})",
                f.note.as_deref().unwrap_or("")
            )),
            _ => {}
        }
    }
    if parts.is_empty() {
        "—".into()
    } else {
        parts.join("; ")
    }
}

/// The report in Markdown.
pub fn markdown(results: &[EtalonResult], header: &str) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "# edge-check\n\n{header}\n");
    let _ = writeln!(
        s,
        "| etalon | ticks | steps (orig/port) | matched until | first divergence | original's journal before it | random draws (orig/port) | verdict |"
    );
    let _ = writeln!(s, "|---|---|---|---|---|---|---|---|");
    for r in results {
        let until = match &r.state {
            Some(StepVerdict::Match { steps }) => format!("all {steps} steps"),
            Some(StepVerdict::Diverged { index, .. }) => match r.matched_until_tick {
                Some(t) => format!("step {index} of {} (original frame {t})", r.original_steps),
                None => format!("step {index} of {}", r.original_steps),
            },
            None => "—".into(),
        };
        let journal = if r.journal_before.is_empty() {
            "—".to_string()
        } else {
            r.journal_before.join("<br>")
        };
        let draws = match r.original_first_draw {
            Some(t) => format!(
                "{}/{} (original's first at frame {t})",
                r.original_draws, r.port_draws
            ),
            None => format!("{}/{}", r.original_draws, r.port_draws),
        };
        let _ = writeln!(
            s,
            "| {} | {} | {}/{} | {} | {} | {} | {} | **{}** |",
            cell(&r.name),
            r.ticks,
            r.original_steps,
            r.port_steps,
            cell(&until),
            cell(&divergence_text(r)),
            cell(&journal),
            draws,
            r.verdict
        );
    }
    for r in results {
        let _ = writeln!(s, "\n## {}\n", r.name);
        if let Some(e) = &r.error {
            let _ = writeln!(s, "No verdict: {e}");
            continue;
        }
        let _ = writeln!(
            s,
            "Actions: {} ({} taps with no meaning, skipped by the port; {}). Keys: `{}`.\n",
            r.actions,
            r.unmapped_taps,
            r.actions_source,
            r.keys.join(",")
        );
        let ev = |list: &[SemEvent]| {
            if list.is_empty() {
                "—".to_string()
            } else {
                list.iter()
                    .map(|e| format!("{} `{}`", e.tick, e.event))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        };
        let _ = writeln!(s, "- events of the original: {}", ev(&r.original_events));
        let _ = writeln!(s, "- events of the port: {}", ev(&r.port_events));
        if let Some(f) = &r.frames {
            let _ = writeln!(
                s,
                "- frames: {}{}{}",
                f.verdict,
                f.pictures
                    .as_deref()
                    .map(|p| format!(" — {p}"))
                    .unwrap_or_default(),
                f.note
                    .as_deref()
                    .map(|n| format!(" ({n})"))
                    .unwrap_or_default()
            );
        }
    }
    s
}

/// 0 — every etalon matched; 3 — one diverged; 1 — none diverged but one
/// had no verdict (or there were no etalons).
pub fn exit_code(results: &[EtalonResult]) -> i32 {
    if results.iter().any(|r| r.verdict == "diverged") {
        3
    } else if results.is_empty() || results.iter().any(|r| r.verdict != "match") {
        1
    } else {
        0
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Command line
// ─────────────────────────────────────────────────────────────────────────────

pub const USAGE: &str = "\
usage: <robot> edge-check [--etalons DIR] [--port-bin PATH] [--frames] [-o OUT]
           [--keys K1,K2,…] [--orig-frames DIR] [--fresh] [--window N]";

struct Opts {
    etalons: PathBuf,
    port_bin: String,
    frames: bool,
    out: PathBuf,
    keys: String,
    orig_frames: Option<PathBuf>,
    fresh: bool,
    window: u64,
}

fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        etalons: PathBuf::from("emulator/playthrough"),
        port_bin: "edge-replay".into(),
        frames: false,
        out: PathBuf::from("edge-check"),
        keys: DEFAULT_KEYS.into(),
        orig_frames: None,
        fresh: false,
        window: 60,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (k, inline) = match a.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or(format!("{k}: needs a value"))
        };
        match k {
            "--etalons" => o.etalons = PathBuf::from(value()?),
            "--port-bin" => o.port_bin = value()?,
            "-o" | "--out" => o.out = PathBuf::from(value()?),
            "--keys" => o.keys = value()?,
            "--orig-frames" => o.orig_frames = Some(PathBuf::from(value()?)),
            "--window" => o.window = value()?.parse().map_err(|_| "--window: a number")?,
            "--frames" => o.frames = true,
            "--fresh" => o.fresh = true,
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(o)
}

/// `<robot> edge-check …`: returns the exit code (0 — every etalon matched;
/// 1 — no verdict; 2 — bad arguments; 3 — a divergence).
pub fn main(args: &[String]) -> i32 {
    let o = match parse_opts(args) {
        Ok(o) => o,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("edge-check: {e}");
            }
            eprintln!("{USAGE}");
            return 2;
        }
    };
    match run(&o) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("edge-check: {e}");
            1
        }
    }
}

fn mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// The port's `--help` names `--original`: it can draw the original's screen
/// and write frame hashes (`--hashes-out`, `--frames-dir`).
fn port_has_original(bin: &str) -> bool {
    Command::new(bin)
        .arg("--help")
        .stdin(Stdio::null())
        .output()
        .map(|o| {
            let t = format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            t.contains("--original")
        })
        .unwrap_or(false)
}

/// Frame `tick` in a frames folder: cp-uarm's `frame_NNNNNNN.png` (seven
/// digits), else four.
fn palm_frame(dir: &Path, tick: usize) -> Option<PathBuf> {
    [
        format!("frame_{tick:07}.png"),
        format!("frame_{tick:04}.png"),
    ]
    .into_iter()
    .map(|f| dir.join(f))
    .find(|p| p.is_file())
}

/// The newest frame file at or before `tick` (a folder keeps only the frames
/// that changed).
fn palm_frame_at(dir: &Path, tick: usize) -> Option<PathBuf> {
    (0..=tick).rev().find_map(|t| palm_frame(dir, t))
}

fn run(o: &Opts) -> Result<i32, String> {
    let etalons = find_etalons(&o.etalons)?;
    if etalons.is_empty() {
        return Err(format!(
            "{}: no etalons (NAME.json of format {FORMAT} with NAME.timeline.jsonl)",
            o.etalons.display()
        ));
    }
    std::fs::create_dir_all(&o.out).map_err(|e| format!("{}: {e}", o.out.display()))?;
    let with_original = o.frames && port_has_original(&o.port_bin);
    let mut results = Vec::new();
    for et in &etalons {
        let r = check_one(o, et, with_original).unwrap_or_else(|e| EtalonResult {
            name: et.name.clone(),
            verdict: "no_verdict".into(),
            error: Some(e),
            ..Default::default()
        });
        println!("{}: {} — {}", r.name, r.verdict, divergence_text(&r));
        results.push(r);
    }
    let header = format!(
        "Etalons: `{}`; port: `{}`; frames: {}.",
        o.etalons.display(),
        o.port_bin,
        if !o.frames {
            "not compared (no --frames)"
        } else if with_original {
            "compared"
        } else {
            "asked, but the port has no --original"
        }
    );
    let md = markdown(&results, &header);
    let code = exit_code(&results);
    let report = json!({
        "format": "brighella-edge-check",
        "version": 1,
        "etalons": o.etalons.display().to_string(),
        "port_bin": o.port_bin,
        "frames": o.frames,
        "exit_code": code,
        "results": results,
    });
    let md_path = o.out.join("report.md");
    let json_path = o.out.join("report.json");
    std::fs::write(&md_path, &md).map_err(|e| format!("{}: {e}", md_path.display()))?;
    std::fs::write(
        &json_path,
        serde_json::to_string_pretty(&report).unwrap_or_default() + "\n",
    )
    .map_err(|e| format!("{}: {e}", json_path.display()))?;
    println!("report: {} , {}", md_path.display(), json_path.display());
    Ok(code)
}

fn check_one(o: &Opts, et: &Etalon, with_original: bool) -> Result<EtalonResult, String> {
    let dir = o.out.join(&et.name);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let play = read_playthrough(&et.playthrough)?;
    let orig = read_timeline(&et.timeline)?;

    // 1. The semantic actions: cached while newer than the etalon.
    let actions_path = dir.join("actions.jsonl");
    let fresh_enough = !o.fresh
        && match (
            mtime(&actions_path),
            mtime(&et.timeline),
            mtime(&et.playthrough),
        ) {
            (Some(a), Some(t), Some(p)) => a >= t && a >= p,
            _ => false,
        };
    let (actions, source) = if fresh_enough {
        let text = std::fs::read_to_string(&actions_path)
            .map_err(|e| format!("{}: {e}", actions_path.display()))?;
        (parse_actions(&text)?, "cache")
    } else {
        let a = extract_semantics(&orig, Some(&play), o.window);
        std::fs::write(&actions_path, actions_text(&a))
            .map_err(|e| format!("{}: {e}", actions_path.display()))?;
        (a, "extracted")
    };

    // 2. The port's replay.
    let port_tl = dir.join("port.timeline.jsonl");
    let hashes = dir.join("port.hashes.json");
    let port_frames = dir.join("port.frames");
    let log = dir.join("port.log");
    let _ = std::fs::remove_file(&port_tl);
    let _ = std::fs::remove_file(&hashes);
    let mut cmd = Command::new(&o.port_bin);
    cmd.arg(&actions_path)
        .arg("--ticks")
        .arg(play.ticks.to_string())
        .arg("-o")
        .arg(&port_tl);
    let logf = std::fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
    let run = |cmd: &mut Command, logf: &std::fs::File| -> Result<(), String> {
        let status = cmd
            .stdin(Stdio::null())
            .stdout(logf.try_clone().map_err(|e| e.to_string())?)
            .stderr(logf.try_clone().map_err(|e| e.to_string())?)
            .status()
            .map_err(|e| format!("{}: {e}", o.port_bin))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!(
                "the port's replay failed ({status}); see {}",
                log.display()
            ))
        }
    };
    run(&mut cmd, &logf)?;
    if with_original {
        // The original's screen is a run of its own: the same pen input by
        // frame as the emulator's, from the etalon's playthrough
        // (`PORT --original PLAY.json`), not from the semantic actions.
        let mut cmd = Command::new(&o.port_bin);
        cmd.arg("--original")
            .arg(&et.playthrough)
            .arg("--ticks")
            .arg(play.ticks.to_string())
            .arg("--hashes-out")
            .arg(&hashes)
            .arg("--frames-dir")
            .arg(&port_frames);
        run(&mut cmd, &logf)?;
    }
    let port = read_timeline(&port_tl)?;

    // 3. Meaning: state and events.
    let mut r = check_timelines(&et.name, &orig, &port, &o.keys);
    r.ticks = play.ticks;
    r.actions = actions.len();
    r.unmapped_taps = actions
        .iter()
        .filter(|a| a["act"] == "unmapped_tap")
        .count();
    r.actions_source = source.into();

    // 4. Frames.
    if o.frames {
        let mut f = if !with_original {
            FramesResult {
                verdict: "no_verdict".into(),
                note: Some(format!(
                    "{} has no --original (frame hashes of the original's screen)",
                    o.port_bin
                )),
                ..Default::default()
            }
        } else {
            match read_playthrough(&hashes) {
                Ok(h) => check_frames(&play.frames, &h.frames),
                Err(e) => FramesResult {
                    verdict: "no_verdict".into(),
                    note: Some(format!("no port hashes: {e}")),
                    ..Default::default()
                },
            }
        };
        if let (Some(tick), "diverged") = (f.tick, f.verdict.as_str()) {
            let orig_dir = o
                .orig_frames
                .as_ref()
                .map(|d| d.join(&et.name))
                .filter(|d| d.is_dir())
                .or_else(|| o.orig_frames.clone())
                .unwrap_or_else(|| o.etalons.join(format!("{}.frames", et.name)));
            match (
                palm_frame_at(&orig_dir, tick),
                palm_frame_at(&port_frames, tick),
            ) {
                (Some(a), Some(b)) => {
                    match pair_pictures(tick, &a, &b, &dir.join("diverged"), ("original", "port")) {
                        Ok(line) => f.pictures = Some(line),
                        Err(e) => f.note = Some(format!("no pictures: {e}")),
                    }
                }
                (a, _) => {
                    f.note = Some(if a.is_none() {
                        format!(
                            "no PNG of the original in {} (replay the etalon with --frames-dir)",
                            orig_dir.display()
                        )
                    } else {
                        format!("no PNG of the port in {}", port_frames.display())
                    })
                }
            }
        }
        if f.verdict == "diverged" {
            r.verdict = "diverged".into();
        } else if f.verdict == "no_verdict" && r.verdict == "match" {
            r.verdict = "no_verdict".into();
        }
        r.frames = Some(f);
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes an executable script (a stand-in port) without this process
    /// ever holding it open for writing. A test that writes a script itself
    /// and runs it races the other tests: one that forks while the script is
    /// open gives its child a copy of the descriptor until the child's exec,
    /// and running the script meanwhile fails with ETXTBSY ("Text file busy")
    /// — the port's `--help` reads as "no --original", its replay as broken.
    /// The text goes to a side file; `install`, a child of its own, writes
    /// the script and closes it before it exits.
    fn write_script(path: &Path, text: &str) {
        let side = path.with_extension("txt");
        std::fs::write(&side, text).unwrap();
        let ok = Command::new("install")
            .args(["-m", "755"])
            .arg(&side)
            .arg(path)
            .status()
            .unwrap()
            .success();
        assert!(ok, "install {}", path.display());
    }

    fn rows(text: &str) -> Vec<Value> {
        parse_timeline(text).unwrap()
    }

    fn hero(x: i64, y: i64, gold: i64) -> String {
        format!(
            r#""hero": {{"tile_x": {x}, "tile_y": {y}, "hp": 10, "max_hp": 10, "mana": 20, "max_mana": 20, "gold": {gold}, "xp": 0, "level": 1, "combat_class": 2, "str": 9, "int": 9, "wis": 9, "dex": 9, "vit": 9, "cha": 9, "name": "Zodiax"}}"#
        )
    }

    /// An original: title rows, the game at 100, a walk at 200, a talk at 300
    /// with a purchase at 400; random draws from 150.
    fn original() -> Vec<Value> {
        rows(&format!(
            r#"{{"tick": 5, "events": [{{"kind": "host", "args": ["selector=0x0101"]}}]}}
{{"tick": 50, "map_id": 0, {h0}}}
{{"tick": 100, "map_id": 1, {h1}, "events": [{{"kind": "trace", "text": "LoadMap..."}}, {{"kind": "watch", "name": "map", "change": "0 -> 1"}}]}}
{{"tick": 150, "map_id": 1, {h1}, "events": [{{"kind": "rand_call", "caller": "code3+0x305e"}}, {{"kind": "trace", "text": "NVFS: free = 1"}}]}}
{{"tick": 190, "map_id": 1, {h1}, "events": [{{"kind": "trace", "text": "Go Toward Target. 10 9 (whoX/Y 10 10)"}}]}}
{{"tick": 200, "map_id": 1, {h2}, "events": [{{"kind": "rand_call"}}]}}
{{"tick": 300, "map_id": 1, {h2}, "events": [{{"kind": "trace", "text": "Clicked on Jyn, barkeep (4)"}}, {{"kind": "trace", "text": "Talk to Jyn, barkeep?"}}, {{"kind": "trace", "text": "...Load Speech"}}]}}
{{"tick": 360, "map_id": 1, {h2}, "events": [{{"kind": "trace", "text": "...Load Speech"}}]}}
{{"tick": 400, "map_id": 1, {h3}, "events": [{{"kind": "trace", "text": "...Load Speech"}}]}}
"#,
            h0 = hero(65, 85, 11890),
            h1 = hero(10, 10, 50),
            h2 = hero(10, 9, 50),
            h3 = hero(10, 9, 49),
        ))
    }

    /// A port that walks and talks but never buys (one answer only).
    fn port_no_buy() -> Vec<Value> {
        rows(&format!(
            r#"{{"tick": 100, "map_id": 1, {h1}, "rand_draws": 0, "events": [{{"kind": "port", "text": "new_game"}}]}}
{{"tick": 191, "map_id": 1, {h1}, "rand_draws": 0, "events": [{{"kind": "port", "text": "go_toward 10 9"}}]}}
{{"tick": 210, "map_id": 1, {h2}, "rand_draws": 0}}
{{"tick": 300, "map_id": 1, {h2}, "rand_draws": 0, "events": [{{"kind": "port", "text": "talk Jyn, barkeep: Talking"}}, {{"kind": "port", "text": "page 4: I am Jyn"}}]}}
"#,
            h1 = hero(10, 10, 50),
            h2 = hero(10, 9, 50),
        ))
    }

    fn play() -> PalmPlaythrough {
        parse_playthrough(
            r#"{"format": "palm-playthrough", "version": 1, "device": "PalmTungstenE2",
                "screen": {"width": 320, "height": 320}, "ticks": 500, "meta": {"scenario": "x.script"},
                "events": [
                  {"tick": 20, "cmd": ["pen", "17", "350"]}, {"tick": 24, "cmd": ["pen", "up"]},
                  {"tick": 30, "cmd": ["install", "original/Edge.prc"], "sha256": "ab"},
                  {"tick": 120, "cmd": ["pen", "287", "282"]}, {"tick": 124, "cmd": ["pen", "up"]},
                  {"tick": 185, "cmd": ["pen", "160", "100"]}, {"tick": 189, "cmd": ["pen", "up"]},
                  {"tick": 295, "cmd": ["pen", "197", "150"]}, {"tick": 299, "cmd": ["pen", "up"]},
                  {"tick": 340, "cmd": ["pen", "160", "278"]}, {"tick": 344, "cmd": ["pen", "up"]},
                  {"tick": 390, "cmd": ["pen", "160", "256"]}, {"tick": 394, "cmd": ["pen", "up"]},
                  {"tick": 460, "cmd": ["pen", "160", "100"]}, {"tick": 464, "cmd": ["pen", "up"]}
                ],
                "frames": [{"tick": 0, "sha256": "a"}, {"tick": 3, "sha256": "b"}]}"#,
        )
        .unwrap()
    }

    #[test]
    fn reads_a_palm_playthrough_and_its_frames() {
        let p = play();
        assert_eq!(p.device, "PalmTungstenE2");
        assert_eq!(p.screen, (320, 320));
        assert_eq!(p.events.len(), 15);
        assert_eq!(p.events[2].cmd, vec!["install", "original/Edge.prc"]);
        assert_eq!(p.events[0].pen_down(), Some((17, 350)));
        assert_eq!(p.events[1].pen_down(), None);
        assert_eq!(p.frames.len(), 500);
        assert_eq!((p.frames[2].as_str(), p.frames[3].as_str()), ("a", "b"));
        assert_eq!(p.meta["scenario"], "x.script");
    }

    #[test]
    fn reads_a_hashes_file_and_refuses_others() {
        let h = parse_playthrough(
            r#"{"format": "palm-playthrough-hashes", "version": 1, "ticks": 4,
                "frames": [{"tick": 0, "sha256": "a"}, {"tick": 2, "sha256": "c"}]}"#,
        )
        .unwrap();
        assert_eq!(h.frames, vec!["a", "a", "c", "c"]);
        assert!(h.events.is_empty());
        assert!(parse_playthrough(r#"{"format": "midp-playthrough", "version": 1}"#).is_err());
        let e = parse_playthrough(r#"{"format": "palm-playthrough", "version": 2}"#).unwrap_err();
        assert!(e.contains("newer"), "{e}");
    }

    #[test]
    fn timeline_rows_need_a_tick() {
        assert!(parse_timeline("{\"tick\": 1}\n\n{\"tick\": 2}\n").is_ok());
        assert!(parse_timeline("{\"map_id\": 1}").is_err());
    }

    #[test]
    fn extracts_the_semantic_actions_like_the_python_tool() {
        let a = extract_semantics(&original(), Some(&play()), 60);
        let acts: Vec<(u64, &str)> = a
            .iter()
            .map(|x| (x["tick"].as_u64().unwrap(), x["act"].as_str().unwrap()))
            .collect();
        assert_eq!(
            acts,
            vec![
                (100, "new_game"),
                (120, "unmapped_tap"),
                (190, "go_toward"),
                (300, "talk"),
                (340, "choose"),
                (390, "choose"),
                (460, "unmapped_tap"),
            ]
        );
        assert_eq!(a[0]["stats"], json!([6, 6, 6, 6, 6, 6]));
        assert_eq!(a[0]["class_id"], 2);
        assert_eq!(a[0]["name"], "Zodiax");
        assert_eq!(
            (a[2]["x"].clone(), a[2]["y"].clone()),
            (json!(10), json!(9))
        );
        assert_eq!(a[3]["name"], "Jyn, barkeep");
        assert_eq!(a[4]["index"], 1);
        assert_eq!(a[5]["index"], 0);
    }

    #[test]
    fn game_ticks_are_actions_in_order_and_do_not_mean_a_tap() {
        let rows = rows(&format!(
            "{}\n{}\n{}\n{}\n",
            r#"{"tick": 100, "map_id": 1, "hero": {"name": "Z", "combat_class": 2}}"#,
            r#"{"tick": 130, "map_id": 1, "events": [{"kind": "game_tick", "n": 1}]}"#,
            r#"{"tick": 131, "map_id": 1, "events": [{"kind": "npc_tick", "n": 7}]}"#,
            r#"{"tick": 200, "map_id": 1, "events": [{"kind": "game_tick", "n": 2}, {"kind": "trace", "text": "Go Toward Target. 10 9"}, {"kind": "game_tick", "n": 3}]}"#,
        ));
        let mut p = play();
        p.events.retain(|e| e.tick == 120);
        let a = extract_semantics(&rows, Some(&p), 60);
        let acts: Vec<(u64, &str)> = a
            .iter()
            .map(|x| (x["tick"].as_u64().unwrap(), x["act"].as_str().unwrap()))
            .collect();
        assert_eq!(
            acts,
            vec![
                (100, "new_game"),
                (120, "unmapped_tap"),
                (130, "game_tick"),
                (200, "game_tick"),
                (200, "go_toward"),
                (200, "game_tick"),
            ]
        );
        assert_eq!(a[5]["n"], 3);
        // the NPC half ran in tick 1 (its marker spilled into the next
        // frame's row), not in tick 3 (a talk)
        assert_eq!(a[2]["world"], true);
        assert_eq!(a[5]["world"], false);
        // the trace came inside tick 2 (after its marker), not from a tap
        assert_eq!(a[4]["in_tick"], true);
    }

    #[test]
    fn go_toward_reads_a_tile_past_the_edge() {
        assert_eq!(
            go_toward("Go Toward Target. -1 11 (whoX/Y 2 14)"),
            Some((-1, 11))
        );
        assert_eq!(go_toward("Go Toward Target. 3 -1"), Some((3, -1)));
        assert_eq!(go_toward("Go Toward Target. 10 9x"), Some((10, 9)));
        assert_eq!(go_toward("Go Toward Target. - 9"), None);
    }

    /// A talk is open: its ticks have no NPC half, so the last marker is a
    /// `game_tick` even frames later. The tap that closes the talk and walks
    /// (EDGE autoplay etalons, 7969..7973) prints «Go Toward» before the next
    /// tick marker — a tap; the hero's step right after that marker — in the
    /// tick.
    #[test]
    fn a_go_toward_frames_after_a_talk_tick_is_a_tap() {
        let rows = rows(&format!(
            "{}\n{}\n{}\n",
            r#"{"tick": 100, "map_id": 1, "hero": {"name": "Z", "combat_class": 2}}"#,
            r#"{"tick": 7969, "map_id": 1, "events": [{"kind": "game_tick", "n": 1976}]}"#,
            r#"{"tick": 7972, "map_id": 1, "events": [{"kind": "trace", "text": "Go Toward Target. 14 10 (whoX/Y 12 12)"}, {"kind": "game_tick", "n": 1977}, {"kind": "trace", "text": "Go Toward Target. 14 10 (whoX/Y 12 12)"}]}"#,
        ));
        let a = extract_semantics(&rows, None, 60);
        let go: Vec<bool> = a
            .iter()
            .filter(|x| x["act"] == "go_toward")
            .map(|x| x["in_tick"].as_bool().unwrap())
            .collect();
        assert_eq!(go, vec![false, true]);
    }

    /// The arrow keys, a tap on the field with no path and a reload of the
    /// world's pictures (EDGE etalons town_walk and shop_sell).
    #[test]
    fn arrow_keys_field_taps_and_world_reloads_are_actions() {
        let rows = rows(&[
            r#"{"tick": 100, "map_id": 1, "hero": {"name": "Z", "combat_class": 2, "facing": 3, "tile_x": 10, "tile_y": 10}}"#,
            r#"{"tick": 150, "map_id": 1, "events": [{"kind": "game_tick", "n": 1}, {"kind": "trace", "text": "DoButton!"}]}"#,
            r#"{"tick": 200, "map_id": 1, "events": [{"kind": "game_tick", "n": 2}]}"#,
            r#"{"tick": 212, "map_id": 1, "hero": {"name": "Z", "combat_class": 2, "facing": 5, "tile_x": 10, "tile_y": 10}}"#,
            r#"{"tick": 300, "map_id": 1, "events": [{"kind": "trace", "text": "Teleport Hero!"}]}"#,
            r#"{"tick": 320, "map_id": 2, "events": [{"kind": "trace", "text": "Loading World Bitmaps..."}]}"#,
            r#"{"tick": 900, "map_id": 2, "events": [{"kind": "trace", "text": "Loading World Bitmaps..."}]}"#,
        ]
        .join("\n"));
        let ev = |tick: u64, cmd: &[&str]| PalmEvent {
            tick,
            cmd: cmd.iter().map(|s| s.to_string()).collect(),
        };
        let mut p = play();
        p.events = vec![
            ev(147, &["key", "up", "down"]),
            ev(149, &["key", "up", "up"]),
            ev(196, &["pen", "297", "228"]),
            ev(200, &["pen", "up"]),
            ev(400, &["pen", "35", "300"]),
            ev(404, &["pen", "up"]),
        ];
        let a = extract_semantics(&rows, Some(&p), 60);
        let acts: Vec<(u64, &str)> = a
            .iter()
            .map(|x| (x["tick"].as_u64().unwrap(), x["act"].as_str().unwrap()))
            .collect();
        assert_eq!(
            acts,
            vec![
                (100, "new_game"),
                (150, "game_tick"),
                (150, "key"),
                // the release frame, before that frame's world tick
                (200, "field_tap"),
                (200, "game_tick"),
                (400, "unmapped_tap"),
                (900, "reload_world"),
            ]
        );
        assert_eq!(a[2]["key"], "up");
        assert_eq!(
            (a[3]["x"].clone(), a[3]["y"].clone()),
            (json!(297), json!(228))
        );
    }

    #[test]
    fn without_the_playthrough_only_the_journal_speaks() {
        let a = extract_semantics(&original(), None, 60);
        assert_eq!(a.len(), 3);
        // A round trip through the file form.
        assert_eq!(parse_actions(&actions_text(&a)).unwrap(), a);
    }

    #[test]
    fn steps_skip_the_title_and_collapse_repeats() {
        let keys: Vec<String> = ["map_id", "hero.tile_x", "hero.tile_y", "hero.gold"]
            .map(String::from)
            .to_vec();
        let s = semantic_steps(&original(), &keys);
        let ticks: Vec<u64> = s.iter().map(|x| x.tick).collect();
        assert_eq!(ticks, vec![100, 200, 400]);
        assert_eq!(s[2].state["hero.gold"], 49);
    }

    #[test]
    fn rand_draws_are_counted_from_events_or_read_from_the_port() {
        let keys = vec!["rand_draws".to_string()];
        let o = semantic_steps(&original(), &keys);
        assert_eq!(
            o.iter()
                .map(|s| s.state["rand_draws"].clone())
                .collect::<Vec<_>>(),
            vec![json!(0), json!(1), json!(2)]
        );
        assert_eq!(total_draws(&original()), 2);
        assert_eq!(first_draw(&original()), Some(150));
        assert_eq!(total_draws(&port_no_buy()), 0);
        assert_eq!(first_draw(&port_no_buy()), None);
    }

    #[test]
    fn a_missing_step_names_the_change_the_original_made() {
        let r = check_timelines("tavern_buy", &original(), &port_no_buy(), DEFAULT_KEYS);
        assert_eq!(r.verdict, "diverged");
        assert_eq!((r.original_steps, r.port_steps, r.matched_steps), (3, 2, 2));
        let StepVerdict::Diverged {
            index,
            original_tick,
            port_tick,
            missing_at,
            fields,
        } = r.state.clone().unwrap()
        else {
            panic!()
        };
        assert_eq!((index, original_tick, port_tick), (2, Some(400), None));
        assert_eq!(missing_at.as_deref(), Some("port"));
        assert_eq!(
            fields,
            vec![FieldDiff {
                field: "hero.gold".into(),
                original: json!(49),
                port: json!(50)
            }]
        );
        let t = divergence_text(&r);
        assert!(t.contains("hero.gold 50 -> 49"), "{t}");
        assert!(t.contains("original frame 400"), "{t}");
        // The journal is cut at the original's step, the noise left out.
        assert_eq!(r.journal_tick, Some(400));
        assert_eq!(
            r.journal_before,
            vec![
                "100 LoadMap...",
                "190 Go Toward Target. 10 9 (whoX/Y 10 10)",
                "300 Clicked on Jyn, barkeep (4)",
                "300 Talk to Jyn, barkeep?",
                "300 ...Load Speech (×3, to 400)"
            ]
        );
        // The events agree: map 1, the talk.
        assert_eq!(r.events, Some(EventVerdict::Match { events: 2 }));
    }

    #[test]
    fn a_differing_field_shows_both_values() {
        let mut port = port_no_buy();
        port[2]["hero"]["tile_y"] = json!(8);
        let r = check_timelines("t", &original(), &port, DEFAULT_KEYS);
        let StepVerdict::Diverged {
            index,
            fields,
            missing_at,
            ..
        } = r.state.clone().unwrap()
        else {
            panic!()
        };
        assert_eq!((index, missing_at), (1, None));
        assert_eq!(fields[0].field, "hero.tile_y");
        assert_eq!(
            (fields[0].original.clone(), fields[0].port.clone()),
            (json!(9), json!(8))
        );
        assert!(divergence_text(&r).contains("hero.tile_y: original 9, port 8"));
    }

    #[test]
    fn an_extra_port_step_is_a_divergence_too() {
        let mut port = port_no_buy();
        port.push(json!({"tick": 480, "map_id": 1, "rand_draws": 0,
            "hero": {"tile_x": 10, "tile_y": 9, "hp": 10, "max_hp": 10, "mana": 20, "max_mana": 20,
                     "gold": 49, "xp": 0, "level": 1, "combat_class": 2, "str": 9, "int": 9, "wis": 9,
                     "dex": 9, "vit": 9, "cha": 9, "name": "Zodiax"}}));
        port.push(json!({"tick": 490, "map_id": 2, "rand_draws": 0,
            "hero": {"tile_x": 1, "tile_y": 1, "hp": 10, "max_hp": 10, "mana": 20, "max_mana": 20,
                     "gold": 49, "xp": 0, "level": 1, "combat_class": 2, "str": 9, "int": 9, "wis": 9,
                     "dex": 9, "vit": 9, "cha": 9, "name": "Zodiax"}}));
        let r = check_timelines("t", &original(), &port, DEFAULT_KEYS);
        let StepVerdict::Diverged {
            index,
            missing_at,
            port_tick,
            ..
        } = r.state.clone().unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (index, missing_at.as_deref(), port_tick),
            (3, Some("original"), Some(490))
        );
        // The events: the port went to map 2, the original did not.
        let Some(EventVerdict::Diverged {
            index,
            original,
            port,
        }) = r.events.clone()
        else {
            panic!()
        };
        assert_eq!(index, 2);
        assert_eq!(original, None);
        assert_eq!(port.unwrap().event, "map 2");
    }

    #[test]
    fn identical_timelines_match() {
        let r = check_timelines("t", &original(), &original(), DEFAULT_KEYS);
        assert_eq!(r.verdict, "match");
        assert_eq!(r.state, Some(StepVerdict::Match { steps: 3 }));
        assert_eq!(divergence_text(&r), "—");
        assert!(r.journal_before.is_empty());
        assert_eq!(exit_code(&[r]), 0);
    }

    /// Lorne's potion comes by her script: the journal says nothing, the
    /// inventory does (EDGE quest_lorne, frame 6050); a map load empties the
    /// inventory for a frame or two (10746..10748) — not an event.
    #[test]
    fn the_original_inventory_gives_item_events_once_settled() {
        let mut rows = Vec::new();
        for t in 6045..6060 {
            let gear = if t < 6050 {
                json!([])
            } else {
                json!([{"id": 13, "qty": 0}])
            };
            rows.push(json!({"tick": t, "map_id": 1, "gear": gear}));
        }
        for t in 10744..10760 {
            let gear = if (10746..10748).contains(&t) {
                json!([])
            } else {
                json!([{"id": 13, "qty": 0}])
            };
            rows.push(json!({"tick": t, "map_id": 3, "gear": gear}));
        }
        let e: Vec<(u64, String)> = semantic_events(&rows)
            .into_iter()
            .map(|e| (e.tick, e.event))
            .collect();
        assert_eq!(
            e,
            vec![
                (6045, "map 1".to_string()),
                (6050, "item +13".to_string()),
                (10744, "map 3".to_string()),
            ]
        );
        // a sale: the item goes
        let mut sale = rows[..15].to_vec();
        for t in 6060..6070 {
            sale.push(json!({"tick": t, "map_id": 1, "gear": []}));
        }
        let e = semantic_events(&sale);
        assert_eq!(e.last().map(|e| e.event.as_str()), Some("item -13"));
    }

    #[test]
    fn a_failed_talk_of_the_port_is_another_event() {
        let mut port = port_no_buy();
        port[3]["events"][0]["text"] = json!("talk Jyn, barkeep: на карте нет");
        let e = semantic_events(&port);
        assert_eq!(e[1].event, "talk Jyn, barkeep — failed: на карте нет");
        let r = check_timelines("t", &original(), &port, DEFAULT_KEYS);
        assert!(matches!(
            r.events,
            Some(EventVerdict::Diverged { index: 1, .. })
        ));
    }

    #[test]
    fn items_on_both_sides_are_the_same_event() {
        let o = rows(
            r#"{"tick": 1, "map_id": 3, "events": [{"kind": "trace", "text": "Added Item #12 (Short Sword)"}]}"#,
        );
        let p = rows(
            r#"{"tick": 9, "map_id": 3, "events": [{"kind": "port", "text": "ItemGained(12)"}, {"kind": "port", "text": "ItemLost(4)"}]}"#,
        );
        let (eo, ep) = (semantic_events(&o), semantic_events(&p));
        assert_eq!(eo[1].event, "item +12");
        assert_eq!(ep[1].event, "item +12");
        assert_eq!(ep[2].event, "item -4");
    }

    #[test]
    fn later_keys_join_when_both_sides_have_them() {
        let o = rows(r#"{"tick": 1, "map_id": 1, "inventory": [1]}"#);
        let p1 = rows(r#"{"tick": 1, "map_id": 1}"#);
        let p2 = rows(r#"{"tick": 1, "map_id": 1, "inventory": [2]}"#);
        assert_eq!(effective_keys("map_id", &o, &p1), vec!["map_id"]);
        assert_eq!(
            effective_keys("map_id", &o, &p2),
            vec!["map_id", "inventory"]
        );
        let r = check_timelines("t", &o, &p2, "map_id");
        assert!(divergence_text(&r).contains("inventory: original [1], port [2]"));
    }

    #[test]
    fn frames_compare_tick_by_tick() {
        let o: Vec<String> = ["a", "a", "b"].map(String::from).to_vec();
        assert_eq!(check_frames(&o, &o).verdict, "match");
        let f = check_frames(&o, &["a", "c", "b"].map(String::from));
        assert_eq!((f.verdict.as_str(), f.tick), ("diverged", Some(1)));
        let f = check_frames(&o, &["a"].map(String::from));
        assert_eq!((f.tick, f.port.clone()), (Some(1), None));
        assert_eq!(check_frames(&[], &o).verdict, "no_verdict");
        // a port that draws from tick 1 on (`first_tick`): tick 0 is left out
        let late = ["", "b", "c"].map(String::from);
        let f = check_frames(&["a", "b", "c"].map(String::from), &late);
        assert_eq!(f.verdict, "match");
        assert_eq!(f.frames, 2);
        let f = check_frames(&["a", "b", "d"].map(String::from), &late);
        assert_eq!(f.tick, Some(2));
        let h = parse_playthrough(
            r#"{"format": "palm-playthrough-hashes", "version": 1, "ticks": 4, "first_tick": 2,
                "frames": [{"tick": 2, "sha256": "c"}]}"#,
        )
        .unwrap();
        assert_eq!(h.frames, vec!["", "", "c", "c"]);
    }

    #[test]
    fn exit_codes() {
        let r = |v: &str| EtalonResult {
            verdict: v.into(),
            ..Default::default()
        };
        assert_eq!(exit_code(&[r("match"), r("match")]), 0);
        assert_eq!(exit_code(&[r("match"), r("no_verdict"), r("diverged")]), 3);
        assert_eq!(exit_code(&[r("match"), r("no_verdict")]), 1);
        assert_eq!(exit_code(&[]), 1);
    }

    #[test]
    fn the_report_has_a_row_per_etalon() {
        let mut a = check_timelines("tavern_buy", &original(), &port_no_buy(), DEFAULT_KEYS);
        a.ticks = 500;
        let b = EtalonResult {
            name: "broken".into(),
            verdict: "no_verdict".into(),
            error: Some("the port's replay failed".into()),
            ..Default::default()
        };
        let md = markdown(&[a, b], "h");
        assert!(
            md.contains("| tavern_buy | 500 | 3/2 | step 2 of 3 (original frame 200) |"),
            "{md}"
        );
        assert!(md.contains("300 Talk to Jyn, barkeep?<br>"), "{md}");
        assert!(md.contains("2/0 (original's first at frame 150)"), "{md}");
        assert!(md.contains("| broken |"), "{md}");
        assert!(md.contains("no verdict: the port's replay failed"), "{md}");
    }

    #[test]
    fn finds_etalons_next_to_their_timelines() {
        let d = std::env::temp_dir().join(format!("brighella-palm-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let w = |n: &str, t: &str| std::fs::write(d.join(n), t).unwrap();
        w("a.json", r#"{"format": "palm-playthrough", "version": 1}"#);
        w("a.timeline.jsonl", "");
        w(
            "a.hashes.json",
            r#"{"format": "palm-playthrough-hashes", "version": 1}"#,
        );
        w("b.json", r#"{"format": "palm-playthrough", "version": 1}"#);
        w("c.json", r#"{"format": "other"}"#);
        w("c.timeline.jsonl", "");
        let e = find_etalons(&d).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(
            e.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
            vec!["a"]
        );
    }

    /// The whole command against a stand-in port (a shell script that copies
    /// a prepared timeline), no emulator.
    #[test]
    fn the_command_runs_a_port_and_writes_the_reports() {
        let d = std::env::temp_dir().join(format!("brighella-palm-cmd-{}", std::process::id()));
        let et = d.join("etalons");
        std::fs::create_dir_all(&et).unwrap();
        std::fs::write(et.join("buy.json"), {
            let mut s = String::from(
                r#"{"format": "palm-playthrough", "version": 1, "ticks": 500, "events": [{"tick": 340, "cmd": ["pen", "160", "278"]}], "frames": [{"tick": 0, "sha256": "a"}]}"#,
            );
            s.push('\n');
            s
        })
        .unwrap();
        std::fs::write(et.join("buy.timeline.jsonl"), actions_text(&original())).unwrap();
        let port_tl = d.join("port.jsonl");
        std::fs::write(&port_tl, actions_text(&port_no_buy())).unwrap();
        let port = d.join("port.sh");
        write_script(
            &port,
            &format!(
                "#!/bin/sh\n[ \"$1\" = --help ] && {{ echo 'edge-replay ACTIONS'; exit 0; }}\n\
                 while [ $# -gt 0 ]; do [ \"$1\" = -o ] && cp '{}' \"$2\"; shift; done\n",
                port_tl.display()
            ),
        );
        let out = d.join("out");
        let s = |x: &Path| x.display().to_string();
        let args: Vec<String> = vec![
            "--etalons".into(),
            s(&et),
            "--port-bin".into(),
            s(&port),
            "--frames".into(),
            "-o".into(),
            s(&out),
        ];
        let code = main(&args);
        let report: Value =
            serde_json::from_str(&std::fs::read_to_string(out.join("report.json")).unwrap())
                .unwrap();
        let md = std::fs::read_to_string(out.join("report.md")).unwrap();
        let cached = mtime(&out.join("buy/actions.jsonl"));
        // A second run takes the actions from the cache.
        let code2 = main(&args);
        let report2: Value =
            serde_json::from_str(&std::fs::read_to_string(out.join("report.json")).unwrap())
                .unwrap();
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(code, 3, "{md}");
        assert_eq!(code2, 3);
        assert!(cached.is_some());
        let r = &report["results"][0];
        assert_eq!(r["name"], "buy");
        assert_eq!(r["verdict"], "diverged");
        assert_eq!(r["actions_source"], "extracted");
        assert_eq!(report2["results"][0]["actions_source"], "cache");
        assert_eq!(r["frames"]["verdict"], "no_verdict");
        assert!(md.contains("asked, but the port has no --original"), "{md}");
        assert!(md.contains("hero.gold 50 -> 49"), "{md}");
    }

    /// `--frames` with a port that draws the original's screen: the first
    /// differing frame and its pictures (original, port, difference).
    #[test]
    fn frames_of_a_port_with_original_diverge_with_pictures() {
        use crate::visual_compare::{save, Rgba};
        let d = std::env::temp_dir().join(format!("brighella-palm-fr-{}", std::process::id()));
        let et = d.join("etalons");
        std::fs::create_dir_all(&et).unwrap();
        std::fs::write(
            et.join("walk.json"),
            r#"{"format": "palm-playthrough", "version": 1, "ticks": 10, "events": [],
                "frames": [{"tick": 0, "sha256": "a"}, {"tick": 4, "sha256": "b"}]}"#,
        )
        .unwrap();
        std::fs::write(et.join("walk.timeline.jsonl"), actions_text(&original())).unwrap();
        let px = |c: u8| Rgba {
            width: 4,
            height: 4,
            data: [c, c, c, 255].repeat(16),
        };
        // The original's PNGs (only frames that changed: 0 and 4).
        save(&px(10), &et.join("walk.frames/frame_0000000.png")).unwrap();
        save(&px(20), &et.join("walk.frames/frame_0000004.png")).unwrap();
        let prep = d.join("prep");
        save(&px(10), &prep.join("frames/frame_0000000.png")).unwrap();
        save(&px(99), &prep.join("frames/frame_0000006.png")).unwrap();
        std::fs::write(
            prep.join("hashes.json"),
            r#"{"format": "palm-playthrough-hashes", "version": 1, "ticks": 10,
                "frames": [{"tick": 0, "sha256": "a"}, {"tick": 6, "sha256": "z"}]}"#,
        )
        .unwrap();
        std::fs::write(prep.join("tl.jsonl"), actions_text(&original())).unwrap();
        let port = d.join("port.sh");
        write_script(
            &port,
            &format!(
                "#!/bin/sh\n[ \"$1\" = --help ] && {{ echo 'edge-replay ACTIONS [--original]'; exit 0; }}\n\
                 P='{}'\n\
                 while [ $# -gt 0 ]; do case \"$1\" in\n\
                   -o) cp \"$P/tl.jsonl\" \"$2\";;\n\
                   --hashes-out) cp \"$P/hashes.json\" \"$2\";;\n\
                   --frames-dir) mkdir -p \"$2\"; cp \"$P\"/frames/*.png \"$2\";;\n\
                 esac; shift; done\n",
                prep.display()
            ),
        );
        let out = d.join("out");
        let s = |x: &Path| x.display().to_string();
        let code = main(&[
            "--etalons".into(),
            s(&et),
            "--port-bin".into(),
            s(&port),
            "--frames".into(),
            "-o".into(),
            s(&out),
        ]);
        let report: Value =
            serde_json::from_str(&std::fs::read_to_string(out.join("report.json")).unwrap())
                .unwrap();
        let pics: Vec<bool> = ["original", "port", "diff"]
            .iter()
            .map(|l| {
                out.join(format!("walk/diverged/tick_0004_{l}.png"))
                    .is_file()
            })
            .collect();
        std::fs::remove_dir_all(&d).unwrap();
        // The meaning matches (same timeline); frame 4 does not.
        assert_eq!(code, 3);
        let f = &report["results"][0]["frames"];
        assert_eq!(f["verdict"], "diverged", "{report}");
        assert_eq!(f["tick"], 4);
        assert_eq!(f["original"], "b");
        assert_eq!(f["port"], "a");
        assert!(
            f["pictures"]
                .as_str()
                .unwrap()
                .contains("16 of 16 pixels differ"),
            "{f}"
        );
        assert_eq!(pics, vec![true, true, true]);
        assert_eq!(report["results"][0]["state"]["verdict"], "match");
    }
}
