# `brighella codex-learn` — what Codex keeps finding, by kind

```
brighella codex-learn [--repo OWNER/REPO]… [--examples N] [--gh PATH] [--json]
```

Codex reviews every pull request of ours. `codex-learn` reads all its
review comments in the repositories asked (`wehrwolfmann/brighella` by
default; `--repo` again for more) and sorts each into a kind of
[`pre-review`](pre-review.md), so we know which kinds the robot still has to
learn and which ones it was taught and still misses.

What it reads, through `gh api`, page by page:

* `repos/R/pulls/comments` — every review comment; a note is a comment of
  `chatgpt-codex-connector[bot]` that opens its thread (no
  `in_reply_to_id`);
* `repos/R/pulls?state=all` — when each pull request was opened and merged.

A note goes into a kind by plain word rules over its **title** (the bold
first line, what Codex asks to change); only when no rule takes the title
are its words read — the text tells the consequences, and those look alike
across kinds. No model, nothing guessed: a note no rule takes stays in no
kind.

## The table

```
codex-learn: 108 Codex notes in wehrwolfmann/brighella; 54 sorted into kinds, 54 in none
kind                     notes    again-after     missed-by  pull requests
                                      a merge    pre-review
first-page                   8              5             0  brighella#37 brighella#44 …
…
Came back after a merge (pre-review did not stop them):
  first-page: brighella#44 (after #37), …
In no kind — candidates for new kinds (15 of 54, newest first):
  brighella#69 src/live_numbers.rs:240  Bound output captured from count commands
```

* **notes** — how many notes of the kind, and in which pull requests;
* **again after a merge** — notes in a pull request opened after an
  earlier pull request with the same kind had been merged: the fix was on
  main, the mistake came back;
* **missed by pre-review** — notes made after `pre-review` looked for the
  kind (the first fourteen kinds since #63; `new` for the kinds not yet
  merged): each is a miss of the rules, worth a look at why;
* **in no kind** — the candidates for new kinds, newest first, `--examples
  N` of them in the text (all in `--json`).

`--json` gives the same with every note of every kind (`items`).

Exit codes: 0 — the report; 1 — a list could not be read whole (no
network, a page that failed, more pages than allowed): an error, never an
empty or short report; 2 — bad arguments.

When a kind of note keeps coming with no kind for it, it becomes a rule of
`pre-review` (with a test that catches it and one that does not) and a
word rule here.
