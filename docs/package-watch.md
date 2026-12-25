# Re-checking what waits for a package: `brighella package-watch`

Some checks wait for something outside the project: an example that crashes a
compiler until the fix ships in a release, a program that fails under Wine
until a version carries the fix, a daemon whose every new version must pass
the project's scenarios. `package-watch` runs each such check exactly when its
package changed on the system, and says in one line what came out.

```bash
brighella package-watch                        # ~/.config/brighella/package-watch.toml
brighella package-watch --config FILE --init   # first time: record the versions, run nothing
brighella package-watch --config FILE          # after an update: run what changed
brighella package-watch --force clang-modules-segv   # run one now (or --force all)
brighella package-watch --dry-run              # what would run, run nothing, keep the state
brighella package-watch --json                 # the same as JSON
checkupdates | brighella package-watch --updates -   # which pending updates concern us
```

An example configuration with real entries: [package-watch.example.toml](package-watch.example.toml).

## What a run does

1. Reads the installed versions of every package the watches name
   (`pacman -Q NAME…`; a package that is not installed is left out).
2. Compares them with the state file of the last run
   (`~/.local/state/brighella/package-watch.json`, `[settings] state`,
   `--state FILE`). A watch runs when its versions differ from the recorded
   ones (an upgrade, a downgrade, a package added or removed), when it was
   never recorded, or when `--force` names it.
3. Before the first check of the run, two controls go through the same runner
   and judge: `echo` with an expectation it can never meet must come out
   `still failing`, with one it meets must come out `PASS`. If not, the judge is
   blind: the run stops with exit 4 and runs nothing else.
4. Runs the check: `heavy-run sh -c RUN` (`[settings] heavy_run`, per watch
   `heavy = false` to run it directly) in `<work>/<name>/`, stdout and stderr
   together into `<work>/<name>/last.log`, the whole process group killed at
   `timeout`. The environment has `PW_WORK` (that folder), `PW_VERSIONS`
   (`clang 23.1.8-1, llvm 23.1.8-1`) and `BRIGHELLA_PACKAGE_WATCH` (the name).
5. Judges it and records the result with the versions.

Results:

| shown | means |
|---|---|
| `PASS` | every expectation holds: what we waited for arrived; `on_pass` says what to do |
| `still failing` | it ran, an expectation does not hold (the reasons are listed); `on_fail` |
| `error` | it could not be judged: it did not start, the shell could not run it (exit 126/127, unless that is the expected exit), or it ran past its time limit. Not recorded: the next run tries again |
| `waiting` | the package is older than `min_version`; recorded, so it waits for the next version |
| `unchanged` | the versions did not move; the last result with its date |
| `baseline` | `--init` recorded the versions without running |
| `not installed` / `disabled` | none of its packages is installed / `enabled = false` |

Exit code: 0 — nothing new (unchanged, still failing, waiting); 3 — a check
passed (something to act on); 1 — a check could not be judged; 4 — a control
failed (blind); 2 — bad arguments or a bad configuration.

The time limit counts the wait in `heavy-run`'s queue too: give a check room
for it.

## Configuration

```toml
[settings]                     # all optional
state = "~/.local/state/brighella/package-watch.json"
work = "~/build/package-watch"
heavy_run = "heavy-run"        # split at blanks; "" = no wrapper
pacman = "pacman"              # what answers `-Q NAME…` (split at blanks)

[[watch]]
name = "clang-modules-segv"    # unique; the folder under `work`
package = ["clang", "llvm"]    # one name or a list: a change of any re-runs it
run = '"$HOME/repro/run.sh" /usr/bin/clang++ "$PW_WORK/out"'   # sh -c
timeout = "5m"                 # 90s, 10m, 1h or seconds (default 10m)
heavy = true                   # through heavy_run (default)
expect_exit = 0                # the exit code of a passing run (none: any)
expect_output = "ALL OK"       # must be in the output (a string or a list: all)
expect_no_output = ["PLEASE submit a bug report"]   # must not be (any of them)
match = "substring"            # or "regex", for both of the above
min_version = "23.1.8"         # wait while the first installed package is older
on_pass = "the pin can go"     # what a PASS means for a person
on_fail = "the pin stays"
enabled = true                 # false: listed, never run

[[relevant]]                   # for --updates: a package that concerns us
package = "treeland"           # one name or a list
note = "our PR #1524 is not merged: check whether this release carries it"
min_version = "0.12.6"         # optional: an update below it is marked "(below …)"
```

