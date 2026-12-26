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
`#[test]`, `tests/`, `…/tests.rs`) is skipped except by `shell-quote` and
`exec-busy`, whose mistakes live in the fake scripts of tests.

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
| `exec-busy` | in test code only: `set_permissions(E, …)` with an execute bit (`0o755`, `0o700`, … on the line or the three before it) of a file `E` (`fake`, `bin.join("conky")`) that the same function wrote before (`fs::write(E, …)`, `File::create(E)`) and runs after it: `Command::new(E)`; a script (`#!` in the write) handed to a call that is no file operation, on one line or as an argument line of a split call; a script in `B.join(…)` with `B` put into `"PATH"` — or a script written by a helper (a closure, a function with no test attribute) for its callers to run. Quiet when the file waits out ETXTBSY anywhere (`ExecutableFileBusy`, `ETXTBSY`, `Text file busy`, a `*_busy(` helper), and on files only kept or packed with their mode (no run seen). A parallel test that forks while the file is open for writing keeps a write descriptor of it until its child execs, and the exec answers «Text file busy». The fix: retry on `ErrorKind::ExecutableFileBusy`, or write the file out of process (`test_support::write_script`, `install -m 755`) | Rexon `conky_procs.rs` `failed_start_tells_the_reason_from_log` (fell in a full test-core under load); right: `spawn_retry_busy` in Rexon's `tests/sudo_shim.rs` |

`exec-busy` on our trees (26.12.2026, every file with a `set_permissions`
read whole): Rexon integrate/0.1.5 — 11 findings, all fake tools run by the
test (the conky test that fell, `conky_autostart` ×4, `conky_overlay`,
`de_customization`, `distro_looks_manifests` ×2, `qml_modules_parity`,
`rxn_live_roundtrip_parity`); Brighella main — 3, fixed with the rule;
Arlecchino main — 0. A first, looser draft also took directories,
`File::open` and scripts only packed with their mode: 24 in Rexon, 13 of
them false.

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
