# `brighella land` — ready and merge a stack of our pull requests

```
brighella land --plan [--repo OWNER/REPO] [PR…]
brighella land --apply N,N,… [--repo OWNER/REPO] [--no-codex-ok] …
brighella land --rerequest-reviews [--dry-run] [--repo OWNER/REPO] [PR…]
```

`--plan` only looks; `--apply` merges exactly the list given, in that order,
and stops at the first thing it cannot settle. `brighella land --help` lists
every option; the module documentation of `src/land.rs` tells each step.
This page is about Codex's review and its usage limit.

## Codex's review

Codex keeps one summary comment per PR with a hidden state
(`<!-- codex-review-state:v1 {…} -->`: `running`, `completed`, `failed`, the
commit). `--plan` shows it per PR; `--apply` waits while it runs and stops
on an unanswered note newer than the last commit, on a failed review and on
the usage limit, unless the owner says `--no-codex-ok`.

## The usage limit

When Codex is out of quota it marks the review `failed` and writes "You have
reached your Codex usage limits for code reviews…". `land` reads that as the
limit, not as "no review":

```
land --plan: 13 open PR(s) in wehrwolfmann/brighella
Codex on its limit (usage limits, since 05:01), waiting; after the reset `land --rerequest-reviews` asks again

#79 push-gate: CI's checks before a push; run-eta: scenario times and when a run ends
  …
  Codex review: Codex on its limit (usage limits, since 06:47), waiting
```

The time is local. Per PR it is Codex's first limit notice after the last
review it finished there (a receipt or a completed state); at the top it is
when the limit began across the PRs. That start is kept in
`$XDG_CACHE_HOME/brighella/codex-limit.json` (`~/.cache/…`; `--state FILE`
for another), so a PR Codex has not answered at all yet says "none yet —
Codex on its limit (since …)" too. The limit counts as over once Codex
finishes a review newer than its newest limit notice.

## Asking again after the reset: `--rerequest-reviews`

Codex does not come back to the PRs it refused. After the reset:

```
brighella land --rerequest-reviews --dry-run   # what would be asked
brighella land --rerequest-reviews             # ask
```

It writes `@codex review` into every open PR of ours (not from a fork, not
someone else's) whose review is "on the limit" — its last attempt failed on
the limit and no review of a later head came since — **once per head**:

- the head asked for is written into the state file the moment the comment
  is made (a run cut short does not ask that head again);
- an `@codex review` of ours newer than the PR's last limit notice counts as
  asked as well (the state file lost or another machine);
- a new push gives a new head, which may be asked once again.

It asks the first PR and waits for Codex's answer (`--answer-wait MIN`,
default 3). When Codex answers with its limit again, nothing else is asked,
that head is taken back out of the state file (it was not reviewed) and the
exit code is 3. When Codex says nothing in that time, nothing else is asked
either and that head counts as asked (exit 3: look at the PR). When Codex
takes the review, the rest are asked one after another and the limit is
marked over.

```
land --rerequest-reviews: wehrwolfmann/brighella — Codex on its limit since 05:01
  #65 ask: its last review failed on the limit (since 05:11), head 90c9399b68
  #67 skip: not on the limit: reviewed f7f89a9, no findings
  #73 skip: not on the limit: reviewed df4bdce, findings (unresolved)
  #79 ask: its last review failed on the limit (since 06:47), head cb56e74d77
Dry run: nothing written.
```

Without the network (any `gh` call failing) it is an error, exit 1 — never
an empty list. A state file that cannot be read stops it before any ask (it
must not be taken for "never asked").

Exit codes of `--rerequest-reviews`: 0 asked or nothing to ask, 3 Codex is
still on its limit or did not answer the first ask, 1 an error, 2 usage.

The tests run on gh answers recorded on 26.12.2026
(`tests/fixtures/codex-limit/`), with a fake `gh` that changes a PR's
comments after `pr comment`.
