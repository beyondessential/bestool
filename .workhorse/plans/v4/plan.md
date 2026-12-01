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

## Explicitly rejected

- A direct-upload fallback in `archive_command` when the daemon is unreachable. The command fails and postgres keeps the WAL until the daemon is back, under the free-space floor above. This also removes the need to give the postgres service account access to Canopy credentials on either platform.
- Guarding `archive_command` against the bestool binary having been removed by hand: Tamanu doesn't start without bestool, so that's a hard outage noticed long before WAL matters.
