# `brighella pre-review` — Codex's old findings, looked for before the PR

```
brighella pre-review [--repo DIR] [--base REV] [--head REV] [--json]
brighella pre-review --replay [--repo DIR] [--gh-repo OWNER/REPO] [--gh PATH] [--json] PR|FROM-TO…
```

Codex reviews every pull request of ours and keeps finding the same kinds of
mistakes. `pre-review` looks for those kinds in a branch **before** the pull
request is opened, so the review that follows has less to say.

It reads the changes of the branch: `git diff` from the merge base of
`--base` (`origin/main` by default) to `--head`, or, without `--head`, to
the working tree, with Rust files not yet added counted whole. Only the
**added lines of Rust files** are looked at, each with its file around it
(its function, its loop, its neighbours). Test code (`#[cfg(test)]`,
`#[test]`, `tests/`, `…/tests.rs`) is skipped except by `shell-quote`, whose
mistakes live in the fake scripts of tests.

Every finding is `file:line [kind] why`, the line itself, and where Codex
found one like it (`before: #58 src/land.rs «…»`). The exit code is 0 with
no findings, 1 with findings, 2 when the diff could not be read.

Run it before every pull request (CONTRIBUTING.md). A finding is a question,
not a verdict: fix the line, or say why it is right where it stands:

```rust
// pre-review: allow swallowed-error — the log is best effort, the run must go on
let _ = writeln!(log, "{line}");
```

The comment goes on the line or in the comment lines right above it, names
one or more kinds (`allow first-page, look-alike — …`) and needs a reason
after `—`, `--`, ` - ` or `:`; an allow without a reason silences nothing.

## The kinds

