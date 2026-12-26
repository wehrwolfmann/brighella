# The robot: running it, the scenario format, stands

This is the reference of everything the robot can do. It started as the
accessibility robot of [Rexon](https://github.com/wehrwolfmann/rexon), so the
examples name Rexon's window, sections and scenarios; in another project read
"the application" and its own `tools/robot-scenarios/`. In Rexon the robot
binary is `rexon-a11y-robot` (Brighella with Rexon's facts); elsewhere it is
`brighella --window PATH` or the project's own small binary (see README).

Paths in this text: `scenario.rs`, `robot.rs`, `desktop_stand.rs` and
`visual_compare.rs` are in `src/` of this repository; their tests run with
`cargo test` here. Environment variables are `BRIGHELLA_*`; the older
`REXON_*` names (`REXON_UPDATE_GOLDEN`, `REXON_A11Y_*`, `REXON_TESSDATA_DIR`)
still work when the application's id is `rexon`.


The second path next to `--tour`. The tour walks the window from inside; the robot
drives it from OUTSIDE, through the accessibility tree (AT-SPI2 over D-Bus) — the
same tree a screen reader (Orca) sees. It finds elements only by role and name,
acts like a person (switches section tabs, presses buttons, chooses in windows,
types, presses keys) and writes down what it could not find. It has two jobs:

* the **audit** (no `--scenario`): every section tab, the search field, the
  search button, a Tab walk in every section; the report lists controls without
  a name, controls that cannot take keyboard focus, clickable things without a
  role, and per section the keyboard walk: how many Tab stops until the focus
  comes back, stops without a name or a visible focus, whether one Shift+Tab
  goes back a stop, the focusable controls on screen Tab never reached, and
  what is clickable but takes no focus (mouse only);
* a **scenario** (`--scenario FILE`): the steps of a live check of a change —
  "open Appearance → Global Themes, press Apply on Blue-Submarine, answer the
  window, check that the card says Active" — with a journal and a screenshot
  of every step. This is how a fix is checked without a person clicking
  through it.

```bash
cd rust && cargo build-app                     # builds the robot next to the window
R=rust/target/release/rexon-a11y-robot         # in a worktree: target-wt/release/…
$R                                             # audit, all sections, report in ~/.cache/rexon/a11y
$R --sections=appear,steam --language en --out ~/a11y
$R --scenario tools/robot-scenarios/mate-theme-apply.toml \
   --window ../wt-appearance-fix/target-wt/release/rexon-main-window --out ~/robot-mate
#   --window <path>    the window binary (default: rexon-main-window next to the robot)
#   --language <lang>  the interface language of the window (LANGUAGE), e.g. en
#   --keep-size        stand: keep the window at its own size (not spread over the
#                      screen) — checks scrolling, as on a desktop with a small window
#   --update-golden    scenario: `compare` steps write what they see as the golden
#                      picture (also REXON_UPDATE_GOLDEN=1), see "Visual comparison"
#   --query <word>     audit: the search word (default: girl)
#   --settle <s>       audit: wait after every action (default: 2.5)
#   --tabs <n>         audit: Tab presses for the keyboard walk (default: 30, 0 = off)
```

`--sections` matches substrings of the TAB LABELS as the window shows them (in the
interface language), not section ids: the robot knows only what is on screen.

Output folder. Audit: `report.txt` (summary at the end), `tree-NN.txt` — the whole
tree of every section (`[role] «name» (description) {actions} ✎=editable <S
showing, v visible, s sensitive, F focusable, * focused, c checked, x selected>`),
`tree-NN-search.txt` — after the search. Scenario: `journal.txt` (every step as it
runs, with times — written line by line, so a killed run leaves it too),
`report.txt` (steps OK/FAIL/skip/STOP, the scenario's notes, the blocked commands,
every action performed), `NN-<step>.png` — a screenshot after every step,
`tree-NN-failure.txt` — what was on screen when a step failed, `NN-<step>-actual.png`
and `NN-<step>-diff.png` — a failed `compare`. Both:
`window.log`, `dbus.log`, `xvfb.log`.

Exit codes: 0 — the audit finished (findings do not fail it) / every scenario step
passed; 1 — the stand could not start or the window never appeared on the
accessibility bus; 2 — bad arguments or a bad scenario; 3 — a scenario step
failed; 4 — the scenario reached a password prompt and stopped; 5 — the scenario was
skipped: this machine lacks what its stand needs (a desktop stand's programs).

## Scenarios

A scenario is a TOML file in `tools/robot-scenarios/` (the file name is the
`name`; every file there is parsed by `cargo test`). The format, the checks
and every decision live in the core, `src/scenario.rs` (tests
there); the binary only talks to the bus.

```toml
name = "mate-theme-apply"
description = "Blue-Submarine applied with «Keep mine» becomes Active"
branch = "fix/mate-theme-apply"      # what it is written for (shown in the report)
language = "en"                      # names below are in this interface language
allow = ["Apply", "Keep mine"]       # the "dangerous" controls this scenario presses
settle = 1.5                         # pause after every action, s (default 1.5)
shots = true                         # a screenshot after every step (default)

[stand]                              # ignored in a live run
env = { XDG_CURRENT_DESKTOP = "MATE" }   # the window's environment on the stand
                                     # (wins over the application's stand defaults)
share = ["~/.local/share/Steam"]     # live paths shown READ-ONLY in the stand HOME;
                                     # "$XDG_CACHE_HOME/rexon/x" (and the other XDG roots):
                                     # the person's folder shown in the stand's own one;
                                     # a * in the last part binds every match ("…/inventory_*.json")
offline = true                       # the window gets no network (bwrap --unshare-net)
expect_blocked = true                # the window will call pkexec (a stub): go on, do not stop
window_size = [1920, 1000]           # the window size instead of the whole 1920×1200 stand screen:
                                     # maximized on 1920×1080 minus a panel and the title bar
window_kind = "appimage"             # only for this kind of --window ("appimage" or "package");
                                     # another kind skips the scenario
screen = [1366, 768]                 # the stand's screen (Xvfb) instead of 1920×1200
panel = 40                           # a panel strip at the bottom: the free area
                                     # (_NET_WORKAREA) the window sees is the screen without it
window_manager = "openbox"           # a window manager on the stand (marco, xfwm4,
                                     # openbox): dialogs placed over their parent, moves as on
                                     # a desktop; not with panel; missing on the machine → skipped
window_args = ["-reverse"]           # arguments of the window: Qt mirrors it right to left
                                     # (no right-to-left translation needed)

[stand.network]                      # a slow, unreliable network (not with offline): a
slow = ["images.pling.com"]          #   proxy for these hosts and subdomains (empty: all)
delay = 3.0                          #   wait before each connection, s
drop = 0.25                          #   share refused before the tunnel opens
cut = 0.25                           #   share closed after the first 12 KiB of the answer
seed = 11                            #   which ones fail: the same on every run

[[stand.file]]                       # a file written into the stand profile first
path = "~/.config/conky/W/conky.conf"   # ~/ or $XDG_{CONFIG,DATA,CACHE,STATE}_HOME/
text = "conky.text = [[W]]"          # {home} {config} {data} {cache} {state} → real paths
exec = false                         # true: mode 0755 — a stub of an outside program

[[stand.store_item]]                 # a store card in the stand's catalog cache
section = "conky"                    # Appearance section key
id = "9000001"                       # store number (pair it with an install log
name = "Robot Store Clock"           # entry in $XDG_CONFIG_HOME/rexon/ocs_installed.json
author = "rexon-robot"               # to make it "installed from the store")
preview = "tools/robot-scenarios/media/w-preview.jpg"  # optional: its store picture (a tree file),
                                     # put where the app's picture cache keeps downloads
file = "tools/robot-scenarios/media/w.png"  # optional: its downloadable file (a tree file),
                                     # laid out as a file the app fetched earlier

[[step]]
do = "open"                          # a section tab, then a subsection (sidebar row, sub-tab)
section = "Appearance"
sub = "Global Themes"

[[step]]
do = "press"                         # press a button (or click an element with no action)
name = "Apply"
role = "push button"
in = "Blue-Submarine"                # the Apply of THAT card

[[step]]
do = "press"
name = "Keep mine"
window = "dialog"                    # main | dialog | child | any (default)
timeout = 30                         # every finding step waits up to this (default 20 s)

[[step]]
do = "wait"
name = "Active"
in = "Blue-Submarine"
timeout = 90

[[step]]
do = "order"                         # this card comes before its siblings (screen position)
first = "Blue-Submarine"

[[step]]
do = "align"                         # every button at the start of its line, none pushed to the edge
role = "push button"
window = "main"
except = ["Restore"]                 # row actions of a list line up at the row end

[[step]]
do = "rows"                          # the cards of a row: one height, their buttons on one line
role = "panel"                       # the cards (named elements of this role)
inner = "push button"                # optional: the element of each card that lines up
window = "main"

[[step]]
do = "no_overlap"                    # nothing of a card runs into anything
role = "list item"                   # the cards
inner = "label"                      # optional: the parts judged (default: every named one)
slack = 1                            # optional: pixels forgiven (default 1)
ink = true                           # optional, the stand: the text on screen stays in its elements

[[step]]
do = "placeholders"                  # no card shows the stand-in of a missing picture
role = "panel"
placeholder = ["🧩"]

[[step]]
do = "scroll_bars"                   # every scroll bar in view runs along its view
min_length = 40                      # optional (default 40 px)
```

Steps (`do`): `open` (`section`, `sub`), `press`, `choose` (an option: radio
button, list item, check box; the robot reports whether it shows as selected),
`type` (`text`, then Enter), `key` (`Escape`, `Return`, `Tab`, `BackTab` — Shift+Tab, `space`, arrows;
the report says where the focus is on the accessibility bus after the key — a stop a screen reader never hears of reads "no element has the focus"),
`wait` (until the element appears; `gone = true` — until it disappears; `seconds` with it —
and stays away that long: a grid rebuilt on every update is empty for a moment), `assert`
(on screen now, `state = ["checked", "!selected", …]`; `min_width`/`max_width`/
`min_height`/`max_height` — limits of its rectangle in pixels, measured over
AT-SPI: a combo box that must not run across a wide window; `min_count` — at
least that many matching elements on screen: every card of a grid, not only the
first; `right_of`/`left_of` — the name
of another element it must stand beside, its left edge at or past that one's right edge
(or the reverse): a picture next to the text, not above it), `order` (`first`, optional
`names`), `align` (every element of the main window that matches — usually
`role = "push button"` — stands at the start of its line: flush with the text
above it or right after the control before it; the empty gap may not exceed
`max_gap` pixels, default 24; `except` — names not judged, such as the row
actions of a list; an entry ending in `*` is a prefix: `"Disable ·*"` spares the
style rows' «Disable · Bold» but still judges the family's «Disable»), `pictures`
(every card on screen — `role = "list item"` — shows something: an element whose
name holds one of `waiting`, the stand-in the window draws while the picture is
made, or a picture — `part = [left, top, right, bottom]`, shares of the card —
that is not one colour: less than `flat` of it, default 0.998, near its most
common colour; an empty card's picture is kept as `NN-<step>-empty-K.png`;
`min_width`/`max_width`/`min_height`/`max_height` keep only cards of that size —
the rows of a side panel are list items too),
`unique` (no two matching cards carry one `AccessibleId` — Qt Quick
`Accessible.id`: two items may share a title, one item shown twice is a defect;
cards without ids fail, they cannot be told apart; the same size limits),
`own_pictures` (within the step's timeout, looked at again every 1.5 s:
every card on screen shows ITS OWN picture — `part` is the card's picture
box, filled the way a frame fills (scaled to cover and cut in the middle,
or a small picture at its own size in the middle); the files a card's
picture comes from are a fact of the application (`App::card_picture_sources`
by the card's `AccessibleId`: its picture, then its spares). A card fails
when it shows a stand-in or one colour, when none of its files is there,
or when what it shows is none of its files — and if it is another card's
file, the report names that card (a picture left from the previous page or
search, or delivered to the wrong card). Two cards that look the same
while each shows its own file are the source's content: a `NOTE (not a
defect)` in the report says whether the source gives both one file or
alike files of one series; without the application's facts such cards
fail. Pictures are compared by 8×8 colour fingerprints; `alike` is the mean
distance per channel that is still one picture, default 8 (one picture
drawn again stays within ~4, two pictures of one series are 11.6 apart and
more); the failed cards' pictures are kept as `NN-<step>-card-K.png`), `rows`
(the named elements of the main window that match — the cards — are grouped in
rows by their top edge; the cards of a row must have one height within 2 px, and
with `inner` the first such element inside each card — its action button — one top
edge: a card with an extra note is no taller than its neighbours, its button no
lower; cards scrolled out of view are judged by their rectangle; a card whose
top is a few pixels below its neighbours' — it starts above the middle of the
row before — is reported as a row whose tops are not on one line, not taken for
a row of its own; `slack` — the pixels two edges may differ by, default 2; the
step looks again within its timeout while a grid is still filling), `no_overlap`
(the named elements of the main window that match — the cards — and their
parts: the drawn elements inside each card that match `inner` (roles), every
named one without it; a part inside another part — the label of a button — is
not a part of its own. Every part lies inside its card, no two parts of a card
overlap, no two cards overlap, each by more than `slack` pixels, default 1 — a
title that took a second line and pushed the source badge out of the card or
under itself, a card grown into the row below. A part wholly inside another
part that is not a text (a stand-in icon under the "open large" button laid
over the whole picture) lies on it by design; on a text — `label`, `text`,
`heading` — nothing may lie. Scrolled out cards are judged by their
rectangles; the complaint names both rectangles. `ink = true` (the stand only):
then the screen is read once with tesseract (see "OCR" below) and every line
of text over the cards wholly in view (none in view — a small window: the
first card is scrolled wholly into view first) is held against the tree — a line whose
middle is in a card does not stand out of it above or below; a line whose
middle is in a part does not stand out of that part above or below by more
than 0.6 of one line of its text (an accent over a capital, measured at 0.53;
the rounded edges of a badge, 0.5 — a text drawn past by a whole line stands
out by 1.0 or more), and its
words are that part's own name, not another part's of the card; a line in no
part does not run into one. The tree has the rectangle a text item was GIVEN:
a text its layout squeezed draws past it, over the badge below, and only the
screen shows that. Sideways a line is not judged (tesseract joins a title and
the star after it); lines below the OCR confidence floor are left out. The
cards, their parts and every line read go to `NN-<step>-ink.txt`), `placeholders`
(no matched card holds a drawn element named one of `placeholder` — the stand-in a
window draws when the card's own picture is missing; a stand-in kept hidden behind
the real picture does not count; only cards whose contents are published — in
view — are judged), `scroll_bars` (every scroll bar of the main window in view is
at least `min_length` pixels long: a bar nobody laid out keeps its own 12 px size
in a corner of its view), `shot`, `compare` (the picture of an element against a golden one —
see "Visual comparison" below), `sleep` (`seconds`), `note` (`message` — a line into the report
for what the robot cannot check), `fits` (no vertical scroll bar of the main window is
shown: the page fits without scrolling — with `[stand] window_size`, a maximized window
of that screen; the report names every bar that is there; `axis = "horizontal"` judges
the horizontal bars instead — in a narrow window nothing runs past the right edge —
and `axis = "both"` all of them), `reachable` (`name`/`role`/`in` of one element: it is
in view, or a vertical scroll bar of its window brings it into view — the robot moves the
bars only, by their action, else by their value, as a person drags a bar with a touchpad
that does not scroll, and never turns the wheel; a bar that does not move the element — the
page's, beside a side panel — is put back and the next is tried. The other steps fall back
on the wheel for a list without a bar and pass where a person without a wheel is stuck:
`reachable` fails there, "… is reached only by the mouse wheel: its list … has no scroll
bar"; with `[stand] window_size` of a small laptop screen it checks that the lowest row of
a side panel can be reached; every bar move goes into the report), `position` (where an element stands: `right_of`, `left_of`, `above` or `below` = `{ name, role, in }` or a plain name
of another — at least `min_gap` pixels apart (default 0), at most `max_gap` when given (a status or
a button that belongs to a label stands next to it, not at the far edge), and overlapping it on the other axis,
side by side and not diagonal — and/or `within = "window"`: its whole rectangle inside the
main window, nothing cut off below; both rectangles are read over AT-SPI and written into
the report), `focus` (stand only: the keyboard reaches the element and its focus shows —
`key` (Tab, default; BackTab or an arrow, as a gamepad sends them) is pressed up to `presses`
times, default 30, until the element holds the focus; after one round trip (on and back, so
both pictures are taken at the same scroll position) the element's band of the screen — its
height and 16 pixels above and below, the main window's width — is taken focused and with one
more press moving the focus on, and the focus is moved back; at least 20 pixels must change
(else the focus does not show), and `max_width` caps the columns they span — a row's focus
mark stays in the row, not across the window; the two bands are kept as
`NN-<step>-focused.png` and `NN-<step>-moved-on.png`), `not_blank` (stand only: the element's picture on the stand's screen is drawn —
at least `min_colors` distinct colours, default 64, and none covering more than `max_share`
of it, default 0.9; a preview left empty, black or showing only a placeholder fails; the
picture is kept as `NN-<step>-picture.png`), `full_text` (stand only: every element that matches — usually
`role = "label"` and the `name`s of card titles — shows its whole name: each name is waited for and
scrolled wholly into view, its rectangle is cut from the screen and read with tesseract (see "OCR"
below) — a name in Latin letters with the English model alone (the Russian or Ukrainian model turns "SteamOS"
into «Зеато$»; a window in a Latin-script language — German, French, Spanish, Italian, Polish,
Portuguese — reads it with its own model and English, accents and all), a crop under 20 px (the 11 px text of a badge) enlarged six times, not four; while no read is the whole
name, the crop is read again at other sizes (tesseract reads one crop as garbage at one size and right
at the next — a text really cut is cut at every size); the read must be the name, forgiving a misread letter in eight — a trailing "…" or only the
beginning of the name is a cut text; `min_count` — at least that many such elements; `tooltip = true` —
an element still cut passes when the pointer over it brings a `tool tip` with its whole name, the
honest end of a card really too narrow; the picture of a cut one is kept as `NN-<step>-cut-K.png`), `script` (elements on screen — all, or those of
`role`, `contains`, `in` = an ancestor of that name; default window `main` — whose name or
description has a letter of `script = "cyrillic" | "latin" | "greek" | "cjk"`: at least
`min_count` and at most `max_count` of them, polled within the timeout, the list in
`NN-<step>-script.txt`; an English window shows no Cyrillic titles: `max_count = 0`), `journal` (the text areas of the window read as a person
reads them — see "Progress journal" below), `home_paths` (no path in a home folder is
spelled out on screen: the names, descriptions and text areas of the window read
`~/…`, not the window's HOME — the stand profile's on the stand — nor any
`/home/<name>/…`; a whole path only, so `/home/uX` is not `/home/u`, and
`file:///home/u` or `/srv/home/u` are not homes; the findings go to
`NN-<step>-home-paths.txt`), `no_text` (stand, `ocr = true`: a text that
must be nowhere on screen, or nowhere in a whole list scrolled with `notches`
— see "Untranslated text and OCR"); on the stand also `click_at`, `remember`,
`changed`/`unchanged` and `log` — see "Desktop stand" below. Every step may have `label`, `timeout`,
`settle` (the pause after its action; `0` when the next step must catch a
short-lived message), `shot = false`, `optional = true` (a failure is reported but does not stop the run)
and `only = "stand" | "live"`.

The kind of window. One application can be checked as a binary of the tree or
of a distribution package and as an AppImage; the AppImage brings its own Qt,
fonts and antialiasing. The robot takes the kind from `--window`: a file named
`*.AppImage` (any case) is an AppImage, anything else is a package; a live run
attaches to the person's own window and counts as a package. The file name is
the sign because it is what an AppImage is run as and what `appimagetool` and a
release check name it — known before the window starts, the same on the stand
and in CI, nothing read from the running process. The journal names a kind other than a
package. `compare` takes
the kind's own golden picture (see "Visual comparison").

Finding an element: `name` — the whole name, any of a list, compared without case,
outer spaces, a trailing "…" and the icons around the words ("🎨 Appearance" is
`"Appearance"`, "✅ Active" is `"Active"`); `contains` — a part of the name or
description; `words` — a whole word of the name or description, any of a list,
case-sensitive (no letter or digit around it: `"du"` finds «Hast du Zeit?», not
«Modul» or «Du bist» — list `"Du"` too for that). With `assert … gone = true` it
is a register check: `words = ["du", "dich", "dein", …]` — a German window
that says «Sie» to the person never uses the informal «du» on that page; `role` — AT-SPI role names (`push button`, `list item`, `check box`,
`radio button`, `page tab`, `label`, `frame`); `in` — the element belongs to the
card/row named so (the smallest container around that name that has a match, and
never across another card's title; `"Title (description)"` picks one of two cards
with the same title — a Steam card's description is its source badge); `window` — `dialog` is any Rexon window but the
main one, `child` — a window of a process Rexon started (the full-screen show).
Only what is on screen counts: an element the toolkit marks SHOWING and VISIBLE
comes first, then one that is VISIBLE inside a shown container (Qt marks the items
inside a grid card "offscreen"); an element with neither — a hidden delegate that
stays in the tree — is never pressed (its states are read again right before the
action). An element that exists but lies below or above the visible part of a
scrolled area is scrolled to. "In view" is decided by the element's RECTANGLE, not
by the toolkit's SHOWING alone: its middle inside the window and the whole of it
inside the visible span of the area that holds it (the vertical scroll bar whose
container in the tree has the element inside). SHOWING is not reliable for the
items of a Qt Quick grid: a live session never marked a card's button SHOWING while
it scrolled into view, and Qt marks cards clipped ABOVE the area SHOWING. A place
is taken only when it held still between two looks (a grid being filled shows
delegates at places they leave a moment later). The scroll itself: the direction
from where the target is now, at every step; a first small step (the mouse wheel
over the area — inside a Rexon window, live with the window activated — or, without
it, the bar's action) measures how far the content moves per unit of the bar's
value; then the value is set over AT-SPI (`CurrentValue`) so the target stands in
the middle of the visible span. One step of the bar's own action is ~10 % of the
list and jumped right over a button (the live failure of 28.11); a target that left
the tree brings a small step back. Each step writes the bar's value, the target's
states and rectangle into the report; a failure dump (`tree-NN-failure.txt`) has
the rectangle of every named element.
An area WITHOUT a scroll bar (a list or a flickable: the Appearance side panel) is
scrolled with the mouse wheel in the target's own column, over the nearest ancestor
that clips the target (or the window when the tree names none); the first notches
measure how far the target moves per notch, the next ones bring it to the middle.
A flat tree is one such case: Qt 6.8 puts the items of a QML list straight under
the window, without the list itself, so an item below the fold has neither a bar
nor a clipping ancestor; the window is then the clipped area, and the wheel turns
in the item's own column.
The same wheel takes over when a bar does not move the target in two steps: Qt
Quick flattens the tree, and the bar of the page content passes for the bar of the
side panel next to it.
A card a grid has not created yet is looked for by moving every vertical
scroll bar from the top down; as soon as the target appears in the tree, the
precise scroll above takes over. When no bar helps — Qt may publish the bars of a
page without a rectangle (a 1280×720 stand: the Steam page), and a bar without
a place cannot be judged or turned — the mouse wheel turns over the middle of
the window, to the top and then down two notches at a time, as a person
scrolls; the cards below the fold, nameless fillers until then, come into the
tree. The view stays where the search ended. Each
attempt is in the actions list of the report. Checking these paths on the stand:
`REXON_A11Y_SCROLL_FROM=1` (no wheel), `REXON_A11Y_IGNORE_SHOWING=in` (SHOWING
ignored for an element of a card — the live case; `=1` — for every target),
`REXON_A11Y_STAND_WM=marco` (a window manager on the stand's display: frames,
reparenting and focus as on a desktop).
Without a window manager nothing keeps a desktop window under the others: the
stand's wallpaper engine maps "waywallen screen" (`_NET_WM_WINDOW_TYPE_DESKTOP`)
over the whole screen after Rexon, and every screenshot came out black. The robot
lowers such windows on the stand's display before each step, each screenshot and
while it waits (the first time goes into the actions list).
The waywallen pages are built from QmlMaterial controls — plain items, not Qt Quick
Controls — which publish no role, name or action to AT-SPI: a vendor button is
missing from the tree or shows as a nameless `filler`. The controls declared in our
own shell (`qml_ui/PageHost.qml`: Plugins, Settings, About; `AboutWaywallenPage.qml`)
set `Accessible.*` themselves; the ones inside the vendor pages wait for QmlMaterial
upstream.
A page of Appearance holds as many cards as the window shows: in a small window a
theme may be on another page — search for it first (`do = "type"` into the search
field), as a person would.

Names are those of the interface language. `language = "en"` (or `--language`)
runs the stand window with `LANGUAGE=en`: English names do not change with
translation work, so scenarios are written in English. In a live run the window
keeps its language; give alternatives (`name = ["Special Delivery", "Специальная
доставка"]`) for what comes from outside (Steam titles).

The first scenarios: `mate-theme-apply` (fix/mate-theme-apply), `steam-owned-movies`
(fix/owned-startup-movies), `steam-screensaver-previews`
(fix/steam-screensaver-previews), `conky-start-stop` (the Start/Stop button of a
Conky widget on the installed tile, the store tile and the store item's details;
it also checks that a conky of the live desktop does not show on the stand),
`conky-store-remove` (the card's Remove of a widget installed from the store
restates the card and the store tile to Install), `aur-wallpaper-previews`
(HD Wallpapers → AUR: system76-wallpapers shows a real wallpaper from its
repository on the tile and in the card; needs the network — the AUR RPC, one
GitHub tree request, raw files), `wallhaven-details` (network;
a Wallhaven card in Russian: our «Метки»/«Страница на Wallhaven» rows, no
translation offer, the picture at least 560 px wide in the card and half the
screen in the large view), `aur-description-translated` (network; an AUR
package description is translated like its comments, with «показать оригинал»).
A scenario written for a branch runs against THAT
branch's window binary (`--window …/wt-<branch>/target-wt/release/rexon-main-window`)
— and the robot from the same or a newer tree.

Staging without the network. `[[stand.file]]` and `[[stand.store_item]]` prepare the
stand profile before the window starts: `conky-start-stop` puts two widgets into
`~/.config/conky`, an install log entry that ties one of them to store item 9000001,
and that item's card into the catalog cache (`ocs_cache.db`, the first page of every
sort order with an empty search, plus fresh details), so Conky Widgets shows the
store tile of a widget "installed from the store" with `offline = true`. conky itself
runs on the stand's Xvfb (the screenshots show the widget's window). The window
counts running widgets by `/proc`, but only those of its own session: the same HOME
and the same `DISPLAY`/`WAYLAND_DISPLAY` (`conky_procs::same_session`), so a conky
of the live desktop is neither shown nor stopped on the stand (`conky-start-stop`
checks the empty strip). Still, "Stop all" is not pressed in scenarios: a stand
widget is stopped by its own button.

A scenario is written for a change, and it stays: one scenario per toggling action
("Start → Stop", "Enable → Disable", "Apply → Active"), so a regression in any of
them shows up in the next run of all of them.

## In sight, not only in the tree: `visible = true`, `require_visible`, `scenario-lint`

A tree lookup (`press`, `choose`, `type`, `wait`, `assert`) takes what the
accessibility tree offers, and when it lies out of view it **scrolls to it**. That
is right for a long list and wrong for "does a person see it now?": a button whose
strip went `visible: false`, or that a fold left above the top of the page, is still
in the tree — the step scrolls to it and passes.

```toml
[[step]]
do = "press"
name = "Show one row"
role = "push button"

[[step]]
do = "wait"
label = "folded: «Show all» in sight"
name = "Show all"
role = "push button"
visible = true            # found only in sight, never scrolled to
```

With `visible = true` an element counts as found only when

* it is VISIBLE and SHOWING (an item VISIBLE inside a SHOWING element counts as
  SHOWING: Qt Quick marks the items of a grid delegate "offscreen");
* its rectangle has a real size (not 0×0, not missing);
* the rectangle meets the window and the visible part of the scrolled area that
  holds it, both its height and its width (meeting is enough: a row cut by the
  bottom edge is seen);

and nothing is scrolled. When none qualifies before the timeout the step fails with
`in the tree, but not on screen for N s (visible = true): [push button] "Show all"
(main window): not VISIBLE (hidden by the toolkit …)` (or `above the top edge of the window …`, `zero size
…`, `scrolled away over the top of its area …`), and the run keeps the screenshot
and `tree-NN-failure.txt` as for every failure. `gone` lookups and `ocr = true`
steps take no `visible` (away from sight is away; a screen read is in sight).
An `assert` with `min_count` in sight counts only the matches in sight.

`require_visible = true` at the top of a scenario makes every tree lookup a
`visible = true` one; a step that means to scroll (a list read to its end) says
`scroll = true`. `scroll = true` without `require_visible`, or together with
`visible = true`, is an error.

**Lint.** A tree lookup right after a press that changes the layout — a toggle
button, a page tab or a check box, or a name that folds, unfolds, shows, hides or
switches ("Show all", "Collapse", «Свернуть», …) — gets a warning unless it is in
sight, reads the screen, or says `scroll = true`; pauses, notes and `gone` lookups
between them are passed over, any other step ends the watch. The warnings go into
`journal.txt` (`lint: …`) at the start of every run, and

```bash
$R scenario-lint                         # tools/robot-scenarios above the current folder
$R scenario-lint FILE.toml DIR …         # files, or the *.toml of the folders (one level down too)
$R scenario-lint --strict …              # a warning fails too (exit 3)
```

prints the parse errors (exit 1) and the warnings (exit 0) without running anything.
It is one command with the lint of numbers from live data (see "Numbers from live
data" below): one run prints both, `--json` lists these under `errors` and
`in_sight`.

## Roles and names: `accessible`

`do = "accessible"` fails when a control on screen (the window `window`
selects, the main one by default) is something a screen reader user cannot
make out. A screen reader says a control's role and name and nothing else, so
the step looks at every element on screen with a control role (button, check
box, slider, combo box, field, tab, menu item, link) or with a press action,
the items of a grid card included, and flags (rules and tests in
`scenario::find_inaccessible` and `scenario::looks_technical`):

* **no role** — clickable, but its role is filler, panel, label, image or none:
  read as not a control at all;
* **no name** — only the role is said ("slider"); **only a description** — the
  name is empty and the description comes late, after the role;
* **symbols only** — "☰", "✕": read as the symbol's name, not what it does;
* **technical name** — an identifier (`btn_apply`, `iconButton`), a Qt type
  (`QQuickMouseArea`, `ToolButton`), a file or resource path, the role itself
  ("button"), an unfilled placeholder (`undefined`, `%1`, `{name}`);
* **English** — in a window of another language, a name `untranslated` would
  flag (the shared allow file next to the scenario and `allow_english` apply);
* **no keyboard focus** (a warning, does not fail the step) — an enabled
  control Tab never stops at.

`except` — names not judged (an entry ending in `*` is a prefix). Repeats (the
same button in every card) are one line with a count; the list goes into the
report and `NN-…-accessible.txt`. One such step after every `open` of a
scenario that walks all sections and subsections is the accessibility check
of a whole application.

## Untranslated text and OCR: `untranslated`, `ocr = true`, `scroll`

`do = "untranslated"` fails when the window, in a language other than
English, shows English nobody translated. It walks the tree on screen (names
and descriptions; typed text in fields is skipped) and flags a string by the
rule in `scenario::looks_untranslated` (tests there): Latin letters only;
URLs, files, numbers, units, acronyms ("FPS", "MSAA") and identifiers are
dropped; what is left is flagged when it is one English INTERFACE word
("Presets", "Apply"), a phrase with lower-case words and an interface word
("Enable audio", "Mouse parallax"), or nothing but interface and function
words ("Frame Rate"). Title Case made of other words ("Deep Space") is a name
and passes. Strings that may stay English: `allow_english = [...]` on the step
and the shared `tools/robot-scenarios/untranslated-allow.txt` (brands; `*` at
an end matches any prefix/suffix). The step looks again every second until the
page is clean or its `timeout` runs out (plugin labels arrive a moment after
the page); the failure lists each string with its role and path in the tree
(`NN-…-untranslated.txt`). An English window passes at once. The audit (no
`--scenario`) runs the same check on every section when the language is not
English and prints "untranslated English" per section and in the summary.

`ocr = true` (on `press`, `wait`, `assert`, `scroll`, `no_text`, `untranslated`; the
stand, or live with `only = "both"` — see "Reading the screen live" under Safety) reads the SCREEN with tesseract instead of the tree — for the waywallen
pages, which publish nothing to AT-SPI. `name`/`contains` then match a line of
text (`name` — whole words of the line); `press` clicks the middle of the line
(through the same safety door); `untranslated` judges the lines read with at
least 60 % confidence. Four reads are merged (see `no_text` below): inverted grey with raised
contrast (text on the plain background), a hard threshold (captions over
wallpaper previews), plain grey (dark text on a light button) and a white
top-hat (light text over anything). Needs `import`/`magick` (ImageMagick) and `tesseract`; for the
Russian model put `rus.traineddata` with `eng.traineddata` into
`~/.cache/rexon/tessdata` (or point `REXON_TESSDATA_DIR` at a folder) — the
system package ships only English here, and without the window's language a
Russian label cannot be found by name. The window's language picks the model:
`ru` → `rus`, `uk` → `ukr`, `de` → `deu`, `fr` → `fra`, `es` → `spa`, `it` →
`ita`, `pl` → `pol`, `pt` → `por`, `zh` → `chi_sim` (each with `eng`; Arch:
`tesseract-data-<model>`). A `full_text` step in a window whose model is not
installed is SKIPPED with the model to install: read with another language's
model the window's own words would come out "cut" or whole by chance.
The models are read from the application's own folder only when it holds the
window's model; otherwise from the system folder that does (one tesseract call
reads one folder). A name mixing Latin with another script («Шпалери HD»,
«GTK-теми») is read three ways — with both models, with the window's model
alone and with English alone — and is whole when every word, the last one
included, came out in one of the reads: read with both, tesseract puts the
other script's word in the letters of one («Обои НО» for «Обои HD»).

`do = "scroll"` turns the mouse wheel over the target, `notches` down
(negative: up) — for a list without a published scroll bar (the waywallen
details panel: `name = "Отражение"`, `ocr = true`, `notches = 15`). The notches
go 15 ms apart: sent back to back they reach Qt as one burst and most are lost
(40 of them scrolled a settings page by about 200 px instead of about 2400).
With `until = "text"` (`ocr = true` only) the wheel turns `notches` at a time,
at the point where the target was read, until a line containing that text is
on screen (or the step's timeout runs out): for a long page whose length
differs from run to run, where a fixed number of notches lands in a different
place each time (Rexon's Settings tab after a wallpaper is applied).

`do = "no_text"` (`ocr = true` only) is the opposite of `wait`: no line on
screen reads like `name`/`contains` — for a text that must NOT be there, such
as the stand-in title a grid draws for an item without one (waywallen's
«Untitled»/«Без названия»). A miss of tesseract is a false pass for such a
step, so one look is not enough (`assert` with `gone = true` passes on the
first read without the text): the screen is read at all three scales,
low-confidence lines count too, and `scenario::ocr_line_resembles` forgives
a misread letter — the words of the phrase in a row among the line's words,
each of four letters or more at most one edit per six letters away
("Untitied", «Без назвация»), shorter ones exactly. With `notches` (1…50) the
wheel then turns that many notches down over the middle of the main window
and the next screen is read, until the screen no longer changes (the end of
the list) or `max_rounds` screens (default 30; the report says the end was
not reached). A hit fails the step with its place, and its screen is kept as
`NN-<step>-found.png`.

```toml
[[step]]
do = "no_text"
contains = ["Untitled", "Без названия"]
ocr = true
notches = 5
```

Every read is four pictures merged: inverted grey with raised contrast, a
hard threshold, plain grey, and a white top-hat taken at the screen's own
size before the enlargement — light text against whatever lies under it. The
top-hat is what reads white captions over light previews and a pale title
over the grey gradient of a card without a picture (the waywallen Discover
grid: the other three read 2 of 6 titles and none of 3 «Untitled»).

The first such scenario: `we-tab-translations` (needs the person's Steam
library: `share = ["~/.local/share/Steam"]`; the cards it opens are this
machine's).

## Progress journal: `journal`, `[[stand.command]]`, `[[stand.privileged]]`

`do = "journal"` (optional `window`, default `main`) reads every non-editable
text area on screen (`text`/`paragraph` over AT-SPI; Qt separates paragraphs
with U+2029, the robot turns them into lines) until it holds still, writes each
into `NN-<step>-journal-K.txt` and judges it by the application's journal lint (`App::lint_journal`; in Rexon `rexon-core/src/journal_lint.rs`)
(tests there) — for ANY progress journal, not one desktop:

* **raw output** — a line made for a machine: `repo/package  1:1.12.0-1.1
  51.96 MiB  15.06 MiB`, or only names, versions and sizes with no words for a
  person; a block of such lines is one finding;
* **counter run** — two or more lines in a row that differ only by a `(k/N)`
  counter (or not at all): "🔧 (1/6) Finishing…" … "🔧 (6/6) Finishing…";
* **count mismatch** — "Installing N packages" ≠ "Total packages: M", and
  "Checking: N packages" ≠ the lines "already installed" + M;
* **plural** — a number and a noun of the dictionary that do not agree
  ("4 пакетов"); Russian for now (`plural_dictionary`), after a preposition
  ("из 21 пакета") the number is not judged.

The counting lines are recognised by the product's OWN messages in the window's
language (`JournalVocab::current`: `check_intro`, `pkg_install_start_message`,
`pkg_total_message`, "already installed"), so a changed wording changes the
check with it.

To get such a journal without installing anything, the stand fakes both ends of
the package manager:

```toml
[stand]
expect_blocked = true                # required by [[stand.privileged]]

[[stand.command]]                    # first in the window's PATH, mode 0755
name = "pacman"                      # not a blocked command, not rexon*
text = '''#!/bin/sh
…answers -Q/-Qq/-Qi/-Sg/-Sp/-Si/-T from its own lists…'''

[[stand.privileged]]                 # what a blocked call answers instead of failing
contains = "rexon_install_"          # … when its arguments contain this
exit = 0
output = '''warning: cosmic-session-1:1.12.0-1.1 is up to date -- skipping
…the log of a real pacman run…'''
```

* the stub of `pkexec` & co. still RUNS NOTHING: it prints `output` and appends
  it to every existing `*.log` file its arguments name (a whole argument, or a
  word of a script passed as one — `pkexec bash -c '… > /tmp/x.log'`), each
  once; any other call stays blocked (126). With an answer the privilege session
  helper is shown owned by the person (a bwrap bind), so the window takes its
  old path — one `pkexec` with the log file in the arguments (rule Z5);
* ⛔ a `[[stand.command]]` must NEVER call the real program — by name it reaches
  itself, and by `/usr/bin/<name>` too under bubblewrap: on 06.12.2026 a fake
  pacman that did so made 12 411 processes and froze the session. Now the fake
  is only first in `PATH` (never bound over `/usr/bin`), sits behind a guard
  (`stand_command_guard`: a nested call of itself exits 125), is tried once with
  `-V` before the window starts (more than 16 processes in its group or 5 s — the
  stand refuses), and the window runs with `RLIMIT_NPROC` = the person's tasks
  + 2048, so a runaway gets fork failures instead of the machine. Keep the fake
  self-contained: a made-up database in the script.

`desktop-repair-journal-cosmic` (COSMIC, 2 of 29 packages missing — the journal
of 06.12.2026) and `desktop-repair-journal-xfce` (XFCE, 8 members of the
xfce4-goodies group missing) run «Проверить / Восстановить» in Russian and FAIL
on 0.1.3: raw table rows, "(k/N) Завершение установки…" runs, "Установка 29
пакетов" for 2, "Проверка: 4 пакета" for 44 + 21, "4 пакетов". They turn green
when the journal is fixed (plan 0.1.4).

## A program the machine has, hidden: `[stand] hide`

```toml
[stand]
hide = ["plasmashell"]   # the window runs as on a machine without Plasma
```

What an application says or does only where a program is installed ("in
Plasma too", a menu entry for a tool) is checked both ways on one machine:
every folder of the window's PATH that holds a hidden program is replaced by a
stand folder of links to all its other programs (`<profile>/hidden-path`), so
the window, and every program it starts, finds everything but those. Plain
program names, no slash; nothing of the machine changes. The journal says
`hidden from the window: plasmashell`. A program looked up by a fixed path
(`/usr/bin/plasmashell`) is not hidden — the application should look it up in
PATH like a shell does.

## A command on the stand: `stand_run`

```toml
[[step]]
do = "stand_run"
command = "XDG_CURRENT_DESKTOP=GNOME xdg-mime query filetype \"$HOME/probe.rxn\""
contains = "application/x-rexon-extension"   # every text must be in the output
lacks = ["application/zip"]                  # and none of these
timeout = 20
```

What a person would run in a terminal next to the application, on the stand:
`sh -c` with the window's environment (the stand's HOME and XDG folders, its
session bus, PATH with `hide` applied) in the window's sandbox (the live HOME
read-only, pkexec/sudo stubs), started in the stand's HOME. It passes on exit
0 within the step's timeout with every text of `contains` and none of `lacks`
in stdout + stderr; a command still running then is stopped (its process
group) and fails. The output goes to `NN-<step>-stand-run.txt`. A live run
skips it; a VM stand uses `guest_run`.

In `command`, `{app}` is the application's binary (`--window`) and `{home}`,
`{config}`, `{data}`, `{cache}`, `{state}` are the stand's folders — the same
placeholders a session stand fills in its `run` arguments and `[[stand.file]]`
texts. A value the shell would split (a space, a quote) is put in single
quotes — or, inside the command's own quotes (`cat "{home}/a file"`,
`'{app}'`), escaped for those quotes — so the scenario starts the same
application a second time without naming its path:

```toml
[[step]]
do = "stand_run"
command = "{app} --page settings >{home}/second.log 2>&1 & sleep 3; echo started"
contains = ["started"]
```

## A window without AT-SPI: `[stand] x_class`

```toml
[stand]
x_class = "org.vui.interaction"      # the WM_CLASS (instance or class) of the window

[[step]]
do = "stand_run"
command = "xprop -len 2000000 -name 'vui interaction' _NET_WM_ICON"
contains = ["Icon (16 x 16)", "Icon (256 x 256)"]
lacks = ["no such atom"]
```

A window whose toolkit has no accessibility bridge yet (a Vulkan UI) never
appears on the accessibility bus. With `x_class` the plain stand waits up to
60 s for a viewable X window of that `WM_CLASS` instead, and the scenario may
only use the steps that do not read the tree: `stand_run`, `fetch`, `file`,
`desktop_entry`, `sleep`, `note`, `window_shot` — what the window sets on the
X server is read with `xprop` in `stand_run`, what it draws with
`window_shot`. Not with `desktop`, `session` or `vm`.

## A picture of one window, read: `window_shot`

```toml
[[step]]
do = "window_shot"
x_class = "waywallen"            # the WM_CLASS (instance or class) of the window
name = "03-settings"             # the picture: 03-settings.png (default NN-<step>-window.png)
contains = ["Settings"]          # read in THIS window: every text there…
lacks = ["Error"]                # …and none of these (optional)
ocr_lang = "eng+rus"             # tesseract models (default: English + the window's language)
timeout = 20
```

The largest viewable X window of that `WM_CLASS` on the stand's own display —
found the way `[stand] x_class` finds it, so it works for a window with or
without AT-SPI — is cut from the stand's screen by its own place and size
(what the screen shows there, a GPU-drawn window included) and saved in the
output folder. With `contains`, `lacks` or `ocr_lang` the picture is read with
tesseract (the same four preparations as the `ocr = true` steps, each further
look at another scale) and judged by the text of that window alone: case and
runs of spaces do not count, a phrase may span two lines, lines tesseract is
unsure of (below 60 % confidence) are left out. The text read goes next to the
picture (`03-settings.txt`).

The step fails when no viewable window of the class appears within the
timeout, when nothing at all is read in it, or when a text of `contains` is
missing (one of `lacks` present) at every look until the timeout. Without
`contains`, `lacks` and `ocr_lang` it only takes the picture. Stand only (a
live run never photographs the person's screen); not with `session` or `vm`.
It replaces `import -window root` + `magick -crop` + `tesseract` in a
`stand_run`.

## A web page without a window: `fetch`

```toml
[[step]]
do = "fetch"
url = "https://wehrwolfmann.github.io/rexon/ru/"   # https://, http:// or file://
contains = ["releases/latest", "<html lang=\"ru\""]
lacks = ["releases/download/v0.1.3"]
untranslated = true                 # no English nobody translated in its text
allow_english = ["Wallpaper Engine"]  # as for `untranslated`
timeout = 30
```

A project's site, a download page, a feed: fetched with `curl` over the
robot's own network (the stand's `offline` is the window's), saved as
`NN-<step>-page.html`. It passes when the page is served (HTTP 200; a
`file://` page that exists), its HTML holds every text of `contains` and none
of `lacks`, and with `untranslated = true` none of the texts a reader reads —
the words between the tags, `<title>`, `alt`, `title`, `aria-label`,
`placeholder` and the description and `og:`/`twitter:` title metas; not
scripts, styles, `<code>`, `<pre>`, `<kbd>` or `<svg>` — looks like English
nobody translated (the same judge as `untranslated`, with `allow_english`
and the shared `english-allow.txt`). The window is not involved.

## Another distribution: `[stand] distro`, `[[stand.system_file]]`

A defect that shows only on Debian, Mint or Fedora (a store source offered
where it cannot work, a package name that exists only on Arch) is caught on
any machine: the stand shows the window another distribution's
`os-release`.

```toml
[stand]
distro = "debian"                    # arch, debian, ubuntu, mint, lmde, fedora, opensuse, steamos
# os_release = '''ID=void …'''          # or a text of the scenario's own (needs ID=)

[[stand.system_file]]                # any other file at a system path, read-only
path = "/etc/debian_version"
text = "12.8"

[[stand.command]]                    # the package manager the window looks for
name = "apt-get"
text = '''#!/bin/sh
echo "apt-get (stand) $*" >> "$HOME/apt-calls.txt"'''
```

* the text (`stand_system::DISTROS`, a fresh install of that release) is
  written into the stand profile and bound READ-ONLY over `/etc/os-release`
  and `/usr/lib/os-release` inside the sandbox (bubblewrap is required); the
  journal names the `ID`;
* a `[[stand.system_file]]` path is absolute and under a system folder
  (`/etc`, `/usr`, `/var/lib`, `/opt`…; never `/proc`, `/sys`, `/dev`, `/run`,
  `/tmp`, homes). A path whose folder does not exist on this machine
  (`/etc/apt/sources.list.d/x.list`, `/var/lib/dpkg/…` on Arch) is reached
  through a throw-away overlay of the nearest folder that does
  (`--overlay-src /etc --tmp-overlay /etc`): the window sees that folder as
  it is plus the new file, and anything it writes there is gone with the
  stand. bubblewrap 0.9 or newer;
* only what the window READS changes: the host's own programs (pacman on
  Arch) stay. A program that also looks for the package manager's binaries
  gets them as `[[stand.command]]` fakes (first in PATH, never calling the
  real program) — and what it would run as root goes to `[[stand.privileged]]`
  (see the journal section above), checked with `called` (below);
* a desktop stand refuses these keys: they are for the application window.

## A busy package manager: `[[stand.hold_lock]]`, `called`, `within_seconds`

"Another program holds the package database" is a state a person meets
after every login (the update notifier), and one a robot never sees on its
own. The stand holds the lock itself:

```toml
[stand]
distro = "debian"
expect_blocked = true

[[stand.hold_lock]]
path = "/var/lib/dpkg/lock-frontend"   # an absolute system path
kind = "fcntl"                         # fcntl (default) | flock | file
seconds = 20                           # held this long after the countdown starts…
after = "Install"                      # …at the end of the step with this label
                                       # (no after: from the window's start)

[[stand.privileged]]
contains = "conky-all"
exit = 0

[[step]]
do = "press"
name = "Install"
label = "Install"

[[step]]
do = "wait"                            # the waiting message «at once»:
contains = "waiting"                   # at most 5 s after the PREVIOUS step began
within_seconds = 5                     # (its action and settle included)

[[step]]
do = "called"                          # a blocked call whose arguments hold every word
contains = ["apt-get", "conky-all"]
after_lock = "/var/lib/dpkg/lock-frontend"   # … made after the lock was released
timeout = 60
```

* `fcntl` and `flock`: the stand opens a file of its profile, takes an
  exclusive lock (a POSIX record lock on the whole file, or `flock`) BEFORE
  the window starts and binds the file over `path` inside the sandbox (its
  folder through a throw-away overlay when it does not exist here — see
  `[[stand.system_file]]`). The window sees the same inode: a lock test
  (`F_SETLK`, `flock -n`) fails, `/proc/locks` lists it. When the time is up,
  the robot drops the lock;
* `file`: the lock is the file's presence (pacman's `db.lck`). The file lives
  in the sandbox's own overlay, so a shell started inside before the window
  creates it and removes it when the robot drops a flag file;
* every call of a blocked command (`pkexec`, `sudo`, AUR helpers — the
  stubs) is written with its time (epoch seconds) into `blocked.log`;
  `called` waits (the step's `timeout`) for one that holds every word of
  `contains` and, with `after_lock`, fails a call made while that lock was
  still held. `gone = true`: no such call (judged at once). The report shows
  every time from the window's start (`+12.3 s`). Stand only;
* `within_seconds` on `wait`: the element must be there at most that long
  after the previous step BEGAN, so a message that comes only after the
  press's settle, or ten seconds later, fails; the report gives the time.

## Toolkit warnings in the window's output: `no_warnings`, `[stand] warnings`

Qt and QML print a warning and go on: a binding loop, a value of the wrong
type ("Unable to assign [undefined] to QColor"), a script error. Nothing shows
on a screenshot, yet each is a defect a person meets somewhere — a page that
flickers, a colour left at its default, a button that does nothing. The
stand window's output is `window.log`; the robot reads it for the lines of
`window_log::WARNING_PATTERNS`: "Binding loop detected", "Unable to assign",
"ReferenceError", "TypeError", "is not a type", "Cannot read property".

```toml
[stand]
warnings = "fail"                    # at the end: any warning not excused fails the run
                                     # ("report": only listed in the report)
warnings_allow = [                   # a part of the line; say why in a comment
    # known: the empty-state column decides its visibility from its children
    'AppearancePage.qml:3039:13: QML ColumnLayout: Binding loop detected for property "visible"',
]

[[step]]
do = "remember"
mark = "start"

[[step]]
do = "no_warnings"                   # the output since that remember (no mark: since the start)
mark = "start"
except = ["Card.qml:42"]             # excused here
```

* each distinct line counts once (`×N` in the list), without its time and
  process prefix; the list goes to `NN-<step>-warnings.txt` (the step) or
  `warnings.txt` (the end of the run), the report quotes the first;
* the stand runs the window with `QT_FORCE_STDERR_LOGGING=1`, so Qt's own
  messages reach `window.log` and not the system journal (a scenario's
  `[stand] env` may override it); an application with its own message
  handler (Rexon's `qt:` lines) is read the same way;
* stand only. A scenario that walks every tab with `warnings = "fail"` is the
  check of the whole window.

## Numbers from live data: `scenario-lint`, `count_from`, `log_limit`

A scenario written on one machine easily expects a number that is true only
there. `steam-owned-movies` waited for "Startup movies available: 9" — seven
clips Rexon brings plus the two the owner's account bought in the Points
Shop. A third clip bought, and the scenario goes red with nothing broken; on
another machine it never meant anything.

### The lint: `scenario-lint`

```bash
brighella scenario-lint                       # tools/robot-scenarios of this tree
brighella scenario-lint path/to/scenarios x.toml --json
brighella scenario-lint --strict              # exit 3 when it finds any
```

It reads the expected texts of every `[[step]]` — `contains`, `name`,
`words` — and lists the numbers that look like counts: after a colon
("available: 9"), after a counting word ("Found 12", "Всего 9"), in brackets
("Downloads (3)"), before a plural ("9 items", "9 роликов"), in "3 of 7" /
"3 из 7", or a text that is only a number. It leaves alone what is no count:
a number inside a word (`mp3`, `Qt6`, `x86_64`), versions and decimals
(`0.1.5`, `2.5`), times and dates (`12:30`, `2026-12-26`), sizes
(`1920×1080`, `5120 × 2880`, `2x`), years (`1999`, `2026`), measures (`30 s`,
`2 GB`, `50%`), codes with a leading zero (`patch 0023`), and `#42`. Not
read: `label` (a title of the report, it decides nothing) and `gone` steps
(what must NOT be on screen cannot turn the run red with nothing broken).

A number it lists is either a constant or live data — say which in the step:

```toml
[[step]]
do = "wait"
contains = "Rexon fixed the paths (4 places)"
number_source = "fixed"              # a constant of the program or of the stand's own files
```

or compute it (next section). Findings are warnings: exit 0, unless
`--strict` (3). A scenario that does not parse — 1; a file that does not
read as TOML — 2. The same run prints the lookups that should be in sight
(see "In sight, not only in the tree" above).

### The expected number from its source: `count_from`

```toml
[[step]]
do = "wait"
contains = "Startup movies available: {count}"
count_from = { file = "~/.local/share/Steam/userdata/*/config/localconfig.vdf", lines = "GetStartupMovies", pattern = '\\"movie_webm\\"', plus = 7 }
timeout = 150
```

Before the step the robot counts and puts the number in place of `{count}`
in `name`, `contains`, `words` and the label (`wait`, `assert`, `log`):

* `file` — `~/…` is the robot's own HOME (the live data a stand shares
  with `[stand] share`), or an absolute path; a `*` in any part matches any
  run of characters, the counts of all the files it matches are added up; no
  file at all — the step fails ("no file matches");
* `pattern` — a regular expression; its matches are counted, line by line
  (required with `file`);
* `lines` — only the lines matching this regular expression are counted in;
* `files` instead of `file` — the number of files a path with `*` matches
  (their names filtered by `pattern`, if given); none at all is 0;
* `command = ["prog", "arg", …]` instead of `file` — a program run without a
  shell (30 s and 16 MiB of output at most, it must exit 0); its output is counted with `pattern`,
  or without one its first whole number is the count;
* `plus` — the constant part (what the program brings itself), may be
  negative;
* a list `count_from = [{ … }, { … }]` adds its sources up.

Rexon's startup movies, every source of the tab counted where it lies — the
clips Steam ships, the ones the account bought, the custom ones:

```toml
count_from = [
    { files = "~/.local/share/Steam/steamui/movies/*.webm", pattern = '^(deck_startup|oled_startup|bigpicture_startup|steam_os_startup|startup_machine|steamframe_startup_450x450|steam_os_family_startup)\.webm$' },
    { file = "~/.local/share/Steam/userdata/*/config/localconfig.vdf", lines = "GetStartupMovies", pattern = '\\"movie_webm\\"' },
    { files = "~/.local/share/Steam/config/uioverrides/movies/*" },
]
```

The journal and the report say how the number was found:
`{count} = 9 = 7 + 2 match(es) of … in …/localconfig.vdf`.
`{count}` without `count_from`, `count_from` without `{count}` in the texts
it looks for, or with `number_source = "fixed"` — a bad scenario.

### A warning, not a failure: `log_limit`

```toml
[[step]]
do = "remember"
mark = "start"
…
[[step]]
do = "log_limit"
label = "no startup movie downloaded for longer than 30 s"
log = "window"                       # default; any log of the stand
pattern = 'downloaded (?:to .* )?in (\d+(?:\.\d+)?) s'   # the first group is the number
max = 30
level = "warn"                       # default; "fail" makes it a failure
mark = "start"                       # only what was written since that remember
```

Every line of the log (since `mark`) where the number the first group of
`pattern` captures (a decimal comma reads as a point) is above `max`. With
`level = "warn"` the step is `WARN`: yellow in the journal (`  WARN …`), the
step list and the summary (`every step passed, 1 with a WARNING`, one
`WARNING step N (…): …` line each), listed in `NN-<step>-over-limit.txt`
and in `step-warnings.txt` of the run folder — and the exit code stays 0.
`--all` shows such a scenario as `PASS (1 warning(s))` and counts them on a
line of their own; its exit code does not change. Stand only.

## A second start: `relaunch`

What one start of the window leaves behind — caches, settings, a database —
is read by the next. A cache written in Russian and read by an English start
is a defect no single run shows. `relaunch` closes the stand window and
starts it again on the same stand:

```toml
language = "ru"                      # the first start

[[step]]
do = "open"                          # … the Russian start writes its caches …
section = "Steam"
sub = "Видеозаставка"

[[step]]
do = "relaunch"
language = "en"                      # the next start's language (default: the same)
keep_profile = true                  # the profile the first start left (default);
                                     # false: a fresh one, seeded again

[[step]]
do = "script"                        # … and the English start shows no Russian
script = "cyrillic"
role = "list item"
max_count = 0
```

* the window's whole process group is stopped (SIGTERM, then SIGKILL after
  5 s), the new start runs with the same buses, display, sandbox and locks;
  the robot finds its window on the accessibility bus (60 s), sizes it as
  the first and goes on with it; the journal names both pids;
* with `keep_profile = false` the stand HOME and XDG folders are emptied and
  `[[stand.file]]`, `[[stand.store_item]]` and the application's own seeding
  are done again;
* `window.log` goes on (both starts, each line with its pid); stand only, not
  on a desktop stand.

## The tray icon: `[stand] tray`, `tray`

A click on a tray icon that silently does nothing, a menu entry that leads
nowhere — no window test sees them. The stand serves a system tray: a
StatusNotifierWatcher (`org.kde.StatusNotifierWatcher`, the protocol of KDE,
GNOME's AppIndicator extension, Cinnamon, XFCE and Qt's `QSystemTrayIcon`)
on its session bus, started before the window, with the robot as its host.
A toolkit puts its icon there only when such a watcher is present (Qt asks
`IsStatusNotifierHostRegistered` first).

```toml
[stand]
tray = true

[[step]]
do = "tray"                          # the item: name = its id, title or (a part of)
name = "Rexon"                       # its tooltip; none — the first registered
names = ["Open Rexon", "Quit"]       # its menu holds these entries (anywhere)

[[step]]
do = "tray"
name = "Rexon"
menu = ["Sections", "Steam"]         # click this entry: a submenu, then its entry

[[step]]
do = "tray"                          # neither: Activate, as a left click does
name = "Rexon"
```

* the step waits up to its `timeout` for the item to register, then writes
  the item (id, title, tooltip, bus and path) and its whole menu — toggles
  as `[x]`/`[ ]`, disabled entries marked — into `NN-<step>-tray.txt`;
* the menu is read over `com.canonical.dbusmenu` after `AboutToShow` (Qt
  builds its menu just before it is shown); a click is the `clicked` event of
  the entry, through the same safety door as a press (`Quit`, `Remove`… need
  `allow`); a disabled entry fails the step instead of being clicked;
* what the click did is checked by the next steps: a tab of the window
  (`wait`), a file (`file`), a program a `[[stand.command]]` fake writes
  its calls from;
* stand only. Hiding the window to the tray needs a window manager's close
  button, which the stand has only with `BRIGHELLA_A11Y_STAND_WM`.

## Files after an action: `file`, `desktop_entry`

What a button leaves on disk is half of what it did: "Install for everyone"
that writes a shortcut starting a removed binary, "Remove" that leaves a
file behind, a description only in English. Both steps poll within the
step's `timeout`.

```toml
[[step]]
do = "file"
path = "$XDG_CONFIG_HOME/autostart/rexon*.desktop"   # ~/…, $XDG_{CONFIG,DATA,CACHE,STATE}_HOME/…
contains = "Exec="                                  # or an absolute path; * in the last part
min_count = 1                                       # matches holding every text (default 1)
lacks = ["NotShowIn=sway;"]                         # …and none of these (an old line a migration removes)

[[step]]
do = "file"
path = "/usr/share/applications/rexon.desktop"
gone = true                                         # nothing matches the path

[[step]]
do = "desktop_entry"
path = "~/.local/share/applications/rexon*.desktop"
names = ["Name", "Comment", "Exec"]                 # the keys that must be there (default)
language = "ru"                                     # and Name[ru], Comment[ru]… (or ru_RU)
except = ["for key \"NotShowIn\""]                  # known findings: listed, not failed
```

* paths are the window's: on a stand, its own HOME and XDG folders; an
  absolute path is read as the robot sees it (under `bwrap` the window sees
  the same root, with `[[stand.system_file]]` views on top);
* `desktop_entry` reads the `[Desktop Entry]` group of every match: each key
  of `names` present and not empty; with `language`, a translation for the
  translatable ones (`Name`, `GenericName`, `Comment`, `Keywords`); `Exec`
  and `TryExec` start a program that exists and is executable (`env` and its
  assignments skipped, `PATH` searched); `Type=Link` has no `Exec`;
* `desktop-file-validate`, when installed, adds its errors (its warnings are
  listed only); the whole verdict per file goes to `NN-<step>-desktop.txt`;
* `except` excuses a finding that contains one of its texts — say why in a
  comment.

## A login session: `[stand] session`, `starts`, `run`, `notification`, `clipboard`

What happens at LOGIN — autostart records, the compositor's startup lines,
the session's systemd units — no window step can see. A session stand raises
a session of its own instead of the window and counts what started.

```toml
[stand]
session = "sway-systemd"           # how the session is started (list below)
sync_args = ["--autostart-sync"]   # the application runs once with these BEFORE the session
beacon = ["rexon@rexon:tray"]      # <desktop id>@<managed block>: whose program becomes a beacon
session_wait = 16                  # seconds the session runs before the first step (default 16)

[[stand.file]]                     # {app} — the application's binary (--window)
path = "$XDG_CONFIG_HOME/autostart/rexon.desktop"
text = "[Desktop Entry]\nType=Application\nName=Rexon\nExec={app} --tray\n"

[[step]]
do = "starts"
program = "rexon"                  # a desktop id of `beacon`
expect = 1                         # how many starts
how = "unit"                       # optional: every start by the systemd unit (unit) or not (direct)

[[step]]
do = "run"                         # the application in the session (its environment, bus, display)
args = ["--autostart-check", "--notify"]
background = true                  # not waited for; else expect = <exit code>, contains = [output words]
                                   # (waited for up to the step's timeout, at least 2 min: a program
                                   # still running then is stopped with its group, the step fails)

[[step]]
do = "notification"                # came to the stand's notification service
contains = ["Autostart of"]        # words of its title and text
key = "copy"                       # then "press" the button with this action key
timeout = 30

[[step]]
do = "clipboard"                   # the session's clipboard (wl-paste) holds every word
contains = ["Rexon autostart report", "Starts:"]
```

What the stand raises — nothing of it shared with the person's session:

* its own `systemd --user` (own `XDG_RUNTIME_DIR`, HOME, config folders, a
  delegated scope `brighella-session-*.scope`; units that would touch the
  machine — sound, keyring, updates — masked) with its own session bus;
* a headless compositor (`WLR_BACKENDS=headless`) started as the kind says:

  | kind | how |
  |---|---|
  | `sway` | `sway -c` — nothing runs XDG autostart |
  | `sway-archconf` | + Arch's `/etc/sway/config.d/50-systemd-user.conf` |
  | `sway-systemd`, `sway-systemd-late` | + sway-systemd (session and autostart targets; `-late`: the autostart target 6 s late) |
  | `sway-uwsm` | `uwsm start sway` |
  | `sway-dex` | + `/etc/…/50-systemd-user.conf` and `exec dex -a` (a stand-in for dex that runs the records as dex does) |
  | `labwc`, `labwc-target`, `labwc-uwsm` | bare / its autostart starts `labwc-session.target` / under uwsm |
  | `wayfire`, `river` | their own autostart only |
  | `niri`, `niri-session` | bare / as its systemd service (niri-session); nested in a headless sway, niri has no headless backend |

* the `org.freedesktop.Notifications` service on the session bus: it keeps
  what was shown; `notification` with `key` sends `ActionInvoked` and
  `NotificationClosed` as a click on the button does.

Order: files → `sync_args` (in the environment the session will have:
`XDG_CURRENT_DESKTOP`, `XDG_SESSION_TYPE`) → beacons → the manager → the
compositor. A `[[stand.file]]` at the compositor's config is the person's
part of it; the stand's own lines (the screen, the environment, the kind's
lines) follow it.

The beacon: after the sync the PROGRAM of the record (`Exec=`, an absolute
path) and of the lines inside the named managed block (`>>> rexon:tray` …
`<<< rexon:tray`) is swapped for a beacon with the same name; arguments,
guards and units stay as the application wrote them; the person's own lines
(outside every block of the application) are swapped too — a second
`exec <program>` of theirs is a start as well; the application's OTHER blocks
(the same binary with other arguments) are not. The beacon writes down each
start — `how=direct` or `how=unit:<unit>` from its cgroup — and stays, as a
tray program does.

Kept in the output folder: `sync.txt` (the application's output),
`written.txt` (the records and configs as the application wrote them,
before the beacons), `units.txt`, `manager-env.txt`, `beacons.log`,
`guard-logs.txt` (`$XDG_RUNTIME_DIR/autostart-helpers/*.log`),
`compositor.log`, `run-NN.txt`, `notification-NN.txt`, `clipboard-NN.txt`.

uwsm and sway-systemd's scripts are not everywhere: they come from the folder
named by `BRIGHELLA_SESSION_ASSETS` (`uwsm-prefix/{bin,lib/systemd/user}`,
`sway-systemd/{units,config.d,src}` — the sway-systemd source tree), or,
without it, from the installed packages (`uwsm`, `sway-systemd`: the units
of `/usr/lib/systemd/user`, the snippets of `/etc/sway/config.d` or
`/usr/share/sway/config.d` turned back into templates — a VM guest that
installs them in `setup`). Without either, or without the compositor, the
scenario is skipped (exit code 5). The stand ends by PID: every process
whose environment has the stand's HOME. A session stand has only the steps
`starts`, `run`, `notification`, `clipboard`, `file`, `sleep`, `note`; it
never runs live.

`run` takes `program` — another program of the session instead of the
application (`program = "/bin/sh"`, `args = ["-c", "…"]`); `{app}`,
`{home}`, `{config}`, `{data}`, `{cache}`, `{state}` in the arguments are
filled in.

Any session scenario runs in a virtual machine with `--vm NAME` (the
scenario's own `[stand] vm` otherwise): the robot inside raises the same
session there (`--window` — the application delivered, an AppImage).
Two kinds exist ONLY in a VM guest:

* `session = "login:<command>"` — a REAL login: the user `bglogin` (made if
  missing) logs in on tty3 by the getty's autologin and its login shell runs
  the command once (`login:niri-session`, `login:Hyprland`, `login:sway`,
  `login:uwsm start -e -D Hyprland hyprland.desktop`): the person's own
  systemd manager, logind session, seat and GPU. The files go into its HOME,
  the sync runs as that user, the beacons are as above; `run` and
  `clipboard` run as that user in the session's environment (taken from the
  compositor's process). The guest robot runs as root (`sudo -n`); the
  session stays after the run, so `vm-final.png` is what the person sees.
  The getty drop-in (`zzzz-brighella-autologin.conf`) sorts after a live
  ISO's own autologin. `login:env XDG_SESSION_TYPE=wayland gnome-session`
  is GNOME's own session on the console (desktop name GNOME).
  `login:gdm` — an installed GNOME machine booted to a console: GDM's own
  automatic login for the user (`/etc/gdm/custom.conf`, Debian's
  `/etc/gdm3/daemon.conf`, other keys kept), the display manager restarted;
  GNOME starts as after a typed password, its first-login assistant marked
  done.
* `session = "here"` — the guest's OWN desktop (the live session of Plasma,
  GNOME…): its notification service and clipboard. The files go into the
  real HOME; `[stand] env` is added to the sync and to every `run`. A
  `notification` step there looks for the notification ON THE SCREEN — the
  desktop shell's accessibility tree (`plasmashell`, `gnome-shell`…), one
  window holding every word of `contains` — and presses the button `name`
  (its label, any of) by its action named click, press or activate (else the
  first). Without an action the VM host clicks the button's middle; a button
  with neither an action nor a place on the screen (GNOME Shell 49) is
  pressed as a person does: Super+N or Super+V, then Tab, Shift+Tab or
  arrows until the accessibility tree gives it the focus, then Enter; else
  the host reads its words on the screen and clicks them.

## Visual comparison: `compare`

`assert` measures a rectangle; `compare` looks at the pixels: the picture of an
element (or of the whole main window) against a golden PNG kept in the tree,
within a tolerance. It catches what names and states do not show — a grid that
lost a column, a preview drawn black, a card that shifted by 30 px.

```toml
[[step]]
do = "compare"
label = "Global Themes grid looks as before"
golden = "tools/robot-scenarios/golden/release-0.1.3-mate/global-themes.png"
region = { name = "Menta", role = "list item" }  # or name/role/in on the step itself;
                                                  # neither — the whole main window
tolerance = 0.02         # share of differing pixels allowed (default 0.002 = 0.2 %)
pixel_threshold = 24     # a pixel differs when a channel moves by more (default 24)
mask = [ { x = 0, y = 0, w = 200, h = 40 } ]      # ignored, in the region's pixels
```

The rule lives in `src/visual_compare.rs` (tests there) and knows
nothing about AT-SPI — two RGBA buffers in, a verdict and a diff out:

* a pixel differs when one of R, G, B, A moves by more than `pixel_threshold`
  (antialiasing noise stays under 24, a changed colour or a moved edge does not);
* masked rectangles leave both the count and the total;
* the step fails when differing / compared > `tolerance`;
* a different SIZE fails whatever the tolerance, without scaling: the stand's
  screen and fonts are fixed, so a card that is 12 px wider IS the regression,
  and scaling would blur it into "a few pixels differ".

How the picture is taken (stand only — `compare` defaults to `only = "stand"` and
refuses `"live"`: a live desktop has its own theme, fonts and wallpaper): the
element is found as for `press` (an element only partly in view — a card
half under the edge of its scrolled area, which the toolkit still marks SHOWING —
is first scrolled into the middle of the area, else its rectangle would cut out
the page above it), its rectangle is read over AT-SPI, the stand's
screen is captured and the rectangle cut out of it; this repeats every 0.5 s
until two looks in a row are identical (at most 10 s; the report says "steady
after N looks" or "NOT steady"). The report line of the step has the share of
differing pixels, the tolerance, the pixel threshold, the largest difference and
the box around the differences. On a failure the output folder gets
`NN-<step>-actual.png` (what the robot saw) and `NN-<step>-diff.png` (the golden
picture greyed out; red — differs, blue — masked, magenta — only one of the two
pictures has this area).

Golden pictures: `golden` is a relative `.png` path from the root of the tree
that holds the scenario (the folder above `tools/robot-scenarios`), by custom
`tools/robot-scenarios/golden/<scenario>/<what>.png`. They are rewritten only on
purpose:

```bash
$R --scenario tools/robot-scenarios/release-0.1.3-mate.toml --window … --update-golden
REXON_UPDATE_GOLDEN=1 $R --all --window …      # every scenario (the flag works with --all too)
```

An AppImage window (see "The kind of window" above) takes its own golden picture
`<what>.appimage.png` next to `<what>.png` when there is one, else the common
picture; `--update-golden` with an AppImage writes `<what>.appimage.png` and
leaves the package's picture alone. The tolerance stays the same for both: a
kind that draws differently gets a picture of its own, not a wider margin.
Measured (Rexon 0.1.3, `release-0.1.3-mate`, 07.12.2026): the AppImage's Menta
card differed from the package's golden picture by 9.4 % of its pixels (other
font files and hinting), against its own picture by 0 %.

With the flag a `compare` step writes what it sees and passes with "golden
created" / "golden updated"; look at the new PNG before committing it. Without
the flag a missing golden file is a FAIL with `NN-<step>-actual.png` and the hint
— a new step never passes against itself. Take golden pictures with the window
binary of the branch they are for, and run the same scenario again without the
flag: it must pass.

What to mask or avoid. The stand draws the same picture twice in a row when
nothing moves (measured: see the numbers below), so the masks are for what
moves by itself:
* a clock or a "N minutes ago" label — mask its rectangle;
* animations: a busy indicator, a pulsing highlight, a GIF or video preview,
  a spinner while a catalog loads — wait until it is gone (`wait … gone = true`,
  `sleep`) or mask it; the steady-look loop waits for a picture that holds
  still, but a looping animation never does;
* the mouse pointer: `import` on Xvfb does not capture it, nothing to mask;
* text antialiasing: by default Qt Quick drew some labels with subpixel
  (coloured) edges and others grey, a different mix on every run — the same
  Settings window differed by 0.03…1.35 % (largest channel difference 90) with
  nothing changed. The stand therefore runs the window with
  `QSG_DISTANCEFIELD_ANTIALIASING=gray` (a scenario's `[stand] env` may override
  it; golden pictures taken with another value will not match);
* hover and focus: the robot's own clicks leave a hovered or focused control —
  compare before pressing, or compare an element away from the last click;
* content from the network (store cards, their order and pictures) changes
  without us — compare local things (installed themes, the Settings page), or
  stage the store with `[[stand.store_item]]` and `offline = true`;
* text in the interface language: golden pictures are taken with the scenario's
  `language`; a changed translation changes the picture (that is a real change).

Measured on the stand (`release-0.1.3-mate`, two runs in a row, 30.11.2026):
with grey text antialiasing, the Menta card (324x285) had 0 differing pixels in
every run against the golden picture of the first, the largest channel
difference 0–3 of 255 (the default `pixel_threshold` of 24 leaves a wide
margin). The whole Settings window (1920x1200) too, except that one run in two
showed a keyboard focus ring on the Desktops tab (0.061 %, difference 174) — the
scenario masks the tab strip. Before the antialiasing fix the same window
failed one run in three.

Games and other windows without buttons. The comparison takes buffers, not
AT-SPI elements, so a frame of a game port is compared the same way:
`visual_compare::compare(&frame, &golden, &params)` with frames captured from
the window (by name or PID) after a sequence of key presses.

## Desktop stand: clicks on the wallpaper under the icons

`[stand] desktop = "mate"` raises a DESKTOP on the stand instead of the Rexon window
(`src/desktop_stand.rs` decides, the robot runs it): Marco with
compositing (`marco --composite`), Caja's desktop (`caja -n --force-desktop`) and the
waywallen daemon (`/usr/bin/waywallen --no-ui --no-tray --plugin /usr/lib/rexon/engine`)
showing `wallpaper` — a source id of a package the scenario writes with
`[[stand.file]]` under `~/.steam/steam/steamapps/workshop/content/431960/` (the
robot asks the daemon over its control plane to auto-detect the library, rescan
and apply it). Caja runs with its own HOME, dconf, session bus and
`GDK_CORE_DEVICE_EVENTS=1` (under Xvfb GTK takes XTest clicks only from the core
device). The stand's dconf gets `org.mate.background picture-filename=''` (the
packaged default is an unexpanded `${prefix}/…/Stripes.png`: on a fresh profile
Caja retries it without end, one core busy and ~25 MB/s of memory — measured
04.12.2026; the desktop also runs under a 2 GiB data limit),
`draw-background=false`,
`show-desktop-icons=true`, `org.mate.Marco.general compositing-manager=true`:
only with compositing is Caja's icon window 32-bit with transparent empty places,
as on a real MATE desktop.

Which display client the daemon starts is a manifest the stand writes into its
own `$XDG_DATA_HOME/waywallen/displays/x11.toml`: `[stand] display_client`, or
`--display-client PATH` on the command line (it wins; `--all` passes it on);
default — `waywallen-x11` of the daemon's own installation.

The daemon is the application's system package one (`WallpaperEngine::system_daemon`),
else `waywallen` in PATH, else the first of `WallpaperEngine::fallback_daemons` that
exists (the launcher of a Flatpak app; such a daemon gets no `--plugin`: its sandbox
does not see the engine folder).

`[stand] web_page = "~/…/index.html"` (a `[[stand.file]]` of the stand HOME) shows
the page with the application's own wallpaper host instead of the daemon
(`App::web_page_host`: the host built next to the window; without it the scenario
is SKIPPED). No waywallen, no display client; the host's output is the `host` log
(`log = "host"`).

```toml
[stand]
desktop = "mate"
wallpaper = "3999999001"

[[step]]
do = "remember"                      # the picture of an area and where every log ends
mark = "a"
area = { x = 560, y = 400, w = 800, h = 400 }

[[step]]
do = "click_at"                      # XTest click: x/y, point = "empty", or an element
point = "empty"                      # an empty spot of the desktop (transparent icon window)
near = [960, 450]                    # … nearest to this point
button = "left"                      # left (default) | middle | right; double = true

[[step]]
do = "changed"                       # the area of "a" differs (within timeout); "unchanged":
mark = "a"                           # it holds still for `seconds` (default 3)
tolerance = 0.05                     # pixel_threshold, mask: as in compare

[[step]]
do = "log"                           # a log of the stand has a line with `contains`
log = "daemon"                       # daemon (with the display client's lines) | client | desktop | wm |
contains = "pointer button"          # host | window | xvfb | dbus
mark = "a"                           # only what was written after that remember
gone = true                          # … has NO such line
```

`click_at` with `name`/`role`/`contains` clicks the middle of an element found over
AT-SPI (a desktop icon: Caja is the application the steps look into); with
`ocr = true` it clicks `dx`/`dy` pixels from the middle of a text read on screen — a
control of the application window that reads neither way, next to a line that does
(Rexon's `desktop-steam-animated-apply`: «Stop Live Wallpaper» just above «From a
file», `dy = -38`). A fixed point does not do: the scroll position differs from run
to run. `assert …
state = "selected"` also asks the element's container (`Selection.IsChildSelected`):
a GTK icon view — Caja's desktop — keeps the selection there and never marks the
icon itself SELECTED. The point
`"empty"` is read from the icon window's alpha: the nearest spot (on a 4-pixel grid)
with 12 transparent pixels every way. `click_at`, `remember`, `changed`/`unchanged`
and `log` run on the stand only (`only = "live"` is refused): a live run never clicks
at a bare point of the person's screen (live OCR clicks only a read text inside the
active app window — see "Reading the screen live" under Safety). A failed `changed`/`unchanged` leaves
`NN-<step>-after.png` and `NN-<step>-diff.png`; `remember` leaves `NN-<step>-area.png`.

A machine without Marco, Caja, waywallen or the display client SKIPS the scenario:
exit code 5, `SKIPPED (not here)` in the `--all` summary, which does not fail the run.
Time: about a minute (the web renderer starts).

`tools/robot-scenarios/desktop-wallpaper-clicks.toml`: (a) a click on an empty spot
changes the web wallpaper and the client logs a forwarded button; (b) a click on a
Caja icon leaves the wallpaper as it was, logs nothing, and the icon is selected; (c)
a right click on an empty spot opens Caja's desktop menu. The released
`waywallen-x11` 0.4.8 fails (a); the build with the click-through fix passes:

```bash
$R --scenario tools/robot-scenarios/desktop-wallpaper-clicks.toml --out ~/robot-desk
$R --scenario tools/robot-scenarios/desktop-wallpaper-clicks.toml --out ~/robot-desk-fix \
   --display-client ~/build/waywallen-x11-clickthrough/waywallen-x11
```

### As a person has it: `display_client = "packaged"`, the Rexon window on the desktop

`display_client = "packaged"` (or `--display-client packaged`, which turns any
desktop scenario into this mode) runs only what the installed packages give: the
stand writes no display manifest, `PATH` loses the folders of the live HOME
(`~/.local/bin` with a waywallen AppImage, `~/.cargo/bin`), and a missing client is
not a reason to skip. Before the stand starts the robot decides
(`desktop_stand::packaged_client`): `/usr/bin/waywallen-x11` if a package installed
it; else, with `window = true`, Rexon's own output (`rexon-wallpaper-host --mode
waywallen`, which Rexon registers with the daemon on «Apply»); else the run FAILS
(exit code 3) with "no X11 display client: waywallen-x11 is not installed … —
Wallpaper Engine wallpapers cannot reach the desktop". The decision is in the journal.

`[stand] window = true` puts the Rexon window (`--window`, maximized) over the
desktop, as a person opens it: Rexon starts the daemon itself (its output file
is linked as `daemon.log`, a copy stays after the run), and the wallpaper is picked
in the Wallpaper Engine tab — the stand applies nothing, so no `wallpaper`. The
steps still look into Caja over AT-SPI; the Rexon window is driven with
`ocr = true` (the waywallen pages publish nothing to AT-SPI). `[stand] share`
works here too, only with `window = true`: the live folders are bound read-only
into the window's HOME (the Steam tab over a real desktop needs `~/.steam`); a
desktop stand without the window refuses it. Two more steps:

```toml
[[step]]
do = "minimize"                      # the Rexon window, to look at the desktop;
                                     # do = "restore" brings it back
[[step]]
do = "color"                         # >= share of the area is that colour
area = { x = 40, y = 98, w = 100, h = 22 }
color = "#20c040"
pixel_threshold = 48                 # per channel (default 40)
share = 0.8                          # default 0.9; polled until the timeout
```

The reverse, for "the desktop went black": `absent = true` — the colour must
cover LESS than `share` (default 0.5) of the area at every look until the
timeout, and the step fails at the first look where it does not. `not_black`
is that for black (±12 per channel):

```toml
[[step]]
do = "not_black"                     # = color "#000000", absent, share 0.5
area = { x = 400, y = 200, w = 1400, h = 900 }
timeout = 8                          # looked at every half second, all 8 s
```

It catches a window of ours painted black over the desktop's background (a
DESKTOP-type window of a wallpaper or widget host) without knowing what the
wallpaper looks like.

### When the session with the daemon ends: `display_spawn`, `stand_process`, `x_window`

A display client the daemon starts dies with the daemon (the daemon gives it
`PR_SET_PDEATHSIG`), so what such a client does when its session ends never
shows on a stand the daemon runs. `[stand] display_spawn = "stand"` makes the
stand start the client itself, as a session or a person would (the manifest
says `spawn = "external"`, the client gets `--socket` of the daemon in the
stand's runtime folder, its output is the `client` log): it outlives the
daemon. `[stand] background = "#208080"` gives the desktop a background of its
own (a root pixmap in `_XROOTPMAP_ID`, as a desktop sets it; the compositing
Marco paints the root black without one), so "the window went away" is a
colour on screen.

```toml
[stand]
desktop = "mate"
wallpaper = "3999999002"
display_spawn = "stand"              # the client outlives the daemon (log "client")
background = "#208080"               # the desktop's own background

[[step]]
do = "stand_process"                 # a process of the stand: daemon | client
process = "daemon"
stop = "TERM"                        # TERM | KILL to the process itself, not its group;
                                     # or start = true: the same command line, the log goes on

[[step]]
do = "x_window"                      # every X window of this WM_CLASS (instance or class)
x_class = "waywallen-x11"
state = "withdrawn"                  # normal | iconic | withdrawn (by WM_STATE; withdrawn
                                     # is also not viewable), polled until the timeout
```

`process = "daemon"` works on ANY stand, not only a desktop one: where the stand
did not start a daemon itself (a plain stand, or `window = true`), the step
stops the wallpaper daemon the application started — the one process under
the robot whose file (or `argv[0]`) is the application's daemon
(`App::wallpaper_engine`: its system daemon, `waywallen`, the fallbacks), never
one of the person's session. Its command line, environment and working folder
are read from `/proc` first; `start = true` runs it again the same way, in the
window's sandbox, as the stand's own (output in `daemon.log`, stopped with the
stand) — what `systemctl --user restart` does to a person's daemon. Without
`--ws-port` on its command line the start only checks the daemon stays up; the
next steps wait for the application to reconnect:

```toml
[[step]]
do = "stand_process"                 # the daemon the application started
process = "daemon"
stop = "TERM"

[[step]]
do = "stand_process"
process = "daemon"
start = true

[[step]]
do = "wait"                          # the window is alive and talks to it again
name = "About waywallen"
timeout = 60
```

A stopped daemon's group members still there 2 s after it exited are
stopped and named in the step's line (the renderers it started should go
with it by themselves). After `start = true` the daemon shows the wallpaper
it showed before (its own restore); a step waits for the client's
`first frame` line. Example: `desktop-x11-session-end` (kept with the
waywallen-display check, not in a project tree).

`[[stand.file]] from = "tools/robot-scenarios/media/robot-green.mp4"` copies a file of
the tree (a path from the tree root, as `golden`) instead of `text`. A package file of
this machine may be copied too — `from = "/usr/lib/wine/x86_64-windows/aero.msstyles"`
(under `/usr/lib/` or `/usr/share/`, no `..`); where it is missing the scenario is
SKIPPED (exit code 5). In a VM scenario such a path is the guest's.

The waywallen «Apply» is a QmlMaterial button: not in the tree, and tesseract does
not read its dark label on the light button. The scenarios click it at its place
(`click_at x = 1766, y = 1159`: the bottom of the details panel of the maximized
window on the 1920×1200 stand), after an OCR wait for the panel ("Layout
override"), and check the effect (a display registered, the colour on the desktop).

`desktop-we-wallpapers` (the self-built client) and `desktop-we-wallpapers-packaged`:
Wallpaper Engine → Auto detect libraries → the card of a Workshop video
(`Robot Green Video`, green with a moving white square) → Apply → minimize: the
green is between the Caja icons and on the open desktop, the frames change; then
restore → the picture card (`Robot Magenta`, the waywallen image source,
`~/Pictures/Wallpapers`) → Apply: magenta, holding still.
`desktop-wallpaper-clicks-packaged`: the web wallpaper of `desktop-wallpaper-clicks`
applied from Rexon with packages only, the web page's colour checked on the desktop
before the clicks (a)–(c). Time: about a minute each.

## A virtual machine: `[stand] vm`, `[stand.deliver]`

A scenario may run inside a virtual machine instead of this machine's stand: a
live session of another distribution, the application as a person there gets it.

```toml
[stand]
vm = "lmde"                     # <vms>/lmde/brighella-vm.toml; <vms> = $BRIGHELLA_VM_DIR or ~/VMs
distro = "lmde"                 # used when the same file runs on this machine's stand (--no-vm)

[stand.deliver]
appimage = "~/build/rexon-appimage/out/Rexon-*-x86_64.AppImage"   # a * takes the newest match
# package = "~/build/out/rexon_*_amd64.deb"   # installed with the machine's install_package
# run = "/usr/lib/rexon/rexon-main-window"    # the window binary the package installs
collect = ["~/.cache/rexon", "/tmp/rexon-*.log"]   # guest files brought back (collected/)
```

`--window PATH` delivers that file instead of `[stand.deliver]`. The machine
describes itself in its own folder, `brighella-vm.toml`:

```toml
name = "LMDE 7 Cinnamon, live session"
iso = "lmde-7-cinnamon-64bit.iso"          # files of the machine's folder only
iso_sha256 = "520b9de3…"                    # checked once, remembered by size and time
# disk = "disk.qcow2"                       # attached with -snapshot: never written
# uefi = true                               # OVMF firmware (a disk installed in UEFI mode);
                                            # variables: a run copy of ./ovmf-vars.fd or the empty store
# kernel = "boot/vmlinuz"  initrd = "boot/initrd.img"  append = "…"   # direct boot
memory = 6144                               # MiB (default 4096)
cpus = 4                                    # (default 2)
resolution = [1280, 800]                    # the guest screen (default)
boot_seconds = 360                          # the boot to a still desktop may take (default 300)
settle_seconds = 45                         # the screen is not looked at before (default 40)
terminal = ["ctrl+alt+t"]                   # keys that open a terminal in the session
setup = ["sudo apt-get update -qq", "sudo apt-get install -y -qq xdotool imagemagick tesseract-ocr tesseract-ocr-rus"]
install_package = "sudo apt-get install -y {file}"
# guest_robot = "bin/robot-old-glibc"       # a robot built for an older C library
# debs = "debs"                             # packages delivered BEFORE setup (offline install)
# gpu = "venus"                             # virtio-vga-gl through the host's GPU
                                            # ("virgl" or "gl": OpenGL; "venus": + Vulkan), -display egl-headless
# render_node = "/dev/dri/renderD129"       # with gpu: the host's GPU that draws (default: qemu's first)
```

`debs` names a folder of the machine's folder whose `*.deb`/`*.rpm` come into
`~/brighella/debs/` before `setup` (sha256 checked): the robot's programs
installed without the network — a live session has no package lists, and on
a slow or shared line `apt-get update` alone took over 20 minutes (10.12.2026,
three machines at once). `~/VMs/lmde-venus` installs the missing ones of 52
Debian 13 packages (xdotool, ImageMagick and their libraries) with `dpkg -i`;
its first `setup` line also turns the screensaver and the lock off (a long
setup otherwise leaves the session at the lock screen, and every colour step
sees the clock).

`gpu` gives the guest a render node (what the waywallen renderers need: on a
plain `virtio-vga` they get none). It is a machine of its own folder — the
same ISO linked there (`~/VMs/lmde-venus`) — so the plain one stays as it is.
QMP `screendump` has no surface for such a device (qemu 11.1, egl-headless):
the robot then reads the frame over the machine's own VNC socket (raw RFB,
`vnc_grab`), so the boot is still watched and `vm-final.png` still taken; with
neither, the boot goes on blind and the agent's line decides.

`uefi = true` boots an installed disk with the OVMF firmware (Fedora Atomic,
openSUSE Aeon, Vanilla OS, NixOS with systemd-boot, SteamOS boot only in
UEFI mode). The firmware writes its variables (boot entries) while it runs,
so the run gets a copy, `<vm>/brighella/ovmf-vars.fd`, made afresh for each
boot: of the machine's own `ovmf-vars.fd` (the one its manual start has
been writing, with the installed system's entry) or, without it, of the
firmware's empty store — the firmware then finds the disk's
`\EFI\BOOT\BOOTX64.EFI` by itself. The machine's own file is only read,
as the disk under `-snapshot`. No OVMF on this machine (`edk2-ovmf`,
`ovmf`) — the run stops before qemu starts and says so.
`~/VMs/steamos`: SteamOS 3.9 installed from Valve's recovery image,
straight into Desktop Mode.

What happens (`src/vm_stand.rs`):

1. The machine is taken: an exclusive `flock` on `<vm>/brighella.lock`, and no
   other qemu may use the machine — its folder (also as the working folder of a
   qemu started with relative paths, like a hand-made `start-vm.sh`), its ISO or
   disk. A busy machine is waited for with `--vm-wait SECONDS` (looked at once a
   minute) or the scenario is SKIPPED (exit code 5) and the report names the
   PIDs of the qemu that holds it. ⛔ Somebody else's qemu is never stopped.
2. The robot starts its own qemu: KVM, user networking only (`-netdev user`,
   no `hostfwd`/`guestfwd`), the disk with `-snapshot`, no window; QMP, VNC
   (`vnc.sock`, to watch it), the serial log and the pidfile in
   `<vm>/brighella/`. The qemu dies with the robot (`PR_SET_PDEATHSIG`) and is
   quit over QMP at the end.
3. The boot: QMP `screendump`s until the screen is graphical and still
   (`boot.png`); then the `terminal` keys and ONE typed line start the guest
   agent from the robot's channel — a small HTTP server on `127.0.0.1` at a
   free port, `10.0.2.2` for the guest. The agent asks for commands and posts
   their output back; nothing in the guest listens. No agent → up to five tries
   (`bootstrap-failed.png`).
4. `setup` (each command must succeed), then the delivery: the robot binary
   itself (`guest_robot` if given), the scenario and the application, each
   checked with sha256; a package is installed.
5. The robot runs INSIDE the guest: `--vm-guest` attaches to the guest
   session's accessibility bus like a live run, starts `--window` there
   (`QT_FORCE_STDERR_LOGGING=1`, the output in `window.log`), and treats the
   guest's whole screen as the stand's: every step works — `open`, `press`,
   `assert`, `full_text`, `not_blank`, `color`/`not_black`, `compare`, `log`,
   screenshots of the whole guest screen; `only = "stand"` steps run, `only =
   "live"` ones are skipped. `[[stand.file]]`, `distro` and the other stand
   preparations are for this machine's stand: the guest is the real system.
6. Before the machine goes down (a live session forgets everything): the
   guest's output folder, `collect` and the journals (`collected/journal-user.txt`,
   `journal-warnings.txt`) come back over the channel into `--out`; the last
   screen is `vm-final.png`; `vm.txt` is the host's journal of the machine
   (boot, agent, setup, delivery). `report.txt` starts with these lines, then
   the guest robot's report. The exit code is the guest robot's.

A command in the guest — what the application is judged by from outside it,
such as a screen reader started before the checks and its speech log read
after them:

```toml
[[step]]
do = "guest_run"
command = "sudo -n apt-get install -y -qq orca"   # sh -c in the guest
timeout = 600                                      # must exit 0 within it

[[step]]
do = "guest_run"
command = "orca --replace --debug --debug-file=/tmp/orca-debug.txt"
background = true                                  # started; ends with the run

[[step]]
do = "guest_run"
command = "grep -c \"SPEECH OUTPUT: '.*Rexon\" /tmp/orca-debug.txt"
contains = ["1", "2"]                              # optional: texts the output must hold
```

* only in a scenario with `[stand] vm`; outside a guest (`--no-vm`) the step
  is SKIPPED — the command is for the guest, never for this machine;
* passes on exit 0 (and every text of `contains` in stdout + stderr) within
  the step's timeout; a command still running then is stopped (its process
  group) and fails; the output goes to `NN-<step>-guest-run.txt`, which comes
  back with the guest's output folder;
* `background = true` only starts the command (no `contains`); its process
  group is stopped when the run ends.
  Rexon: `tools/robot-scenarios/brighella/vm-lmde-orca.toml`.

A machine may keep guest folders between boots: `cache = ["/var/cache/libdnf5"]`
in its description (dnf with `keepcache`, apt's `/var/cache/apt/archives`):
after the first `setup` that succeeds each is packed into
`<vm>/cache/<path with _>.tgz`, later boots unpack it before `setup` — a slow
line downloads packages once. `console = true`: the machine boots to a text
console with a shell logged in (an install ISO such as Arch's) — the agent's
line is typed there, no `terminal` keys, a still screen counts without a
desktop's colours. `console_user = "bgarch"` with it: the typed line makes
that user (sudo without a password, lingering) and runs the agent as them
with its `XDG_RUNTIME_DIR`, so `setup` and the robot run as a person, not
root (uwsm refuses root). `[[stand.file]]` of a scenario with `[stand] vm`
may take `from = "/usr/share/…"`: the package file of the guest (Hyprland's
example config). Besides `journal-user.txt` the run brings back the user's
whole journal of the boot, `collected/journal-uid.txt` (a session's own
systemd manager logs there, not to `journalctl --user`).

The guest's channel also takes input from the host, through QMP's USB
tablet and keyboard: `POST /click` (`"x y"`, screen pixels), `POST /keys`
(QMP qcodes, `"meta_l+n tab ret"`) and `POST /click-text` (a phrase: the
host takes the screen, reads it with tesseract, eng+rus, and clicks the
middle of the phrase on one line; the screen and its TSV stay in the run as
`ocr-<id>.png`). The answer says what was done or why not.

`--vm-console NAME --out DIR` boots a machine as for a scenario (agent,
`cache`, `setup`) and runs the shell scripts that appear in `DIR/cmd/`
(`001.sh`, `002.sh`… in name order) in the guest: the output and
`__EXIT=<code>` into `NNN.out`; directives in a script — `#OFFER
name=/host/path` (the guest fetches it from `$BRIGHELLA_CHANNEL/f/name`),
`#KEYS ctrl+alt+f3` (pressed by the host before), `#SHOT name.png` (the
host's screenshot after), `#TIMEOUT s`; files the guest posts to
`$BRIGHELLA_CHANNEL/up/<name>` land in `DIR/up/`. `DIR/stop` ends it. For
looking around in a guest and for what the robot cannot do yet.

`--no-vm` runs a `[stand] vm` scenario on this machine's stand (the AppImage
or `--window` as usual); `--all` does that for every such scenario unless
`--with-vm` is given — a whole run does not boot machines by itself.
Needs: `/dev/kvm`, `qemu-system-x86_64` (else SKIPPED), `sha256sum`, `tar`.
In the guest: `bash`, `curl`, a terminal on a key, and what `setup` installs.
The guest robot is this binary: its C library must be as old as the guest's or
older (a build on glibc 2.39 runs on Debian 13; for Debian 12 give `guest_robot`).
The window is found as everywhere: by its binary's name (the application's
facts; with `brighella --window PATH` — the delivered file's name) under the
process the guest robot started. A window that never reaches the guest's bus
is reported with the reason when its Qt has no AT-SPI bridge (an AppImage
whose bundled Qt was built without it: no screen reader sees it either).
Time on LMDE 7 live: about 1.5 min to a desktop, then `setup` (`apt-get
update` and the robot's programs: minutes on a slow line), then the scenario.
Rexon: `tools/robot-scenarios/brighella/vm-lmde-appimage-smoke.toml`.

### The session's own desktop: `desktop = "cinnamon"` with `vm`

A desktop scenario inside a machine checks the wallpaper on the real
desktop of its session (Cinnamon: Muffin composites, Nemo draws the icons),
not on a desktop the robot raises:

```toml
[stand]
vm = "lmde-venus"
desktop = "cinnamon"            # the guest session's (only with vm)
wallpaper = "3999999002"
display_client = "waywallen-x11-new"     # next to the scenario, delivered with it
display_spawn = "stand"         # or the daemon starts it (default)
background = "#208080"          # the session's own plain background (gsettings)

[stand.deliver]
appimage = "~/build/rexon-host/waywallen-0.6.3-x86_64.AppImage"   # the daemon
files = ["waywallen-x11-new", "clip.mp4"]   # plain names next to the scenario
```

Inside the guest the robot writes `[[stand.file]]` into the guest's home (the
live session is thrown away with the machine), sets `background` with the
desktop's own settings (`org.cinnamon.desktop.background`: no picture, a
solid colour — what Muffin paints where no wallpaper window covers it),
unpacks the delivered AppImage beside it (the daemon is then the process a
`stand_process` step signals, no FUSE runtime in between), writes the display
manifest of `display_client`, starts the daemon (`daemon.log`) and, with
`display_spawn = "stand"`, the client (`client.log`), shows `wallpaper` and
attaches to the desktop's icon window (`nemo-desktop`). `show_wallpaper`
looks for the libraries again while the wallpaper is not found (the daemon
skips a library found before its plugin is registered), and `wallpaper` may
be an absolute file of a library (the video plugin's `~/Videos/Wallpapers`)
where the application's protocol supports it. `click_at` with `point =
"empty"` finds Nemo's icon window by its class (Nemo names none on the root),
but Nemo's desktop icons are not on the accessibility bus by name: click
them by `x`/`y`. Every desktop step
works there: `click_at`, `color`/`not_black`, `log`, `stand_process`,
`x_window`. The daemon and the client are stopped when the run ends.
`--no-vm` skips such a scenario: this machine's stand has no Cinnamon.

### The host's package cache: `<vms>/pkg-cache.toml`

A live session downloads the robot's programs and the package's dependencies
again on every run. One cache on the host serves every machine whose guest
has `apt-get`:

```toml
# ~/VMs/pkg-cache.toml
[[cache]]
kind = "apt"                    # apt-cacher-ng; dnf/zypper are refused for now
port = 3142                     # 127.0.0.1 on the host, 10.0.2.2 in the guest
seed = ["~/build/pkg-ci/dl/pkgcache/debian-trixie"]   # .deb files the host already has
```

* Before the machine boots, the robot brings the cache up: the image
  `localhost/brighella-pkg-cache:apt` (Debian with apt-cacher-ng, built once
  with podman; nothing is installed on the host), the container
  `brighella-pkg-cache-apt` with its data in `<vms>/.pkg-cache/apt` and the
  seed folders read-only. The container stays up for the next run
  (`podman stop brighella-pkg-cache-apt`); a container made with other
  arguments (another seed, port) is made again.
* In the guest, before `setup`: apt goes through the proxy
  (`/etc/apt/apt.conf.d/00brighella-cache`), `https://` sources are rewritten
  to apt-cacher-ng's `http://HTTPS///host/…` so they are cached too (the
  release files stay signed). A guest that cannot reach the cache runs without
  it, and `vm.txt` says so.
