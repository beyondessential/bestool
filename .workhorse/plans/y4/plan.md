# Rip miette out

Replace miette across the workspace.
The trigger is `bail!` in expression position warning as future-incompatible (`semicolon_in_expressions_from_non_local_macros`) because miette's macro ends in a semicolon; the goal is to drop the dependency, not to patch the call sites.

## What miette is doing today

Almost all of it is the eyre-style dynamic report, used the way anyhow is used:

- `miette::Result` / `Report` as the return type in every crate except improv-wifi, including the public APIs of the library crates (canopy, kopia, tamanu, postgres, psql, algae-cli).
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

- **Library crates get typed errors**: alertd, algae-cli, canopy, kopia, postgres, psql, rpi-st7789v2-driver, tamanu, and improv-wifi (whose thiserror types convert).
  Every public function returns the crate's own error types, never `Whatever` or a boxed dyn error.
- **Application code uses a whatever-style type**: bestool, the binaries of algae-cli and psql, and the command entry points those two crates export for bestool to run (algae-cli's `cli` module, psql's REPL and audit CLI entry points), whose callers only ever report the error.
  Everything those entry points call is typed.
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

## Shape of the typed errors (decided)

- **One error enum per module**, variants named for the operation that failed (`ReadConfig { path }`, `ConnectDatabase { url }`), built with context selectors at the failing call.
  This is snafu's own idiom, and it is what turns each of today's `wrap_err("...")` strings into a variant with its data as fields rather than formatted into text.
  A crate's public API re-exports the enums its public functions return.
