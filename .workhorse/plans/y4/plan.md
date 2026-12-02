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
Nothing else in the workspace renders spans, so the replacement splits them: pick a report type on its own merits, and have `PgDatabaseError` render its own snippet through a snippet renderer inside its `Display`.
That also puts the caret wherever the error is displayed, not only where a graphical miette handler happens to be installed.

miette itself has had no release since 7.6.0 (April 2025) and no code change since September 2025; the upstream issue for this exact `bail!` warning is open with no fix.

## Report type: candidates surveyed

Figures are from crates.io and the source of each crate's latest release, as of December 2026.

| Crate | Version / last release | Shape | Notes for this workspace |
|---|---|---|---|
| anyhow | 1.0.105, Nov 2026 | Dynamic `Error`, `context`, `bail!`, `ensure!`, `downcast_ref`, `chain()` | One-to-one with how miette is used here. `bail!` has no trailing semicolon. `{err:#}` gives the one-line cause chain. Stable 1.x indefinitely. Plain `Error:` / `Caused by:` output, no locations. |
| rootcause | 0.13.0, Jun 2026 | Dynamic or typed `Report<C>` tree, `context`, `attach`, `bail!`, formatter hooks | Closest to miette's output: box-drawn tree with caller locations per layer, no ANSI by default, typed attachments with pluggable formatters (the SQL snippet or a pg hint could be an attachment). Pre-1.0 with breaking minors every few months (0.11 Dec 2025, 0.12 Feb 2026, 0.13 Jun 2026), small user base. `Report` derefs to `dyn Error` but is not itself one. |
| n0-error | 1.0.3, Nov 2026 | `StackError` derive for typed errors plus `AnyError` | Call-site locations through the whole chain, but only collected when an env var is set. Std errors need `.std_context()` / `anyerr` rather than bare `?` (the same friction as `into_diagnostic`). One company's crate, used mostly by its own stack. |
| error-stack | 0.8.0, Aug 2026 | `Report<C>` with a mandatory typed context per layer, `change_context`, `attach` | Rich tree output with locations, but every layer needs a context type; string context (`wrap_err("...")`) has no direct equivalent, so each of the ~590 context sites becomes a type or an attachment. |
| exn | 0.3.1, Aug 2026 (0.4 in RC) | Typed `Exn<E>` tree | Small and young; 0.4 reshapes the erased type. Same typed-context cost as error-stack. |
| snafu | 0.9.2, Jul 2026 | Context-selector derive, `Whatever` for stringly errors | A thiserror alternative more than a report type; `Whatever` needs explicit context on every std error, and the typed side would mean redesigning the existing thiserror enums. |
| eyre / color-eyre | 0.6.14, Aug 2026 / 0.6.5, May 2025 | miette's ancestor | Source-compatible (`wrap_err` survives), `bail!` semicolon fixed in 0.6.14. color-eyre has not released since 2025, and span traces / panic hooks are unused here. |

## anyhow, snafu and exn compared

