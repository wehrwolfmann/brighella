# Merged changes in other projects: `upstream-main`

A pull request to another project is not finished when it says "Merged". The
maintainer may have squashed it, rewritten it, merged it into a branch that
does not build, or reverted it a week later. `upstream-main` checks the
other project's branch itself: is our change still there, and does it work
there?

```sh
brighella upstream-main --config FILE [--only NAME]… [--build] [--json] [--work-dir DIR]
```

- `--only NAME` — only this check (repeat it, or give `a,b`).
- `--build` — also run the heavy part of every check (`[check.build]`).
- `--json` — the whole report as JSON on stdout.
- `--work-dir DIR` — where the clones are kept (default
  `~/build/upstream-main`, or `[tools] work_dir`).

A working example with real merges is
[`upstream-main.example.toml`](upstream-main.example.toml).

## The file

One `[[check]]` per merged change (a file with none is refused):

```toml
# build = true            # run every check's build, as --build does

# [tools]
# heavy_run = "heavy-run" # the build queue the build runs through ("" = directly)
# work_dir = "~/build/upstream-main"

[[check]]
name = "dde-calendar-545"                 # letters, digits, . _ - (a directory name)
repo = "https://github.com/linuxdeepin/dde-calendar"
ref = "master"                            # default: the project's default branch
pr = "https://github.com/linuxdeepin/dde-calendar/pull/545"   # for the report
# forge = "gitlab"                        # when the URL does not say it

[[check.contains]]
file = "src/calendar-service/assets/dde-calendar-service.desktop"
text = "OnlyShowIn=Deepin;DDE;"

[[check.commit]]
sha = "066eaf81c8bf6e804f29c385b1f23e8a95b6a054"

[check.build]
command = "true"
verify = "desktop-file-validate src/calendar-service/assets/dde-calendar-service.desktop"
expect_exit = 0
# expect_output = "…"
timeout_s = 600
# auto = true             # run this build even without --build
```

The checks go from the cheapest proof to the heaviest. The branch is
resolved to its head commit once, and every light check of a `[[check]]`
reads that same commit.

### `contains` — a line the change left (or removed)

| key | meaning |
|---|---|
| `file` | a file of the branch |
| `dir` | instead of `file`: any file directly in this directory (not its subdirectories, at most 60) |
| `text` | a plain substring that must be there |
| `regex` | instead of `text`: a regular expression (Rust `regex` syntax; `(?m)^…$` for whole lines) |
| `absent` | `true`: the text must NOT be there — a line the change removed |

A file that is not in the branch fails the check (our change was in it).
Read through the forge's API, no clone.

### `commit` — our commit is in the branch's history

| key | meaning |
|---|---|
| `sha` | a full or abbreviated SHA: the repository must have it, and it must be an ancestor of the branch's head |
| `title` | instead of `sha`: a commit with this title among the newest `depth` commits of the branch. GitHub's squash suffix ` (#123)` is allowed, nothing else |
| `depth` | how many commits a title search reads (default 300) |

A squash-merge leaves our SHA out of the branch: check the merge commit's
SHA, or the title, which survives a squash. Through the API, no clone.

### `build` — it builds and works

A shallow clone at `<work_dir>/<name>`, kept between runs: each run fetches
again (`git fetch --depth 1`) the very commit the light checks read — by its
SHA, so a branch that moves on meanwhile does not change what is built —
resets to it and removes untracked files, but keeps ignored ones (a `build/` directory in
`.gitignore` survives, so a build may be incremental). Then, in the clone:

1. `command` — `sh -c`, through the build queue (`heavy-run` by default). A
   non-zero exit is `FAILED`; its output is in `<work_dir>/<name>.build.log`.
2. `verify` (optional) — `sh -c`, through the build queue: a test, a
   validator (`desktop-file-validate`, `appstreamcli validate`), the program
   itself. Its exit code must be `expect_exit` (default 0) and its output
   (stdout and stderr) must contain `expect_output` if given. Its output is in
   `<work_dir>/<name>.verify.log`.

