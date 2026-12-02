# Undo the bestool-systemd split

U4 (#1035) moved the systemd client out of `bestool-tamanu` into a new published crate, `bestool-systemd`. Nobody asked for that crate, and it blocks the release. This card works out why U4 split it and how to put the client back.

## Why U4 split it out

- U4 required the host checks to build without `bestool-tamanu`. Two of them, `munin` and `tailscale_config`, read systemd through `bestool_tamanu::systemd`.
- Its implementer moved the whole client into a new crate as the first build step and repointed every caller. The U4 plan recorded this as done, not as a choice. The implementer raised it with the user only after the build was finished, and nobody answered before review and merge.
- The move commit (dda8c2fc) is a pure rename of `crates/tamanu/src/systemd.rs` to `crates/systemd/src/lib.rs` plus call-site edits. Since then the crate has gained only `unit_file_state`, which only `tailscale_config` uses.

## What the host checks actually need

Two reads of one unit's file state, both on Linux only:

- `munin`: whether `munin-node.service` has a unit file (`unit_file_exists`), falling back to the binary on `PATH`.
- `tailscale_config`: the unit file state of `tailscaled.service` (`unit_file_state`), where only `enabled` passes.

Everything else that uses the client (starting, stopping, restarting, unit resources, units by PID, listing units) belongs to the alertd daemon, `bestool-tamanu` and `bestool`'s Tamanu lifecycle commands. All of these can depend on `bestool-tamanu`.

## Why the client can't go into another existing crate

- `bestool-alertd` depends on `bestool-tamanu` (under `daemon`), and `bestool-tamanu` uses the client itself (`services.rs`, `seedling/oi.rs`). Putting the client in alertd would be a cycle.
- The other crate both share, `bestool-canopy`, is the Canopy client.

So the undo is: the client goes back to `bestool-tamanu`, and the two host checks get their reading some other way.

## Undoing the move

- Move `crates/systemd/src/lib.rs` back to `crates/tamanu/src/systemd.rs`, keeping the changes made since the split. Its Linux-only dependencies go back under `bestool-tamanu`'s target table.
- Point every caller back at `bestool_tamanu::systemd`: the alertd daemon (`runtime/systemd.rs`, `runtime/pg.rs`, `checks/fhir_jobs.rs`), `bestool-tamanu` itself, and `bestool`'s `tamanu` actions. `bestool`'s `tamanu-lifecycle` feature drops `dep:bestool-systemd`.
- Remove `crates/systemd` from the workspace and from the lockfile.
- `bestool_tamanu::systemd` is still public in the published `bestool-tamanu` 0.21.0. If the undo lands before the next release, `bestool-tamanu` never publishes the removal, and no breaking change goes out for it.

## Options for the two host-check reads

1. **Ask `systemctl is-enabled <unit>`.** The host checks already shell out for their readings (`df`, `timedatectl`, `btrfs`), and `tailscale_config` already uses `sc qc` on Windows. stdout carries the same state names `unit_file_state` returns. A missing `systemctl` or an unparseable answer follows the existing broken rule. With this option the non-daemon build pulls in no D-Bus client at all.
2. **A small private zbus reader in alertd's host module.** This keeps the D-Bus path, but duplicates the connection and bounded-read code from the client, and alertd's non-daemon build keeps `zbus_systemd`.

## Side finding

- The release build warned that two `bail!` calls in the client, used in expression position, rely on a trailing-semicolon behaviour rustc is phasing out. The same warning comes from miette's `bail!` at about 60 sites across the workspace, so it is recorded as needing a card of its own rather than fixed here.

## Decision

The host checks read the unit file state with `systemctl is-enabled` (option 1). Option 2 is rejected below.

## Reading `systemctl is-enabled`

- One shared helper in the host module, Linux only, gives the unit file state of one unit: `Some(state)`, `None` when the unit has no unit file, or an error when the answer can't be determined. `munin` and `tailscale_config` both use it. It takes the place of `unit_file_exists` and `unit_file_state` for them.
- The first line of stdout is the state, whatever the exit status: the command exits non-zero for `disabled`, `masked` and `not-found` but still prints the state. `not-found` means `None`.
- Empty stdout means the state can't be determined: older systemd prints only an error on stderr for a missing unit, and systemd that isn't running prints nothing useful. The same goes for `systemctl` failing to start. The stderr text goes into the reason. For `tailscale_config` that is broken, as with systemd failing to answer today. `munin` keeps its fallback: the binary on `PATH` still settles it.
- The read runs through the host module's shared command runner (`host::output`, from X4), so it is bounded and stopped like every other command a host check runs. This keeps the protection 4ac86c1a gave the D-Bus reads, so a hung manager can't stall a sweep.
- The helper is tested on its parsing (state line, `not-found`, empty output), separately from running the command.

## Build steps

- [x] `systemctl is-enabled` helper in alertd's host module, with parsing tests; `munin` and `tailscale_config` use it
- [x] Move the client back to `bestool_tamanu::systemd`, repoint every caller, remove `crates/systemd`
- [x] clippy, fmt, alertd tests with and without `daemon`, Windows GNU check of the libraries

## Explicitly rejected

- Keeping `bestool-systemd` and publishing it for the first time by hand.
- A private zbus reader in alertd's host module: it duplicates the client's connection and timeout code, and it keeps `zbus_systemd` in the non-daemon build.
- Moving the client into `bestool-alertd`: `bestool-tamanu` would have to depend on it, which is a cycle.
