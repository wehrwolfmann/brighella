# Facts for an answer to a person: `brighella reply-facts`

When someone asks a question in an issue or pull request — "how did you
measure this?", "don't you miss exit code 2?" — the answer needs facts: what
exactly was asked, what we said and promised before, where the things named
are in our code, what we did since, and numbers measured before and after.
Gathering that by hand costs time, and a number typed from memory is how a
wrong figure ends up in public. `brighella reply-facts` gathers it all into
one summary; the answer is then written around the summary, and the draft is
checked against it.

```text
brighella reply-facts OWNER/REPO#N [--config FILE] [--repo DIR] [--draft FILE] [--no-run] [--json] [--gh PATH]
```

The target is `OWNER/REPO#N` or a GitHub link to the issue or pull request.
It only reads: nothing is posted, nothing in the checkout changes.

## What the summary holds

1. **Asked** — the last comment of a person who is not us (the `gh` user and
   the `us` of the config; bots do not count): its sentences ending in `?`
   and the lines it quotes, and whether we have answered after it.
2. **What we said before** — each comment of ours, short, with the promises
   in it: sentences with `I'll`, `I will`, `we'll`, `we will`, `we're going
   to`, `we're switching`, `next release`, `научим`, `сделаем`, `исправлю`, ….
   Each promise is matched against the commits on every branch of the
   checkout, from a week before that comment on (an answer often promises
   what is committed but not pushed yet): a code span or an identifier-like
   word of the promise (`$sf$`, `giving_up_stubs`, `fix/x`) in the commit
   message, or two of its longer words. It is **done** (a pushed commit),
   **done locally, NOT pushed**, or **OPEN**.
3. **Named in the question, and where it is** — code spans, flags
   (`--semdiff`), file names, identifiers (`snake_case`, `camelCase`,
   `call()`), exit codes (`exits with code 2` → the places that test or
   report that code), versions, proper names said inside a sentence, and the
   `terms` of the config: every hit counted, the first six shown as
   `path:line: text`, code under `src/` before tests and docs.
4. **Ours since our last answer** — commits on every branch (★ those that
   name something the question names; pushed or not), local branches
   touched and how they stand against their upstream, pull requests updated,
   and how far the checked-out branch is ahead of its upstream (done, but
   people cannot see it).
5. **Numbers** — from files only, see below.
6. **Draft check** — with `--draft FILE`, see below.

## Numbers: `[[run]]`

```toml
# ~/build/sf-drift/reply-facts.toml
repo = "~/Projects/arlecchino"          # the checkout (or --repo)
us = ["other-login"]                     # more logins that are us
terms = ["semdiff", "giving_up_stubs"]   # more names to look up
facts = ["~/build/sf-drift/notes.txt"]   # files whose numbers count as sourced

[[run]]
name = "main"                            # a column of the table
summary = "~/build/sf-drift/check-main/suite/summary.md"

[[run]]
name = "fix"
summary = "~/build/sf-drift/check-fix/suite/summary.md"
command = ["brighella", "j2me-check", "--config", "~/build/sf-drift/corpus-fix.toml", "--suite"]
heavy = true                             # through heavy-run
timeout_s = 14400                        # 4 h by default
cwd = "~/build/sf-drift"
```

A run's `summary` is the `summary.md` of `j2me-check --suite` — the total of
every variant (`isolated/whole-tree/still failing/semdiff`) and of the
negative control, and every cell of the `engine-order.md` tables it links —
or any JSON file, whose numbers are keyed by their path (`a.b.0.c`). With a
`command` the run is made first (not with `--no-run`): a command that fails
and leaves no fresh summary is an error; one that exits non-zero but writes
its summary (j2me-check does when a claim fails) is noted. A run whose
summary is not there yet is **not ready**: named, left out of the table,
never filled in.

The table puts the ready runs side by side, the totals first, then only the
rows whose values differ; `Δ` is the change from the first ready run to the
last, part by part. Every row names its source files as footnotes.

## The draft check

Every number of the draft is looked up in the sources: the ready runs (whole
values and their parts), the thread itself, and the `facts` files.

- **number** — a quadruple (`12/4/3/56`, spaces and `**` allowed) or a
  number that is in no source. Numbers inside words (`N9`, `240x320`,
  `$sf$rethrow0`), links, references (`#30`) and dates (`24.12`) are not
  checked.
- **stale** — found only in a run between the first and the last: a later
  run replaced it. The warning says what the last run has for the same key.
- **promise-open** — the draft promises something no commit since the
  question keeps.
- **promise-done** — the draft promises something a commit already does:
  say it is done (and push it, if the commit is local).
- **promise-unknown** — git failed while reading the commits: whether the
  promise is kept is unknown (a failure is not "open").
- **branch** — a code span that names a branch (`fix/…`, `feat/…`,
  `steps/…`) that does not exist, or exists only locally: people cannot see
  it.
- **path**, **flag** — a path or `--flag` in a code span that is not in the
  checkout (or, for `~/…` and `/…`, on disk).

## Exit codes

| code | meaning |
|---|---|
| 0 | the summary is complete (and the draft, if any, agrees with it) |
| 3 | the draft disagrees with the summary: see the warnings |
| 1 | something could not be read: the thread (no network is an error, never an empty summary), the pull list, a run, a facts file |
| 2 | bad arguments or config |

`--json` prints the same summary as JSON.