* The seed: `/usr/local/sbin/apt-get` (first in sudo's path) asks apt which
  files an `install`/`upgrade` would download and puts those the seed has into
  `/var/cache/apt/archives/` from the cache's `/brighella-seed/<n>/`; apt checks
  their sums and downloads only the rest. `vm.txt` counts them
  (`taken from the seed`). The seed is used by `apt-get`, not by `apt`.
* With a cache, one `setup` command or the installation may take up to 3 h:
  the first run fills the cache on a slow line, the next ones take it from
  the host. `vm-setup.log` and `vm-install.log` keep the commands' output.

## All scenarios: `--all`

```bash
R=rust/target/release/rexon-a11y-robot          # in a worktree: target-wt/release/…
$R --all                                        # tools/robot-scenarios of this tree
$R --all=path/to/scenarios --out ~/robot-all --window path/to/rexon-main-window
```

Every `*.toml` of the folder and of its folders one level down (`brighella/x.toml`)
in name order, each by a child robot on a stand of its
own (`--out DIR/<name>/`, the other flags passed on); one crashing does not stop the
rest. At the end a summary (`PASS`/`FAIL`/`STOP (password prompt)`/`BAD SCENARIO`/
`STAND FAILED` per scenario, with the path of its `report.txt`), also written to
A scenario that passed with warnings of its steps (`log_limit`) is
`PASS (N warning(s))`, counted on a line of its own; the exit code stays 0.
`DIR/summary.txt`. Exit code: 0 — every scenario passed; otherwise the most telling
failure: 2 (a bad scenario, or none found), 1 (a stand did not start), 4 (a password
prompt), 3 (a step failed); a scenario skipped for lack of its stand (5) does not
fail it — nor one whose `[stand] share` this machine lacks (no Steam account: a
missing path or a `*` matching nothing skips the scenario); but when EVERY scenario
was skipped, nothing was checked and the run exits with 5 too. `--all` never runs live.

⭐ This is the step before merging ANY branch that changes the interface: build
it (`cargo build-app`), run `--all` against its window, read the FAILs. The core
tests do not see a button whose text was not recomputed (29.11.2026: a Conky
widget's button stayed at "Start" after starting, all core tests green); the robot
does. Time on the stand: about 25 s for `conky-start-stop`, a few minutes for all.

## Machine health: `machine-health`, `--skip-health`

```bash
brighella machine-health                 # a table; exit 0 / 2
brighella machine-health --strict        # a warning gives exit 1 too
brighella machine-health --json          # {"status", "checks": [{name, status, message, advice}]}
brighella machine-health --temp-warn 80 --disk /mnt/data   # other limits, other paths
```

A run on a sick machine fails with errors that do not name the cause. On
25.12.2026 a kernel update left the running kernel 7.3.10 without
`/usr/lib/modules/7.3.10-1-cachyos`, an NTFS disk would not mount ("Filesystem
type ntfs3 not configured in kernel") and so would anything else needing a
module not loaded yet; the same night the CPU reached 91.6 °C with four agents
building. Each check says `ok`, `warn` or `fail`, what it found and what to do:

| check            | warn / fail                                                       |
|------------------|-------------------------------------------------------------------|
| `kernel-modules` | fail: no `/usr/lib/modules/$(uname -r)` — reboot, or install kernel-modules-hook |
| `reboot-pending` | warn: a newer kernel of the running one's flavour is installed (folders of `/usr/lib/modules` with a `vmlinuz`, compared like `vercmp`; `cachyos` and `cachyos-lts` are different flavours); or the systemd manager running (`systemctl show -p Version`, over D-Bus from PID 1) is not the installed binary (`/usr/lib/systemd/systemd --version`) |
| `modules-hook`   | warn: `pacman -Q kernel-modules-hook` fails, or `linux-modules-cleanup.service` is not enabled (no pacman: does not apply) |
| `cpu-temp`       | warn ≥ 85 °C, fail ≥ 95 °C (`--temp-warn`, `--temp-fail`); k10temp Tctl, zenpower Tdie, coretemp Package id 0, as `brighella agents` reads them; no sensor: not checked |
| `load`           | 1-minute load per core: warn ≥ 1.5, fail ≥ 3 (`--load-warn`, `--load-fail`) |
| `memory`         | MemAvailable: warn < 4 GiB, fail < 1 GiB (`--mem-warn`, `--mem-fail`) |
| `disk <path>`    | free space of `~/build` and `/tmp` (or each `--disk PATH`): warn < 20 GB, fail < 5 GB (`--disk-warn`, `--disk-fail`); on a tmpfs (`statfs` type `TMPFS_MAGIC`, sized as a part of RAM, so 20 GB free is never there) by its size instead: warn below 10 %, fail below 2 % or below 1 GB; a path not made yet counts as its nearest parent |

Exit code: 0 — no failure (warnings only count with `--strict`, then 1); 2 — a
check failed (also for a bad argument).

**Before a run.** `--all` and `--scenario` (on a stand or `--live`) run the same
checks with the default limits first. A failure prints the reasons and stops
with exit code 1 (`STAND FAILED`) before any stand starts; warnings are printed
to stderr and the run goes on. `--skip-health` runs anyway. `--all` checks once
and gives its child robots `--skip-health`; the robot inside a VM stand
(`--vm-guest`) does not check (the host did), nor does an audit run.

## Night load watch: `load-watch`

```bash
brighella load-watch --log ~/build/night/load.log        # a line every 120 s, to stdout and the log
brighella load-watch --every 60 --warn-temp 85 --hot-temp 90 --crit-temp 94
brighella load-watch --once [--json]                      # one sample and exit
brighella load-watch summary ~/build/night/load.log [--json]   # the morning summary
```

It replaces a shell loop that appended `HH:MM load=… temp=…` to a log every
two minutes through `sensors`. Each sample is one line; the first three fields
keep that format, so old and new logs read the same, and new fields follow:

```text
03:51 load=8.68 temp=+92.1°C mem=11.4G heavy=4(cargo:1,rustc:3) HOT
03:53 load=8.80 temp=+93.0°C mem=11.2G heavy=4(cargo:1,rustc:3) HOT
03:53 HOT for 2 min: top processes: 380% rustc --crate-name brighella …; 95% ld.lld …
```

* `load` — the 1-minute load average (`/proc/loadavg`);
* `temp` — the CPU temperature from hwmon, as `brighella agents` and
  `machine-health` read it (k10temp Tctl, zenpower Tdie, coretemp Package id 0;
  no `sensors`); with no such sensor `temp=unknown`, never 0, so a summary does
  not take a missing sensor for a cool CPU;
* `mem` — MemAvailable in GiB;
* `heavy` — heavy jobs by their process name: `cargo`, `rustc`, linkers
  (`ld`, `ld.lld`, `mold`, `collect2`… as `ld`), `javac`, `qemu-*`;
* `WARN` at or above `--warn-temp` (88 °C), `HOT` at or above `--hot-temp`
  (92 °C), `HOT CRIT` at or above `--crit-temp` (95 °C).

When HOT holds for two samples in a row, a `HOT for N min` line names the five
processes that took the most CPU since the previous sample (percent of one
core, the command line cut to 100 characters); while it stays hot the line
comes again every 5 samples. A single hot sample is a spike, not a report.
A sample at or above `--crit-temp` does not wait: a `CRIT: top processes: …`
line (the same list) follows it at once, after every such sample.

`--once` takes one sample (for a glance before a run, or from another tool)
and exits; with `--log` it is appended too. `--json` prints each sample (and
each HOT report) as one JSON object per line; the log keeps the text lines.

**`summary FILE`** reads a log of either format (other lines are skipped):
the number of samples and the time span, the peak temperature and the peak
load with their times, the averages, the minutes at or above warn and hot (each
sample stands for the median gap between samples, across midnight too), the
longest hot stretch, the number of samples at or above crit with their times, samples with the temperature unknown (the old loop wrote
`temp=` with nothing when `sensors` failed) and the HOT reports. `--warn-temp`,
`--hot-temp` and `--crit-temp` apply to the summary as well.

## Safety

⛔ Every action goes through one door, `scenario::action_allowed` (tests:
`cargo test`):

* without a scenario — section tabs; focus; text only into a field whose name says
  "search"/"поиск"; Press only on a button whose name says "search"/"найти";
* with a scenario — also ordinary buttons and fields; a control whose name has
  install/remove/apply/reset/… (`DENY_WORDS`) only when the scenario lists it in
  `allow` (the same name; `"Apply without*"` — a prefix). In a window whose title
  has such a word, every button but Cancel/Close/No/Back must be listed;
* never: a `password text` field, a window that looks like a password prompt
  (polkit, "Authentication", "пароль"…), an element of another program. `allow`
  cannot list a password prompt;
* a key that activates something (Return, KP_Enter, Space — `ACTIVATING_KEYSYMS`,
  of a `key` step, the Enter after `type`, the Space on a tab) is a press of what it
  lands on: the focused element (a text field — as typing into it) and, for
  Return, every default button of the window must pass the same door
  (`key_allowed`); with no focused element seen the key is refused. Escape, Tab and
  the arrows pass.

### Reading the screen live: `ocr = true` with `--live`, `live_allow`

The waywallen pages publish nothing to AT-SPI, so a live check of them needs
OCR. A step that reads the screen runs live only when it says so, `only =
"both"` (or `"live"`); without it an `ocr` step stays on the stand, as every
scenario written before. A live OCR step keeps three rules (code:
`Run::live_window_picture`, `Run::live_guard`, `scenario::live_point_allowed`,
`scenario::live_ocr_click_allowed`, tests in `scenario.rs`):

1. **Only the application's window is read**, never the screen: the app window
   is made the active one (`xdotool windowactivate`, then checked: the active
   window's process must be the application or one it started — otherwise the
   step fails), and `import -window <id>` takes the picture of THAT window; the
   lines read are moved to screen pixels by the window's place.
2. **A click or a wheel notch only into the active app window**: right before
   every click, and before every notch of the wheel, the active X window is read
   again; another program's window in front (a terminal that raised itself, as
   on 10.12.2026) or a point outside the app window's rectangle fails the step
   and nothing is clicked.
3. **Only navigation is clicked**: live, an OCR step clicks only a line that is
   one of the scenario's `live_allow` texts (whole words, as `name` matches a
   line). An empty `live_allow` — no click by OCR live at all. List there the
   sections, chips and menu items the check walks through, never a control
   that changes something (Subscribe, Apply, a setting).

```toml
live_allow = ["Discover", "Обзор", "Workshop", "Мастерская",
              "Trending today", "Популярное за день"]

[[step]]
do = "press"
name = ["Discover", "Обзор"]
ocr = true
only = "both"                        # runs live too, under the three rules
```

Run it with the window's own language for the OCR model (`--language ru` for
a Russian window: the scenario's `language` names the stand's):

