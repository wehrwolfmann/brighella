# Bringing the installed tools up to Arlecchino: `brighella tools-refresh`

The checks run the shared `arlecchino` binary and the installed
`midp-rt.jar`; when Arlecchino's main changes they fall behind, and somebody
rebuilds and copies them by hand. `tools-refresh` does that with a backup and
a check, and puts the old copies back when the check is red.

```bash
brighella tools-refresh --dry-run    # the plan: builds, what differs, backups, suites
brighella tools-refresh              # do it
brighella tools-refresh --config FILE
```

The config (default `~/.config/brighella/tools-refresh.toml`):
[tools-refresh.example.toml](tools-refresh.example.toml) — Arlecchino's
checkout, the binary for `~/build/teach-arl/arl-bin/arlecchino`, midp-rt for
`~/.arlecchino/engines/midp-rt.jar` and `~/build/teach-arl/rt/midp-rt.jar`,
then the suites `midp-rt-fresh-installed` and `game-regressions`.

## What a run does

1. The source must be a git checkout without uncommitted changes to tracked
   files (`require_clean = false` allows them, with a note): what is
   installed is a build of its HEAD, which the report names.
2. Every `[[tool]]` is built in the source through `heavy` (default
   `["heavy-run"]`), its output in `log_dir/build-NAME.log`. A tool with
   `fresh = "midp-rt"` is built only when `midp-rt/build/midp-rt.jar` is
   missing or older than its sources — the rule of the `midp-rt-fresh`
   suite kind. A cargo build is always run (it does nothing when current).
   A build that fails, or leaves no `built` file, stops the run with the end
   of its log: **nothing is replaced**.
3. Every installed copy is compared with the build **by content**. Only a
   copy whose bytes differ is replaced; when none differs the run is done
   (up to date) and no suite runs.
4. The old copy is kept as `<file>.before-<date>` (`-2`, `-3` … when the name
   is taken), the new one put in with `install -m MODE` into a temporary file in the
   same folder and then an atomic rename: never written in place, so a running
   binary is not disturbed, and an install that breaks off (a full disk)
   leaves the old file as it was and removes its temporary file.
5. The suites run: `brighella j2me-check --config CORPUS --suite NAME…`
   through `heavy`, output in `log_dir/suites-DATE.log`. Green — done. Red —
   every replaced copy is put back from its backup (the backup stays), and
   the report shows the suite's FAILED/BLIND lines: why.

`--dry-run` builds nothing and writes nothing: the HEAD, the builds that
would run (and whether the existing build is older than the HEAD commit, so
the comparison after it may differ), what differs now, where the backups
would go and the suite command.

## Exit codes

0 — up to date, or updated with green suites (dry run: the plan shown);
1 — no verdict: a build failed or left nothing, a backup or install failed,
the source is dirty, or the suites were red and a copy could not be put back
(the report names every file still the new build); 2 — bad arguments or
config; 3 — the suites were red and every old copy is back.

## Tests

On temporary folders with a fake build script, a fake `heavy-run` that logs
its calls and a fake `brighella` whose suites go red on demand: an update
with backup and the exact suite command; a second run that finds nothing to
do; the control — a broken build and a build that leaves nothing must not
replace the working file; red suites put the old file back; a dry run
changes nothing; a dirty source is refused; a current midp-rt is not built
again.
