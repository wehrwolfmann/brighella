# What people wait for from us: `brighella inbox`

Notifications are a poor list of what is still open: a mail can be read by
mistake, a notification marked done and forgotten. That is how a question in
arlecchino#1 waited weeks in September. `brighella inbox` reads the open
issues and pull requests of OUR repositories themselves, over all time, and
sorts out what needs us.

```text
$ brighella inbox
inbox: 8 repositories
The rest open: 30 (1 of people answered by us last, 29 ours, 0 of bots)
checked: 8 repositories (0 failed), 29 open issues, 1 open PRs, 25 comments and reviews
```

```text
brighella inbox [--owner LOGIN] [--repo OWNER/REPO]… [--config FILE] [--quiet-days N] [--json]
```

## Which repositories

Every repository of the owner that is neither a fork nor archived — the
owner is the `gh` user (its own list includes the private ones) or
`--owner`. `--repo` (repeated) or `repos` in the config replace the list.

## The groups

An item can be in several groups.

1. **Waiting for our answer** — the last word of a person (the opening, a
   comment, a review comment, a review) is not ours. Sorted by how many days
   it has waited.
2. **New contributors** — the author's first contribution to the repository:
   `author_association` `FIRST_TIME_CONTRIBUTOR` or `FIRST_TIMER`, and `NONE`
   on a pull request (on an issue `NONE` is anybody).
3. **We promised and went quiet — check** — the last word is our answer, it
   holds a promise word (`will`, `I'll`, `we'll`, `after`, `once`, `soon`,
   `later`, `tomorrow`, `посмотрю`, `сделаю`, `проверю`, `исправлю`,
   `отвечу`, `позже`, `завтра`, `после`, `скоро`; quoted lines do not count)
   and nothing happened for `--quiet-days` (7) days or more. Our own opening
   of an issue is no promise to anyone.
4. **People's pull requests that need help** — not ours and not a bot's,
   with red CI (a failed, timed out or cancelled check run, a failed
   status, or the combined status of the commit failed — its `state`
   counts every status even when the failed one is not on a page read),
   CI still running (check runs queued or in progress, or combined status
   `pending`), CI waiting for our
   approval to run (`action_required`, the first
   pull request from a fork), a conflict with the base, or a merge state
   GitHub has not computed yet (`mergeable` null is read again up to three
   times; still `unknown`: shown to check, never taken for clean).
5. **The rest open** — one line: answered by us last, ours, of bots.

Bots (user type `Bot`, `[bot]`, `-bot`, `-robot`, the `bots` of the config)
are not people: their words are skipped, their items only counted. We are the
`gh` user and the `us` of the config.

## Completeness

Every list is read page by page. A list that breaks off half-way makes its
repository fail as a whole — named under `INCOMPLETE`, never reported from
half its comments — and the other repositories report as usual; the exit
code is then 1. The last line counts what was checked. `--json` gives the
same with every item and its flags.

Reading only: nothing is written to GitHub.

## Config

`~/.config/brighella/inbox.toml` (`$XDG_CONFIG_HOME`), every key optional:

```toml
owner = "wehrwolfmann"          # whose repositories (default: the gh user)
repos = ["wehrwolfmann/rexon"]  # instead of the owner's list
bots = ["deepin-ci-robot"]      # more bots
us = ["a-co-maintainer"]        # more logins that are us
quiet_days = 7                  # silence after a promise
```
