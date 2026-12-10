# Changelog

## Unreleased

- New step `accessible`: every control on screen has a role and a name a
  screen reader can say — no nameless sliders, no clickable fillers, no
  symbol-only or code-like names, no English in a translated window.
- The audit walks the keyboard in every section, not only the first: Tab stops
  until the focus comes back, Shift+Tab, controls Tab never reaches, and what
  is clickable but takes no focus. The audit also counts the items of grid
  cards, which Qt marks visible but not showing.
- Steps may press `BackTab` (Shift+Tab).
- `[stand] share` takes a `*` in the last part of a path: every match is shown
  (a cache file named by an account number the scenario does not spell out).
- `script` step: count the elements on screen whose names have letters of a
  writing system (no Cyrillic titles in an English window, and the like).
- `not_blank` step: the picture of an element is really drawn (many colours,
  none covering most of it), not an empty or one-colour frame.
- `position` step: an element stands right of / left of / above / below another
  (side by side, at least `min_gap` apart) and/or wholly inside the window.
- `right_of`/`left_of` are one key for `assert` (the other element's name) and
  `position` (a name or `{ name, role, in }`); `min_count` serves `assert` and
  `script`.
- The accessibility robot of Rexon becomes a library and a program of its own:
  `brighella::run(app)` with one extension point (`App`), and the `brighella`
  binary for projects without their own facts.
- The stand answers `org.a11y.Bus` / `org.a11y.Status`, so applications built
  with AccessKit (egui and others) show up on the accessibility bus.
- Roles are read with `GetRole` when an application has no `GetRoleName`.
- `assert` takes `min_count`: at least that many matching elements on screen
  (every card of a grid, not only the first).
- A desktop stand with `window = true` takes `[stand] share`: the live folders
  are bound read-only into the window's HOME.
- `wait` with `gone = true` takes `seconds`: the element must stay away that
  long (a grid rebuilt on every update is empty for a moment).
- A `scroll` step pauses 15 ms between two wheel notches: notches sent back to
  back reached Qt as one burst and most were lost.
- `click_at` with `ocr = true` clicks `dx`/`dy` pixels from the middle of a text
  read on screen: a control that reads neither over AT-SPI nor with OCR, next to
  a line that does.
- A `scroll` step with `ocr = true` takes `until = "text"`: the wheel turns
  `notches` at a time until a line with that text is on screen.
- Items of a flat accessibility tree (Qt 6.8: list items straight under the
  window) are scrolled to: the window is the clipped area, the wheel turns in
  the item's column.
- New steps for pages of cards: `rows` (the cards of a row have one height
  and their buttons stand on one line), `placeholders` (no card shows the
  stand-in of a missing picture) and `scroll_bars` (every scroll bar in view
  runs along its view, none is left as a small square in a corner).
- The kind of window under test: `--window *.AppImage` is an AppImage. `compare`
  takes `<what>.appimage.png` for it when there is one (`--update-golden`
  writes that file).
- `compare` scrolls an element that is only partly in view into the middle of
  its area first: a wait that scrolled a loading grid could leave the card half
  under the edge, and the picture took the page above it.
- A `home_paths` step: nothing on screen spells out a home path
  (`/home/<name>/…` or the window's HOME) where a person reads `~/…`.
- `assert` takes `right_of` / `left_of`: the element stands beside another
  one (a picture next to the text, not above it).
- New steps `pictures` (every card on screen shows a picture that is not one
  colour, or the stand-in it draws while the picture is made) and `unique` (no
  two cards carry one `AccessibleId`); both take the size limits of `assert`.
- New step `fits`: no scroll bar of the main window can move — the page fits
  without scrolling; `[stand] window_size` gives the window the size of a
  maximized window on a smaller screen, `axis` picks the bars judged.
- The stand extracts an AppImage window into the profile (`TMPDIR`), so no
  `/tmp/appimage_extracted_*` is left behind after a run.
- `[stand] share` takes paths under `$XDG_CACHE_HOME/` and the other XDG
  folders: the stand gives the window XDG folders of its own outside HOME.
- The body text of a pop-up question is not taken for a card title: a button
  is found by the question's title again.