| kind | what it catches mechanically | Codex found it in |
|---|---|---|
| `first-page` | a page size (`per_page=`), `--limit N` to `gh`, GraphQL `first:/last: N` (N > 1) without `pageInfo`/`hasNextPage`, a page loop with a cap (`for _page in 0..15`), a GitHub list endpoint (`/comments`, `/check-runs`, `/status`, `/commits`, …) read with one `.api(` call — unless the function reads on (`api_pages`, `paginate`, `hasNextPage`) or tells the list may be cut (`truncat…`, `INCOMPLETE`, `more than`, `len() >=`) | #37 ×3, #44, #58, #59 ×2 |
| `incomplete-as-complete` | a `truncated`/`partial`/`capped`/`cut` variable of the function that is not weighed in the 8 lines before `::Complete` / `complete = true` | #49 |
| `unknown-as-zero` | `let x = ….unwrap_or(0);` and then `x > 0` / `x == 0` | #39 (#47) |
| `swallowed-error` | `let _ =` or `.ok();` on `writeln!`/`write!`/`write_all`/`flush`/`fs::write`/`rename`/`copy`/`set_permissions` — not into a `String`, not to stderr/stdout | #52 |
| `stale-state` | an «inside» flag (`open`, `inside`, `in_*`, `*_open`) set while reading `.lines()` and never cleared; a `Some("completed") =>` verdict in a function that reads a `commit_sha` but never compares it with the head | #59, #58 |
| `look-alike` | identity by `.headline ==`/`.authored ==`; `patch-id --stable`; a header-like key (`MIDlet-Name`, `Content-Type`) looked up with `.get(` in its exact case; numbers through `f64` in a file that compares with a tolerance | #58 ×2, #40, #36 |
| `relative-cwd` | a path turned into a string (`display()`, `to_string_lossy()`) and put into argv/vars, in a function that starts a program in another directory (`current_dir`, `cwd`, `run(…, Some(dir))`), with nothing made absolute | #36, #51 |
| `path-by-slash` | `if …contains('/')` / `starts_with('/')` / `starts_with("~/")` next to `is_file`/`exists`/`Path::new`/`file://` | #40, #38 |
| `name-collision` | in a loop, a `file_stem()`/`file_name()`/`stem_of(` used as an output path (`join`) or a map key | #34 |
| `non-atomic-replace` | `fs::copy`/`fs::write`/`File::create`/`install(` to a `dest`/`target`/`installed` path in a function with no `rename(`, temporary or `.part` file | #60 |
| `env-vs-config` | `env_remove("X")` with no `.env("X", …)` in the function (Cargo also reads `CARGO_*` from `.cargo/config.toml`) | #60 |
| `overwrite-key` | `map.insert(key, …);` in a loop, the old value dropped, the key pieced together from text (`format!`, slices, splits, `strip_prefix`), and no `contains_key`/`get`/`entry` | #60 |
| `shell-quote` | a `format!`/`write!` string that is a shell script (`#!/bin/sh`, `cd`, `cat`, `echo`, `$(`, …) with a placeholder in hand-made `'{…}'` quotes, or a path-like one (`{dir}`, `{path}`, `{}` of a `.display()`) with no quotes at all; `shell_quote` near it makes it right | path-robust on main (tests of j2me_parity, land, notifications, upstream_status, weblate_watch) |
| `guessed-parse` | `starts_with`/`strip_prefix` of a whole conflict marker (`>>>>>>>` with no space after it); `rfind(" (")`/`split_once('(')` in a function reading `.lines()` of another program's output | #58, #60 |
| `swallowed-failure` | a read or a process (`fs::…`, `read_dir`, `.output()`, `Command::new`, or a function of the file that starts one) whose failure quietly becomes «nothing»: `let Ok(..) = … else { continue / return }` with no error said in the `else`; `if let Ok(..) = …` with no `else`; `.unwrap_or_default()` / `unwrap_or("")` / `unwrap_or(0)` right on its result | #65 ×3, #68 |
| `pipe-wait` | `try_wait()` / `wait()` on a child whose stdout or stderr is `Stdio::piped()`, with nothing reading the pipe between `spawn()` and the wait (no `stdout.take()`, reader thread, `wait_with_output`) | #69, #38 |
| `silent-cap` | `.take(N)` / `.truncate(N)` (a number, a CONSTANT, a `*max*`/`*limit*` name) on a list that is sorted only after the cut, or in a function that never says what was left out (`omitted`, `more than`, `total`, `shown`, `saturating_sub`, `len() >`) — not text (`chars()`), not a loop that keeps nothing (a look-back window) | #68, #61 |
| `stale-output` | a program run (`Command::new`, `.status()`, `.output()`, `run_in(`) and a file read after it as its result, in a function with no freshness check (`remove_file`, `File::create`, `mtime`, `.modified()`); or a `fresh`/`renewed` flag that only the `Err` arms weigh | #68, #75 |
| `origin-only` | a `"refs/remotes/origin/…"` or `"origin/{…}"` string (not our own `--base origin/main` default, not in a file that fetches `origin` itself, not in a function that lists the remotes); `splitn(N, '/')` next to `refs/remotes`/`remote` | #68, #74 |
| `process-per-item` | a process (`Command::new`, or a function of the file that starts one, `git(`, `self.run(`, `gi.pushed(`) inside a loop that fills a list which is truncated, drained, retained or `.iter().take(…)` after the loop | #74 |
| `symlink-walk` | in a tree walk (`read_dir` with a stack, a queue or recursion): `is_symlink()` followed by a bare `continue`; or `read_dir(` in a walk that never says `symlink`/`file_type()` (`is_dir()` follows links) | #65 ×3 |
| `one-axis` | in a function that names both axes (x/left/right and y/top/bottom), a condition comparing only one axis: a containment test (`y >= ay && y + h <= ay + ah`) with no comparison of the other axis within three lines, or a block (`if let Some((top, bottom)) = port { … }`) all of whose comparisons are on one axis | #70 ×2 |

## Holding the rules to Codex's past: `--replay`

`--replay 34-60` reads Codex's review comments on those pull requests
(`chatgpt-codex-connector[bot]`, the first comment of each thread) and, for
each commit Codex reviewed, runs the rules on the diff Codex saw: that
commit against the merge base with the PR's base (`git fetch` brings the
commits it lacks). A note is **caught** when a finding is in its file and
within 5 lines of it, or in the same function. A finding with no note near
it is listed too, once per (PR, file, kind, line text).

On #34–#60 (25.12.2026, 51 notes; Codex was still reviewing #59 and #60):

