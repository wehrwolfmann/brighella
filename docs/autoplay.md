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
(midp-rt, much slower).

## Commands

```sh
brighella autoplay build   GAME.toml                    # the explore build of the port
brighella autoplay run     GAME.toml [--minutes N] [--rounds N]
brighella autoplay export  GAME.toml [--cell best|finale|KEY] [--no-check]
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
reports = "~/Загрузки/Автоигрок"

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