- **Public enums, `#[non_exhaustive]`**, so callers in bestool can match on them (replacing today's `downcast_ref` for broken pipes and pg errors), and adding a variant later is not a breaking change.
- **Library variants carry no location.**
  On stable Rust a `Location` field cannot be read back through `dyn Error` (snafu's `Report` only appends one under its nightly `unstable-provider-api` feature), so a library location would only ever show in `Debug` output.
  The operation-named variant says where in the library it failed instead, and library display text stays free of source paths for consumers outside the workspace.
- **The application error type is a whatever-style struct** (`#[snafu(whatever)]`) with an implicit `location`.
  Release builds strip symbols, so backtraces carry nothing in production; a location is a compiled-in file and line that survives stripping.
  snafu's derive fills implicit fields for custom whatever types through `#[track_caller]`, so application errors carry locations where snafu's stock `Whatever` does not.
  It lives in `bes-errors` (below), so bestool, algae-cli's and psql's binaries use the same type.

## Conversion conventions

The rules every module's conversion follows, so conversions done separately agree on names and shape.

- **Naming.** Each module with its own failures defines `pub enum Error` (`#[derive(Debug, Snafu)]`, `#[non_exhaustive]`), referred to from elsewhere by path (`crate::config::Error`, `bestool_postgres::pool::Error`). A submodule shares its parent's enum only when it has a handful of failures that belong with the parent's. When the module is private and its enum reaches a public signature, the crate root re-exports it under a descriptive name (`pub use config::Error as ConfigError`).
- **Variants** are named for the operation that failed (`ReadConfig`, `SpawnPgDump`), carry the data the old `wrap_err` text formatted in as fields, and use snafu's default `…Snafu` context selectors. `display` text describes the failing operation in lower case, as the old messages did, and never includes `{source}`: the chain is rendered by whoever displays it.
- **Sources** are typed: a std or third-party error as itself, another workspace library's error as its `Error` enum. A source that would make the enum large (clippy's `result_large_err`) is boxed through `#[snafu(source(from(T, Box::new)))]`.
- **Leaf failures** with no source use `ensure!(cond, FooSnafu { .. })` or `FooSnafu { .. }.fail()`; an `Option` uses `.context(FooSnafu { .. })`.
- **thiserror types** become snafu derives with the same variants and messages: `#[error(transparent)]` / `#[from]` become `#[snafu(transparent)]` or `#[snafu(context(false))]`.
- **Public functions** return `Result<T, Error>` with the module's enum (a module may define `pub type Result<T, E = Error> = std::result::Result<T, E>`).
- **Application code** returns `bes_errors::Result<T>`, with `.whatever_context("…")` (or `with_whatever_context`) on every fallible call and `whatever!("…")` for leaf failures; each message names what was being attempted.
- **Logging an error** on one line uses `bes_errors::one_line(&err)`.
- **Tests** that returned `miette::Result` return `Result<(), Box<dyn std::error::Error>>` or unwrap; tests asserting error text are updated to the new messages, and matching on variants replaces downcasting.
- **Manifests** swap `miette` / `thiserror` for `snafu = { workspace = true }` (non-optional, even where the old dependency sat behind a feature) and add `bes-errors = { workspace = true }` only where application code or one-line logging needs it.

## Rendering at the edges (decided)

- `main` in bestool, algae-cli and the psql binaries uses `#[snafu::report]`, which prints the error and its cause chain (with snafu's de-duplication of messages that already embed their source's text).
- One-line rendering for log lines, status fields and canopy reports walks the `source()` chain through `snafu::CleanedErrorText` and joins with `": "`, appending the location of each link that is `bes-errors`'s application type (the one type it can downcast to).
  That one helper replaces `LogError`, `trim_error`, `describe_error` and `why`.
  Errors are logged one-line from bestool, psql, alertd and canopy, which share no common dependency today.

A small new workspace crate, `bes-errors` at `crates/errors`, holds both the application whatever type and the one-line chain helper, depended on by every crate that logs errors or has application code.
The name is not bestool-specific so other BES Rust projects can take it up; it is published like the others, since published crates depend on it (the name is free on crates.io).

## SQL error rendering in psql

`PgDatabaseError` loses its `Diagnostic` impl and renders the query snippet itself.
Its `Display` already lists severity, code, detail, hint and the other server fields; the snippet with a caret under the error position (and the hint as a help line) joins them, rendered with annotate-snippets: the plain renderer for logs and non-terminal output, the styled one for an interactive terminal.
`format_miette_error` goes: psql matches on bestool-postgres's error type to find a `PgDatabaseError` and otherwise prints the cause chain.

## Library crates and semver

Every library crate's public error types change, which is a breaking change for anyone depending on it from outside the workspace.
`release-plz.toml` turns `semver_check` off only for bestool, so every library crate goes through release-plz's API check, which picks up the changed error types as a breaking bump.
No `!` in commit subjects (it breaks the auto-versioning); the release PR is where to confirm each library got its breaking bump.

snafu's default features target Rust 1.81, above the `rust-version = "1.76.0"` that algae-cli and rpi-st7789v2-driver declare, so both raise theirs.

rpi-st7789v2-driver's `miette` feature is removed; its `help` strings fold into the variants' display text where they add something. bestool stops enabling the feature.

## Sequencing (decided)

Many small commits, each one kind of change over whatever slice of the code it suits (one module, one pattern across several crates, one helper and its callers), not crate by crate and not one sweeping rewrite.
Intermediate commits do not have to build: the tree only has to be green at the end of the card, so no temporary bridges between miette and the new types are written at crate boundaries.
Small commits are also what keeps this bisectable: `git bisect skip` steps over a commit that does not build, and the culprit lands on one small change, where a single workspace-wide rewrite would leave bisect pointing at everything at once.

Each commit stays reviewable on its own: one kind of rewrite or one hand-written change, with the subject naming which.
Typed errors are hand-written throughout, so most commits are one module's error enum and its call sites. The pieces outside that each get their own commit: `PgDatabaseError` rendering with annotate-snippets, the `bes-errors` crate, the one-line chain helper and its callers, the application whatever type, the rpi driver's `miette` feature, algae-cli's doc examples, and deleting the orphaned psql files.

At the end: no `semicolon_in_expressions_from_non_local_macros` warnings anywhere, clippy and fmt clean, and a Windows GNU `cargo check` (alertd and bestool have Windows-only modules that use miette).

## Checklist

Library crates go bottom-up in dependency order, so each crate's call sites are written against its dependencies' final error types.
Within a crate, one commit per module (or per small group of related modules).

### Foundations

- [x] Add `snafu` and `annotate-snippets` to `[workspace.dependencies]` with `cargo add`, pinned to full versions.
- [x] Create `crates/errors` (`bes-errors`): manifest on the workspace's licence, lints and authors; add it to the workspace members. Edition 2021 with `rust-version = "1.81.0"` (snafu's floor), so algae-cli can depend on it without moving to edition 2024.
- [x] `bes-errors`: the application whatever type (`#[snafu(whatever)]`, message, optional boxed `Send + Sync` source, implicit `location`) and a `Result<T, E = …>` alias.
- [x] `bes-errors`: the one-line chain helper, as a `Display` wrapper over `&dyn Error` that walks `CleanedErrorText`, joins with `": "`, and appends the location wherever a link in the chain is `bes-errors`'s own type.
- [x] `bes-errors` tests: chain joining, de-duplication of messages that embed their source, location appended for the application type.
- [x] Delete psql's orphaned `src/error.rs`, `src/pool.rs` and `src/pool/` (`manager.rs`, `parse.rs`, `tls.rs`).
- [ ] Before this card merges: hand-publish a `bes-errors` 0.0.0 stub to crates.io and add the `release-plz.yml` trusted publisher. Trusted-publishing tokens cannot create a crate, so without the stub the release job fails on the first push to `main` (the same failure `bestool-systemd` hit).