Each step may take `timeout_s` (default 3600); a step still running then is
stopped with its whole process group and fails the check. A step that exits
but leaves something running in its group (`server &`) has it stopped too,
and its output is not waited for past the deadline.

A server that will not give a commit by its SHA gets the branch fetched
instead; if its head is no longer the commit the light checks read, the build
line is `error` ("the branch moved on … run again"), never an `ok` about
another commit.

Builds are heavy, so they run only with `--build`, `build = true` at the top
of the file, or `auto = true` in the check's `[check.build]`. Otherwise the
report lists them as `skipped`. A check whose only line is a skipped build
proved nothing: it is `unverified`, not `ok`.

## Forges

| repo | read through |
|---|---|
| `https://github.com/OWNER/REPO` | `gh api` (its login and rate limit; `gh` must be installed and logged in) |
| any other `https://HOST/GROUP/…/PROJECT` | the GitLab REST API (v4) with `curl`; `GITLAB_TOKEN` is sent if set (on stdin, not on the command line) |
| a path (`/…`, `./…`, `../…`, `~/…`) or `file://` URL | `git` itself; a relative path is taken from the directory Brighella runs in |

`forge = "github"` or `forge = "gitlab"` overrides the guess from the host
(a GitHub Enterprise or a GitLab on a host named otherwise). A GitHub
Enterprise host is passed to `gh api --hostname`, so `gh` must be logged in
there too (`gh auth login --hostname HOST`). Every request
has a timeout (60 s; a fetch 10 min) and is tried once more after a pause
when the network stumbles; a login or rate-limit refusal (401/403) is not
retried.

## Verdicts

Every line of the report is one of:

- `ok` — the branch holds what it must.
- `FAILED` — the branch is not what it must be: the text is not there (or
  still there), the commit is not in its history, the build or the verify
  command failed. The reason follows.
- `error` — the branch could not be read: the network, the forge, a missing
  tool, a fetch that failed. This is never a verdict about our change.
- `skipped` — a build in a light run.

A check is `FAILED` if any line failed; else `BLIND` if a negative control
passed (below); else `error` if any line could not be read; else
`unverified` if no line said `ok` (only skipped builds); else `ok`.

## Every check proves it can fail

Each check runs negative controls next to its own lines, as all of
Brighella's checks do:

- `contains`: the first file it read is searched for a text made at run time
  (no file, not even this documentation, can hold it);
- `commit`: the branch's commits are searched for a title made the same way;
- `build`: the verify command's real exit and output are judged against an
  output they cannot have.

Each control must get `FAILED` (the text report shows it as `ok control …`;
in `--json` a control's `status` is its raw verdict, which must be
`FAILED`). A control that passes means the check would say `ok` to anything,
so the check is `BLIND` and its `ok`s prove nothing.

## Output and exit codes

The text report lists each check with its branch and head commit, the PR,
its lines and its controls, then one summary line:

```
ok      cachyos-installer-68  https://github.com/CachyOS/New-Cli-Installer master@f309e92a
                              https://github.com/CachyOS/New-Cli-Installer/pull/68
          ok      contains net-profiles.toml: "\"haruna\""
          ok      contains net-profiles.toml: no "baka-mplayer"
          ok      commit title "profiles: replace baka-mplayer with haruna in LXQt"
          ok      control contains: net-profiles.toml: a text no file holds
          ok      control commit: a title no commit has
upstream-main: 1 ok, 0 FAILED, 0 BLIND, 0 error, 0 unverified of 1 checks (light)
```

While it runs, the first line of each check also goes to stderr.

`--json` prints `{"checks": [...], "summary": {"ok", "failed", "blind",
"error", "unverified", "builds"}}`; each check has `name`, `repo`, `ref`, `sha`, `pr`,
`status`, `items` and `controls` (each `{kind, what, status, reason}`).

| exit | meaning |
|---|---|
| 0 | every check `ok` |
| 1 | a check `FAILED` |
| 4 | a check `BLIND` (none failed) |
| 3 | a check could not be read (none failed or blind) |
| 5 | a check `unverified`: it proved nothing (run it with `--build`) |
| 2 | a bad command line or file (a file with no `[[check]]` too) |
