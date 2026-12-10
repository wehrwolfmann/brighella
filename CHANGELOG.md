# Changelog

## Unreleased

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
