# Is it done already? `brighella queue-check`

A queue of tasks — a plan, a handoff note, a to-do list — goes stale: a pull
request gets rebased or filed, a branch merged, a document written, and the
line stays in the queue. Offering such a task again wastes the time of the
person who has to say "that's done". `brighella queue-check` reads the queue
and, for every item, looks at the signs it names:

| verdict        | meaning |
|----------------|---------|
| `already done` | every sign says done |
| `partly done`  | some signs say done, others not; or a pull request is open but not merged / not rebased |
| `not done`     | every sign says not done |
| `can't check`  | a sign could not be read (no network, no such repository, a branch that is nowhere): the reason is given — it is **never** taken for "not done" |

```text
brighella queue-check FILE [--fetch] [--json] [--gh PATH]
```

* `--fetch` — `git fetch --all --prune` in every local repository the queue
  names, first. Without it the remotes are as they were last fetched, and
  the report says how long ago that was. A fetch that fails makes the signs
  of that repository `can't check`.
* `--json` — the report for programs.
* `--gh PATH` — the `gh` to call (tests give a fake one).

Exit code: `0` — the report (whatever it says); `1` — the report, and at
least one item could not be checked; `2` — bad arguments or a bad queue file.

## Example: three tasks that were done already

On 26.12.2026 three tasks were offered although each had been done:
rebasing the Shelly-ALPM pull request, filing the waywallen `--page` pull
request, and writing up the MIDletPascal compiler in Arlecchino's docs.
[queue-check.example.toml](queue-check.example.toml) names their signs:

```text
$ brighella queue-check docs/queue-check.example.toml
queue-check: docs/queue-check.example.toml — 3 items: 2 already done, 1 partly done, 0 not done, 0 can't check

partly done   Rebase the Shelly-ALPM pull request on development
  ~ pr Seafoam-Labs/Shelly-ALPM#2339: #2339 open, 28 commits behind development now — gtk: make the transaction confirmation dialog translatable

already done  waywallen: open the UI on a page with --page
  + pr from wehrwolfmann:ui/start-page in waywallen/waywallen: #527 open (filed) — ui: open on a page with --page and switch pages over D-Bus

already done  Write up how the MIDletPascal compiler works
  + file ~/Projects/arlecchino:docs/midletpascal.md at main contains "recursive-descent parser": found in main, line 5
```

The Shelly pull request had been rebased, and its base moved on by 28
commits since: the task "rebase it" is not "do it from scratch", and the
report shows by how much. With `at = "origin/main"` the third item reads
`not done — no such file at origin/main`: the write-up was in the local
`main` only, 251 commits ahead of the published one. Both are true; the
sign says which one the item means.

## The queue file

### TOML (`*.toml`)

```toml
[[item]]
title = "Rebase the Shelly-ALPM pull request on development"
pr = "Seafoam-Labs/Shelly-ALPM#2339"
want = "rebased"

[[item]]
title = "Merge the land fixes"
branch = "~/Projects/brighella:fix/land"
into = "main"                      # default: a remote's HEAD (origin first), else main, master

[[item]]
title = "Docs for the compiler"
file = "~/Projects/arlecchino:docs/midletpascal.md"
contains = "recursive-descent parser"
at = "main"                        # default: the working tree
```

An item has a `title` and any of these signs (several signs in one item are
all checked):

| key | value | done when |
|-----|-------|-----------|
| `pr` | `owner/repo#N` (or its link) | merged; `want = "open"`: filed (open or merged); `want = "rebased"`: merged, or open and 0 commits behind its base (GitHub's compare) |
| `pr_head` | `owner/repo@user:branch` | as `pr`, for any pull request from that head (all states, read page by page) |
| `issue` | `owner/repo#N` | closed as completed (closed as not planned: not done); a pull request behind the number is checked as one |
| `branch` | `repo-path:branch` | the branch is merged into `into`: an ancestor of it; or its content is already there (squashed, rebased — `git merge-tree` changes nothing); or every commit is there by patch (`git cherry`). Some commits there: partly done |
| `into` | a revision | for `branch` and `commit`; tried as given, then as `<remote>/<into>` of every remote (`origin` first) |
| `commit` | `repo-path:sha` | the commit is in the repository; with `into`, in `into` (or the same patch is) |
| `file` | `repo-path:path` | the file is there |
| `contains` | text | the file holds the text (exactly, case and all) |
| `at` | a revision | read the file at it (`git show rev:path`) instead of the working tree |
| `want` | `merged` \| `open` \| `rebased` | what counts as done for `pr`, `pr_head`, `issue` |

`repo-path` is any checkout (`~/` allowed). The branch is looked for locally
(`refs/heads/`) and on every remote (`refs/remotes/<remote>/`, by the
remote's full name); the best of them
counts. A branch found nowhere is `can't check`: it may have been deleted
after the merge, or never fetched. A commit that is not in the repository is
`not done`, with the time of the last fetch.

Unknown keys, a `want` without a pull request, `into` without a branch or a
commit, `contains`/`at` without a file are refused (exit 2).

### Markdown and text

In a Markdown file (any name but `*.toml` and `*.txt`) every list item is a
task: `- `, `* `, `+ `, `1. `, with or without `[ ]`/`[x]`. In a `*.txt` file
every line that is not empty and not a `#` comment. Other lines (headings,
prose) are not tasks.

The signs of a line: the keys above as code spans `` `key=value` ``, GitHub
links to pull requests and issues, and bare `owner/repo#N` (an issue or a
pull request, whichever it is):

```markdown
- [ ] Rebase Shelly `pr=Seafoam-Labs/Shelly-ALPM#2339` `want=rebased`
- [ ] waywallen --page: https://github.com/waywallen/waywallen/pull/527 `want=open`
- [ ] MIDletPascal write-up `file=~/Projects/arlecchino:docs/midletpascal.md` `contains=recursive-descent parser`
- [ ] Something with no sign
```

The key spans are taken out of the title; a line with no sign is `can't
check — no sign to check`, so a queue shows which items say nothing about
how to tell they are done.

## GitHub

Through `gh api`, tried again after a pause when the network drops it (as
`inbox` and `notifications` do). An error — no network, 404, a rate limit —
is the item's `can't check` with gh's words. A list of pull requests by head
that breaks off half-way is `can't check`, never the part that was read.
