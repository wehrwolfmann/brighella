# Checking the CI files before they are pushed: `brighella ci-lint`

A typo in `.github/workflows/*.yml` shows only after the push, as a red run or
no run at all. `ci-lint` checks the workflows of a repository locally.

```bash
brighella ci-lint                    # the repository in the current folder
brighella ci-lint --repo ~/Projects/arlecchino
brighella ci-lint --no-actionlint    # the own check even when actionlint is there
brighella ci-lint --json
```

## Who checks

* **actionlint**, when it is on `PATH`: it runs on every workflow
  (`actionlint -no-color -oneline FILE` in the repository) and its exit code
  is the verdict; its lines are the findings.
* **Brighella's own minimal check** otherwise:
  * no tab characters (YAML allows spaces only; a tab is reported with its
    line, without a second YAML error for the same cause);
  * every `${{` is closed by a `}}` before the next `${{`;
  * the file reads as YAML (`yaml-rust2`) and is a mapping;
  * it has `on` and a non-empty `jobs` mapping;
  * every job calls a reusable workflow (`uses`, then no `steps`) or has
    `runs-on` and a non-empty list of `steps`;
  * every step has `run` or `uses`, not both, and it is not empty (`- uses:`
    with nothing after it reads as null); a job's `uses` neither;
  * every `needs` names a job of the same file.

The first line of the report always says which of the two checked, so a green
own check is not taken for actionlint's: it does not know the expressions'
contexts, the inputs of actions or shell scripts inside `run`.

## Exit codes

0 — every workflow passed; 1 — no workflows (`.github/workflows` has no
`*.yml`/`*.yaml`) or actionlint could not be run; 2 — bad arguments;
3 — a workflow has a finding.

Its own test (`brighellas_own_workflows_pass`) runs the own check on
Brighella's `ci.yml`; broken workflows (no `runs-on`, a step without `run`, a
tab, an open `${{`, bad YAML, an unknown `needs`) must each be caught.
