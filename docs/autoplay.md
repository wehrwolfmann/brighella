# The automatic player: `brighella autoplay`

`brighella autoplay` plays a J2ME game by itself, for hours, without a person
and without a language model: it looks for new places in the game, keeps the
shortest key path to each of them, and goes on from the most promising one
(the Go-Explore idea). What it finds is written as chapters of a playthrough
(`pN.json`, format version 6), which Arlecchino's `check-chapters` must replay
frame for frame in the original before they are kept.

It is built for the ports of [Arlecchino](https://github.com/wehrwolfmann/arlecchino):
a port is deterministic and runs on one OS thread, so the player can fork it
at a tick and try many branches of keys from the same point, at about
1 000–2 000 ticks a second. A game without a port can be played in the original
(midp-rt, much slower), and a Palm OS game (EDGE) in its deterministic
emulator (`mode = "palm"`, below).

## Commands

```sh
brighella autoplay build   GAME.toml                    # the explore build of the port
brighella autoplay run     GAME.toml [--minutes N] [--rounds N]
brighella autoplay export  GAME.toml [--cell best|finale|KEY|milestones] [--max N] [--no-check]
brighella autoplay edge-check GAME.toml [-o OUT]        # palm: the port on the etalons found
brighella autoplay witness GAME.toml --site ID          # a recording that reaches a code site
brighella autoplay status  [GAME.toml]
brighella autoplay service [--once]                     # the queue, game after game
brighella autoplay install-service                      # a systemd --user unit (not enabled)
```

Every command takes `--queue FILE` (default
`~/.config/brighella/autoplay-queue.toml`). Everything runs silent and offline
(no sound device, no network).

## How it works

1. **The explore build.** The port's crate is copied, and two things are added
   from its sources: a *probe* that reads the port's statics (numbers, arrays up
   to 160 elements with their length and a hash, fields of objects held in
   statics) and *coverage counters* (`jrt::api::cov_hit`) at the start of every
   method and every `if`/`else`/loop/`match` arm (`sites.tsv` lists them with
   the Java line). A binary `explore` drives jrt's explore hooks
   (`trace --playthrough … --probe-out … --branches …`, see Arlecchino's
   `docs/playthroughs.md`).
2. **A round.** A cell of the archive is chosen; its key path is replayed up to
   its tick; there the process forks into `branches` children, each playing
   random keys (sticky directions, held keys, pauses, macros from the hints) for
   `branch_ticks`. Every `sample_every` ticks a child reports the frame, the
   probe's values and the new coverage sites.
