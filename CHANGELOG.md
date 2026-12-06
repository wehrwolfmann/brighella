# Changelog

## Unreleased

- The accessibility robot of Rexon becomes a library and a program of its own:
  `brighella::run(app)` with one extension point (`App`), and the `brighella`
  binary for projects without their own facts.
- The stand answers `org.a11y.Bus` / `org.a11y.Status`, so applications built
  with AccessKit (egui and others) show up on the accessibility bus.
- Roles are read with `GetRole` when an application has no `GetRoleName`.