### postgres

- [x] `src/pool/url.rs`, `src/pool.rs`: error enums; the rustls / `tokio_postgres::Error` downcasts in `pool.rs` stay as `source()` downcasts.
- [x] `src/pool/manager.rs`: thiserror + `Diagnostic` derive becomes a snafu enum.
- [x] `src/error.rs`: `PgDatabaseError` drops `Diagnostic`, `NamedSource` and `SourceSpan`, keeps the query and byte offset, and renders the snippet with annotate-snippets in `Display` (plain renderer by default, styled through an explicit terminal-facing formatter).
- [x] `src/error.rs`: `format_miette_error` replaced by a formatter over the crate's error type that finds a `PgDatabaseError` in the chain; `format_error` / `format_db_error` keep their callers.
- [x] `src/error.rs` tests: rewrite the tests that build `miette::Report`s to assert the rendered snippet for a single-line query, a multi-line query, and a position past the end of the query.

### rpi-st7789v2-driver

- [x] `src/error.rs`: thiserror enum becomes snafu, `help` strings folded into display text where they add something; drop the `miette` feature and dependency; raise `rust-version`.

### improv-wifi

- [x] `src/error.rs`, `src/rpc/parse.rs`: thiserror enums become snafu.

### kopia

- [x] `src/barman/`: the thiserror types in `archive.rs`, `client.rs`, `client/error.rs`, `codec.rs`, `destination.rs`, `fetch.rs`, `history.rs`, `layout.rs`, `name.rs`, `reach.rs` become snafu; the `barman` feature's `dep:thiserror` goes.
- [x] `src/lib.rs`, `src/proxy/stream.rs`, `src/cache.rs`, `src/barman/client/list.rs`: error enums for the miette sites.

### algae-cli

- [x] `src/keys.rs`, `src/files.rs`, `src/streams.rs`, `src/passphrases.rs`, `src/lib.rs`: typed error enums.
- [x] `src/cli/{decrypt,encrypt,keygen,protect,reveal}.rs`: command entry points return `bes-errors`'s application type.
- [x] `src/main.rs`: `#[snafu::report]`; drop `miette`'s `fancy` feature.
- [x] `src/lib.rs` doc examples rewritten for the new API.
- [x] Raise `rust-version`.

### canopy

- [x] `src/enrolment.rs`: thiserror types become snafu.
- [x] `src/certificates.rs`, `src/reqwest_transport.rs`, `src/registration.rs`, `src/machine_store.rs`, `src/backup.rs`, `src/connect.rs`: error enums.

### tamanu

- [x] `src/config/{container,loader,structure}.rs`: error enums.
- [x] `src/secret_key.rs`, `src/seedling.rs`, `src/seedling/oi.rs`: error enums.
- [x] `src/server_info.rs`, `src/pm2.rs`, `src/roots.rs`, `src/services.rs`, `src/lib.rs`: error enums.
- [x] `src/systemd.rs` (the systemd manager client, ~40 miette sites): error enum.

### alertd

- [x] `src/checks/reporting_schema.rs`, `src/checks/external_users.rs`, `src/checks/fhir_jobs.rs`, `src/checks/legacy_config.rs`: error enums (the check result keeps its error text through the one-line helper).
- [x] `src/sweep.rs`, `src/sweep_cache.rs`, `src/host/btrfs.rs`: error enums; drop `dep:miette` from the feature list and the dependency.

### psql

