# Translations of a gettext catalog: `brighella po-status`

```sh
brighella po-status --dir po                     # every po/*.po
brighella po-status --dir po --pot po/app.pot    # + strings the template has and a file lacks
brighella po-status --dir po --show all          # every suspicious entry (default: 20 per language)
brighella po-status --dir po --json
brighella po-status --dir po --no-msgfmt         # without the outside check
```

For each language (`<lang>.po`): all strings, translated, fuzzy (with a
translation), untranslated, obsolete (`#~`), the number of suspicious
entries and what `msgfmt -c` says (when it is installed). With `--pot`:
strings of the template the file lacks (`NOT-IN-PO`) and strings it has
beyond the template (`NOT-IN-POT`) — a catalog not merged since the template
changed. The `.po` files are read by our own parser (contexts, plurals,
continued strings, `#|` previous sources, obsolete entries); nothing is
written.

## Suspicious entries

Every entry with a translation, fuzzy or not:

| kind | what |
|---|---|
| `placeholder` | `%s`, `%5.2f`, `%1$s` (printf), `%1`, `%L1`, `%n` (Qt), `{}`, `{0}`, `{name}` (braces) of the source missing in the translation or added to it. Placeholders that name their value may be repeated or moved; `%s` and `{}` are counted. In plural forms a form may drop the number (`%n`, `%d`, `%1`…), never add a placeholder, and all the forms together keep every one |
| `tag` | the tags of HTML or Qt rich text (`<b>`, `</a>`, `<br/>`) differ; `<set name>` in a usage line is a word, not a tag |
| `punctuation` | the source ends with `:`, `.`, `…`, `?` or `!` and the translation with something else (full-width `：。？！` and `...` count as the same; closing quotes are looked through), or a leading or trailing newline differs. A translation that ends with a short abbreviated word (`выкл.`, `Préc.`) where the source has no full stop is not counted, nor a source ending with `etc.` |
| `length` | the translation is over three times the source (plus 25 characters) — another string's text — or under a quarter of it (cut off; not for Chinese, Japanese, Korean) |
| `guess-far` | fuzzy, and the source moved far from the one its translation was made for (`#| msgid`; similarity of character pairs under 0.5) |
| `guess-copied` | fuzzy, and the translation is word for word that of another string |
| `nonsense` | the translation is the English source of another string («Allow» → «yellow» of 25.12.2026, where msgmerge took the near «Yellow»), in a fuzzy entry or in a language not written in Latin letters; there also a translation of Latin letters only with words that are not in the source |

Before judging, the checks run on a spoiled catalog of their own (a wrong
placeholder, a lost tag, a lost colon, «Allow» → «yellow», a copied
translation, a sentence for a button, and one sound entry that must stay
clean); one that misses its case makes the run BLIND, exit 2. Otherwise the
exit code is 1 when anything is suspicious or msgfmt fails, 0 when not.

## On Rexon (25.12.2026, integrate/0.1.5)

All nine languages 6480 of 6480 translated, nothing fuzzy, msgfmt clean, the
template and the files in step. The first run found 16 suspicious entries,
among them «Switch to SDDM…» translated in de, es and fr with the sentence
about store themes (`length` and `punctuation`), fixed the same day; 9 are
left, all endings: the button «Add to Group» gaining an ellipsis in seven
languages and two in zh_CN.