```bash
brighella --window /usr/bin/waywallen-ui --language ru \
  --live --i-understand-this-changes-the-desktop \
  --scenario ww-workshop-no-untitled.toml --out ~/robot-live
```

The steps that read the stand's own data (the fake service's titles, its log)
stay `only = "stand"` or keep the default. `click_at` stays stand-only: a live run
never clicks at a bare screen point, only at a text it read inside the app window.

The robot never types a password and never answers a polkit window. When a step
reaches one, the run stops with code 4 and says where. On the stand that is the
moment the window runs `pkexec`/`sudo`/`paru`/`yay`/… — they are stubs there (see
below), so a step that would install a package stops at that point; a scenario
for the stand keeps installation out of its steps (`only = "live"` for those). A scenario that checks how the window handles the failed
privileged step (the desktop operation window, `desktop-install-details`)
declares `[stand] expect_blocked = true`: the stub call is written into the
actions list and the run goes on (`scenario::blocked_call_stops`; a live
run stops anyway, and a password WINDOW stops every run).

The stand (default) — nothing on the live desktop is touched:

* its own X server: `Xvfb` on a free display number (`:140` and up), the window is
  invisible, synthetic key presses and clicks (XTest through the AT-SPI registry)
  go only there; screenshots are of that screen;
* its own session bus (`dbus-daemon --session`) and its own accessibility bus (a
  second `dbus-daemon` with the at-spi2 configuration at a fixed address, the
  registry exec-activated on it — the `org.a11y.Bus` launcher is not used: built
  with dbus-broker it activates the registry through the systemd user manager, which
  a private bus does not have); no system bus (`DBUS_SYSTEM_BUS_ADDRESS` points to
  nothing), so nothing reaches polkit;
