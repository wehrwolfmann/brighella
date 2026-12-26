# Who is busy with what: `brighella agents`

When several background agents (or people) work on one machine, each in a
git working copy of its own, the question "which of them finishes first?"
used to take a round of `git status`, `git log` and `ps` by hand.
`brighella agents` answers it with one short table, from honest signs only:
it never predicts how long anything will take.

```text
$ brighella agents
machine: load 5.12 on 16 cores (0.32 per core), k10temp Tctl 83.0 °C, memory available 22.4 of 30.6 GiB

COPY                               BRANCH                         AHEAD DIRTY  NEW   QUIET PUSHED  STATE
~/build/wt-brighella-jarinfo       steps/jar-info                     0     2    1      0m no      testing
~/build/wt-brighella-agents        steps/agents                       0     3    2      0m no      running
~/build/wt-brighella-palm          fix/palm-flaky-test                1     0    0     10m no      committed
~/build/wt-brighella-grade         steps/j2me-grade-rust              1     0    0     79m yes     committed
~/build/ww-pages                   ui/start-page                      0     8    1     65m no      idle
~/build/wt-integrate-015           integrate/0.1.5                    0     0    0     16m no      clean
… and 172 copies quiet for over 12h or missing (--all lists them)

PID       MIN WHAT       COPY                               COMMAND
3205798     0 heavy:test ~/build/wt-brighella-jarinfo       cargo test --lib jar_info
3209754     0 heavy:run  ~/build/wt-brighella-agents        sleep 40

committed, nothing running: ~/build/wt-brighella-palm, ~/build/wt-brighella-grade
```

```text
brighella agents [--config FILE] [--json] [--all]
```

* `--json` — everything, for programs: the machine, every copy (also the
  quiet ones) and every job, with Unix times.
* `--all` — the table lists every copy, not only the recently active ones.

## What it shows

**The machine.** The 1-minute load and the load per core (`/proc/loadavg`,
cores from `/proc/stat`), the CPU temperature as `sensors` shows it (`Tctl`
of k10temp read from `/sys/class/hwmon`; else zenpower `Tdie` or coretemp
`Package id 0`; no `sensors` call), and the available memory
(`MemAvailable`).

**Working copies.** Every worktree of every repository in the config (or
only the folder itself, `worktrees = false`):

| column | meaning |
|--------|---------|
| AHEAD  | commits on top of the repository's `base` (`?`: the base is unknown there) |
| DIRTY  | changed tracked files, staged or not |
| NEW    | untracked files (not ignored), counted apart |
| QUIET  | minutes (hours, days) since the later of: the newest file of the copy, HEAD's commit |
| PUSHED | `yes` — the remote branch of the same name is at HEAD; `differs` — it is elsewhere; `no` — there is none; `-` — detached HEAD |
| STATE  | see below |

The newest file is found by mtime, without following symlinks and without
walking `.git`, `target*`, `node_modules`, the config's `scan_skip` names or
nested checkouts (a folder with a `.git` of its own); the walk stops after
`scan_depth` levels and `scan_budget` entries per copy. git runs with
`--no-optional-locks`, so it never takes an index lock from under an agent.

**What runs.** Read from `/proc` (cmdline, cwd, exe, cgroup, start time):

