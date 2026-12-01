# Unblock the release after the bestool-systemd split

U4 (#1035) moved the systemd client out of `bestool-tamanu` into a new crate, `bestool-systemd` 0.1.0. The release run on `main` after that merge failed, so no release PR has opened since.

## Why the release is blocked

- The `Publish to crates.io` job (release-plz `release`) tried to publish `bestool-systemd` 0.1.0, the only package whose version is not yet on crates.io.
- crates.io answered `403 Forbidden: Trusted Publishing tokens do not support creating new crates. Publish the crate manually, first`. The workflow authenticates through `rust-lang/crates-io-auth-action`, which only ever yields a trusted publishing token.
- `Open or update release PR` needs the publish job, so it was skipped. Every later push to `main` fails the same way until the crate exists on crates.io.
- The name is still free on crates.io; nothing has been published under it.

The split itself is sound. It is the first-publish step that was missed: a new crate has to exist on crates.io, with a trusted publisher configured, before release-plz can publish it.

## Precedent

`bestool-kopia` was added as an empty 0.0.0 stub (9df4f8e5), published by hand to reserve the name and set up trusted publishing, and its real content followed in a later PR at 0.1.0. That keeps every real version published from CI.

## Why undoing the split is costly

The dependency graph rules out folding the client back into an existing crate:

- The host checks (`munin`, `tailscale_config`) read systemd and are built without the `daemon` feature, which is what drops `bestool-tamanu`. So the client cannot go back into `bestool-tamanu` without the host checks losing it.
- It cannot move into `bestool-alertd` either: `bestool-tamanu` uses it (`services.rs`, `seedling/oi.rs`), and `bestool-alertd` already depends on `bestool-tamanu`, so that would be a cycle.
- The remaining shared dependency, `bestool-canopy`, is the Canopy client and no home for a systemd client.

Undoing would therefore mean two copies of the zbus reading code: the full client back in `bestool-tamanu`, and a small private unit-state reader in alertd's host module. That reverses a decision U4 recorded, needs a code PR, and still has to release.

## Options

1. **Hand-publish a 0.0.0 stub, then let CI publish 0.1.0.** Publish an empty `bestool-systemd` 0.0.0 from a scratch directory, add the trusted publisher on crates.io (repository `beyondessential/bestool`, workflow `release-plz.yml`), then re-run the failed release run. release-plz publishes 0.1.0 itself and goes on to open the release PR. No code change. Matches the `bestool-kopia` precedent.
2. **Hand-publish 0.1.0 from `main`.** `cargo publish -p bestool-systemd` at the merge commit, then configure the trusted publisher and re-run. One step fewer, but 0.1.0 is the one version not published from CI.
3. **Undo the split** as described above.

Options 1 and 2 are crates.io account steps for the crate owner, not changes on this branch.

## Side findings

- The packaged build warns twice that `bail!` in expression position (`crates/systemd/src/lib.rs`, in `bounded` and in the job-wait loop) relies on a trailing-semicolon behaviour being phased out of the compiler. Harmless today, a hard error in a future Rust.
- Nothing in the repository says a new published crate needs a first manual publish. The `bestool-kopia` commit message is the only record.

## Decision

Pending.
