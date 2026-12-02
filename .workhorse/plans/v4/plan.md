# Continuous WAL archiving for postgresql backups

Specs: WARC (`.workhorse/specs/canopy/wal-archiving.md`), with the `archive_timeout` field and the replay-start tags in BAK.
Device API is Canopy card M7's (`crates/public-server/openapi.json` on Canopy's `workhorse/m7`): `wal_archives` on the status push, `wal_archive` on the response, `GET /wal-archive-target`, `POST /wal-archive-credentials`.

## Decisions

- `archive_mode` is turned on as soon as alertd finds a cluster able to archive, with a non-uploading `archive_command`, so Canopy naming the cluster later is a reload. A cluster whose `archive_mode` is still pending restart reports `ready` until named, then `waiting-restart`.
- Settings go in `postgresql.auto.conf`; an archiving setting found anywhere else makes the cluster not ready rather than being overridden.
- While postgres is down, state comes from the data directory and config files, never `not-ready`, so an outage doesn't turn archiving off.
- When archiving keeps failing, the database wins over the archive: once the handoff fails with the WAL volume under 20% free (`disk_free`'s warning line), `archive_command` succeeds without uploading and alertd alerts. The check lives in the command itself, since the daemon being down is one of the cases it covers.
- The daemon's archive endpoint accepts only a file in a named cluster's `pg_wal` with an `archive_status/<name>.ready` marker; no caller identity check, so Linux and Windows behave alike.
- Archive alerting is a `wal_archive` check on the Postgres application. Every cluster a `postgresql` definition names becomes a Postgres application (keyed by port, merged with the discovered one on a matching port), and all the server checks run on it, not just `wal_archive`. This touches the sweep's subject discovery in `crates/alertd/src/sweep.rs`.
- "Failing for ten minutes" needs the time archiving started failing, which `pg_stat_archiver` doesn't give; alertd tracks it across sweeps. Segments given up at the floor need recording by the command so the check can see them even when the daemon was down.
- A cluster captured by two definitions is `not-ready`, naming both types.
- alertd neither checks nor grants the postgres service account's permission to run the command; an account that can't run it makes archiving fail, which `wal_archive` grades critical.
- `archive_command` runs bestool rather than curl: the 20% floor and the record of a given-up segment have to run in the command while the daemon is down, and writing them once in Rust beats per-shell `/bin/sh` and `cmd.exe` variants.
- The disabled `archive_command` is the shell's own no-op. alertd records the clusters it prepared and switches one whose definition is removed back to it.
- A handoff fails after two minutes without upload progress; the daemon streams progress to the command.
- alertd reaches a defined cluster through the definition's `connection_url` when it sets one. Otherwise, on Linux, it connects as the postgres OS user over peer auth, in-process (see the notes); on Windows there is no other way in. The server checks on a defined cluster use the deployment's URL when it is on the same port, else that connection. With none, `db_connect` reports broken ("no connection configured") and the other server checks are left off.
- A cluster whose settings postgres refuses to change (for example a role without `ALTER SYSTEM`) is `not-ready`, with the refusal as the reason (WARC). One alertd cannot reach keeps its state from the data directory.

## Explicitly rejected

- A direct-upload fallback in `archive_command` when the daemon is unreachable. The command fails and postgres keeps the WAL until the daemon is back, under the free-space floor above. This also removes the need to give the postgres service account access to Canopy credentials on either platform.
- Guarding `archive_command` against the bestool binary having been removed by hand: Tamanu doesn't start without bestool, so that's a hard outage noticed long before WAL matters.

## Implementation notes

- Canopy M7 has merged, but the latest published `bes-canopy-api` (3.0.1) predates it, and bestool is still on 2.0.0. Bumping to the release with M7's types also brings in 3.0's removal of the public `GET /applications`, which bestool doesn't call. Until that release is out, build against a `[patch.crates-io]` path to Canopy's `crates/canopy-api`, and never commit the patch.
- The binary owns the backup definitions and Canopy, and the `alertd` crate owns checks and the sweep. So the daemon (in the binary) writes WAL archiving state to disk, and the `wal_archive` check reads it, the way `held_captures` reads hold records. The given-up record works the same way, which lets the check see it even when the daemon was down.
- The postgres account writes the given-up record into the cluster's data directory, the one place it can always write. It is excluded from snapshots (`ignore_globs`) so a restored cluster doesn't inherit a stale give-up.
- The handoff reuses the daemon's task-endpoint machinery: a guarded POST returning `JsonLines`, as backup runs already stream. Progress events carry the bytes read across the library's two passes over the file (checksum, then upload), so the command's no-progress timer sees real movement and not a heartbeat.
- The replay-start tags are best-effort, like the pre-snapshot `CHECKPOINT`. A run that can't read them still succeeds, without the tags and with a warning, because BAK already defines an untagged snapshot as one that restores only as itself.
- On a running cluster, `pg_settings` gives each archiving setting's source file and pending restart. When postgres is down, the same facts come from parsing `postgresql.conf` with its `include`, `include_dir` and `include_if_exists` directives (winnow, per AGENTS.md), plus `postgresql.auto.conf`, `standby.signal`/`recovery.signal`, and `pg_controldata` for the identifier, timeline, segment size and latest checkpoint.

- Peer auth works in-process, without `psql` or `sudo`. The kernel records a Unix socket's peer credentials (`SO_PEERCRED`) from the connecting thread's effective uid at `connect(2)`. Credentials are per thread in the kernel, and only glibc's `setresuid` wrapper spreads a change across the process, so the raw syscall changes one thread alone. So a short-lived `std::thread` sets its own effective uid to postgres with `rustix::thread::set_thread_res_uid` (real and saved uid stay 0), connects to the cluster's socket, then exits; the process and every tokio worker stay root. The connected stream goes to `tokio_postgres::Config::connect_raw`. Verified in a user namespace: the server saw the thread's uid, and the thread got 0 back. Under the alertd unit, `CAP_SETUID` is in the bounding set and `@system-service` allows `setresuid`, as kopia's `setpriv` drop already depends on.

## Checklist

### Canopy API

- [ ] `cargo add bes-canopy-api@<x.y.z>` in `crates/canopy` for the release with M7's types; fix whatever 3.0 broke at call sites
- [ ] `crates/bestool/src/canopy_contract.rs`: the status request with `wal_archives` validates, the response's `wal_archive` decodes, and `GET /wal-archive-target` and `POST /wal-archive-credentials` exist

### WAL library

- [ ] `crates/kopia/src/barman/archive.rs`: `archive` takes a progress sink reporting bytes read in the checksum and upload passes; tests that progress advances and that a stalled body reports none

### Backup definition and base backup tags (BAK)

- [ ] `PostgresqlConfig.archive_timeout` (`method.rs`): a duration string such as `"5m"`, where one that doesn't parse is a load error; `config.rs` parse and reject tests
- [ ] Read the replay start before the freeze in `postgresql.rs`, after the `CHECKPOINT`: system identifier, timeline, written position and segment size from the running server; from `pg_controldata`'s latest checkpoint when the cluster is stopped
- [ ] Streamed base backups: take the start position and timeline from the staged copy's `backup_label`
- [ ] `metadata_tags` writes `pg-system-identifier`, `pg-timeline`, `pg-wal-start` and `pg-wal-segment-size`, and leaves all four out with a warning when any can't be read; tests for each strategy's source
- [ ] Add the given-up record's path to `ignore_globs`

### Cluster facts

- [ ] New `crates/bestool/src/alertd/wal_archive.rs` module tree, with `// spec: WARC` traceability
- [ ] `cluster`: resolve each `postgresql` definition with `resolve::resolve`. A definition whose data directory can't be found or read contributes nothing
- [ ] `cluster`: running reads of `wal_level`, `pg_is_in_recovery()`, archiving settings with their `sourcefile` and `pending_restart`, `archive_library`, the current timeline, `pg_current_wal_lsn()`, `pg_walfile_name()`, and `pg_stat_archiver`
- [ ] `cluster`: stopped reads, through a winnow parser for `postgresql.conf` includes and `postgresql.auto.conf`, the recovery signal files, and `pg_controldata`; parser tests on include chains and quoting
- [ ] `cluster`: the not-prepared rules (minimal `wal_level`, standby, archiving settings set outside `postgresql.auto.conf`, any `archive_library`, settings refused, captured by two definitions, which names the types and reports the first sorted), each with its reason; table tests

### Connecting to a defined cluster

- [ ] `crates/postgres/src/pool/manager.rs`: a peer variant of `PgConnectionManager` (Linux) that opens the socket on a short-lived thread as the named OS user (`rustix::thread::set_thread_res_uid`, resolved like `certificates/peer.rs` resolves users), and hands the stream to `connect_raw`. A test runs it as the current user without changing uid, plus an ignored root-only test that connects as `postgres`
- [ ] A per-cluster connection: the definition's `connection_url`, else the peer variant on Linux, else none

### Settings control

- [ ] `settings`: apply `archive_mode`, `archive_command` and `archive_timeout` with `ALTER SYSTEM`, then `pg_reload_conf()`, over the cluster's connection; a refusal makes the cluster `not-ready` with postgres's message
- [ ] `settings`: the disabled command is the shell's own no-op (`true` under `/bin/sh`, `exit /b 0` under `cmd.exe`). The enabled command is the daemon's own executable (`std::env::current_exe`) plus `alertd wal-archive` and `%p`, each quoted for the platform's shell. Quoting tests with spaces, quotes and `%`
- [ ] `settings`: `archive_timeout` from the definition, or `5min`, and postgres's default (0) while disabled; a changed definition is applied with a reload
- [ ] `state`: a persisted record of the clusters alertd has prepared (system identifier, data directory, port) under `/var/lib/bestool` (`StateDirectory`) or `%ProgramData%\bestool`, plus the effective named/not-named state the check reads
- [ ] `reconcile`: on start, every sweep tick and every reload, prepare each preparable cluster that's running, and switch any recorded cluster whose definition is gone back to the no-op before dropping it from the record
- [ ] `reconcile`: after each status response (`doctor.rs`, beside `backup_dispatch`), enable the clusters in `wal_archive` and disable those left out; a failed or unanswered push changes nothing

### Destination and credentials

- [ ] `provider.rs`: a `CanopyCredentialProvider` constructor for `wal_archive_credentials { type }`, using the cluster's base backup type
- [ ] `archiver`: per named cluster, an in-memory barman `Client` with the system identifier as server name. `wal_archive_target` is fetched on each credential refresh, and the client is rebuilt when the target changes; nothing is written to disk

### Handoff

- [ ] `handoff` endpoint `/tasks/wal-archive/archive` (guarded POST, `{ path }`). It accepts only a file whose canonical path is in a defined cluster's `pg_wal`, whose name parses as a `WalFile`, and which has an `archive_status/<name>.ready` marker; anything else is refused
- [ ] `handoff`: stream `JsonLines` progress events while bytes advance, then one outcome (`archived`, `already-archived`, `conflict` with both checksums, or `failed` with the error), so a second request for a path already in flight joins it
- [ ] `bestool alertd wal-archive <path>` (`actions/alertd.rs`): post to the daemon's loopback addresses, read the stream, fail after two minutes with no progress, and exit 0 only on `archived` or `already-archived`; log to stderr for the postgres log
- [ ] `wal-archive`: on any failure, check free space on the volume holding `<path>` (`space::available` with the volume total). Under 20% free, append `{segment, at}` to the given-up record in the data directory and exit 0
- [ ] `wal-archive` needs neither root nor Canopy credentials; check it builds under the `canopy-backup` feature on Linux and `x86_64-pc-windows-gnu`

### Reporting

- [ ] `report`: one `WalArchiveReport` per cluster a definition names, with state from the WARC table, including a stopped cluster set to archive reporting `archiving` while named
- [ ] `report`: timeline, `written_lsn`, `writing_segment`, `last_archived_segment` and `last_archived_at` while waiting or archiving, leaving out positions only a running server gives
- [ ] `doctor.rs`: set `wal_archives` on the sweep payload before posting status

### Postgres applications and the check (SUBJ, WARC)

- [ ] `crates/alertd/src/sweep.rs`: `SweepTargets` carries every defined cluster's port and connection besides the deployment's, merging on a matching port, with a `PgCx` and pool per Postgres application (the deployment's URL on a shared port, else the cluster's connection)
- [ ] The server checks (`db_connect`, `db_version`, `pg_tuning`, `pg_checksums`) run for every Postgres application; with no connection, `db_connect` reports broken ("no connection configured") and the others are absent
- [ ] New `crates/alertd/src/checks/wal_archive.rs`: pass while not named. Critical when every attempt has failed for over ten minutes, with the failing-since time kept in the sweep store across sweeps, or when a segment was given up after the last archived one. Broken with the reason when the archiver can't be read, unless a segment was given up. Detail carries the failure count, the last archived and last failed segments with times, and the reported state. Grading tests
- [ ] Register `wal_archive` in the Postgres application's catalogue, and check whether Canopy's check catalogue needs the name (file on #canopy/M7 if so)

### End to end

- [ ] Linux: an ignored integration test with a CI job against the RustFS store the `barman-interop` job already runs. Prepare a cluster, restart it, name it, `pg_switch_wal()`, and see the segment in the archive; stop the daemon and see the command fail; fill past the floor and see the give-up recorded and `wal_archive` go critical
- [ ] Windows: add archiving to the `vss-wmi` job, the same round trip against an S3 store on the runner, run as the postgres service account so the quoting and the account's access to `bestool.exe` are exercised