- [x] `src/audit/`: error enums for `compact.rs`, `legacy.rs`, `lock.rs`, `paths.rs`, `read.rs`, `tailscale.rs`, `verify.rs`, `writer.rs`, `audit.rs`; `tools.rs`'s `OutputClosed` becomes a variant and `is_broken_pipe` matches on it.
- [x] `src/query.rs`, `src/query/vars.rs`, `src/query/display.rs` and `src/query/display/*`: error enums.
- [x] `src/parser/metacommands.rs`, `src/parser/query_modifiers.rs`, `src/column_extractor.rs`, `src/ots.rs`, `src/schema_cache.rs`, `src/signals.rs`, `src/snippets.rs`: error enums.
- [x] `src/repl.rs`, `src/repl/result.rs`, `src/repl/execute.rs`: REPL internals typed, the REPL entry point and `audit/cli.rs`'s `run_audit_cli` return the application type; `execute.rs` prints through bestool-postgres's new formatter.
- [x] `src/lib.rs`, `src/main.rs`, `src/bin/audit.rs`: `#[snafu::report]` on the binaries; the `cli` feature drops `miette/fancy`.

### bestool

- [x] `src/main.rs`, `src/lib.rs`: `#[snafu::report]`; drop `miette` and the rpi driver's `miette` feature from the manifest.
- [x] `src/alertd.rs`: delete `LogError`, its callers use the one-line helper.
- [x] `src/alertd/certificates.rs` (`why`, `Failure`'s `From`), `src/actions/canopy/backup.rs` (`trim_error` keeps its tail-trim over the helper's output), `src/actions/self_update/task.rs` (`describe_error`), `src/actions/self_update.rs` (`delegated_update_failed`), `src/alertd/commands/logs.rs` (`unreadable`).
- [x] `src/alertd/` remainder: `backup.rs`, `certificates/{delivery,peer}.rs`, `commands.rs`, `commands/{control,status}.rs`, `daemon.rs`, `doctor.rs`, `tasks.rs`, `windows_service.rs`.
- [x] `src/actions/canopy/backup.rs` and `src/actions/canopy/backup/**`.
- [x] `src/actions/canopy/restore.rs` and `src/actions/canopy/restore/**`.
- [x] `src/actions/canopy.rs` and the rest of `src/actions/canopy/` (certs, dns, export, hold, import, kopia, names, register, tags, unregister).
- [x] `src/actions/tamanu.rs` and `src/actions/tamanu/**`.
- [x] `src/actions/kopia.rs` and `src/actions/kopia/**`.
- [x] `src/actions/crypto.rs` and `src/actions/crypto/**`.
- [x] `src/actions/rdp.rs` and `src/actions/rdp/**`.
- [x] `src/actions/iti.rs` and `src/actions/iti/**`.
- [x] `src/actions/file.rs`, `src/actions/file/**`, `src/actions/alertd.rs`, `src/actions/audit_psql.rs`, `src/actions/caddy.rs`, `src/actions/caddy/upgrade.rs`, `src/actions/ssh.rs`, `src/actions/docs.rs`, `src/actions/self_update.rs`, `src/actions.rs`.
- [x] `src/args.rs`, `src/download.rs`, `src/find_postgres.rs`, `src/interactive.rs`.
- [x] Places that log a report with `{err:?}` or `{err}` use the one-line helper instead.
- [x] bestool's `leon` dependency takes `default-features = false` (leon's defaults pull in miette).
- [x] `seedling::Reach::Unreachable` now holds a typed `OiError`: the restart, stop, logs and start commands keep it as the source (`whatever_context`) rather than formatting it into a message.

### Finish

- [x] Remove `miette` and `thiserror` from `[workspace.dependencies]` and every manifest. No workspace crate depends on either directly.
- [x] Replace `node-semver` (which depends on miette unconditionally) with `semver`; runtime version strings parse through bestool-tamanu's `parse_version_loose`.
- miette still arrives transitively through `turso_core` 0.7.2 (psql's SQLite support), which depends on it unconditionally. Not ours to remove.
- [x] `cargo build --workspace --all-features` with no `semicolon_in_expressions_from_non_local_macros` warnings; `cargo clippy --workspace --all-targets --all-features`; `cargo fmt`.
- [x] `cargo check` for a Windows GNU target on alertd and bestool (bestool on a feature subset: `--all-features` stops in `turso_sdk_kit`'s build script, which needs a Windows resource compiler).
- [x] Tests for `bes-errors` and bestool-postgres's error rendering pass.
- [x] Set the PR title.