* `heavy` — a job of [heavy-run](#heavy-run) that got its turn: the root
  process of a `run-p<PID>-….scope` in the `heavy_slice`;
* `queued` — a `heavy-run` (or `build-queue`) still waiting for its turn;
* `cargo`, `rustc`, `linker` (ld, ld.lld, mold, collect2), `build` (make,
  ninja, cmake), `podman`, `qemu`, `test` (a binary in a `…/deps/` folder).

A process below a listed one is folded into it: one line per job, not one
per rustc. Each job is tied to the copy its working directory lies in (the
deepest one, as a worktree may sit inside another checkout); a job outside
every copy shows its working directory in brackets. `WHAT` of a heavy job
says what its whole tree does: `heavy:test`, `heavy:build`, `heavy:run`.

## States

The first rule that holds:

| state       | sign |
|-------------|------|
| `testing`   | a job tied to the copy runs tests (`cargo test`, `cargo nextest`, `ctest`, a test binary) |
| `building`  | cargo, rustc, a linker, make or ninja runs in it |
| `running`   | another heavy job, podman or qemu runs in it |
| `queued`    | a heavy job of it waits for its turn |
| `missing`   | git knows the worktree, its folder is gone |
| `committed` | commits on top of the base, no changed or untracked files, nothing runs |
| `editing`   | a file changed less than `idle_minutes` ago (a fresh checkout counts too) |
| `idle`      | changes nobody touched for `idle_minutes`: waiting for something, or stuck |
| `unknown-base` | no changes, but the base is unknown in this copy (not fetched, misspelt; AHEAD is `?`): whether anything is on top of it cannot be told, so it is neither `clean` nor `committed` |
| `clean`     | nothing on top of the base, nothing changed |

`committed` is the closest a copy gets to "done" by these signs; the last
line of the table names those copies.

## The config

`--config FILE`, default `$XDG_CONFIG_HOME/brighella/agents.toml`
(`~/.config/brighella/agents.toml`):

```toml
idle_minutes = 15                  # no file change for so long → idle
recent_hours = 12                  # the table lists copies active this recently
heavy_slice = "rexon-build.slice"  # where heavy-run puts its jobs
# scan_depth = 6
# scan_budget = 20000
# scan_skip = ["build"]
logs = ["~/build/*/run.log"]       # run logs: see "Run logs" below
# hung_minutes = 30
# finished_hours = 12

[[repo]]
path = "~/Projects/brighella"      # any checkout: all its worktrees are listed
base = "origin/main"

[[repo]]
path = "~/build/wt-integrate-015"
base = "integrate/0.1.5"           # tried as given, then as origin/<base>

[[repo]]
path = "~/build/mate-panel-src"    # only this folder
base = "origin/master"
worktrees = false
```

A worktree reached through two entries is listed once. Unknown keys are
refused.

## heavy-run

heavy-run is the machine's queue for heavy work: it waits for a free slot,
then runs the command with `systemd-run --user --scope --slice=<slice>` and
`nice`, each exec'ing the next, so the command keeps the PID the scope is
named after. That is how `brighella agents` tells the job's root from its
children. Without such a queue, `heavy_slice = ""` turns the `heavy` kind
off; cargo, rustc and the rest are still listed.

## Run logs: finished and stuck runs

A run started in the background — a full robot pass, a long test — is best
started so that its log ends with its exit code:

```sh
(heavy-run brighella --all; echo "EXIT $?") > ~/build/robot-all-2012/run.log 2>&1
```

With the logs named in the config, `brighella agents` adds a section after
the table: what has finished, when, with what code and its last words, and
what seems stuck. No more "the full pass is still running" about a run that
ended an hour ago with `EXIT 4`.

```text
RUN LOG                                  STATE    EXIT   QUIET LAST LINE
~/build/vm-stand/run.log                 hung?       -     61m waiting for the VM
~/build/robot-all-2012/run.log           finished    4     35m test result: FAILED. 211 passed; 1 failed
~/build/pkg/run.log                      no EXIT     -     20m Compiling rexon v0.1.5
~/build/wt-brighella-queue/run.log       running     -      1m Compiling brighella v0.1.0
possibly hung: ~/build/vm-stand/run.log — no write for 61m (over 30m), held by 200 (qemu-system-x86)
… and 3 logs that ended over 12h ago
```

```toml
logs = ["~/build/*/run.log", "~/build/robot-all-*/run.log"]
hung_minutes = 30      # held open, nothing written for so long → possibly hung
finished_hours = 12    # list runs that ended this recently
```

`~/` and `*` (within one path component; hidden folders only when the
pattern names them) are allowed; a file named by two patterns is one log.

| state      | sign |
|------------|------|
| `hung?`    | no `EXIT` line, a process still holds the log open for writing, and nothing was written for over `hung_minutes`: possibly hung (a line below names the process) |
| `finished` | the last line with words in it is `EXIT N` (also `EXIT=N`, `EXIT: N`): the run ended with code N |
| `no EXIT`  | no `EXIT` line and no process holds the log for writing: killed, or a run that does not write one |
| `running`  | a process holds it for writing and wrote lately |

QUIET is the time since the log's last write (mtime): for a finished run,
when it ended. LAST LINE is the last line with words in it before `EXIT`
(colours, carriage-return progress, separator lines and `sh -x` traces such
as `+ echo …` removed; only the
last 64 KiB are read). Who holds a log is read from `/proc/PID/fd` and the
access mode in `/proc/PID/fdinfo`: a reader such as `tail -f` is not a
writer. Finished and `no EXIT` logs older than `finished_hours` are only
counted; `--json` has every log, with the writers' PIDs and Unix times. A
log, or a folder of a pattern, that is there but cannot be read is listed as
`run logs: can't read …` — never as a run that ended without `EXIT`.

heavy-run's queue (`build-queue`) writes no log per job, so its jobs are
seen in the process table above, not here; a run that wants its ending seen
writes its own log as shown.