3. **Cells.** A cell is the tuple of the game file's `cells.fields` expressions
   (the map, the hero's tile divided by 2, the quest states…). A new tuple is a
   new cell; a known one gets the shorter path. Each cell has a score
   (`cells.score`), and the choice prefers the best band of scores (`frontier`)
   and cells chosen seldom.
4. **The end.** `cells.finale` is an expression; when it holds, the round stops,
   the path is exported and checked.
5. **Export and check.** A path becomes the next chapter after the start folder's
   last one (`pN.json`, starting with the record stores the chapter before ended
   with), with the frames of the port. `arlecchino check-chapters` replays it in
   the original (and the chain from the chapter before, and the explore port);
   only a chapter with the verdict OK is copied to `work/found/` with its end
   stores.

## Two more goals

* **`goal = "coverage"`** (the "new code" mode): a sample that reaches a site no
  branch reached before makes a cell of its own, and the choice weighs cells by
  the new sites they brought. The report `покрытие.md` / `coverage.json` lists
  the methods never run, the `todo_ai` sites and runtime stubs reached (each
  with the shortest recording that reaches it: `witness --site ID` writes it to
  `<reports>/записи/`), and the coverage over time. The recordings found are
  the input of `arlecchino check-chapters`, of `names-observe` (more fields seen
  moving → more names) and of the `j2me-check` corpus.
* **`mode = "original"`** (no port): every branch is one run of the original in
  midp-rt (`Headless --replay … --observe … --hashes-out … --rms-out …`, det-v1),
  at most `search.branches` JVMs at a time. The cells are made of the observed
  primitive fields; without `cells.fields` the player picks them itself (fields
  that change, but seldom, in a baseline run). The finale may name any observed
  field (`n.g:B == 1`).

## Palm: EDGE on the original (`mode = "palm"`)

A Palm OS game has no port that can fork, but its emulator is deterministic
(`cp-uarm --deterministic`, see edge-port's `docs/playthrough.md`) and can
save the whole machine (`save-session FILE`) and start again from that file.
A run started from a session keeps the game's memory frame for frame as the
run that saved it (checked on `start_tavern`: all of the globals, the hero,
the map and the talk are the same on every one of the 696 frames after the
session; only the moment the LCD is captured differs, in about 13 % of the
frame hashes). So:

* the **root** is the end of a boot script run from a cold start (an etalon
  script of edge-port, e.g. `quest_lorne.script`): `work/sessions/root.session`;
* a **cell** keeps the session saved where it was first reached
  (`work/sessions/nNODE-tTICK.session`, ~27 MB; only the `sessions_keep` best
  are kept — the others are reached by replaying their path from the root
  with a script);
* a **round** starts `parallel` (≤ 2) emulators from the chosen cell. Each
  plays `actions` meaningful actions, reading the game's memory between them
  through the emulator's command line (`read-mem` of A5-0x7300…A5 in one
  piece, then the creature list): walk to a tile (the tap point comes from
  the camera, `etalon_macro.py`'s projection), go far in a direction, talk to
  or hit a creature near the hero, open a door and go through (two taps on a
  tile next to the hero), answer a line (in a talk mostly that), pick up,
  rest, cast, wait; after a map change it waits for the loading
  screen and taps DONE. A new or better cell saves a session at an exact
  frame (`until-frame N` holds the command line). The path is the emulator's
  own `--record` (every pen and key command with its frame), counted from the
  root.

The values (`[cells]` expressions use them): `map x y hp mana max_hp max_mana
gold level xp class talk gear weapon armor weight npcs kills maps_seen
seen_lo seen_hi vars keys dead` and `Q[0]`…`Q[95]` (the stage of every quest;
0xFF done). `kills` (creatures whose hit points went to 0) and `maps_seen`
(`seen_lo/hi`: a bit per map) are counted along the path. Cells where `dead`
holds are never chosen.

```toml
mode = "palm"
jar = "~/Projects/edge-port-autoplay/original/Edge.prc"   # for the report
[palm]
cp_uarm = "~/Projects/cloudpilot-emu/src/uarm/cp-uarm"
nor = "~/Projects/edge-port/rom/TungstenE2.NOR.bin"
nand = "~/Projects/edge-port/rom/TungstenE2.NAND.bin"
project = "~/Projects/edge-port-autoplay"       # PRC paths, extracted/maps.json
boot = "emulator/playthrough/quest_lorne.script"
actions = [4, 10]          # per branch
parallel = 2               # emulators at a time
sessions_keep = 150
etalons = "~/build/autoplay-edge/etalons"
port_bin = "~/build/autoplay-edge/target/release/edge-replay"
[cells]
fields = ["map", "x / 4", "y / 4", "level", "nz: Q[0..96]", "sum: Q[0..96] == 255"]
finale = "Q[11] == 255"    # quest 11 "The City of Xersia": "THE CITY, AND THE LAND, IS SAVED."
[[action]]                 # keys: walk far npc door answer done wait key get rest spell
keys = ["walk"]            # hold: the argument (radius, frames, answer)
hold = [1, 4]
weight = 6
```

Hints of a Palm game add two lines:

```
target 3: 3 1 14            # (идти) on map 3 walk toward tile (1, 14), weight 3
macro 2: tap 287 282; wait 90; answer 1; walk 18 7; tile 1 0; key up; done
```

Mind that the operators of an expression work on every element before the
aggregate: `nz: Q[0..96] == 0` counts the quests NOT taken (almost all), so
as an `avoid` it forbids every cell. To avoid the state after the hero's
death (EDGE starts over: the quests are gone) name one quest the root has:
`avoid: Q[2] == 0`.

**Etalons.** `brighella autoplay export edge.toml --cell milestones [--max N]`
takes the shortest cell of each milestone (a new map, a quest taken or a new
stage, a quest done, a new level, the first victory), writes the boot script
followed by its path as a cp-uarm script (`NAME.script`), records it from a
cold start with `brighella autoplay palm-record` (`NAME.json`,
`.state.jsonl`, `.traps.tsv`, `.timeline.jsonl`), checks that the end of the
cold run is the cell (map, tile ±1, every quest) and replays it twice
(`palm-replay --times 2`: the frames, the trap journal and the memory samples
the same). `--cell best|finale|KEY` writes one. Each result is
a line in `work/etalons.log` and in the report. `brighella autoplay
edge-check edge.toml` runs `brighella edge-check` of the port on the etalons
folder (beyond the first location the port is expected to diverge: the
report says where).

**Playthrough tools.** What edge-port's `emulator/playthrough.py`
(`record`, `replay`, `timeline`) did for the player is in Brighella
(`src/autoplay/palm_record.rs`, the memory layout of `gamestate.py`); the
player needs no Python and no `emulator/` folder. `[palm] python` is gone: a
game file that still has it is refused with a message saying so.

```sh
brighella autoplay palm-record SCRIPT -o PLAY.json --project DIR [--cp-uarm P --nor P --nand P --mips N]
brighella autoplay palm-replay PLAY.json --times 2 --project DIR [...]   # last line: ИТОГ: совпало | РАСХОЖДЕНИЕ
brighella autoplay palm-timeline STATE.jsonl --trace TRAPS.tsv [-o OUT] [--project DIR]
brighella autoplay palm-timeline-check SRC_DIR --golden DIR [--project DIR]
```

The timelines are the Python tool's byte for byte (`json.dumps` layout, the
key order of its dicts, a trap journal read as Latin-1). `palm-timeline-check`
keeps that checkable: for every `NAME.timeline.jsonl` in the golden folder (made
once by `playthrough.py timeline`) it builds the timeline from
`SRC_DIR/NAME.state.jsonl[.gz]` + `NAME.traps.tsv[.gz]` and names the first
line that differs; exit 0 only when all are the same.

Reports: `ХОД.md` as for every game, `вехи.md` (every milestone with its
round, frame and cell, the maps visited, the etalons), and `work/rounds.log`
(every action of every branch).

## Files

`~/.config/brighella/autoplay-queue.toml` (outside git):

```toml
[tools]
arlecchino = "~/…/arlecchino"          # check-chapters
midp_rt    = "~/…/midp-rt.jar"         # the original (a game may name its own)
jrt        = "~/…/arlecchino/jrt"      # jrt with the explore hooks
cargo_target = "~/build/autoplay/target-ports"
runner     = ["~/.local/bin/heavy-run"] # heavy work goes through it

[service]
turn_minutes = 60        # one game's turn
stuck_minutes = 120      # no new cell for that long: the next game
stuck_budget_factor = 2  # the next turn of a stuck game is that much longer
mains_only = true        # only on mains power
reports = "~/.local/share/brighella/autoplay"

[[game]]
config = "~/.config/brighella/autoplay/gothic-3.toml"
[[game]]
name = "Age of Heroes 2"
skip = "the original stays on the splash screen in midp-rt"
```

A game (`GAME.toml`):

```toml
name = "GOTHIC-3"
jar = "~/…/gothic.jar"
mode = "port"                    # or "original"
port_crate = "~/…/port"          # the port-rust crate
start = "~/…/chapters"           # p1.json, p2.json … (+ pN.end-rms/): go on from the last
work = "~/build/autoplay/work/gothic-3"
hints = "~/.config/brighella/autoplay/gothic-3.hints"
goal = "finale"                  # or "coverage"

[boot]                           # keys that bring the game to where play starts
keys = "chapter:3:1180"          # the first 1180 ticks of the start's p3, or a key script

[search]
branches = 24
branch_ticks = [120, 420]
sample_every = 10
frontier = 0.6
sticky = 0.7

[cells]
fields = ["SCREEN_STATE", "O[11]", "O[0] >> 16 / 2", "O[0] & 0xffff / 2",
          "S{0..76:4} & 0xffff"]
finale = "S{64} & 0xffff == 2"
show = [["quests done", "sum: S{0..76:4} & 0xffff == 2"]]
[[cells.score]]
expr = "S{0..76:4} & 0xffff"
weight = 100

[[action]]
keys = ["NUM2", "NUM4", "NUM6", "NUM8"]
hold = [5, 60]
weight = 6
```

Expressions: `NAME`, `NAME[i]`, `NAME[i..j:step]` (an array of the probe),
`NAME{i}` (a leaf of a nested array, flattened), `m::S.field` (a field of an
object held in a static), followed by `& | >> << / % + - * == != < >` numbers;
an aggregate in front: `sum:`, `nz:` (non-zero count), `max:`, `min:`, `bits:`
(set bits). In the original mode the names are the observer's (`Cls.f:I`).

**Hints** (`GAME.hints`, edited while the player runs; read every round):

```
prefer: sum: S{0..76:4} & 0xffff == 2 x1   # cells where this is larger are chosen more often (weight x1)
avoid: SCREEN_STATE == 9                    # cells where this holds are not chosen
macro 2: F w5 F w5 F                         # a key sequence the branches may use (weight 2)
note: the end is quest 16 "Конец" (Dusaro)   # copied into the report
```

(`предпочитать`, `избегать`, `приём`, `заметка` are the same in Russian; a line
the player does not understand is listed in the report.)

## Reports

`<reports>/<game>/ХОД.md` and `ход.json` (rewritten every few minutes and at the
end of a turn): where the player is, the best cell with its values, the chapters
found and their `check-chapters` verdicts, growth (cells, score, coverage per
round), advice when it is stuck. `покрытие.md` / `coverage.json` for coverage.

## The service

`brighella autoplay install-service` copies the binary to
`~/.local/bin/brighella-autoplay` and writes
`~/.config/systemd/user/brighella-autoplay.service` (in `rexon-build.slice`,
`Nice=15`, `MemoryHigh=3G`, `MemoryMax=4G`, restarted on failure). It does not
enable it:

```sh
systemctl --user enable --now brighella-autoplay.service
```

The service plays the queue round-robin, one turn per game, saving after every
round (a restart goes on where it stopped), skips games marked `skip` with a
note in their report, pauses on battery, and gives a stuck game a longer turn
next time. `systemctl --user stop brighella-autoplay` stops it after the round
in progress.

## Tests

`cargo test autoplay` (expressions, hints, keys, the probe, instrumentation, the
observer). `tests/autoplay_synth.rs` plays a synthetic maze
(`tests/fixtures/autoplay/MazeMidlet.java`: key, door, exit) from compile to
port to the end, and requires `check-chapters` to replay the found chapter in
the original; it needs `BRIGHELLA_AUTOPLAY_ARLECCHINO`, `_MIDP_RT` and `_JRT`
(else it is skipped).
