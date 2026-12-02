# Rip miette out

Replace miette across the workspace.
The trigger is `bail!` in expression position warning as future-incompatible (`semicolon_in_expressions_from_non_local_macros`) because miette's macro ends in a semicolon; the goal is to drop the dependency, not to patch the call sites.

## What miette is doing today

Almost all of it is the eyre-style dynamic report, used the way anyhow is used:

- `miette::Result` / `Report` as the return type in every crate except improv-wifi, including the public APIs of the library crates (canopy, kopia, tamanu, systemd, postgres, psql, algae-cli).
- `.into_diagnostic()` (around 650 sites), `.wrap_err` / `.wrap_err_with` / `.context` (around 590), `miette!` (around 300), `bail!` (around 210).
- `downcast_ref` on reports in a few places (broken-pipe detection in psql audit, pg error formatting).
- `err.chain()` joined with `": "` to get a one-line cause chain (`trim_error` in canopy backup, `describe_error` in self-update, `why` in alertd certificates).
- `LogError` in bestool's alertd module renders a report through `NarratableReportHandler` for ANSI-free log lines.

The diagnostic-specific features are used in very few places:

- `PgDatabaseError` in bestool-postgres implements `Diagnostic` by hand to show the failing SQL with a caret at the error position and the server's hint as help. psql prints it through `format_miette_error`, and the `fancy` feature makes that the graphical renderer.
- `#[derive(Diagnostic)]` on the pool manager's error and psql's `OutputClosed`, with no attributes that add anything.
- rpi-st7789v2-driver has an optional `miette` feature that adds `help` strings to its error enum; bestool turns it on.
- No `miette!(help = …)` / `code = …` keyed macros anywhere.

`crates/psql/src/error.rs` and `crates/psql/src/pool.rs` are not in psql's module tree: they are stale copies of the bestool-postgres modules and get deleted.

## Replacement (proposed)

`anyhow` for the dynamic report, keeping `thiserror` for the typed errors that already exist.

- It maps one-to-one onto how miette is used here: `Result`, `anyhow!`, `bail!`, `ensure!`, `.context()` / `.with_context()` on both `Result` and `Option`, `downcast_ref`, `chain()`.
- Its `bail!` expands to `return Err(…)` with no trailing semicolon, so the future-incompat warning goes away by construction.
- `{err:#}` renders the whole cause chain on one line (`outer: cause: root`), which replaces both the hand-written `chain().join(": ")` helpers and `LogError`.
- `.into_diagnostic()` has no equivalent and needs none: `?` and `.context()` take any `std::error::Error + Send + Sync + 'static` directly.
- Already in the lockfile transitively (via prost-derive), and the most widely used crate for this job.

Considered:

- `eyre` / `color-eyre`: the closest source-level match (miette is an eyre fork, so `wrap_err` would survive), but slower maintenance, and color-eyre's hooks and span traces are weight this workspace does not use.
- Typed `thiserror` errors throughout the library crates' public APIs: the better shape for published libraries, but a redesign of every library's error surface rather than a dependency swap.

## Rendering at the edges (proposed)

- `main() -> anyhow::Result<()>` in bestool, algae-cli and the psql binaries. The top-level output changes from miette's boxed graphical form to anyhow's `Error: …` / `Caused by:` list; no colour.
- Every place that formats a report into a log line, status field or one-line message uses `{err:#}`. Where a report is currently logged with `{err:?}`, that becomes `{err:#}` too, because anyhow's `Debug` is the multi-line `Caused by:` form.
- The `trim_error`, `describe_error`, `why` helpers reduce to `format!("{err:#}")` plus whatever trimming they already do; `LogError` is deleted.

## SQL error rendering in psql

`PgDatabaseError` loses its `Diagnostic` impl.
Its `Display` already lists severity, code, detail, hint and the other server fields; what goes is the query snippet with a caret under the error position.
Options are open: see below.

## Library crates and semver

Every library crate whose public API returns `miette::Result` changes type, which is a breaking change for anyone depending on it from outside the workspace.
release-plz versions from the commits; each affected crate needs its breaking bump, which has to be expressed without `!` in the subject (that breaks the auto-versioning), so a `BREAKING CHANGE:` footer or a manual version bump in the crate's manifest.

rpi-st7789v2-driver's `miette` feature is removed along with its `help` strings; bestool stops enabling it.

## Sequencing (proposed)

miette's `Report` and anyhow's `Error` do not convert into each other (neither implements `std::error::Error`), so converting one crate at a time needs a bridge at every call from an unconverted crate into a converted one, and those bridges lose downcasting.
Rather than build and then remove those bridges:

1. Delete the orphaned psql `error.rs` and `pool.rs`.
2. One mechanical commit across the workspace: swap the dependency, rewrite imports, `miette::Result` → `anyhow::Result`, `Report` → `anyhow::Error`, `miette!` → `anyhow!`, `wrap_err[_with]` → `[with_]context`, and drop `.into_diagnostic()`, with the hand fixes needed for it to compile folded in. Its message records the rewrite recipe so it can be reviewed as a recipe.
3. Hand-written follow-ups, one commit each: `PgDatabaseError` rendering, `LogError` and the chain-joining helpers, `{err:?}` → `{err:#}` on reports, the rpi driver feature, algae-cli's doc examples.
4. Re-check under the current toolchain that `semicolon_in_expressions_from_non_local_macros` no longer fires anywhere, plus clippy, fmt, and a Windows GNU `cargo check` (alertd and bestool have Windows-only modules that use miette).

## Open questions

- Replacement crate: anyhow as proposed, or something else.
- Library crates: anyhow in their public APIs for this card, or typed thiserror errors.
- SQL caret rendering: how to keep it, if at all.
- Sequencing: workspace-wide mechanical commit as proposed, or per-crate.
