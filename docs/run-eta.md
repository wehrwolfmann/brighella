# `brighella run-eta` — how long the scenarios take, and when the run ends

```
brighella run-eta [--history DIR…] [--live RUN.LOG] [--live-out DIR]
                  [--scenarios DIR] [--slow SECS] [--table] [--json]
```

"When will the full run end?" should be answered from numbers, not by eye.
`run-eta` reads the folders of earlier runs of the robot and the output of a
run that is going.

## Where the numbers come from

A run folder (`--out` of the robot) has a folder per scenario —
`OUT/NAME/`, where `NAME` may be `group/name` as `--all` writes it — with
`journal.txt` and, once the scenario is over, `report.txt`. Every journal
line starts with the scenario's own clock:

```
[    0.0s] scenario "about-star" (…/about-star.toml) — stand
[   10.5s]   OK   [push button] "Поставить Rexon звезду на GitHub" …
```

The last stamp of a finished scenario is its length. The stand's start
before the first line is not in it (about a second per scenario). A scenario
without `report.txt` (running now, or cut off) is not counted. A skipped one
(`SKIPPED:` in its journal) counts with its few tenths of a second: the next
run will most likely skip it again. Symlinks in a run folder are not
followed (and said so).

`--history DIR…` takes run folders: a folder with `out/` in it (and maybe a
`run.log` beside it, whose `PASS` / `FAIL` / … words fill the `fail`
column), or the `out/` itself. The same folder given twice is read once.

## The table and the slow ones

Without `--live` (or with `--table`): one row per scenario — the median and
the longest of its lengths, how many runs have it, how many of them skipped,
how many ended other than PASS — the slowest first. Then the scenarios whose
median or longest time is over `--slow` seconds (120 by default).

## The forecast of a run that is going

`--live RUN.LOG` reads the output of `--all`:

```
[105/224] brighella/steam-backgrounds-thumbs-cached-live
      PASS brighella/steam-backgrounds-thumbs-cached-live
[106/224] brighella/…
```

The run's own `out/` (beside the log, or `--live-out DIR`) is history too.
What is still to come:

* the current scenario — what its median leaves after the time it has been
  running (since its journal was made; a scenario that runs longer than it
  ever did is counted as ending now, and said so);
* the scenarios after it — with `--scenarios DIR` their names come from the
  scenario files (as `--all` lists them); without it, from the history: the
  names that sort after the current one (`--all` goes in name order), cut to
  the number of places `[i/N]` says are left, the places with no name filled
  in;
* each counted at its median; one no run has seen at the median of all
  medians (and at the median of all longest times for the worst case).

```
live run: ~/build/robot-all-2612/run.log
  110 of 224 scenarios ended
  now: brighella/steam-card-layout-9-en-1280 (running 47.5 s; usually 1 min 31 s, at most 1 min 34 s)
  to come after it: 113 — 107 with history (from the scenario files), 6 without (each counted at 30.4 s, the median of all)
  the longest of them (5 of 107):
    brighella/store-previews-slow-network  median 3 min 34 s, max 3 min 46 s
    …
  estimate: about 1 h 24 min more, done about 07:59; if every one takes its longest time: 1 h 44 min, about 08:19
  how sure: sums of medians from earlier runs; a scenario on the network or a VM can take several times its median (see max), and a few seconds of each start are not in the journals
```

It is an estimate and says what it rests on: how many scenarios had no
history, and the worst case. With no history at all it gives no number.

Exit 0; 1 when a folder or the log could not be read (the rest is still
shown); 2 — a wrong argument. Reading only.