The workspace today is overwhelmingly stringly-contexted: about 590 `wrap_err` sites, about 650 bare `into_diagnostic()` conversions, and around 20 thiserror types in total (most in kopia's barman module).
Each candidate is judged by what it does to those sites and to the seven published library APIs.

### anyhow

- Rewrite is mechanical: `wrap_err` becomes `context`, `into_diagnostic()` is deleted because `?` converts any std error.
- Library APIs expose an opaque `anyhow::Error`; callers can only `downcast_ref`, as they can with miette today.
- No call-site locations. Backtraces are the only position information, and release builds strip symbols, so in practice error output is messages only, as it is now.
- `anyhow::Error` does not implement `std::error::Error`, so it cannot sit as a thiserror `#[source]` without wrapping.
- 1.x and effectively frozen API; the lowest-risk type to put in published crates.

### snafu

- One crate for both halves: context-selector derives for typed errors (a thiserror replacement) and `Whatever` for stringly application errors.
- `Whatever` has no blanket `From` for std errors, so every bare `?` that relies on `into_diagnostic()` today needs a message (`.whatever_context("...")`). That is about 650 messages to write: more work, but each one names what was being attempted, where miette and anyhow pass the bare cause through.
- `Whatever` implements `std::error::Error`, so it nests inside typed error enums as a source.
- Typed errors carry call-site locations through an implicit `Location` field, which survives symbol stripping. `Whatever` carries none.
- `#[snafu::report]` on `main` renders the cause chain.
- Pre-1.0 but slow-moving: 0.8 (January 2024) to 0.9 (March 2026), with an upgrade guide per release. Maintained mostly by one person.
- The natural route to typed library errors later, with each library error enum written with context selectors.

### exn

- Every layer of context is an error type: `or_raise(|| SomeError { ... })`. There is no string context, so the ~590 `wrap_err("...")` sites each need a type, or a generic message type of our own, which turns exn into a worse anyhow.
- `?` from a std error works only when the function's error type is that exact error; otherwise `or_raise` is needed.
- Every frame records its call-site location automatically, and output is a tree, which also holds several child errors (useful for batch work such as alertd's checks).
- `Exn<E>` does not implement `std::error::Error`; it converts into `Box<dyn Error>`.
- Very young (first release 2025), breaking changes each minor (0.3 January 2026, 0.4 in RC with a type-erased bare `Exn`), small user base.

## Snippet renderer: annotate-snippets (decided)

Candidates surveyed:

| Crate | Version / last release | Notes |
|---|---|---|
| annotate-snippets | 0.12.18, Nov 2026 | rust-lang project, the renderer rustc and cargo use. Plain and styled renderers, so the same code serves log lines and the terminal. |
| ariadne | 0.6.0, Oct 2025 | Most visually elaborate (colour, multi-label arrows); built for compiler front-ends. |
| codespan-reporting | 0.13.1, Oct 2025 | Mature, file-database model that is heavier than one query string needs. |
| hand-rolled | n/a | One line, one caret, one hint: a few dozen lines, but multi-line queries and wide characters are ours to get right. |

## Rendering at the edges (proposed, assuming anyhow)

- `main() -> anyhow::Result<()>` in bestool, algae-cli and the psql binaries. The top-level output changes from miette's boxed graphical form to anyhow's `Error: …` / `Caused by:` list; no colour.
- Every place that formats a report into a log line, status field or one-line message uses `{err:#}`. Where a report is currently logged with `{err:?}`, that becomes `{err:#}` too, because anyhow's `Debug` is the multi-line `Caused by:` form.
- The `trim_error`, `describe_error`, `why` helpers reduce to `format!("{err:#}")` plus whatever trimming they already do; `LogError` is deleted.

## SQL error rendering in psql

`PgDatabaseError` loses its `Diagnostic` impl and renders the query snippet itself.
Its `Display` already lists severity, code, detail, hint and the other server fields; the snippet with a caret under the error position (and the hint as a help line) joins them, rendered with annotate-snippets: the plain renderer for logs and non-terminal output, the styled one for an interactive terminal.
`format_miette_error` becomes a plain formatter that downcasts to `PgDatabaseError` as it does today and otherwise prints the cause chain.

## Library crates and semver

Every library crate whose public API returns `miette::Result` changes type, which is a breaking change for anyone depending on it from outside the workspace.
release-plz versions from the commits; each affected crate needs its breaking bump, which has to be expressed without `!` in the subject (that breaks the auto-versioning), so a `BREAKING CHANGE:` footer or a manual version bump in the crate's manifest.

rpi-st7789v2-driver's `miette` feature is removed along with its `help` strings; bestool stops enabling it.

## Sequencing (decided)

Many small commits, each one kind of change over whatever slice of the code it suits (one module, one pattern across several crates, one helper and its callers), not crate by crate and not one sweeping rewrite.
Intermediate commits do not have to build: the tree only has to be green at the end of the card, so no temporary bridges between miette's and the new report type are written at crate boundaries.
Small commits are also what keeps this bisectable: `git bisect skip` steps over a commit that does not build, and the culprit lands on one small change, where a single workspace-wide rewrite would leave bisect pointing at everything at once.

Each commit stays reviewable on its own: one kind of rewrite or one hand-written change, with the subject naming which.
The pieces that are hand-written rather than mechanical each get their own commit: `PgDatabaseError` rendering with annotate-snippets, `LogError` and the chain-joining helpers, `{err:?}` on reports in log lines, the rpi driver's `miette` feature, algae-cli's doc examples, and deleting the orphaned psql files.

At the end: no `semicolon_in_expressions_from_non_local_macros` warnings anywhere, clippy and fmt clean, and a Windows GNU `cargo check` (alertd and bestool have Windows-only modules that use miette).

## Open questions

- Report type: anyhow, snafu or exn (see the comparison).
- Library crates: the chosen report type in their public APIs for this card, or typed thiserror errors.