* **caught 28 of 51** by place; **25 of 51 for the right reason** — three
  were found by another rule in the same function (#34 «Bind resumed
  results», #38 «Keep pipe draining», #38 «Fail builds when the branch
  moved» — a `swallowed-error` or a `name-collision` next to them, not what
  Codex meant);
* by kind (caught for the right reason): `first-page` 7, `look-alike`
  4, `path-by-slash` 2, `relative-cwd` 2, `stale-state` 2, and one each for
  `incomplete-as-complete`, `unknown-as-zero`, `swallowed-error`,
  `name-collision`, `non-atomic-replace`, `env-vs-config`, `overwrite-key`,
  `guessed-parse`;
* **findings with no Codex note near them: 42.** Most are real and Codex
  just did not say so: 13 `shell-quote` in fake scripts of tests (the very
  ones path-robust trips on), 7 `swallowed-error` (`let _ = fs::write`,
  `let _ = stdin.write_all`), 9 more lines of a mistake Codex named once
  (other marker lines in `resolve.rs`, the same query's next connection,
  the same code in an earlier commit), `per_page=100` of a GitLab tree that
  is never paged, `--limit 200` with no check. False ones: about 5 — paging
  handled in another function (`upstream_dupes` ×2), `/proc` lines cut at
  `(` (`machine_health` ×2), an HTTP code of 0 meaning «no answer»
  (`weblate_watch`).

The rules were tightened on this material: `write!` into a `String` is no
swallowed error (82 → 7), our own `--limit` argument is no request, a path in
an error message is no argument, a message with «exit» in it is no script,
`::Complete` and not the enum's declaration, an «unknown» 0 only when it is
compared with 0, a map key only when it is pieced together from text.

### The kinds of #65–#74 on history (26.12.2026)

The eight kinds added after the night of #65–#74 were run on every merged
pull request #50–#74, on the last 30 commits of two other projects of
ours, and replayed on #65, #68, #69, #70 and #74:

* replay: 13 of the 15 Codex notes of these kinds caught for the right
  reason (missed: a one-axis test whose line was older than the PR, and a
  symlink case where another kind fired in the same function);
* history: 22 findings — `swallowed-failure` 9 real, 11 false (best-effort
  scans that skip what they cannot read on purpose: `allow` them with the
  reason), `silent-cap` 1 and `origin-only` 1, both the very lines Codex
  named; the other kinds stayed quiet.

First runs were noisy (46 findings, ~30 false) and the rules were narrowed:
a failure counts only on a read or a process, `unwrap_or_default` only right
on its result, an `else` that says or explains something is a decision, a
retry loop retries; a cap only on a list (not a signature's first three
fields, a window, a history kept); `origin` only in a template and not in a
file that fetches `origin` itself; a process per item only when the list the
loop fills is cut; one axis only with core words of both axes in the
function, closure parameters and sizes left out, and the same area's other
axis checked anywhere in the function counts.

## What stays with Codex

The 23 notes the rules miss need to know what the code means, not how it
looks:

* the meaning of arguments and states: `--tag T` taken as a positional
  (#35), a config with no checks accepted (#38), a check of only skipped
  items reported `ok` (#38), unknown mergeability reported clean and in-progress check runs not counted as pending (#59), empty `uses`/`run` accepted (#60),
  a rollback that failed reported as a verdict (#60), newly ignored tests
  not counted (#60);
* other people's formats and protocols: GitHub Enterprise hosts (#38),
  fork PRs (#44), a reply in an old thread (#45), Weblate pages without
  `count` (#53), pacman's version order (#42), Markdown fences (#59 ×2),
  the clone's folder name leaking into tests (#60);
* processes and time: pipes held open by a grandchild (#38), a branch that
  moved between two reads (#38), state not saved before an early return
  (#42), stale resume logs (#34);
* data flow across functions: a `uses` found before preprocessing (#51),
  a prepared source overwritten by its own dependency (#55), a category
  fixed by the first call merged into one site (#50), `MemAvailable` read
  as 0 in another module (#47), the prefix of a stack cut at a later match
  (#58), placeholders quoted inside quotes (#41).

When Codex finds a new kind that can be told by its look, it becomes a rule
here, with a test that catches it and one that does not.
