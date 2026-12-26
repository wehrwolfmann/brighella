# `brighella faults` — does a program tell the truth when things break?

```
brighella faults [--config FILE] [--only NAME]… [--work DIR]
                 [--no-self-check] [--json]
```

Tests usually run where everything works: the network is up, the disk has
room, the input is whole and nobody kills the process. The bugs that hurt
are in the other cases: a command that says "clean" because it could not
reach the server, an install that leaves a cut file after a full disk, a
reader that prints "error" and still exits 0. `faults` runs a command under
one such fault at a time and checks three things:

1. **It says so.** Under the fault the command must fail: exit other than 0,
   or exit 0 with a *last* line about an error. Otherwise:
   - `false-ok` — exit 0 and no error, or an error of a child in the middle
     (`cat: write error`) followed by "done";
   - `mute` — it failed, but no line says what went wrong;
   - `panic` — a Rust panic in place of a message;
   - `hang` — no answer within `timeout` (60 s): it was killed. (A download
     that waits two minutes for a dead network is a finding, not a pass.)
2. **The data stay whole.** Every file under `targets` is either the old
   one, byte for byte, or a new one that passes `validate` (`cmp`, `unzip
   -t`, `jq .`, …; exit 0 = whole). Otherwise `corrupt` (cut, half-written,
   emptied) or `lost` (was there, is gone). Paths under `untouched` (a
   checkout, a config folder; the input of `truncated-input` always) must
   not change at all: `touched`. For a checkout its files, `HEAD` and `git
   status` are compared; `.git` itself is not.
3. **The message is clear.** The last line about the error is shown with
   the result (`says:`), so a person can judge it.

## Faults

All are made without root and without Python, with what a user has. A fault
the machine cannot make is `SKIP` with the reason, never a pass.

| kind | how | keys |
|---|---|---|
| `no-network` | a network namespace of its own, only `lo` in it: `unshare --user --map-current-user --net`, else `systemd-run --user -p PrivateNetwork=yes` | — |
| `disk-full` | `unshare -rm`: a small tmpfs over `target_dir` holding a copy of its old files, filled up with a filler file; the command then runs as our own user (a nested user namespace, so it has no root powers over modes); what it left is copied out and checked. The real folder is never written. | `target_dir`, `room` (bytes left free, default 0) |
| `truncated-input` | `input` is copied cut short; `{input}` in `cmd` is the copy; the original is only read (checked) | `input`, `keep_bytes` or `keep_percent` (default 50) |
| `killed` | SIGKILL to the whole process group after `after_secs`, or once `after_file` exists and is not empty (one `*` in its name stands for any text, e.g. a temporary file named after a pid), or at `kill_points` moments | `after_secs` / `after_file` / `kill_points` |
| `read-only` | `chmod a-w` on `target_dir` and everything in it; the modes are given back after | `target_dir` |

`kill_points = N` is for programs whose dangerous moment is too short to
hit by a guess or a file (a copy of a few milliseconds): one run without a
kill measures the time, then N fresh runs are killed at moments spread
evenly over it. The first run with a finding is the result, with its
moment; it needs `template` or `setup` so that each run starts afresh.

A killed command has no exit of its own: only the data are judged. A run
that ends before the kill proves nothing and is `SKIP`.

## The config

Default `~/.config/brighella/faults.toml`; an example is in
`docs/faults.example.toml`.

```toml
work = "~/build/faults"          # copies, cut inputs, logs

[[fault]]
name = "jar-info on a cut jar"
kind = "truncated-input"
cmd = ["brighella", "jar-info", "--no-arlecchino", "{input}"]
dir = "~/build/faults-live/jars"
input = "game.jar"
keep_percent = 40
untouched = ["."]
```

| key | meaning |
|---|---|
| `name`, `kind`, `cmd` | the check; `cmd` is run without a shell. `{dir}` is the folder it runs in, `{input}` the cut copy; a word starting with `~/` is under the home folder. A program that is not there is an error of the config, not a mute program. |
| `dir` | the folder it runs in, used in place (relative: to the config file) |
| `template` | or: a folder copied afresh into the work folder for every run (`cp -a`); the command runs in the copy, the template is only read |
| `setup` | a command run in the folder before the snapshot (puts things back) |
| `env` | extra environment |
| `targets`, `validate` | files or folders that must be old or whole; the check of a changed one (`{file}`). Without `validate` a changed file is only noted. |
| `untouched` | files or folders that must not change |
| `expect` | `fail` (default), `ok` (it must cope, e.g. an offline mode), `any` (only the data and the time; the default of `killed`) |
| `error_pattern` | a regular expression for a line about an error, tried on the line and on the line in lower case (default: words such as error, failed, cannot, denied, timed out, ошибка, не удалось; also settable for the whole file) |
| `timeout` | seconds before `hang` (default 60) |

## The self-check

Before the checks, the method is tried on small examples of its own: a
program that cuts its output and says "OK" under `truncated-input` must give
`false-ok` and `corrupt`, one that refuses the cut input must be honest; a
program killed half-way through writing in place must give `corrupt`, one
that writes a temporary file and renames it must be honest. If any of these
goes the other way, the result of the real checks would mean nothing:
`BLIND`, exit 1, and no check is run. `--no-self-check` skips it.

## Output and exit codes

```
faults: 12 checks — 8 honest, 4 with findings, 0 skipped, 0 failed (self-check: ok)
  HONEST  inbox offline (no-network, exit 1, 9.2 s)
      says: brighella inbox: who are we? gh api user: exit 1: … network is unreachable
  FINDING tools-refresh on a full disk (disk-full, exit 1, 0.0 s)
      says: FAILED  backup …/bin/tool → …/bin/tool.before-2026-12-26: …
      ✗ corrupt bin/tool.before-2026-12-26: 0 bytes (new), neither the old file nor whole
      log: ~/build/faults/tools-refresh-on-a-full-disk/run.log
```

`--json` gives the same as one object: `self_check`, and per check `name`,
`fault`, `verdict` (`honest`, `finding`, `skip`, `error`), `exit`,
`signal`, `secs`, `message`, `problems` (`kind`, `path`, `detail`),
`notes`, `reason`, `log`.

Exit codes: **0** every check honest or skipped, **3** findings, **1** a
check could not run (a missing folder, a failed `setup`) or BLIND, **2**
usage or a bad config.

## Where it came from

Codex's reviews kept finding the same family of bugs in our own commands: a
check that skipped a file and said "clean", an install that left a half
copy and did not bring the old one back, a status that called unfinished CI
"clean", a journal write whose failure nobody heard; and a download in
Rexon that waited 120 s on a dead network in silence. `faults` makes those
cases on purpose, before review.
