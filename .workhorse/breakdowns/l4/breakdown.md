---
base: default
---

# Barman-style live postgres backups

Continuous WAL archiving, point-in-time restore, exports and replicas, as designed in this card's plan, in dependency order. Entries are created here and moved to their workspace: the Canopy entries to Canopy, the pgro entry to PGRO, the rest stay in bestool. The Canopy and pgro cards each break themselves down.

## Barman-layout WAL archive crate · S4

A library crate in the bestool repository that reads and writes barman's WAL layout in S3: segment and timeline history keys under a destination and server name, gzip, put and get, and listing what an archive holds. Requests are signed with the SigV4 signer bestool already carries for the kopia proxy, so no AWS SDK is added.

It is handed a destination and credentials and knows nothing of Canopy, so both bestool and pgro depend on it. Fixture tests against output from real barman-cloud guard the format. Reading CNPG base backups is left to bestool card M4.

## Canopy support for continuous postgres WAL archives · T4

Canopy's side of continuous WAL archiving for machines backed up with bestool's `postgresql` method: hosts archive every WAL segment beside their kopia base backups, in barman's layout, so a backup can be restored to any point in time. The design is in the plan on bestool card L4.

What bestool proposes that Canopy take on:

- **Enabling and state.** Canopy names the clusters to archive, by system identifier, through the status response, as it does for backup types. alertd's status push reports each cluster's effective state (not ready, ready, waiting on a postgres restart, or archiving) with its timeline, written WAL position, the segment being written and the last archived segment, and Canopy acts on the reported state, not on what it asked for.
- **Destinations and credentials.** Canopy owns the layout and hands each machine its destination, `barman/<machine id>/` in the group's backup bucket, beside the kopia repository target; the device writes barman's layout beneath it with the system identifier as the server name. WAL credentials allow put, get and list under the machine's own destination only, with no delete; the kopia `backup` credentials gain an explicit deny on `barman/`; restore access names an archive, which may be another machine's, and grants get and list on that alone. List is needed to read an archive at all, since without it a get for a key that isn't there comes back as a denial rather than a not-found.
- **Health and cadence.** Show each archive's staleness, recoverable window and gaps. A machine that reports archiving defaults to weekly base backups through the existing per-type interval. When written WAL stays ahead of the archive for more than 12 hours, ask for a base backup at once and then daily until it resumes; on resuming, and on a new timeline, ask for one straight away.
- **Retention.** WAL retention follows base backup retention, keeping every segment from the oldest retained base backup of the archive's life, and devices cannot delete, so Canopy prunes. Object Lock is left as the bucket sets it, since Canopy sets kopia's repository retention mode to none and nothing extends a lock on a base backup blob either.
- **Export requests.** Let an operator ask for a backup to be exported as a dump, optionally to a point in time, for pgro to carry out, and hand the result back. Still open: where the dump is written and pgro's write access to it, an audited expiring download link, encryption beyond S3's own, whether role password hashes are kept, packaging, and who may request an export under which gate.
- **Replica grants.** A standing read grant for pgro's continuous replicas, and a way to choose which machines get one.

The bestool archiving and restore cards depend on the enabling, state, destinations and credentials parts.

## Encrypt WAL archive objects

The WAL archive crate encrypts what it writes and decrypts what it reads, as the plan's encryption decision sets out. It follows S4, which merged without encryption.

- Writing compresses, then encrypts in the age format to an X25519 recipient the caller passes in, and stores the object as `<name>.<compression>.age` with the recipient's key id in its metadata; the writer requires a recipient, so nothing is written in the clear
- Reading takes a set of identities by key id and decrypts `.age` objects with the one the object names, and reads barman-cloud's and CNPG's unencrypted objects as before
- The uncompressed checksum in metadata becomes an HMAC-SHA256 under a checksum key the caller passes in; the repeat-or-conflict check compares that, and treats an `.age` object without it as a conflict rather than downloading it, since the archiving side can't decrypt
- Listing, gap finding and reachability recognise the `.age` suffix
- Interop and end-to-end tests cover encrypted round trips, a wrong or missing identity, a truncated object, and mixed archives of encrypted and unencrypted objects

## Canopy keys for encrypted WAL archives · D5

Canopy's side of WAL archive encryption, following M7, which merged without it. The design is in the plan on bestool card L4.