* its own profile: `HOME`, `XDG_{CONFIG,DATA,CACHE,STATE}_HOME`, `XDG_RUNTIME_DIR` in
  `$TMPDIR/rexon-a11y-<pid>`, removed at the end; the first-run wizard
  (`REXON_FIRST_RUN=never`) and the tutorial (`onboarding_enabled=false`) are off.
  Applying a theme there writes only into that profile (dconf of the private bus);
* bubblewrap (`bwrap`): the window sees the whole system as it is, but the live HOME
  READ-ONLY; `[stand] share` paths are bound read-only into the stand HOME
  (`~/…`) or into the stand's own XDG folders (`$XDG_CACHE_HOME/…` — the person's
  `$XDG_CACHE_HOME`, else `~/.cache`; the same for CONFIG, DATA, STATE), so a
  scenario can show the window a real account's cache without letting it write
  there (`scenario::share_binds`);
  `pkexec`, `sudo`, `su`, `run0`, `doas`, `paru`, `yay`, `pikaur`, `trizen`, `pamac`
  are replaced by a stub (also in `PATH`) that writes the call into the report and
  fails. Without `bwrap` the stand still runs (only the `PATH` stubs), and says so;
* Qt: `QT_QPA_PLATFORM=xcb`, `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1` (the offscreen
  platform has no accessibility bridge), the accessibility bus address is exported
  as `AT_SPI_BUS_ADDRESS`.

