# Before a release: `brighella release-check`

One command for everything a release of ours needs checked, the same for
every project; what differs between projects is a small TOML config.

```sh
brighella release-check --config docs/release-check.arlecchino.example.toml --dry-run
brighella release-check --config FILE                       # every step
brighella release-check --config FILE --only tree,versions,changelog,tag
brighella release-check --config FILE --after --only tag    # after `git tag -s` and the push
brighella release-check --config FILE --version 2.1.1 --json
```

The repository is only read. The project's own commands (`[[step]]`) are the
only steps that write anything — what they write themselves, a build in
`target/` — and their logs go to `log_dir`, outside the repository. A
`log_dir` inside the repository is refused (exit 2): the logs would make the
tree dirty.

## Steps

| step | OK when |
|---|---|
| `tree` | `git status` shows no changed file (and no untracked one unless `allow_untracked`); the branch is `branch`; it is neither ahead of nor behind `remote/branch` (as of the last fetch, or after one with `fetch = true`); every local branch matching `must_merge` (globs: `feat/*`) is merged into it |
| `versions` | the version is in every chosen `Cargo.toml`, the PKGBUILD's `pkgver` and the newest `<release version=…>` of each metainfo; otherwise each other version is named with its files: `expected 2.1.0; 2.0.0 in Cargo.toml (arlecchino), packaging/arch/PKGBUILD` |
| `changelog` | CHANGELOG has a `## …` heading naming the version (`[2.1.0]`, `2.1.0`, `v2.1.0`, not `12.1.0`) with a date `YYYY-MM-DD` and without "Unreleased", and no entries are left in an "Unreleased" section above it; before the release it says how many entries still wait under Unreleased |
| `tag` | before (default): the tag (`v{version}`) exists neither here nor on the remote (`git ls-remote`). With `--after` / `stage = "after"`: it exists here and on the remote, is annotated and `git tag -v` accepts its signature (a note when the branch has moved past it) |
| `merge-sanity` | `brighella merge-sanity --repo REPO [--since REV]` finds nothing; SKIPPED with the reason when this brighella has no such subcommand (until `steps/inbox` is merged) |
| each `[[step]]` | its command (`sh -c`, through the build queue `heavy-run`, in `dir`, with `env`) exits 0 within its time limit; FAILED names the exit code and the last line of output, the table names the log |
| `tree-after` | added after the steps when any command ran (a `[[step]]` or merge-sanity): `git status` again, nothing new may be left, and a file already dirty before must keep its bytes — FAILED names the files the steps left behind |

The end is one table and the exit code: 0 when nothing FAILED (SKIPPED is not
a failure), 1 when something did, 2 for a bad config or arguments.
`--dry-run` prints the same table with what each step would check or run
(the exact command line, its directory, time limit and log) and runs
nothing. `--only` takes step names, repeated or comma-separated.

## Config

```toml
[project]
name = "Arlecchino"
repo = "~/Projects/arlecchino"
version = "2.1.0"                # --version overrides it
branch = "main"                  # not checked when left out
remote = "origin"                # the default; "" checks no remote
# fetch = false                  # true: git fetch the remote first
# tag = "v{version}"
# stage = "before"               # or "after" (--after)
must_merge = ["feat/*"]          # local branches that must be in `branch`
# allow_untracked = false
log_dir = "~/build/release-check/arlecchino-2.1.0"   # the default: ~/build/release-check/<name>-<version>
# heavy_run = "heavy-run"        # "" runs the commands directly
timeout = "30m"                  # of a step without its own; 90s, 10m, 1h or seconds

[versions]
cargo = "published"              # workspace (default) | published | root | none | ["a/Cargo.toml", …]
changelog = "CHANGELOG.md"       # the default when it exists
pkgbuild = "packaging/arch/PKGBUILD"
metainfo = ["data/app.metainfo.xml"]

[merge_sanity]
# enabled = true
since = "v2.0.0"

[[step]]
name = "test"
run = "cargo test --locked --workspace --no-fail-fast"
timeout = "90m"
# dir = "rust"                   # relative to repo
# env = { BRIGHELLA_STRICT = "1" }
# heavy = true                   # false: not through the build queue
```

`cargo = "workspace"` holds the root package and every member of
`[workspace] members` (`dir/*` expanded, `exclude` respected,
`version.workspace = true` read from `[workspace.package]`) to the version;
`published` leaves out the crates with `publish = false` (internal crates
with versions of their own). Step names are words without `/` or blanks and
must not repeat each other or a built-in step. Unknown keys are refused.

`docs/release-check.arlecchino.example.toml` is the working config for
Arlecchino 2.1.0: its CI jobs (fmt, the GUI build, the test helpers, the
tests), clippy with `-D warnings`, `cargo brighella` and the release build.
