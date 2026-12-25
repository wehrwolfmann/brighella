# Traces of a bad conflict merge: `brighella merge-sanity`

A union of both sides of a conflict, or a resolution by hand at night, leaves
traces the compiler does not see: on 25.12.2026, after a merge, the crate
documentation of `src/lib.rs` said `requests and bugs in other projects
([`upstream_status`]), and` a second time, three lines after the first.
`brighella merge-sanity` looks for such traces in the tracked files of a
repository after merges.

```text
brighella merge-sanity [--repo DIR] [--since REV] [--json]
```

```text
$ brighella merge-sanity --since HEAD~3
src/lib.rs:34: repeated-line: repeats line 30: requests and bugs in other projects ([`upstream_status`]), and
merge-sanity: 7 files changed since HEAD~3 checked, 1 findings
```

What it finds:

| kind | where |
|---|---|
| `conflict-marker` | any tracked text file: a line starting `<<<<<<<`, `\|\|\|\|\|\|\|` or `>>>>>>>`, and a line `=======` after an opening marker (alone it is a Markdown heading underline) |
| `repeated-line` | a line again in its paragraph (`CHANGELOG.md`, `README.md`, `CONTRIBUTING.md`, `docs/**/*.md`, outside code: ``` and ~~~ fences indented 3 columns at most, and indented code blocks, as CommonMark has them), or again in a `//!` header of a Rust file |
| `repeated-paragraph` | a paragraph or a list item again anywhere in the same Markdown file or `//!` header |
| `mod-repeat`, `mod-order` | the `mod NAME;` list of `src/lib.rs`: a name twice, or out of the alphabet within its group (a blank line or a comment starts a new group, attributes such as `#[cfg(test)]` do not) |
| `command-repeat`, `command-order` | the table of `src/commands.rs` |

Lines are compared without case, the spaces between words, a list marker,
trailing punctuation and a trailing `and`/`or` — so the line of 25.12 is the
same as its original ending in `).`. Lines under 20 characters and paragraphs
under 40 are not compared; Markdown headings are separators, not text (two
sections of notes may share one).

`--since REV` checks only the files changed since REV (the working tree
against REV, as `git diff --name-only REV`). Untracked files are never
looked at, binary ones are skipped. Exit 1 on a finding, 2 when git fails.
Reading only.