Live (`--live`) — the robot drives the window on the person's own desktop:

```bash
$R --live --i-understand-this-changes-the-desktop \
   --scenario tools/robot-scenarios/mate-theme-apply.toml \
   --window path/to/another-worktree/target/release/rexon-main-window
```

* only with a scenario and only with both flags (`scenario::live_gate`);
  `[stand]` and `only = "stand"` steps are skipped;
* the accessibility bus of the session; if accessibility is off
  (`org.a11y.Status.IsEnabled`), it is switched on for the run and put back after —
  on every way out, a failed connection right after the switch included
  (`scenario::switch_on_for_run`);
* the robot attaches to a running Rexon window (with `--window`: the process of
  that binary) or, when none runs, starts `--window` with
  `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1` (and `LANGUAGE` of the scenario) and leaves it
  running. A Rexon started earlier WITHOUT accessibility takes a new start over
  (one instance): close it first, or start it yourself with
  `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1`;
* it acts only on elements of Rexon's own windows; keys and clicks (clicks only for
  elements without an action, and only at a point inside a Rexon window) are sent
  only while a window of Rexon or of a process it started (the full-screen show)
  is the active one — on X11 by `_NET_ACTIVE_WINDOW` and the process tree. When
  another program is in front, the robot first activates a Rexon window itself
  (`xdotool windowactivate`, only Rexon's own windows: the window of a child
  process first, then a dialog, then the main one); outside X11 the step fails
  instead of typing into another program;
* screenshots are of Rexon's windows only (`import -window <id>` for the windows of
  Rexon and of its child processes, found by `xdotool search --pid`) — never the
  screen; on Wayland there are none;
* a polkit window (on the bus, by title, or an X window of class `polkit`) or a
  password field stops the run: code 4, the prompt is left to the person.

What AT-SPI shows of the window. Qt Quick Controls (`Button`, `TabButton`,
`TextField`, `CheckBox`, `ItemDelegate`…) publish role and name by themselves (name
= `text`). A plain `Text`, `Rectangle`, `MouseArea`/`TapHandler` publish NOTHING.
Closed in the shared components, so every section gets them:

* `RexonText` — static text named by its words (markup removed): card titles,
  status lines and toasts ("Startup movies available: 9") are readable;
* `RexonTextField` — Qt publishes the placeholder only as the description; the
  placeholder is now also the accessible name;
* `RexonButton`, `RexonDangerButton` — a label made only of symbols ("🔍", "✕",
  "🗑️") takes the (already translated) tooltip as its accessible name: its own,
  or that of the wrapper item (a disabled button does not catch hover, so the
  tooltip often hangs on the wrapper);
