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

## Encrypt WAL archive objects · F5

The WAL archive crate encrypts what it writes and decrypts what it reads, to the per-base-backup keys Canopy card W7 mints, as the plan's encryption decision sets out. It follows S4, which merged without encryption. W7's reading of archives is gated on a published release carrying this, so it ships first.

- Writing compresses, then encrypts in the age format to one or more X25519 recipients the caller passes in, and stores the object as `<name>.<compression>.age`; the writer requires a recipient, so nothing is written in the clear
- Each object carries, per recipient, the HMAC-SHA-256 of its uncompressed content as metadata `checksum-<key id>`, the key id and checksum key derived from the recipient's public key exactly as Canopy's BAK spec pins them (SHA-256 prefix; HKDF-SHA-256, no salt, info `canopy-wal-checksum-v1`)
- The repeat-or-conflict check compares the checksum under a key id of a recipient the writer holds, and treats an existing object with none as a conflict rather than downloading it, since the writer can't decrypt
- Reading takes one or more identities, decrypts `.age` objects with whichever opens them, and verifies the checksum under that identity's key id, treating a missing or wrong one as unreadable; barman-cloud's and CNPG's unencrypted objects read as before
- Listing, gap finding and reachability recognise the `.age` suffix
- Interop and end-to-end tests cover round trips to one and two recipients, test vectors for the key id and checksum key that Canopy's tests can share, a wrong or missing identity, a missing or wrong checksum, a truncated object, and mixed archives of encrypted and unencrypted objects

## Canopy keys for encrypted WAL archives · D5

Canopy's side of WAL archive encryption, following M7, which merged without it. Moved to Canopy as card W7, whose specs settle the contract the plan on bestool card L4 records.

- Mint one X25519 identity per base backup run, kept in the secret store, when the run's backup credentials request names `system_identifier`, and return its recipient in `Recipient`
- Return a restore the identity of the base backup its `archive.snapshot_id` names, in `Identity`, and no other
- Delete keys as retention lets their base archives go, and with the archive or the group's backups; escrow them with the passphrase
- Read archives for inspection and corruption checks with every key held, through the shared library once the encryption card's release is out
- The public API stays semver-compatible, with the client regenerated

## Continuous WAL archiving for postgresql backups · V4

Hosts running the `postgresql` method archive every WAL segment to the destination Canopy hands down, under the cluster's postgres system identifier, once Canopy names the cluster to archive. The device API it meets is in the plan, as Canopy card M7 built it.

- bestool sets `archive_mode` once and flags a pending postgres restart rather than restarting it; enabling and disabling archiving after that is a reload, with `archive_command` succeeding without uploading while disabled
- `archive_timeout` comes from the backup definition, with a five-minute default
- Each base backup run names the cluster's `system_identifier` on its credentials request and hands the returned recipient to the daemon before it reads `pg-wal-start`; the daemon encrypts to it and the previous base's recipient until the run's outcome is reported, then to the last successful base's alone, keeping recipients on disk across restarts
- With no recipient for a cluster, the daemon drops its segments and history files and reports them archived, as Canopy's BAK spec requires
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
- The restore credentials request names the base backup's snapshot as `archive.snapshot_id` to get that base's identity; `restore_command` reports segments before `pg-wal-start`'s and history files up to `pg-timeline` absent, since the snapshot holds them encrypted to an earlier key, and aborts recovery on an object it fetches that won't decrypt or verify
- A restore onto the same host as a running original, such as a restore test, has archiving switched off
- Covers in-place VSS restores on Windows as well as the Linux backends

It depends on the WAL archive crate and its encryption, and on Canopy issuing restore access and each base backup's identity.

## pgro support for continuous postgres WAL archives

pgro's side of continuous WAL archiving for machines backed up with bestool's `postgresql` method, whose kopia base backups now come with a barman-layout WAL archive. The design is in the plan on bestool card L4.

What bestool proposes that pgro take on:

- **Point-in-time restores.** Restore a kopia base backup and replay WAL from the archive to a chosen time or to its end, fetching and decrypting segments with the WAL archive crate from bestool, with the identity Canopy hands a restore for the base backup it names. A replica following the archive past its base asks for each later base's identity in turn. The parts below build on this.
- **Exports to a dump.** Pick up an export request from Canopy, restore into a PVC as for a physical restore, replaying to the requested time when there is one, run a throwaway postgres from the official `postgres:<major>` image with archiving and replication settings stripped, dump the globals as SQL plus a custom-format dump of every database, upload, and tear down. (This can be broken out.)
- **Continuous replicas.** For chosen machines, restore the latest base backup and run postgres as a hot replica that follows the archive. The replica verifies the archive continuously with Canopy alerting when it falls behind, and an export as of now dumps from it with replay paused. It's rebuilt from the next base backup after an archive gap, a major upgrade or a restore of the source to an earlier point, and follows promotions as long as timeline history files are archived. Unclear yet how that works with dbt workloads etc for analytics.

It depends on the WAL archive crate, and on Canopy's restore access, export requests and replica grants.