- Generate one X25519 identity and one checksum key per group, kept as secrets the way the kopia repository password is
- `GET /wal-archive-target` for a machine's own archive returns the current recipient with its key id and the checksum key, and never an identity
- The same endpoint for a restore, under the restore window, returns the checksum key and every identity the archive still needs, by key id
- Rotation issues a new identity without re-encrypting; an old identity retires once pruning leaves no retained object naming it
- Canopy's own reading of archives, for inspection and corruption checks, passes the identities to the shared library
- The public API stays semver-compatible, with the client regenerated

## Continuous WAL archiving for postgresql backups · V4

Hosts running the `postgresql` method archive every WAL segment to the destination Canopy hands down, under the cluster's postgres system identifier, once Canopy names the cluster to archive. The device API it meets is in the plan, as Canopy card M7 built it.

- bestool sets `archive_mode` once and flags a pending postgres restart rather than restarting it; enabling and disabling archiving after that is a reload, with `archive_command` succeeding without uploading while disabled
- `archive_timeout` comes from the backup definition, with a five-minute default
- The daemon encrypts every segment to the recipient Canopy hands down with the destination, and archives nothing until it has one
- `archive_command` hands each segment to the alertd daemon over its loopback HTTP API, with no fallback: an unreachable daemon fails the command, and below a free-space floor on the WAL volume the command succeeds without uploading and alertd alerts; a segment counts as archived only once it is offsite
- Each base backup carries the kopia snapshot tags `pg-system-identifier`, `pg-timeline`, `pg-wal-start` and `pg-wal-segment-size`, which is what a restore and Canopy start from when they ask the archive how far it replays unbroken; Canopy shows nothing as recoverable until they are written
- alertd's status push reports every cluster in `wal_archives`, with its effective state (`not-ready` with a reason, `ready`, `waiting-restart` or `archiving`), base backup type, major version, segment size, and while waiting or archiving its timeline, written WAL position, the segment being written and the last segment archived
- alertd alerts on archive failures from `pg_stat_archiver`
- Linux and Windows alike: on Windows the commands are quoted for `cmd.exe`, the postgres service account is given what it needs to run them, and the VSS end-to-end CI job covers archiving

It depends on the WAL archive crate and its encryption, and on Canopy's enabling, destinations, credentials and encryption keys.

## Point-in-time restore from the WAL archive

`bestool canopy restore` for the `postgresql` method restores to a chosen time: it picks the newest base backup frozen before that time, restores it, and replays WAL from the archive Canopy names, which may be another machine's, through a `restore_command` that fetches with bestool.

- A time earlier than any base backup can reach is refused up front, and postgres's own refusal is turned into a message naming the snapshot's time
- A restored cluster that will archive is promoted onto a new timeline, so its WAL cannot take the keys of the original's later segments: recovery always runs with `recovery.signal`, and with `recovery_target = 'immediate'` where there is no WAL to replay
- A restore onto the same host as a running original, such as a restore test, has archiving switched off
- Covers in-place VSS restores on Windows as well as the Linux backends

It depends on the WAL archive crate and its encryption, and on Canopy issuing restore access and the archive's identities.

## pgro support for continuous postgres WAL archives

pgro's side of continuous WAL archiving for machines backed up with bestool's `postgresql` method, whose kopia base backups now come with a barman-layout WAL archive. The design is in the plan on bestool card L4.

What bestool proposes that pgro take on:

- **Point-in-time restores.** Restore a kopia base backup and replay WAL from the archive to a chosen time or to its end, fetching and decrypting segments with the WAL archive crate from bestool, with the identities Canopy hands a restore. The parts below build on this.
- **Exports to a dump.** Pick up an export request from Canopy, restore into a PVC as for a physical restore, replaying to the requested time when there is one, run a throwaway postgres from the official `postgres:<major>` image with archiving and replication settings stripped, dump the globals as SQL plus a custom-format dump of every database, upload, and tear down. (This can be broken out.)
- **Continuous replicas.** For chosen machines, restore the latest base backup and run postgres as a hot replica that follows the archive. The replica verifies the archive continuously with Canopy alerting when it falls behind, and an export as of now dumps from it with replay paused. It's rebuilt from the next base backup after an archive gap, a major upgrade or a restore of the source to an earlier point, and follows promotions as long as timeline history files are archived. Unclear yet how that works with dbt workloads etc for analytics.

It depends on the WAL archive crate, and on Canopy's restore access, export requests and replica grants.