* `RexonZoomArea` (the magnifier) — a button named by its tooltip ("Open large
  view") with the Press action, also while the badge is hidden;
* pictures — the Appearance card's picture and the large view (`RexonImageViewer`)
  publish an element of role `graphic` (older AT-SPI: `image`) whose rectangle is
  the picture AS DRAWN, not its frame: the card's is named by the card
  ("5120 × 2880"), the large view's "Large view: <card>". An `assert` with
  `min_width`/`min_height` on it checks that a picture fills its place — a
  300 px thumbnail in the middle of a 600 px frame or of the screen fails it;
* the cards — an Appearance tile and `SteamMediaCard` are list items named by the
  theme / clip, selected when current, Press opens/chooses; the card's buttons and
  badges are inside it (`in = "<card>"` finds them); the star and delete marks of a
  Steam card are buttons named by their tooltips;
* the Appearance sidebar rows — `ItemDelegate`s with a drawn label: named by it;
* the section tabs (`MainWindow.qml`) — a `TabButton` has only the focus action;
  `Accessible.onPressAction` adds the standard "Press";
* the windows of the C++ shim (`cpp/rexon_ext_dialogs.cpp`, e.g. the yes/no window
  `rexon_ext_confirm`) — top-level windows of the Rexon process with their title
  as the name; the drawn buttons are buttons (named by their labels, Press
  answers), the text is static text. A drawn choice window does the same: options
  are radio buttons, a box a check box. While such a window is open, the click
  that opened it gets no D-Bus reply (the window runs its own event loop inside the
  handler): the robot takes a 5 s silence after Press as "a modal window opened"
  and goes on;
* QML windows opened by a page (`Popup`/`Dialog` inside the main window) are part
  of the main window's tree, not separate windows: find them with `window = "main"`
  or `"any"`, not `"dialog"`.

A bare `MouseArea`/`TapHandler` needs `Accessible.role`, `Accessible.name` and
`Accessible.onPressAction` (as in `DayNightSection.qml`, `ConkyScreenMap.qml`), the
name from a string that is already translated.

Inspecting by hand: Accerciser (GUI tree browser) shows the same tree; KDE's
selenium-webdriver-at-spi drives the same AT-SPI interfaces from Python tests.

---

## A small screen: `screen`, `panel`, `window_manager`, `on_screen`

A window that fits 1920×1200 may hide its buttons on a laptop. `[stand]
screen` sets the stand's screen, `panel` takes a strip off its bottom as a
desktop panel does (the root window's `_NET_WORKAREA`, which Qt and GTK read as
the available geometry), and `window_manager` runs a real window manager, so
that a dialog is placed over its parent and keeps its top edge when it grows,
as on a desktop (Marco re-fits a window that grew past the screen, Openbox and
Xfwm4 keep its top edge, as Muffin does). `assert` with `on_screen = true` checks that the element's
whole rectangle lies inside the free area (the whole screen with a window
manager) and names the edge that does not:

```toml
[stand]
screen = [1366, 768]
window_size = [1366, 700]
window_manager = "openbox"

[[step]]
do = "press"
name = "Show the commands"
window = "dialog"

[[step]]
do = "assert"
label = "Yes is on screen"
name = "Yes"
role = "push button"
window = "dialog"
on_screen = true
```

`on_screen` judges only on the stand (the free area of a live session is not
known) and not together with `gone`.


## Playthroughs of games: `playthrough`

A game is checked by what it shows, frame by frame, for the same input. A
**playthrough** is a recorded run: every key, with the LOGICAL tick (frame)
on which it reached the game — not a moment of wall time — and the hash of
every frame the run showed. Replaying it gives the game the same keys on the
same ticks; if the runtime is deterministic, the frames are the same, and the
first frame that is not names the place where two runs (or the original and
a port of the game) part.

The robot does not know how a game runtime records or replays. The
application gives it the facts — `App::playthrough_runtime` in a project's
own binary, or a facts file with `--runtime`:

```toml
# tools/brighella/playthrough.toml of Arlecchino (midp-rt, a J2ME runtime)
name = "Arlecchino midp-rt"
window_name = "^MicroEmulator$"          # xdotool search --name
record = ["arlecchino", "run", "{game}", "--record", "{file}",
          "--size", "240x320"]
replay = ["arlecchino", "replay", "{file}", "--hashes-out", "{hashes}",
          "-o", "{dir}"]

[keys]                                    # script key → X keysym of the window
FIRE = "Return"
SOFT_LEFT = "F1"
SOFT_RIGHT = "F2"
UP = "Up"
```

Placeholders: `{game}`, `{file}` (the playthrough), `{ticks}` (the script's
tick limit, 0 — none), `{hashes}` and `{dir}` (a replay's own output),
`{facts_dir}` (the folder of the facts file — for a runtime that lives next
to it). The recording window must write `{file}` when it gets SIGTERM.

```text
<robot> playthrough record --script FILE --out PLAYTHROUGH [--game FILE]
        [--runtime FACTS] [--log-dir DIR]
<robot> playthrough replay PLAYTHROUGH [--times N] [--out DIR] [--runtime FACTS]
<robot> playthrough compare PLAYTHROUGH HASHES
        [--frames-recorded DIR --frames-run DIR [--out DIR]]
```

**record** raises an X display of its own (Xvfb, and the first window
manager it finds — Openbox, Marco, Xfwm4, Metacity — so that the window takes
the keyboard focus: a Java window under bare Xvfb does not take XTest keys),
starts the runtime's recording window there, waits for the window, and plays
the robot script with XTest, as a person would: each key goes down and up at
its moment of wall time, counted from the window's appearance. At `end_ms` it
sends SIGTERM to the runtime's process group, and the runtime writes the
playthrough. Nothing appears on the live desktop. The log folder
(`<PLAYTHROUGH>.robot/` by default) has `journal.txt` (every key move with
its time), `runtime.log`, `xvfb.log`, `wm.log`.

```toml
# a robot script
game = "~/J2ME/Flitzer.jar"   # --game wins
end_ms = 20000                 # stop the recording 20 s after the window appeared
ticks = 0                      # the runtime's tick limit ({ticks}), 0 — none

[[press]]
at_ms = 2500
key = "FIRE"                   # a name of [keys], else an X keysym
hold_ms = 120                  # default 120

[[press]]
at_ms = 9000
key = "RIGHT"
hold_ms = 300
times = 4                      # four presses …
every_ms = 600                 # … 600 ms apart (longer than hold_ms)
```

The wall-clock moments are only how the robot plays; what the file keeps is
the tick each key landed on, so the same script played twice may make two
different playthroughs. Each of them must replay to its own frames.

**replay** runs the runtime's replay `--times N` times (separate processes),
each writing its frame hashes to `<out>/run-N/hashes.json`, and compares each
run with the playthrough itself, tick by tick: `run N: match — all F frames`,
or `run N: diverged at tick K — expected … got …` (or "the run ended before
it"). The summary counts the runs and the distinct frame sequences among
them; `<out>/report.txt` keeps it. **compare** does the same for a hashes
file made by anything else — a port of the game writing the same form.

**Comparing a port.** A port of the game (for Arlecchino: a J2ME game
translated to Rust, replayed by its `trace --playthrough` under the same
scheduler rules) writes its frame hashes in the playthrough's form, and
`compare` tells where it parts from the recording. When it does, the report
also says what a person looks at first:

```text
run 1: diverged at tick 533 — expected 0210b925fab932db got db1999518d7e702e
  last key before it: tick 521 RIGHT press (12 ticks earlier)
  frame 533: 366 of 76800 pixels differ in 139x6 at 45,225; pictures in …/diverged
```

* `the run stopped: …` — the hashes file says why the run ended early
  (`meta.stopped`, e.g. a construct the port does not have yet);
* `last key before it` — the last recorded key on or before that tick (the
  first frame that differs is often a few ticks after a key);
* with the frames of both sides (`--frames-recorded`, `--frames-run`: folders
  of `frame_NNNN.png`, frame *i* being the screen after tick *i* — what
  midp-rt's and the port's `--frames-dir` write) it saves
  `tick_K_recorded.png`, `tick_K_run.png` and `tick_K_diff.png` (the recorded
  frame greyed, the differing pixels red) into `--out` (default
  `<HASHES>.diverged/`). The comparison is bit for bit: any changed channel
  counts.

Arlecchino's `arlecchino port-check GAME.jar --playthrough FILE --port-bin
TRACE` does the whole chain in one command (the reference, the port's
replay, this comparison and the pictures); `compare` is the piece the robot
owns, for any runtime that writes the form.

Exit codes: 0 — recorded / every run matched; 1 — the display, the window or
the runtime failed (no playthrough, no hashes); 2 — bad arguments, a bad
script or facts file; 3 — a run diverged.

The file (`"format": "midp-playthrough"`, versions 1 … 6) is JSON with one
event or frame per line; the robot reads `ticks`, `events` (a `"nudge"`
event is a tick the runtime asked for itself, see the runtime's own
documentation), `scheduler` (the runtime's scheduling rules — for midp-rt
`det-v1`, its deterministic scheduler, or `none`; the report shows it),
`env` (version 3: what the game saw of the machine — `microedition.locale`,
fixed by the runtime instead of the host's language; the report shows it),
`meta` and `frames` — the ticks on which the frame hash changes
(`{"tick": 0, "sha256": …}` first), so a still screen costs one line. The
later versions add, and the robot reads and shows:

| version | adds | the robot |
|---|---|---|
| 4 | `env` `"text"`: the glyph set text was drawn from (`midp-glyphs-1/<16 hex digits>`) | shown in the schedule line (`text …`) |
| 5 | pointer events: `{"tick": T, "key": "POINTER", "action": "press" \| "drag" \| "release", "x": X, "y": Y}` (display pixels; `x`, `y` required) | counted (`N pointer events`); `last key before it` names the point (`POINTER drag at 121,60`); a pointer event in an older version, or one without its point, is a broken file |
| 6 | `rms`: `{"manager": "file", "stores": [{"name": …, "records": [{"id": 1, "data": "<base64>"}]}]}` — the run used the file record store and started with these stores (`null` or absent: the memory store) | shown (`rms file (N stores at the start)`); a store without a name is a broken file |

Keys a reader does not know are ignored; a newer version is refused. Whether a replay can honour a recording made
under other rules (an older version, another scheduler) is the runtime's
call: midp-rt refuses a version 1 file — recorded without its scheduler —
and asks for it to be recorded again, and replays a version 2 file (no
`env`) with its default locale, `en-US`.

## Palm playthroughs and a port: `edge-check`

A Palm OS game is recorded in a deterministic emulator (cp-uarm
`--deterministic`: a fixed number of CPU cycles per 1/60 s frame, a clock of
emulated time, every input on a frame boundary). The recording is a
**`palm-playthrough`** file, version 1:

```json
{"format": "palm-playthrough", "version": 1, "device": "PalmTungstenE2",
 "screen": {"width": 320, "height": 320}, "ticks": 3696,
 "events": [{"tick": 700, "cmd": ["pen", "17", "350"]},
            {"tick": 800, "cmd": ["install", "original/Edge_Data.prc"], "sha256": "…"}],
 "frames": [{"tick": 0, "sha256": "…"}, {"tick": 67, "sha256": "…"}]}
```

`events` are the emulator's input commands in words (`pen X Y`, `pen up`,
`key …`, `install`, `launch`) with their frame; `frames` — the frames on
which the screen changed (sha256 of the RGB24 rows). A replay writes the
frames alone as `"format": "palm-playthrough-hashes"`, the same `frames` and
`ticks`. The robot reads both and refuses a newer version.

Next to the playthrough the recording leaves a **timeline**
(`NAME.timeline.jsonl`): one JSON object per line, each with `tick`, written
when the state changed — `map_id`, `hero{tile_x, tile_y, hp, max_hp, mana,
max_mana, gold, xp, level, combat_class, str … cha, name}`, … — and `events`:
lines of the game's own developer journal (`{"kind": "trace", "text": "Go
Toward Target. 10 9"}`), random draws (`{"kind": "rand_call", …}`), watched
globals. A port of the game writes a timeline of the same form (its events
are `{"kind": "port", …}`, and it counts its draws in `rand_draws`).

A port does not show the original's screen (another camera, another
resolution), so it is checked by MEANING:

```text
<robot> edge-check [--etalons DIR] [--port-bin PATH] [--frames] [-o OUT]
        [--keys K1,K2,…] [--orig-frames DIR] [--fresh] [--window N]
```

For every etalon of `--etalons` (default `emulator/playthrough`: each
`NAME.json` of format `palm-playthrough` that has `NAME.timeline.jsonl`):

1. **The semantic actions** — what each tap of the original meant, from its
   journal: `new_game` (the first frame on a map: name, class, raw stats),
   `go_toward X Y`, `talk NAME`, `choose INDEX` (a tap on a row of answers
   while a talk is open), `open_door`, `game_tick N`, `key K` ("DoButton!"
   after an arrow key went down), `reload_world` ("Loading World Bitmaps"
   with no teleport before it), `field_tap X Y` (a tap on the world view —
   y < 240 — after which the hero turned or stepped; at the pen's release,
   before that frame's world tick), `unmapped_tap X Y` (a tap with no meaning within
   `--window` frames, default 60 — the port skips it). The same rules as
   the EDGE port's `emulator/playthrough.py semantics`. They are kept in
   `OUT/NAME/actions.jsonl` and taken from there while the file is newer
   than the etalon (`--fresh` extracts them again).
2. **The port's replay**: `PORT-BIN OUT/NAME/actions.jsonl --ticks TICKS -o
   OUT/NAME/port.timeline.jsonl` (the output in `OUT/NAME/port.log`).
   Default port binary: `edge-replay` from PATH.
3. **The state, step by step**: rows before the game (`map_id` 0) are left
   out, repeats collapse, and the sequences of states are compared step by
   step — the frames may differ (the port walks at another pace), the order
   and the values may not. Keys: `--keys`, default `map_id`, the hero's
   tile, HP and mana (and their maxima), gold, XP, level, class, stats and
   name; `inventory`, `quests` and `flags` join as soon as both timelines
   have them. `rand_draws` is a key too (the original's counted from its
   `rand_call` events), not a default one: the report always shows the
   draws of both sides in a column of its own.
4. **The events**, in order: `map N` (from the state), `talk NAME`
   (original: "Talk to NAME?"; port: "talk NAME: Talking…", any other
   outcome is `talk NAME — failed: …`), `item +N` / `item -N` (original:
   "Added Item #N"; port: `ItemGained(N)` / `ItemLost(N)`).
5. **The frames**, with `--frames`, when the port's `--help` names
   `--original`: a second run of the port, `--original ETALONS/NAME.json
   --ticks TICKS --hashes-out OUT/NAME/port.hashes.json --frames-dir
   OUT/NAME/port.frames` — the same pen input by frame as the emulator's,
   from the etalon's playthrough (it draws the original's 320×320 screen and
   writes the emulator's hashes form), and the frames are compared tick by
   tick with the etalon's. A port that draws only from some tick on says so
   with `"first_tick"` in its hashes; the ticks before it are left out. On the first
   differing frame the robot saves `tick_K_original.png`, `tick_K_port.png`
   and `tick_K_diff.png` into `OUT/NAME/diverged/` — from the original's
   PNGs (`--orig-frames DIR` — `DIR/NAME/` or `DIR` itself — default
   `ETALONS/NAME.frames/`: cp-uarm's `--frames-dir`, `frame_NNNNNNN.png`,
   only the frames that changed) and the port's. A port without
   `--original`, or an etalon without the original's PNGs, is said so in the
   report.

The output: one line per etalon on stdout, and in `OUT` (default
`edge-check/`) `report.md` — a table "etalon / ticks / steps (original /
port) / matched until / first divergence (the field, was / became) / the
original's journal before it (repeats collapsed, storage noise left out) /
random draws / verdict" and the events of both sides — and `report.json`
(`"format": "brighella-edge-check"`, the same per etalon, for a CI-like run).

```text
start_tavern: match — —
tavern_buy: diverged — state step 2 (original frame 3928): the port has no such step; the original changed hero.gold 50 -> 49
```

Exit codes: 0 — every etalon matched; 3 — an etalon diverged (in meaning,
or in frames with `--frames`); 1 — none diverged but one had no verdict (the
port failed, no port hashes with `--frames`, no etalons); 2 — bad arguments.

## J2ME games and their ports: `j2me-check`

For J2ME games the translation is Arlecchino's (`decompile`, `port-rust`,
`port-check`, `run --record`, `replay`, and its runtime midp-rt with the
deterministic scheduler `det-v1`). The robot runs the chain around them the
same way every time and gives one verdict — for a corpus of games with
recordings, and for a new game without any.

```text
<robot> j2me-check [--config FILE] [--game NAME]… [--no-gate] [--no-names]
<robot> j2me-check [--config FILE] [--game NAME]… --audits
<robot> j2me-check [--config FILE] --scout JAR… [--out DIR] [--full-3d]
<robot> j2me-check [--config FILE] --scout-catalog CATALOG.tsv --jar-dir DIR [--out DIR]
<robot> j2me-check --scout-summary DIR
```

### The corpus file

Games and their recordings are not in git: they are listed in
`~/.config/brighella/j2me-corpus.toml` (`--config` for another one).

```toml
[tools]
arlecchino = "~/arlecchino/target/release/arlecchino"   # default: from PATH
midp_rt = "~/arlecchino/midp-rt/build/midp-rt.jar"      # lib/asm-*.jar next to it
jrt = "~/arlecchino/jrt"                                 # port-rust --jrt
source = "~/arlecchino"        # scripts/determinism-gate.sh, assets/port-rust-api.tsv
cargo_target = "~/build/j2me-target"   # shared CARGO_TARGET_DIR of the ports
home = "~/build/branch-home"   # optional: ARLECCHINO_HOME of every run (a branch's own stub)

[check]
work = "~/build/j2me-check"    # crates, logs, report.md / report.json
timeout_s = 1500               # the limit of one step (decompile, build, port-check)
gate_runs = 3                  # determinism-gate.sh runs per jar (0 — no gate)
gate_ticks = 400
gate_par = 1

[scout]
work = "~/build/j2me-scout"
ticks = 300                    # the robot's run of the original
timeout_s = 900
snapshot_every = 50

[[game]]
name = "Lighthouse"                         # an invented game
jar = "~/J2ME/Lighthouse_240x320.jar"
decompiled = "~/build/lighthouse/dec"       # optional: else decompiled once into work
names_map = "~/build/lighthouse/names.map"  # optional: a person's names (copied, never changed)
observed = "~/build/lighthouse/observed.json"   # optional: names-observe candidates
playthroughs = ["~/play/lighthouse-menus.json", "~/play/lighthouse-level1.json"]

[[game]]
name = "Lighthouse-BASIC"                   # a program packed into an interpreter
jar = "~/J2ME/LighthouseBasic.jar"
decompiled = "~/build/interp/dec"           # the interpreter's own decompiled runtime
port_rust_args = ["--report"]               # optional: more port-rust arguments
port_check_args = ["--reference-replay"]    # optional: e.g. a recording older than midp-rt
res_from_jar = true                         # the whole jar unpacked as the port's resources
playthroughs = ["~/play/lighthouse-basic.json"]
```

`port_rust_args` and `port_check_args` go to both ports (`~/` expanded).
`res_from_jar` unpacks the jar into `work/GAME/res` and passes it as
`port-check --res-dir`: one runtime port checked with each program jar.

### The check of a corpus

For every game (or the `--game` ones):

1. `arlecchino decompile` unless `decompiled` is given (cached: a folder with
   `merged/` is not decompiled again);
2. `port-rust --names auto --readable on --tidy on` (with `observed` and a
   copy of `names_map`) and `port-rust --names off --readable off --tidy off`,
   each built with `cargo build --release`;
3. `port-check --self-test` of both ports against every recording; the robot
   reads each recording itself first (versions 1 … 6, see "Playthroughs") — a
   file it cannot read is no verdict. A MATCH proves something only if the
   check could have said otherwise: the self-test spoils the port's output and
   the reference in known ways (a pixel, a lost or extra frame, a short run, a
   frame size, a message) and each spoil must diverge as it must. A MATCH
   whose self-test is not `OK` (blind, or missing) is `blind`, not `match`;
4. **names-check**: the verdict with readable names must be the verdict
   without them (MATCH stays MATCH, a divergence stays at its tick) —
   otherwise `CHANGED`, and the recording counts as diverged (`--no-names`
   skips the second port);
5. **determinism-gate**: Arlecchino's `scripts/determinism-gate.sh` on the
   corpus's jars (`gate_runs` runs of `gate_ticks` ticks each, the JVM varied
   per run); a jar that does not draw the same frames every time makes its
   recordings "no verdict" (`--no-gate` skips it).

`work/report.md` has one row per recording — game, recording, version,
ticks, events (pointer events counted), `todo_ai` of the port, the verdict of
the port with names and without, names-check, determinism-gate, the verdict
and the first divergence (tick, expected/got hashes, the last key or pointer
event before it, and the line about the pictures: `work/GAME/auto/check-REC/
diverged/tick_K_{reference,port,diff}.png`). `work/report.json`
(`"format": "brighella-j2me-check"`) is the same for a CI-like run. Exit
codes as `port-check`'s: 0 — every recording matched; 3 — one diverged; 4 —
none diverged but a check could not fail (blind); 1 — none diverged but one
had no verdict; 2 — bad arguments. The port columns say `MATCH ✓` when the
self-test caught every spoil.

### Bytecode audits and name grades: `--audits`

Arlecchino reads a game's class files and answers three questions without
running it (its docs/bytecode-audits.md): `float-audit` — integer or floating
point, and whether a port uses `f32`/`f64` where the original has none;
`device-audit` — the places that differ from handset to handset and the run
flags of the reference profile (`--size 240x320 --locale ru-RU --device
nokia`); `variants` — what several builds of one game share. A game whose
`[game.audit]` says what they must answer is audited after every check (or
alone with `--audits`):

```toml
[[game]]
name = "KOFighters"
jar = "~/…/KOFighters_240x320_…_RU.jar"
[game.audit]
float = "float"                       # float-audit's verdict
run_flags = ["--size 240x320", "--locale ru-RU", "--device nokia"]
variants = ["~/…/other-build.jar"]    # variants against the game's jar
variants_min_same = 346               # methods the same in every build, at least
```

Each audit runs with its `--self-test` too (the tool spoils its input and
must catch every spoil); when the check made a port (`auto/port` in the work
folder), `float-audit --port` checks it. `[[grade]]` entries measure the name
guesser: a command that regenerates names and grades them against a truth (a
twin build's names, an open-source build's real ones), printing
`{"right": N, "wrong": M}` as its last line:

```toml
[[grade]]
name = "names-vv"
cmd = ["bash", "~/…/brighella-grade.sh", "twin", "vv", "~/…/arlecchino"]
min_right = 3
max_wrong = 8
```

`audits/audits.md` and `audits/audits.json`
(`"format": "brighella-j2me-audits"`) in the check's work folder list every
audit: `ok`, `changed` (an answer moved: a game turned float, a recommended
profile changed, fewer methods shared, fewer names right), `blind` (a
self-test missed a spoil) or `error` (no answer). Exit 3 on `changed` or
`blind`, 1 on `error`; after a check the worse of the two codes.

### Scouting a new game: `--scout`

A jar without recordings. The robot, in `OUT/STEM/`:

* reads the jar: the manifest (name, vendor, version, profile), the classes,
  and every platform member the classes call — as `port-rust`'s API table
  writes them (`javax.microedition.lcdui.Graphics.drawString(java.lang.String,int,int,int)void`;
  a call inherited through the game's own classes is named by the platform
  class it comes from). `api.txt` lists them with their call sites, marking
  those the table (`source/assets/port-rust-api.tsv`) has no line for. It
  also notes 3D (M3G, MascotCapsule, JSR-239), network (HTTP, sockets, SMS,
  Bluetooth, push), vendor APIs and optional packages;
* a game that needs 3D is only read (`--full-3d` runs it anyway): the port
  has no 3D stage;
* runs the original in midp-rt under det-v1 for `ticks` ticks with robot
  keys (`arlecchino run --headless --inputs keys.json --record run.json
  --record-ticks N`): first the keys that get through title screens and
  menus, then keys from a generator seeded by the jar's name, so a game
  always gets the same keys. The recording is a playthrough like any other;
* replays it with frames (it must match itself) and keeps snapshots every
  `snapshot_every` ticks (`snapshots/frame_NNNN.png`);
* decompiles, translates (`port-rust`) and builds the port; the `todo_ai`
  left are split into missing platform API (reasons `api <member>`) and the
  rest;
* checks the port against the robot's run (`port-check`).

`scout.json` keeps it all, with a category: `translates` (the port builds
and draws the robot's run frame for frame), `builds-diverges`, `needs-work`
(the port does not build yet), `no-start` (the original does not start in
midp-rt), `3d`, `unreadable`. `--scout-catalog CATALOG.tsv --jar-dir DIR`
scouts every jar a catalog lists (the first column; `.sis`, `.sisx`, `.zip`
are left out). For many games run one jar per command, so a queue (and a
time limit per game) can hold each — and `--scout-summary DIR` makes
`DIR/summary.md` of every `scout.json` there: the categories, the API the
translations lack by the number of games that want it (and by class), the
platform members missing from the table, and one row per jar.

### Suites: checks of the runtimes, `--suite`

Some checks of Arlecchino are not a game's port: the length of sounds and the
player events in midp-rt and in a port, a change of midp-rt replayed over the
recordings of many games, the Windows build's sound DLLs. Each is a `[[suite]]`
of the corpus file, and `brighella j2me-check --suite [NAME…] [--out DIR] [--update-recordings]` runs
them (all, or the named ones) the same way every time:

```toml
[[suite]]
name = "player-events"
kind = "cargo-test"            # a named test of Arlecchino's source
source = "~/Projects/arlecchino"   # instead of [tools] source (a checkout under test)
test = "port_check"
filter = "player_listeners"    # cargo test --test port_check -- player_listeners --show-output

[[suite]]
name = "mmapi-corpus"
kind = "replay-list"           # recordings replayed with the midp-rt under test
list = "~/build/…/list.tsv"    # name<TAB>ticks<TAB>playthrough<TAB>jar
midp_rt = "~/build/…/midp-rt.jar"
baseline_midp_rt = "~/build/…/main/midp-rt.jar"
max_ticks = 20000

[[suite]]
name = "windows-sound"
kind = "wine-media"            # the Windows build under Wine
exe = "~/build/…/arlecchino.exe"
prefix = "~/build/…/wine"      # a private prefix
samples = ["~/…/a.mp3", "~/…/b.amr"]
```

* `cargo-test` passes when at least one test ran and passed and none printed
  `SKIP:` (a fixture skipped for want of Java proves nothing). The suite adds
  `--show-output` after `--`, so a *passed* test's `SKIP:` reaches the log
  (libtest keeps it otherwise); a `filter` of `--nocapture` or
  `--show-output` already does that and is not doubled.
* `replay-list`: a recording that does not replay with the midp-rt under test
  is replayed with the baseline; failing there too it is `OLD` (a stalled
  recording, not this change's), otherwise `NEW` — a failure.
  `--update-recordings` records such a recording again: the midp-rt under
  test replays its events once more (`arlecchino replay --hashes-out`), the
  frames it drew replace the recorded ones (events, stores, screen, jar and
  the rest kept; `meta` gains `jvm_math: fdlibm` and `rerecorded`), and the
  new file must match in two independent replays — only then the old one
  goes next to it as `<name>.before-<date>.json` and the new one takes its
  place (`REC` in the summary, listed under "Re-recorded"). A recording
  whose re-recording does not match twice is left as it was and stays
  `NEW`: a runtime that draws differently from run to run is a defect, not
  a recording to replace. Use it after a deliberate change of what midp-rt
  draws (Math.sin & co. by fdlibm), never to silence a regression.
* `wine-media`: `media selftest` under Wine must pass, and `media convert` of
  every sample must give the same bytes as the Linux build's (`arlecchino`
  of the suite, else `[tools]`). Give it a release build with its own `lib/`:
  a distribution's libmpg123 built for a newer CPU level (CachyOS, x86-64-v3)
  fuses multiply-adds and differs by one in a few samples — the release's
  libraries, Linux and Windows, agree to the byte. Wine's server is waited for (`wineserver -w`), never killed.

* `command`: any command, after its `setup` commands, judged by its exit
  code (`expect_exit`, default 0), the lines its output must and must not
  hold (`expect`, `reject`) and numbers read from it (`[[suite.metric]]`:
  `name`, `after` — the text the number follows —, `min`, `max`; a number
  that falls out of its bounds is a regression). `{arlecchino}`,
  `{midp_rt}`, `{source}`, `{jrt}` (the suite's tools, else `[tools]`) and
  `{work}` (the suite's work folder) are filled into the arguments; `env`
  adds variables (any kind); `timeout_s` overrides the step limit.

* `midp-rt-fresh`: the reference midp-rt (`midp_rt` of the suite, else
  `[tools]`) must hold the same bytes as `midp-rt/build/midp-rt.jar` of
  Arlecchino's tree (`source`), and that build must be no older than its
  sources (`build.sh`, `lib/`, the `microemu-*` modules, `m3g/src`, the
  `jrt/data` files it copies in) — a reference left behind by a fix in
  midp-rt would otherwise judge every port silently. Red, it names the
  command to run (`build.sh`, then the copy). Its built-in control lays an
  outdated copy (one byte more) in its place and requires it to be caught
  (`SKIP` when the check itself is already red).
  `[[suite]] name = "midp-rt-fresh"  kind = "midp-rt-fresh"` turns it on.

* `tool-parity`: a tool rewritten (Arlecchino's Python scripts as Rust
  subcommands, an old build against a new one) must give what the old one
  gave on the same real inputs. The old tool's outputs are taken once,
  before it goes: a folder per case under `golden`, with `stdout.txt`,
  `stderr.txt`, `exit.txt` (`exit N`) and every file the run wrote. Each
  `[[suite.case]]` runs its `argv` in an empty folder `{out}` (`{golden}` is
  the golden root, the suite's placeholders as for `command`), saves the
  same three files, and every file of the golden case must be in `{out}`
  and equal — byte for byte, or with `compare = "numbers"` the text
  between numbers equal and every number within `tolerance` (default 0);
  a file in `{out}` that the golden has not is a difference too. Its
  built-in control spoils each matching case's golden (one byte of its
  first non-empty file, or its first number moved past the tolerance) and
  requires the comparison to reject it, else `BLIND`.

  ```toml
  [[suite]]
  name = "arl-tools-parity"
  kind = "tool-parity"
  golden = "~/build/py2rust-arl/golden"
  [[suite.case]]
  name = "unstub21"            # golden/unstub21/{stdout,stderr,exit}.txt, GOF2.unpacked.exe, …
  argv = ["{arlecchino}", "unstub21", "~/…/GOF2.exe", "GOF2.unpacked.exe", "0x25eaec", "0x308", "0x27ed3fa9"]
  [[suite.case]]
  name = "ios-names-elven"     # an input of the golden itself: {golden}/ios-elven/out
  argv = ["{arlecchino}", "twin", "ios", "names", "{golden}/ios-elven/out", "~/…/names.map", "{out}/names.map"]
  ```

* `engine-order`: the same jars (`jars`; a folder stands for its `*.jar`)
  decompiled with several engine lists, each a `[[suite.variant]]` with an
  Arlecchino engine config (`config`: another order — the first engine wins
  a tie —, an engine more or less, another build of an engine). Every run is
  `{arlecchino} decompile JAR -o … --config CONFIG` plus `decompile_args`
  (default `--no-metrics --semdiff`); its numbers are the gate's: the
  isolated error sum, the whole-tree errors (javac stops at 100), the
  classes still failing, the semdiff-flagged methods. Each variant is
  compared with the `reference` (default: the first) on the totals: better
  (lower in one number, higher in none), equal, worse or mixed; a `claim`
  (`not-worse`, `better`) must be borne out, else the row is `FAIL`. All
  numbers by jar land in `engine-order.md` of the suite's folder. Its
  built-in control cuts the reference down to its first engine and requires
  it to be judged worse (`BLIND` otherwise; `SKIP` when the reference gave
  no result). `resume = true` keeps a run whose log already holds a result
  (an interrupted comparison goes on where it stopped).

```toml
[[suite]]
name = "sporeflower-first"
kind = "engine-order"
jars = ["~/j2me"]
[[suite.variant]]
name = "current"
config = "~/cfg/current.toml"
[[suite.variant]]
name = "sporeflower-first"
config = "~/cfg/sporeflower-first.toml"
claim = "not-worse"
```

* `pascal-twins`: programs of our own in Pascal (`sources`: folders of
  `*.pas` / `*.mpsrc`, files, or `*` globs), compiled by the MIDletPascal
  compiler of this machine (`compiler`, e.g. the 3.5 compiler built for
  Linux; `preprocessor` expands `{$I file}` as `PP IN OUT`; `libs` is its
  library folder, `-l` and `-p`, whose classes — `FW`, `S`, `F`, `Real`, … —
  are put next to each program as the IDE packs them) and recognised by
  Arlecchino's `pascal-check --json` (Arlecchino's branch `feat/midletpascal`
  until it is merged). Each source says what it must give in `expect:`
  comments; adding a test is dropping a small `.pas` into a source folder:

  ```pascal
  program t08twice;
  { expect: version 3.x; function twice result-slot 1; builtin random }
  { expect: method twice booleans 0; method R booleans 1 }
  { mode: -m2 }
  ```

  An `expect:` comment whose first word is a check holds checks separated by
  `;`; any other `expect:` comment (the templates a program exercises, as
  Arlecchino's fixtures note them) is a note and only counted. The checks:
  `version V` (`3.x`, `2.0x`); `pascal`, `not-pascal [WHY]` (WHY: a part of
  the reason; every source must be recognised unless it says `not-pascal`);
  `role CLASS ROLE` (`program`, `midlet`, `unit`, `record`, `runtime`,
  `library`); `function NAME [result-slot N]`, `procedure NAME` (NAME or
  `CLASS.NAME`, case ignored); `method NAME COUNTER N` with COUNTER one of
  `booleans`, `nots`, `string-copies`, `element-stores`, `endless-loops` (`N+`:
  at least N); `builtin NAME [N]` (inlined somewhere, N times). `{ mode: … }`
  gives a source its compiler options (`-m1`, `-m2`, `-r0`) instead of the
  suite's `mode` (default `-m1`). A unit a program `uses` is found among the
  sources by its `unit NAME;` line and compiled first into the same folder; a
  source with no checks is a `SKIP` and is not compiled. Every step has the
  suite's time limit (`timeout_s`); the class files, the compiler's logs and
  the verdict (`check.json`) of each source land in `work/NAME/` (default:
  the suite's folder). A compile error is a `FAIL` with the compiler's first
  error line. Its built-in controls take the first source that passed: an
  `iinc` (javac's, never the compiler's) in place of an instruction of
  `M.R`, and `M` moved into a package, must each be refused for that reason,
  and its checks with the version turned to the other one must fail —
  otherwise `BLIND`.

  ```toml
  [[suite]]
  name = "pascal-twins"
  kind = "pascal-twins"
  arlecchino = "~/build/arl-pascal/target/debug/arlecchino"
  compiler = "~/build/midletpascal/build/mpc/out/mp3CC"
  preprocessor = "~/build/midletpascal/build/pp.sh"
  libs = "~/build/midletpascal/mpc/Stubs"
  sources = ["~/Projects/brighella/tests/fixtures/pascal-twins"]
  timeout_s = 60
  ```

**Every check can fail.** A check that cannot fail proves nothing, so each
suite carries negative controls — the same check on a spoiled input, which
must come out FAILED, or the suite is `BLIND` (a failure):

```toml
[[suite]]
name = "stale-midp-rt"
kind = "command"
setup = [["cp", "{midp_rt}", "{work}/stale.jar"],
         ["zip", "-qd", "{work}/stale.jar", "org/microemu/app/headless/Playthrough.class"]]
argv = ["{arlecchino}", "replay", "rec.json", "--midp-rt", "{midp_rt}", "-o", "{work}/ok"]
expect = ["MATCH — all 288 frames"]
[[suite.control]]
what = "replay with a midp-rt without the recorder"
argv = ["{arlecchino}", "replay", "rec.json", "--midp-rt", "{work}/stale.jar", "-o", "{work}/bad"]
because = ["cannot record or replay playthroughs"]   # it failed for this reason
within_s = 15.0                                       # and before anything ran
[[suite.control]]
what = "a recording with one frame hash spoiled"
spoil = "rec.json"             # the copy is {spoiled}
argv = ["{arlecchino}", "replay", "{spoiled}", "--midp-rt", "{midp_rt}", "-o", "{work}/sp"]
```

A control runs the suite's `argv` unless it has its own, with the suite's
judgement unless it gives its own `expect_exit`, `expect`, `reject` or
metrics. Some controls are built in: a `replay-list` spoils one frame hash
of the first recording that replayed and requires the replay to fail
(`spoil = false` turns it off); a `wine-media` suite copies `arlecchino.exe`
alone into a folder and requires `media selftest` to fail naming the DLL. A
`cargo-test` suite proves it can fail by the negative controls inside the
tests it runs (Arlecchino's oracle tests spoil one answer and require
exactly that case to differ); `test = "lib"` runs a package's unit tests,
`package` picks the package (`-p`).

The table goes to `DIR/summary.md` (default: the check's work folder,
`suite/`), with the count of negative controls caught; exit 0 — all passed,
3 — a failure (a `BLIND` control too).

### The game's texts: `--texts`

`--texts` (with `--scout JAR…` or `--scout-catalog`) runs no emulator: it
reads the texts of each jar — the string literals of its classes, and every
resource that is not a picture or a sound, decoded as UTF-8 (also Java's
modified UTF-8), UTF-16 (either byte order) or Windows-1251, whichever reads
as text, cut into readable pieces (by-chance bytes left out) — and looks for
signs of a story with choices: `hero` (a choice of hero, character, class or
race), `heroes` (several playable heroes, a party), `sides` (campaigns for
different sides or races), `class_change`, `choices` (choices with
consequences), `endings` (several endings), `unlock` (opens after
completing the game) and `classes` (three character classes named in one
text). `OUT/STEM/texts.json` keeps the signs with up to three quotes each
(`resource: …text…`), `OUT/STEM/texts.txt` every piece. `--scout-summary`
adds a column "story signs", the top candidates with their quotes, and a
table of the games named in `[scout] watch` (parts of jar names). Texts a
game keeps packed or in a code page of its own are not read: they show as
few pieces.

### Quiet and offline

Every tool the robot starts runs without sound — ALSA sees a null device
only (`ALSA_CONFIG_PATH` → `alsa-null.conf` in the work folder), Pulse and
PipeWire clients cannot connect — and without network: midp-rt refuses every
connection under det-v1, and a dead HTTP proxy is set for any other Java
run. Each step runs in a process group of its own and is killed whole at
`timeout_s`.

### Recording with the robot: pointer events

`playthrough record` (above) plays keys; for a game that is played with the
screen (playthrough version 5), a `[[press]]` with `key = "POINTER"` and a
point touches the screen — `x`, `y` in the game's display pixels, a drag with
`to = [x, y]` (the pointer moves there in steps while held):

```toml
[[press]]
at_ms = 6000
key = "POINTER"
x = 120
y = 160

[[press]]
at_ms = 8000
key = "POINTER"
x = 30
y = 40
to = [200, 280]
hold_ms = 600
```

The facts say where the game's screen is in the window: `screen_origin =
[0, 23]` for midp-rt's window (its menu bar is 23 pixels high). A recording
with such touches is version 5; one with keys only stays version 4.

## Our pull requests elsewhere: `upstream-status`

What happened to our pull requests, merge requests, issues and bugs in
other people's projects since the last look — a few lines instead of a pile
of notification mails.

```text
<robot> upstream-status [--config FILE] [--since-state FILE] [--json] [--all] [--no-save]
```

Sources, each asked in a thread of its own, every call with a timeout
(`timeout_s`) and one retry; a source that fails is named on a `!` line and
the others still report:

* **GitHub** through `gh` (logged in): one GraphQL search for every open PR
  and issue whose author we are, outside our own repositories
  (`exclude_owners`, default: our login) — state, mergeability, the checks
  of the head commit and of the base branch, the last comments and reviews.
  Once there is a state file, a second search finds what was merged or
  closed since.
* **GitLab** through `glab api --hostname HOST`: the open merge requests we
  opened on each of `[gitlab] hosts`, and single ones by URL
  (`merge_requests`) — conflicts, the head pipeline (and their base
  branch's last pipeline when ours is red), the notes.
* **Bugzilla** through `curl` and its REST API (`/rest/bug`,
  `/rest/bug/N/comment`): with an API key from the keyring, every bug
  where we are the reporter, in CC or commented; without one, the bugs
  listed in `[[bugzilla]]` (see "Keys from the keyring" below).

Lists are read page by page (GitHub search up to its 1000 results, GitLab
up to 20 pages of 100); a list with pages left over counts as a failed
source, so its time stamp does not move past what it never saw.

Without a config (`--config`, else `~/.config/brighella/upstream-status.toml`)
only GitHub is asked. A commented example: `docs/upstream-status.example.toml`.

Brighella here is a filter, not a judge: what its rules cannot settle goes
to "needs a look", never to "unchanged", and nothing is dropped unsaid.
Every item lands in ONE group, the first that fits:

1. **merged / closed** since the last summary (an item listed by hand in the
   config is reported even on the first run); closed WITHOUT a merge (a PR
   or MR closed, an issue closed as not planned, a bug resolved other than
   `FIXED`) goes to "needs a look" instead;
2. **a person answered**: a comment or review newer than the newest one seen
   last time — on the first look at an item, newer than our own last word —
   by someone who is neither us nor a bot (a login ending in `[bot]`, a
   GitHub `Bot` account, a GitLab account marked `bot`, or one of the bot
   list: built in, `bots`, `extra_bots`). The line below shows who, when and
   the first 200 characters of what they wrote (quoted lines left out);
3. **needs a rebase**: `CONFLICTING` / `DIRTY` on GitHub, `has_conflicts`,
   `conflict` or `need_rebase` on GitLab;
4. **CI red**: the red checks; `[red on main too: not ours]` when every one
   of them is red on their base branch as well (such lines come last);
5. **needs a look**: anything the rules could not settle — a new comment by
   a login named like a bot (`…bot`, `-ci`, `robot`, `jenkins`, …) that is
   not on the bot list, changes requested in a review, a changed title, a
   state the rules do not know (GitHub `LOCKED`, GitLab `locked`, an unknown
   Bugzilla status), a part of the item that could not be read (its notes,
   its pipeline, its comments), and a comment history read only in part
   (the newest 10 comments and 10 reviews on GitHub, 20 notes on GitLab)
   that starts after what was seen last time — a person may have answered
   in the unread part;
6. **unchanged**: only counted (`--all` lists them).

They are printed in the order: answered, needs a look, rebase, CI red,
merged/closed.
Doubts and further facts ride along in brackets when an item is in another
group (`[CI red]` on an answered PR, a bot-like comment next to a person's).
An item that could not be read at all is a `?` line, a failed source a `!`
line. The last line accounts for every item checked:

```text
checked 98 items: 9 need action, 3 need a look, 81 unchanged, 0 failed to load, 2 merged/closed, 3 red only as their base
```

### Is our PR still needed: `superseded?`, `still needed`, `unclear`

A PR in conflict, or without a change for `[staleness] stale_days` (60), is
checked against their base branch — a hint, nothing is closed:

* its files (GitHub `pulls/N/files`, GitLab `merge_requests/N/changes`):
  which of those it changes (not adds) are still in the base branch
  (`contents/PATH?ref=BASE`, `repository/files/PATH/raw?ref=BASE`);
* its markers: the lines it removes or replaces — what we fix — or, where it
  only adds, the lines it adds next to (the place we edit); trivial lines
  (brackets, imports, comments, shorter than `min_marker_len`, 12) are left
  out; spaces are squeezed on both sides before the substring search. A
  file that is gone is not searched for elsewhere.

The verdict, under the item:

* `superseded? … check and close` — every file we changed is gone, every
  line we add is already there, or none of the markers is left;
* `still needed: N of M lines … are still in BASE: rebase` — the problem
  is where it was;
* `unclear: …` — nothing to compare, or a file could not be read.

A long-quiet PR (not in conflict) that is `superseded?` goes to "needs a
look". At most `max_prs` (15) PRs per source and run are checked, conflicts
first, and `max_files` (20) files of each. One PR, open or closed:
`<robot> upstream-status --staleness OWNER/REPO#N`.

### Keys from the keyring: `secret = { … }`

A source that needs a key takes it from the desktop keyring (the Secret
Service) by the attributes it was stored under — the same pairs as
`secret-tool store`:

```bash
secret-tool store --label='WineHQ Bugzilla API key' service bugs.winehq.org user mynick
```

```toml
[[bugzilla]]
url = "https://bugs.winehq.org"
secret = { service = "bugs.winehq.org", user = "mynick" }

[gitlab.secret."invent.kde.org"]
service = "invent.kde.org"
```

The value never shows up in a child's arguments (anyone on the machine reads
those in `/proc`), in the summary, the JSON, the state file or an error: curl
gets it in a config on its stdin (`--config -`), glab as `GITLAB_TOKEN` in
its own environment, and any text that comes back is scrubbed of it. The
same goes for our Bugzilla login (an e-mail address); other people's
addresses are shown as `name@…`. The mechanism lives in `src/secret.rs`
(`secret::lookup`, a `Secret` that prints as `***`) for any part of
Brighella that needs a key; `[tools] secret_tool` names the program.

* **Bugzilla with a key**: the key goes as the `X-BUGZILLA-API-KEY` header
  and the `api_key` parameter (some front proxies, WineHQ's among them, drop
  the header). Our login comes from `login`, else `/rest/whoami`, else a
  user search by the key's `user` attribute (exactly one match). Then every
  bug where we are the reporter, in CC or commented is found by itself
  (`email1=…&emailreporter1=1&emailcc1=1&emaillongdesc1=1`): the open ones,
  and the ones changed since the last look; `bugs` are added to them. A bug
  we only watch (in CC, never wrote to) does not count its older talk as an
  answer on the first look. Comments are read 20 bugs a call.
* **No key** in the keyring, or no keyring: a `·` line says so ("no key in
  the keyring (service=…), reading anonymously") and only `bugs` are read,
  anonymously.
* **GitLab**: a configured token that the keyring does not have is an
  error of that host (a `!` line); hosts without `secret` use glab's own
  login.

The state file (`--since-state`, default
`~/.local/state/brighella/upstream-status.json`) keeps per item its state,
`updated_at`, number of comments, title and the newest activity seen, and
per source when it was last asked without an error (what was merged or
closed after that is news). A source that
failed keeps its old records, so nothing is "new" twice or lost.
`--no-save` leaves the file alone. `--json` prints every item with its
group, tags and the answering comment.

Exit codes: 0 — the summary is printed (even with a failed source); 1 —
every source failed; 2 — bad arguments or config.

Its tests (`cargo test upstream_status`) run the whole command on fake `gh`,
`glab` and `curl` scripts: a person against a bot, a conflict, a merge seen
through the state file, red CI against red on the base branch, a hanging
and a failing source next to a working one, a login named like a bot
(`something-bot`) landing in "needs a look", closed without a merge, a
changed title, the last line adding up.

## A stack of our pull requests: `land`

When several of our pull requests wait in one repository, `land` tells what
stands in the way of each and, for a list the owner names, does the routine
of merging them one after another: wait for Codex, rebase on the fresh base
(or move a stacked PR off a squash-merged one), unite conflicts where both
sides only added lines, push, wait for the CI, merge. It never chooses PRs
by itself.

```text
brighella land --plan [--repo OWNER/REPO] [--checkout DIR] [--no-codex-ok] [PR…]
brighella land --apply 32,34,35 [--repo OWNER/REPO] [--checkout DIR]
               [--work-dir DIR] [--ci-timeout MIN] [--codex-wait MIN]
               [--no-codex-ok] [--check CMD] [--poll SECS]
```

`--repo` defaults to the repository of the checkout (`gh repo view`);
`--checkout` (default: the current folder) is a local clone whose `origin`
is that repository. All of GitHub goes through `gh` (`BRIGHELLA_GH` names
another one), run outside any checkout.

### `--plan`: only looks

For our open PRs (`gh pr list --author @me`), or the ones named, one block
each:

- **CI** of the head commit: green, red (which checks), running, no checks;
- **mergeable** as GitHub has it (`UNKNOWN` while it still computes);
- **stacked**: built on a PR of ours merged by squash (see below), with how
  many commits are its own;
- **conflict with the base** (for a stacked PR: with the merged PR's base,
  without the merged PR's commits — `--merge-base`), found locally: `git
  fetch origin` of the branches (only `origin/*` refs move), then `git
  merge-tree --write-tree` with diff3 markers — no worktree, nothing on disk
  changes. *none*, *only added lines* in the files listed (`--apply` keeps
  both sides, see below), or *in code* with the files;
- **Codex review**: where Codex's own review stands (running, reviewed with
  or without findings, failed, usage limits, none);
- **Codex**: review threads started by `chatgpt-codex-connector` that are not
  resolved and that nobody else has answered, each marked newer or older
  than the PR's last commit, every page of threads read. A newer one is a
  stop for `--apply`;
- **files** shared with the other PRs (`CHANGELOG.md` not counted).

Then the **order**: a PR whose base is another listed PR's branch comes after
it; otherwise the one sharing fewer files with the others first, then the
lower number. **Ready now** is the `--apply` line for the PRs that would not
stop now (not a draft, not from a fork, CI not red, no conflict in code, a
Codex review that is not failed or out of quota — unless `--no-codex-ok` —,
no newer unanswered Codex note, not stacked on a PR that would stop). A
running review is not a stop: `--apply` waits for it. The conflicts are
against the base as it is now: after the first merge a later PR may conflict
where it did not.

A PR from a fork (`isCrossRepository`) is left alone: its branch is not in
`origin`, and a same-named branch there would be another one. Each PR
fetches its own branches, so one that cannot be fetched leaves the others'
conflicts known.

### `--apply`: exactly the list, in its order, one at a time

Nothing outside the list is touched. For each PR:

1. stop if it is not open, is a draft or comes from a fork;
2. **Codex**: while its review runs, wait (`--codex-wait`, default 15
   minutes; see below); then stop on usage limits, a failed review or one
   still running, unless `--no-codex-ok`; stop on an unanswered Codex note
   newer than the PR's last commit;
3. `git fetch origin` of its head; is it **stacked** on a PR of ours merged
   by squash? Then it goes onto that PR's base without that PR's commits;
   otherwise onto its own base;
4. the worktree of the checkout that holds its branch is used (it must be
   clean and at the PR's head), else a detached worktree of our own in
   `--work-dir` (default `~/build`), removed afterwards;
5. `git rebase origin/<base>` — for a stacked PR `git rebase --onto
   origin/<merged PR's base> <the merged PR's last commit in it>`. Conflicts
   where both sides only added lines are resolved by keeping both (below)
   and the rebase goes on; any other conflict aborts the rebase and stops
   with the files, nothing pushed;
6. after such a union, the **local checks** in the worktree (`--check`,
   default `cargo fmt --check`, `cargo clippy --all-targets -- -D
   warnings`, `cargo test`, through `heavy-run` where there is one; nothing
   in a checkout without `Cargo.toml`; `--check ''` for none). Red stops,
   nothing pushed; a person's worktree is reset to where it was;
7. a stacked PR whose base on GitHub is still the merged PR's branch gets
   the new base (`gh pr edit --base`), believed when GitHub shows it — the
   base first, the push second, so that the push starts the CI against the
   new base: a base change alone sends only `edited`, which a
   `pull_request` workflow does not run on by default;
8. `git push --force-with-lease=refs/heads/<head>:<the PR's head>` — only
   the PR's own branch, only leased on the head GitHub showed (nothing is
   pushed when the branch was already on its base). A push whose answer is
   lost counts when `origin` shows the branch at the new head;
9. wait until GitHub shows the new head and its checks are done
   (`--ci-timeout`, default 20 minutes; a PR that had no checks and gets
   none within 2 minutes counts as one without CI). A PR that had checks
   and gets none on the new head within 2 minutes is closed and reopened
   once (`reopened` starts a `pull_request` workflow), believed when GitHub
   shows it open again. Red stops;
10. the Codex check again (a note may have come while waiting);
11. `gh pr merge --squash --delete-branch --match-head-commit <new head>`.
    Its exit status is not believed either way (the network drops answers):
    the PR counts as merged only when `gh pr view` shows it `MERGED`;
12. wait while GitHub still computes whether the next PR of the list is
    mergeable (`UNKNOWN`).

The first stop ends the run. At the end, a table:

```text
PR     result
#43    merged
#37    stopped: CI red: Build and test
#38    not started
```

Exit status: 0 when all merged, 1 on a stop, 2 on a wrong command line.

### Stacked on a PR merged by squash

PR B was built on PR A's branch; A was merged by squash, so main has A's
changes as one new commit, while B still carries A's own commits. A plain
rebase of B on main replays them on top of their squash and conflicts.
`land` finds A in one of two ways:

- B's base is still A's branch, and `gh pr list --head <that branch>
  --state merged` shows A;
- GitHub already moved B's base to main (it does when A's branch is deleted
  on merge), and B's commits (`gh pr view --json commits`) carry A's: the
  same commit, or the same commit rebased — the same headline and author
  date, which a rebase keeps (`land` itself rebases A before merging it).
  The candidates are our PRs merged into B's base (`--state merged --base`),
  read in full up to 1000; a list that long may be cut, and a parent past
  the cut would pass for none, so it stops.
  A headline and date alike under another id is only a hint: it counts
  when `git patch-id --verbatim` of the two commits is equal (A's commit is
  fetched by id or from `refs/pull/<A>/head` into `refs/land/` if it is not
  here). Two different changes that look alike, or a hint that cannot be
  checked, stop — otherwise a commit of B's own could be taken for the old
  base and dropped by the rebase without a word.
  The cut is made only when every commit of B before it is one of A's (by
  id or confirmed patch): a commit of B's own earlier in the list stops,
  since the rebase would drop it with A's.

The last of B's commits that is A's is the old base; `git rebase --onto
origin/main <old base>` replays only B's own commits. When B's list leaves
A's commits out (A's branch still holds them unchanged), A's merged head
must be in B's history. A PR made only of A's commits, or one whose base is
A's branch but where A's commits end cannot be told, stops.

### Conflicts kept from both sides

During the rebase (`merge.conflictStyle=diff3`, so each conflict shows its
base), a conflict is resolved only when, in every hunk, the base part is
empty — both sides inserted lines at one place, neither changed a line —
and the file is one of these lists:

| file | what may be added | how both are kept |
| --- | --- | --- |
| `CHANGELOG.md`, `docs/*.md` | any lines | the base branch's lines, then the PR's |
| `src/lib.rs` | `pub mod NAME;` lines only | the run of `pub mod` lines sorted by name, no repeats |
| `src/commands.rs` | rows `Command { name: "…", … },` only | the run of rows sorted by name, no repeats; one name with two different rows stops |

Anything else — another file, a changed line, code among the `pub mod`
lines or the table rows, a side that deleted the file — aborts the rebase
and stops. A hunk ends only at the real delimiter (the marker length it
opened with — git's 7 or a `conflict-marker-size` — and the same label as
every other hunk of the file); a line inside a hunk that looks like a
delimiter, such as a doc showing a conflict, is an "ambiguous conflict" and
stops too, so no added line can be lost.

### Codex's review

Codex keeps one summary comment per PR with `<!-- codex-review-state:v1
{…} -->`: `code_review.status` (`running`, `completed`, `failed`), its
commit, `has_any_findings`, `has_unresolved_findings`. `land` reads every
page of the PR's comments and takes the state edited last:

- **running** (or anything not finished): wait, looking every `--poll`,
  at most `--codex-wait`; still running then is a stop;
- **completed** for the head: the decision is the inline notes' — an
  unanswered one newer than the last commit stops, otherwise it goes on
  (with or without findings, as the plan shows);
- **completed for another commit** than the head (a push since; Codex
  reviews by itself only when a PR is opened, after that only when asked):
  if the whole PR is the same change at both — equal `git patch-id
  --verbatim` (whitespace kept) of each against where it left the base,
  as after `land`'s own
  rebase — the review stands and the log says so. Otherwise `--apply`
  comments ` review` once (only on a PR whose author is the `gh`
  user) and waits for a review of the head, at most `--codex-wait`; none by
  then, or "usage limits" in answer, stops. `--plan` asks nothing, it says
  "review is for <commit>, head is <commit>" and whether it stands;
- **usage limits** (Codex's comment "You have reached your Codex usage
  limits…" after the last commit, or a failed state with such a comment):
  said as it is and a stop — no review is no clean review;
- **failed** for another reason: a stop;
- no state comment and no limit notice: Codex did not review this PR; it
  goes on, the plan says "no review on this PR".

`--no-codex-ok` is the owner's word to merge without Codex's review: usage
limits, a failed review and one still running after the wait then go on
(the log says so). An unanswered note still stops.

The tests (`src/land/tests.rs`, `src/land/resolve.rs`,
`src/land/review.rs`) run real git on a bare `origin` in
`target/land-tests` with a fake `gh` (written out of process,
`test_support::write_script`) that answers from files and from that
repository, merges by squashing into it, deletes the branch and moves the
PRs based on it to main as GitHub does: the plan (green, red, list-only
conflicts, conflict in code, code among `pub mod` lines, Codex unanswered,
the order, a stack), the union of each kind and the local checks after it
(green: merged; red: stopped, nothing pushed), merging; stacks — moved to
main by GitHub and found by headline and author date, on a kept branch
(the base changed before the push), and the control: the same stack with
the merged PR's commits unknown must stop on a conflict in code; Codex —
running then completed (merged), running past the wait, a finding on the
last commit, usage limits (stop, then merged with `--no-codex-ok`); a merge
whose answer is lost; a new head without checks (closed and reopened once);
the stops on a conflict in code, on red CI and on an unanswered Codex note
(also one on a later page of threads), on a PR from a fork (the others
planned as usual), and that a PR outside the list is not touched.

## GitHub notifications: `notifications`

`brighella notifications` reads what GitHub notified us about, so that the
mails need not be forwarded or read by hand. Reading only: nothing is
commented, nothing is marked read unless `--mark-read` is given.

```sh
brighella notifications                # unread, updated in the last 24 hours
brighella notifications --since 12h    # 30m, 12h, 3d, 2w, a date (2026-12-24), or all
brighella notifications --all          # read notifications too
brighella notifications --json         # the same, as JSON
brighella notifications --mark-read    # afterwards, mark the threads read in full as read
```

For each notification it gives the kind (PR, Issue, CI — a check suite —,
Release, Discussion), the repository, the number, the title, the reason
(author, mention, review_requested, subscribed, ci_activity…) and what
actually happened in the window: since we last read the thread (when it is
unread) and since `--since`, whichever is later. That is read from the
thread's timeline (`issues/N/timeline`), its review comments (`pulls/N/comments`,
read when someone reviewed in the window) and the object
`latest_comment_url` points to (a release; a comment when the timeline has
nothing new):

| what | group |
| --- | --- |
| merged (by whom) | for information |
| our PR closed without merging | to act on |
| closed / reopened / ready for review | for information |
| Codex findings: how many, P1/P2 (from the badge), file:line | to act on; for information when we answered every one |
| "Codex: no findings" | for information |
| a person's comment or review: who, the first ~150 characters | to act on (an approval: for information) |
| a bot asking for a rebase (deepin's TAG Bot: "synchronizing this PR through rebase") | to act on |
| a failed check suite | to act on |
| our review requested | to act on |
| a release, a discussion, another bot's comment | for information |

Noise is not shown, only counted on one line: Codex's "Review Summary"
comment (Running / Completed / Failed — the findings themselves are the
review comments), its "usage limits" comment, the approval notifier
(`[APPROVALNOTIFIER]`), and our own actions (comments, pushes, merges of the
signed-in `gh` user). Labels, subscriptions, commits and force pushes are not
events worth a word. A notification left with nothing is hidden
("nothing new" when it had no event at all in the window).

The output has three parts: "To act on", "For information", and the line
"Hidden N (noise filtered: …)".

The network to GitHub sometimes drops a call: each call is tried three
times with a pause. A list or a thread that still could not be read in full
is never reported as empty: the thread goes to "To act on" with
`! incomplete: …`, the summary starts with `INCOMPLETE`, `complete` is false
in the JSON, and the exit status is 1 (2: wrong arguments). `--mark-read`
marks only the threads read in full.

## Codex findings on our pull requests: `codex-review`

`brighella codex-review` lists the review comments of the Codex reviewer
(`chatgpt-codex-connector[bot]`) on our OPEN pull requests — those whose
author is the signed-in `gh` user — in our repositories. Reading only.

```sh
brighella codex-review                                  # wehrwolfmann/brighella, rexon, arlecchino
brighella codex-review --repo wehrwolfmann/brighella   # these repositories only (repeatable)
brighella codex-review --json
```

For each finding: its priority (P1, P2… from the badge), file:line, its gist
(the bold first phrase), whether we answered in its thread (a reply of ours
whose `in_reply_to_id` is the finding), and whether it is **maybe fixed**: a
commit newer than the comment, between the commit the finding was made on
and the PR's head (`compare/BASE...HEAD`), and that comparison changes the
finding's file. "Maybe" because touching the file is not fixing the line;
when the comparison cannot be read the answer is "unknown", not "no".

The summary line counts the open PRs, the findings and those without an
answer; the findings follow in two groups, "Without an answer" first, then
"Answered". A list that could not be read in full makes the report
`INCOMPLETE` and the exit status 1, as with `notifications`.
## Look-alikes before filing: `upstream-dupes`

Before we file an issue or a pull request in someone else's project: is
the same thing already reported there, open or closed? (On 25.12.2026 an
Arch report "modules of the running kernel are removed on upgrade" was
almost filed by hand while FS#50881, FS#73043 and FS#79441 already said it.)
It only reads the trackers: nothing is created or commented anywhere.

```text
<robot> upstream-dupes (--where SPEC)… [--from-config NAME] [--config FILE] [--json] [--limit N] "QUERY"
```

`SPEC` — one tracker each, several `--where` searched at once (a thread
each):

* `github:OWNER/REPO` — issues and pull requests, open and closed, through
  `gh api search/issues` (the search behind `gh search issues` and `gh
  search prs`; it also tells a merged PR and a partial answer apart);
* `gitlab:HOST/GROUP/PROJECT` — `/api/v4/projects/…/issues` and
  `…/merge_requests` with `?search=`, through curl: anonymous on public
  projects (gitlab.com, invent.kde.org, gitlab.archlinux.org,
  gitlab.gnome.org…), or with the token of `[gitlab.secret."HOST"]` of the
  upstream-status config (as a header in curl's config on its stdin);
* `bugzilla:URL[/PRODUCT]` — `/rest/bug?quicksearch=ALL [product:"PRODUCT"] …`
  (open and closed bugs), with the API key of the `[[bugzilla]]` of the same
  host in the upstream-status config when it has one (see "Keys from the
  keyring"); the summary only is scored, the text is not read;
* `archflyspray` — the old Arch tracker, bugs.archlinux.org (`FS#…`). Since
  the move to GitLab (2023) it is a static read-only copy without a search,
  so it is told as **not supported**, with where to look instead: the tasks
  still open then were moved to gitlab.archlinux.org (search
  `gitlab:gitlab.archlinux.org/archlinux/packaging/packages/PKG`; a moved
  task shows as `was FS#N`), the closed ones only by a web search
  (`site:bugs.archlinux.org WORDS`).

How it searches: the query's significant words (English stop words and
"bug", "issue", "problem" dropped; at most six, the longest) are searched
all together first; while fewer than 10 good candidates are found (found by
a search with more than 60 % of the words), every set with one word left
out, then with two…, down to half the words (at most 7 searches per GitHub
tracker — its search allows 30 a minute — and 16 elsewhere, per kind).
Then come searches with one word swapped for a synonym (at most 3 on
GitHub, 8 elsewhere): the smallest word sets first, and among them the
words with the fewest synonyms first. GitLab and Bugzilla match a word as a
substring, so they get rough stems (`modul`, `remov`); GitHub stems by
itself and gets the words as they are. Each search reads at most 50
results; when a tracker has more, a note says so. A query of five words can
take some 50 searches on GitLab (issues and merge requests), two or three
minutes.

Synonyms — words that say the same in a report, compared by stem: built in
are upgrade/update; remove/delete/missing/gone/erase/wipe;
crash/segfault/SIGSEGV/segmentation/coredump;
translation/translatable/translate/i18n/l10n/localization; icon/pixmap;
startup/autostart; hang/freeze/unresponsive; install/installer/installation.
More groups come from `[dupes] synonyms` (single words only).

How it ranks: a query word in a candidate's title counts 1, only in its
text ½; a synonym in its place counts 0.8 of that. A Bugzilla bug brings no
text (the summary only), so there a word of a search that found it counts
½ too — the tracker saw it, in a comment we do not read. Each word weighs
by how rare it is among the candidates found, `ln((N+1)/(df+1))` (at least
0.1), with no outside data: a word few of them have (`msagent`) outweighs
one most have (`characters`). The score is the weighted share of the words,
plus 0.25 when the whole query stands in the title or text as a phrase; so
a score compares candidates of one run, not of two. Best first; on a tie
open before closed, newer first. Each line: score, kind and number, state
(`open`, `closed` with its resolution or reason, `merged`), the day it was
filed, the tracker, the title, the link.

**Incomplete is not "nothing found".** Every call has a timeout and is tried
again with a growing pause (the network to GitHub drops at times; a 404 or
422 is not retried). A tracker that did not answer every search, or said
its answer was partial (GitHub's `incomplete_results`), or matched more than
the 50 results read of a search (a duplicate may be on the next page), is
`INCOMPLETE`; one that answered nothing is `FAILED`; `archflyspray` is `not supported`. Any of
these makes the verdict `INCOMPLETE — … no candidate there does NOT mean no
duplicate`.

`--from-config NAME` adds the trackers of a project listed in the
upstream-status config (`~/.config/brighella/upstream-status.toml`, or
`--config FILE`):

```toml
[dupes]
linux = ["gitlab:gitlab.archlinux.org/archlinux/packaging/packages/linux", "archflyspray"]
cachyos-installer = ["github:CachyOS/cachyos-calamares", "github:CachyOS/New-Cli-Installer"]
synonyms = [["hidpi", "scaling"], ["wallpaper", "background"]]
```

`--json` prints the query, its words, `complete`, every tracker with its
status, searches asked and answered, errors and notes, and every candidate.
`--limit N` (default 20) only shortens the text.

Exit codes: 0 — every tracker answered in full; 3 — the result is
incomplete (some tracker failed, answered in part, or is not supported); 1 —
no tracker answered; 2 — bad arguments or config.
## Strings waiting on Weblate: `weblate-watch`

The strings still waiting in our translations on a Weblate (Hosted Weblate
by default): what is untranslated and what needs editing (fuzzy), with
`--since-last` only what was not shown before — for a daily look instead of
pulling the units by hand. **Read only**: every call is a `GET` of the REST
API; nothing is ever uploaded or changed.

```text
<robot> weblate-watch [--config FILE] [--json] [--since-last] [--tsv FILE] [--state FILE] [--no-save]
```

The config (`--config`, else `~/.config/brighella/weblate.toml`) lists the
translations:

```toml
# host = "hosted.weblate.org"        # the default of components that name none
# timeout_s = 60  attempts = 4  retry_delay_s = 5  max_pages = 50

[[component]]
project = "faugus-launcher"
component = "faugus-launcher"
lang = "ru"
# host = "translate.example.org"     # another Weblate
# secret = { service = "translate.example.org" }   # default: { service = HOST }
```

For each translation two things are read:

* the statistics (`/api/translations/P/C/L/statistics/`): strings in all,
  per cent translated, fuzzy, failing checks;
* every unit with `state:<translated` (`/api/translations/P/C/L/units/`,
  page by page through `next`): its id, `untranslated` or `needs-editing`,
  context, source and current target (cut to 120 characters in the text
  report; plural forms joined with ` | `), and where it is in the code
  (`location`).

```text
== hosted.weblate.org/faugus-launcher/faugus-launcher/pl
   437 strings, 82.1% translated, 39 fuzzy, 13 failing checks
   waiting: 39 untranslated, 39 needs editing — 78 new since the last run
   #233611915 needs-editing  at faugus/launcher.py:9403
      source: Sign in to GOG
      target: Zaloguj się do Epic Games
   …
   https://hosted.weblate.org/translate/faugus-launcher/faugus-launcher/pl/?q=state%3A%3Ctranslated
2 translations: 324 strings waiting, 78 new, 0 incomplete
```

* `--since-last` remembers in `~/.cache/brighella/weblate-state.json`
  (`--state FILE`) the ids waiting at the last complete run of each
  translation, and lists only the others. A unit translated since drops out
  of the memory; if it comes back (a changed source makes it fuzzy again),
  it is new again. The counts always cover every unit waiting. `--no-save`
  leaves the file alone; a run without `--since-last` neither reads nor
  writes it.
* `--tsv FILE` writes `id<TAB>source<TAB>target` for every unit listed
  (only the new ones with `--since-last`), in full; tabs, newlines and
  backslashes as `\t`, `\n`, `\\`.
* `--json` prints the same with every field (`web_url`, `note`, `new`).

The API key comes from the keyring (see "Keys from the keyring" above;
attributes `service = HOST` unless `secret` says otherwise):

```bash
secret-tool store --label='Weblate API key' service hosted.weblate.org
```

No key, or no keyring, stops the run before any call with a message saying
how to store one. The key goes to curl as an `Authorization: Token` header
in a config on its stdin, never in its arguments; every output (the report,
the JSON, the TSV, errors) is scrubbed of it, and a `next` page on another
host than the translation's is not followed.

A call that fails in a way worth trying again — the network, a timeout, 429,
5xx, an answer cut off — is tried `attempts` times, `retry_delay_s` apart;
401, 403 and 404 are not. A translation whose statistics or pages could not
all be read, or whose pages held fewer units than the first one promised
(`count`), is `[incomplete]` with the reason: what was read is shown, and
its `--since-last` memory does not move, so nothing is lost for the next
run. An answer without `count` (newer Weblate may leave it out) is whole
once every page up to the last `next` was read.

Exit codes: 0 — every translation read whole; 1 — one or more incomplete;
2 — bad arguments or config, no key, the state file not writable.
