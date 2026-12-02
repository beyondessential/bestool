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

`crates/psql/src/error.rs`, `crates/psql/src/pool.rs` and `crates/psql/src/pool/manager.rs` are not in psql's module tree: they are stale copies of the bestool-postgres modules and get deleted.

## Two separate choices

miette bundles two things this workspace uses: a dynamic report type threaded through every crate, and a source-snippet renderer used by one type (`PgDatabaseError`).
Nothing else in the workspace renders spans, so the replacement splits them: an error-handling crate chosen on its own merits, and `PgDatabaseError` rendering its own snippet inside its `Display`.
That also puts the caret wherever the error is displayed, not only where a graphical miette handler happens to be installed.

miette itself has had no release since 7.6.0 (April 2025) and no code change since September 2025; the upstream issue for this exact `bail!` warning is open with no fix.

## Error handling: snafu, with typed errors in the libraries (decided)

snafu replaces both miette and thiserror, so the workspace ends with one error crate and one derive style.

- **Library crates get typed errors**: alertd, algae-cli, canopy, kopia, postgres, psql, rpi-st7789v2-driver, systemd, tamanu, and improv-wifi (whose thiserror types convert).
  Every public function returns the crate's own error types, never `Whatever` or a boxed dyn error.
- **Application code uses a whatever-style type**: bestool, the binaries of algae-cli and psql, and the command entry points those two crates export for bestool to run (algae-cli's `cli` module, psql's REPL and audit CLI entry points), whose callers only ever report the error.
  Everything those entry points call is typed. (Proposed line; the rest of this bullet list is decided.)
  `.whatever_context("...")` takes the place of both `into_diagnostic()` and `wrap_err`, so every bare `?` on a foreign error that relies on `into_diagnostic()` today gets a message naming what was being attempted.
- The existing thiserror types become snafu types; thiserror leaves the workspace.

snafu's `bail!` equivalent (`whatever!`) stopped tripping the semicolon lint in 0.9.2.

### Considered and rejected

- **anyhow**: a one-to-one mechanical swap, stable 1.x, but leaves library APIs opaque and gives no route to typed errors.
- **exn**: context must be a type at every layer, `?` only works between identical error types, and 0.x with breaking changes each minor.
- **rootcause**: the closest to miette's output (box-drawn tree with locations), but 0.x with breaking minors every few months, which would become a breaking bump of every published crate each time.
- **error-stack**: mandatory typed context per layer, same cost as exn without exn's lightness.
- **n0-error**: locations only behind an env var, one company's crate.
- **eyre / color-eyre**: miette's ancestor; nothing gained over anyhow, and color-eyre is idle.

## Snippet renderer: annotate-snippets (decided)

The rust-lang renderer rustc and cargo use, with plain and styled renderers so one code path serves log lines and the terminal.
ariadne (built for compiler front-ends), codespan-reporting (a file-database model heavier than one query string) and a hand-rolled caret (multi-line queries and wide characters ours to get right) were considered.

## Shape of the typed errors (proposed)

- **One error enum per module**, variants named for the operation that failed (`ReadConfig { path }`, `ConnectDatabase { url }`), built with context selectors at the failing call.
  This is snafu's own idiom, and it is what turns each of today's `wrap_err("...")` strings into a variant with its data as fields rather than formatted into text.
  A crate's public API re-exports the enums its public functions return.
- **Public enums, `#[non_exhaustive]`**, so callers in bestool can match on them (replacing today's `downcast_ref` for broken pipes and pg errors), and adding a variant later is not a breaking change.
- **Every library variant carries `#[snafu(implicit)] location: Location`.**
  Release builds strip symbols, so backtraces carry nothing in production; a location is a compiled-in file and line that survives stripping.
- **The application error type is bestool's own whatever-style struct** (`#[snafu(whatever)]`) with an implicit `location` too.
  snafu's derive fills implicit fields for custom whatever types through `#[track_caller]`, so application errors carry locations where snafu's stock `Whatever` does not.
  It lives in the shared crate below, so bestool, algae-cli's and psql's binaries use the same type.

## Rendering at the edges (proposed)

- `main` in bestool, algae-cli and the psql binaries uses `#[snafu::report]`, which prints the error and its cause chain (with snafu's de-duplication of messages that already embed their source's text).
- One-line rendering for log lines, status fields and canopy reports walks the `source()` chain through `snafu::CleanedErrorText` and joins with `": "`, appending locations where present.
  That one helper replaces `LogError`, `trim_error`, `describe_error` and `why`.
  Errors are logged one-line from bestool, psql, alertd and canopy, which share no common dependency today.

A small new workspace crate holds both the application whatever type and the one-line chain helper, depended on by every crate that logs errors or has application code (proposed; published like the others, since published crates depend on it).

## SQL error rendering in psql

`PgDatabaseError` loses its `Diagnostic` impl and renders the query snippet itself.
Its `Display` already lists severity, code, detail, hint and the other server fields; the snippet with a caret under the error position (and the hint as a help line) joins them, rendered with annotate-snippets: the plain renderer for logs and non-terminal output, the styled one for an interactive terminal.
`format_miette_error` goes: psql matches on bestool-postgres's error type to find a `PgDatabaseError` and otherwise prints the cause chain.

## Library crates and semver

Every library crate's public error types change, which is a breaking change for anyone depending on it from outside the workspace.
release-plz versions from the commits; each affected crate needs its breaking bump, which has to be expressed without `!` in the subject (that breaks the auto-versioning), so a `BREAKING CHANGE:` footer or a manual version bump in the crate's manifest.

rpi-st7789v2-driver's `miette` feature is removed; its `help` strings fold into the variants' display text where they add something. bestool stops enabling the feature.

## Sequencing (decided)

Many small commits, each one kind of change over whatever slice of the code it suits (one module, one pattern across several crates, one helper and its callers), not crate by crate and not one sweeping rewrite.
Intermediate commits do not have to build: the tree only has to be green at the end of the card, so no temporary bridges between miette and the new types are written at crate boundaries.
Small commits are also what keeps this bisectable: `git bisect skip` steps over a commit that does not build, and the culprit lands on one small change, where a single workspace-wide rewrite would leave bisect pointing at everything at once.

Each commit stays reviewable on its own: one kind of rewrite or one hand-written change, with the subject naming which.
Typed errors are hand-written throughout, so most commits are one module's error enum and its call sites. The pieces outside that each get their own commit: `PgDatabaseError` rendering with annotate-snippets, the one-line chain helper and its callers, the application whatever types, the rpi driver's `miette` feature, algae-cli's doc examples, and deleting the orphaned psql files.

At the end: no `semicolon_in_expressions_from_non_local_macros` warnings anywhere, clippy and fmt clean, and a Windows GNU `cargo check` (alertd and bestool have Windows-only modules that use miette).

## Open questions

- Confirm the proposed shape of the typed errors: per-module enums, public and `#[non_exhaustive]`, implicit locations on every variant.
- Confirm the application side: one shared whatever-style type with an implicit location, in a new small crate alongside the chain helper, and the line drawn at algae-cli's and psql's command entry points.
