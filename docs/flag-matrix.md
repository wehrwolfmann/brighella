# `brighella flag-matrix` — is every flag of a script heard?

```
brighella flag-matrix --config FILE [--repo DIR] [--show-plans] [--json]
```

A script that quietly drops a flag in some combination looks right in every
single run. Rexon's `scripts/check` turned the virtual machines off for
scenarios named one by one (`--with-vm login-basic` ran without them) and
said nothing.

`flag-matrix` runs the script in its plan-only mode for every combination of
the flags of the config (up to `max_flags` at once) with every set of
positional arguments, and compares the plans. A plan is the exit code and
the output (stdout and stderr) without the lines `ignore` matches.

- **SILENT** — adding a flag to a combination did not change the plan: the
  flag was ignored there. A combination the script refuses already (exit ≠
  0) is not compared: one more flag on a refusal says nothing. `[[noop]]`
  names the flags allowed to change nothing, and when.
- **CASE** — a combination of `[[case]]` did not end with its `exit`, its
  output lacks a `contains` string or has a `not_contains` one.

The script must have a plan-only mode: its own flag (`dry_run_flag`, passed
in every run) or environment variables (`dry_run_env`) when it has no flag.
A config with neither is refused: the script would really run. A run still
going after `timeout` seconds (default 60) stops everything: the plan-only
mode is probably not on.

## Config

```toml
script = "scripts/check"            # relative to --repo (default: the config's folder)
dry_run_flag = "--plan"             # or: dry_run_env = { CHECK_PLAN_ONLY = "1" }
base = []                           # arguments of every run, first
flags = ["--with-vm", "--no-build", ["--out", "x"]]   # a flag with a value: a list
positionals = [[], ["login-basic"], ["login-basic", "settings"]]
max_flags = 3                       # default: all at once too
timeout = 60
ignore = ["^out=", "^started "]     # lines that differ from run to run

[[noop]]                            # --no-build may change nothing with --list
flag = "--no-build"
when = ["--list"]

[[case]]
args = ["--with-vm", "login-basic"]
exit = 0
contains = ["with_vm=1"]
not_contains = ["with_vm=0"]
```

Example for Rexon's `scripts/check` (its `--plan` / `CHECK_PLAN_ONLY=1` mode):
[flag-matrix.rexon-check.example.toml](flag-matrix.rexon-check.example.toml).

## Output

```
flag-matrix: scripts/check — 8 runs (plan only: CHECK_PLAN_ONLY=1)
  SILENT: --with-vm changed nothing with [login-basic] (the same plan as without it)
  SILENT: --with-vm changed nothing with [--no-build login-basic] (the same plan as without it)
  CASE [--with-vm login-basic]: no "with_vm=1" in the output
3 finding(s)
```

`--show-plans` prints the plan of every combination as well; `--json` gives
the findings as JSON.

Exit codes: 0 nothing found, 3 findings, 1 the script could not be run or
timed out, 2 usage or a bad config.

The tests run a small sh script under `target/` that drops `--vm` when
scenarios are named, and the same script without that bug.
