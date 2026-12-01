# Continuous WAL archiving for postgresql backups

Specs: WARC (`.workhorse/specs/canopy/wal-archiving.md`), with the `archive_timeout` field and the replay-start tags in BAK.
Device API is Canopy card M7's (`crates/public-server/openapi.json` on Canopy's `workhorse/m7`): `wal_archives` on the status push, `wal_archive` on the response, `GET /wal-archive-target`, `POST /wal-archive-credentials`.

## Decisions

- `archive_mode` is turned on as soon as alertd finds a cluster able to archive, with a non-uploading `archive_command`, so Canopy naming the cluster later is a reload. A cluster whose `archive_mode` is still pending restart reports `ready` until named, then `waiting-restart`.
- Settings go in `postgresql.auto.conf`; an archiving setting found anywhere else makes the cluster not ready rather than being overridden.
- While postgres is down, state comes from the data directory and config files, never `not-ready`, so an outage doesn't turn archiving off.
- When archiving keeps failing, the database wins over the archive: past a free-space floor on the WAL volume, `archive_command` succeeds without uploading and alertd alerts. The check lives in the command itself, since the daemon being down is one of the cases it covers.

## Explicitly rejected

- A direct-upload fallback in `archive_command` when the daemon is unreachable. The command fails and postgres keeps the WAL until the daemon is back, under the free-space floor above. This also removes the need to give the postgres service account access to Canopy credentials on either platform.

## Open questions

- Free-space floor for the WAL volume.
- Caller and path checks on the daemon's archive endpoint.
- Grading of the archive alert.
- Two `postgresql` definitions capturing one cluster.