At least one expectation is required. Versions are compared as pacman's
`vercmp` does (epoch, version, release; tested against the system `vercmp`).
The output is matched as the program printed it: in a localized session a
crash message may be translated (the shell's «Segmentation fault»), so prefer
markers a program prints itself (clang's `PLEASE submit a bug report`), or set
`LC_ALL=C` in `run`.

## Which pending updates concern us: `--updates`

`--updates FILE` (or `-` for stdin) reads lines `name old -> new` — the format
of `checkupdates`, `pacman -Qu` and `yay -Qu` (a `repo/` prefix and colours
are dropped, other lines skipped) — and lists only the packages named by a
watch or a `[[relevant]]` entry, with what each means:

```
updates that concern us: 3 of 42
  treeland         0.12.5-1.1 → 0.12.6-1.1      our PR linuxdeepin/treeland#1524 is not merged: check whether this release carries it
  faugus-launcher  2.6.6-1 → 2.7.0-1            check whether our Russian translation is in this release
  clang            23.1.7-4 → 23.1.8-1          watch clang-modules-segv: re-runs on the next `brighella package-watch` (PASS → …)
```

Its control: a line for a package of the configuration must be listed and a
line for an unknown package must not; otherwise exit 4. The mode reads no
state and runs nothing (exit 0).

## Running it after every update

Brighella installs nothing in the system. Three ways, each set up by the
owner of the machine:

**By hand** after `pacman -Syu`: `brighella package-watch`.

**A systemd user timer** (no root needed): it runs the checks whose packages
changed since the last run, a few times a day.

`~/.config/systemd/user/brighella-package-watch.service`:

```ini
[Unit]
Description=Brighella: re-check what waits for a package update

[Service]
Type=oneshot
ExecStart=%h/.cargo/bin/brighella package-watch
# exit 3 (a check passed) is news, not a failure
SuccessExitStatus=3
```

`~/.config/systemd/user/brighella-package-watch.timer`:

```ini
[Unit]
Description=Brighella package-watch, every 6 hours

[Timer]
OnCalendar=00/6:15
# a run missed while the machine was off happens at the next boot
Persistent=true

[Install]
WantedBy=timers.target
```

```bash
systemctl --user daemon-reload
systemctl --user enable --now brighella-package-watch.timer
journalctl --user -u brighella-package-watch.service    # the summaries
```

**A pacman hook** runs after every transaction, as root. Running the checks
themselves from it is not a good idea (they belong to a user and may take
long, and pacman waits for the hook), so the hook only asks the user's service
manager to start the service above, which then runs as that user. Replace
`USER` with the user name and install the file as root:

`/etc/pacman.d/hooks/brighella-package-watch.hook`:

```ini
[Trigger]
Operation = Install
Operation = Upgrade
Operation = Remove
Type = Package
Target = clang
Target = llvm
Target = gcc-libs
Target = wine
Target = wine-staging
Target = waywallen
Target = waywallen-bin

[Action]
Description = Asking Brighella to re-check what waited for these packages...
When = PostTransaction
Exec = /usr/bin/systemctl --user --machine=USER@ start --no-block brighella-package-watch.service
```

The `Target` lines are the watched packages (`Target = *` triggers on any
transaction; the state file still runs only the watches whose packages
changed). `--no-block` returns at once, so pacman does not wait for the
checks. `--machine=USER@` reaches the user's service manager from root
(systemd 248 or newer); when the user has none running (not logged in, no
lingering) the start fails with a message and the transaction is not
affected — the timer, or a run by hand, catches up later.

## A check that needs a script first: Wine bug 60177

The example's `wine-60177-msagent` is `enabled = false`: its script
(`~/build/package-watch/wine-60177.sh`) has to be written for the machine.
What it must do, with the system Wine:

1. create a fresh 64-bit prefix under `$PW_WORK` (`wineboot -u`, then
   `wineserver -w`);
2. copy the Microsoft Agent 2.0 runtime (`*.dll`, `*.exe`, `*.tlb`, `chars/`,
   `intl/`) to `C:\windows\msagent` with a character file, register its DLLs
   with the 32-bit `regsvr32 /s` and the server with
   `AgentSvr.exe /RegServer`;
3. run the reproducer, `wine cscript //nologo repro.vbs`: it creates
   `Agent.Control.2`, sets `Connected = True`, calls `Characters.Load` and
   `Show`, and prints `step N: …` with `ok` or `FAIL … 0x…` after each;
4. stop the prefix's server (`wineserver -k`) before it exits.

A PASS is `step 3: Characters.Load` followed by `ok` (`expect_output`, as a
regex) with no `FAIL Load`. It takes minutes and a display, so it goes
through `heavy-run` with a generous `timeout`.
