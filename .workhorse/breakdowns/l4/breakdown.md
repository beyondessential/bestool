---
base: default
---

# Barman-style live postgres backups

Continuous WAL archiving, point-in-time restore, exports and standbys, as designed in this card's plan, in dependency order. Entries are created here and moved to their workspace:

- bestool: the WAL archive crate, continuous WAL archiving, point-in-time restore
- Canopy: archive destinations and credentials, archive health and cadence, WAL retention, export requests
- PGRO: point-in-time restores, exports to a dump, continuous standbys

## Barman-layout WAL archive crate

A library crate in the bestool repository that reads and writes barman's WAL layout in S3: segment and timeline history keys under a destination and server name, gzip, put and get, and listing what an archive holds. Requests are signed with the SigV4 signer bestool already carries for the kopia proxy, so no AWS SDK is added.

It is handed a destination and credentials and knows nothing of Canopy, so both bestool and pgro depend on it. Fixture tests against output from real barman-cloud guard the format. Reading CNPG base backups is left to bestool card M4.

## Issue WAL archive destinations and credentials

Canopy hands each machine the destination of its postgres WAL archive and the credentials to write it, and owns the archive's layout: `barman/<machine id>/` in the group's backup bucket, under which the device writes barman's layout with the cluster's postgres system identifier as the server name.

- Canopy enables WAL archiving per machine and tells the device through its status response, as it does for enabled backup types
- The destination is handed down beside the kopia repository target
- WAL credentials allow put and get under the machine's own destination only, with no delete
- The kopia `backup` credentials gain an explicit deny on `barman/`, so no credential a machine holds can write into another machine's archive
- Restore access names an archive, which may be another machine's, such as for a replacement device, and grants read on that archive alone
- The device's heartbeat gains its effective archiving state (disabled, waiting on a postgres restart, or archiving), its cluster's system identifier, timeline, written WAL position and last archived segment, which Canopy records and shows

The design is in the plan on bestool card L4. The bestool archiving and restore cards depend on this one.

## Continuous WAL archiving for postgresql backups

Hosts running the `postgresql` method archive every WAL segment to the destination Canopy hands down, under the cluster's postgres system identifier, once Canopy enables archiving for the machine.

- bestool sets `archive_mode` once and flags a pending postgres restart rather than restarting it; enabling and disabling archiving after that is a reload, with `archive_command` succeeding without uploading while disabled
- `archive_timeout` comes from the backup definition, with a five-minute default
- `archive_command` hands each segment to the alertd daemon over its loopback HTTP API, and uploads it directly with its own credentials when the daemon is unreachable; a segment counts as archived only once it is offsite
- The heartbeat reports the effective archiving state (disabled, waiting on a postgres restart, or archiving), the system identifier, timeline, how far postgres has written WAL and the last segment archived
- alertd alerts on archive failures from `pg_stat_archiver`
- Linux and Windows alike: on Windows the commands are quoted for `cmd.exe`, the postgres service account is given what it needs to run them, and the VSS end-to-end CI job covers archiving

It depends on the WAL archive crate, and on Canopy issuing archive destinations and credentials.

## Track WAL archive health and drive base backup cadence

Canopy shows each machine's WAL archive and uses it to drive base backups.

- The archive's state: how stale its newest segment is, the window it can recover to, and any gaps
- A machine that reports it is archiving defaults to weekly base backups, through the existing per-type interval; Canopy acts on the reported state, not on what it asked for, so a machine waiting on a postgres restart keeps its existing cadence
- When written WAL stays ahead of the archive for more than 12 hours, Canopy asks for a base backup at once and then daily until archiving resumes
- When archiving resumes after a stall, and when the heartbeat shows a new timeline, Canopy asks for a base backup straight away to start a recoverable chain again
- A machine that stops heartbeating stays with the existing staleness alerts

The design is in the plan on bestool card L4. It depends on the heartbeat fields from the archive destinations and credentials card.

## Point-in-time restore from the WAL archive

`bestool canopy restore` for the `postgresql` method restores to a chosen time: it picks the newest base backup frozen before that time, restores it, and replays WAL from the archive Canopy names, which may be another machine's, through a `restore_command` that fetches with bestool.

- A time earlier than any base backup can reach is refused up front, and postgres's own refusal is turned into a message naming the snapshot's time
- A restore onto the same host as a running original, such as a restore test, has archiving switched off
- Covers in-place VSS restores on Windows as well as the Linux backends

It depends on the WAL archive crate, and on Canopy issuing restore access to the archive.

## Retain and prune the WAL archive

Canopy maintenance keeps each WAL archive to what the recovery window needs. Devices can't delete, so this is Canopy's alone.

- Prunes WAL older than the recovery window, keeping everything the oldest base backup still inside the window needs
- Extends the Object Lock on WAL still needed, since kopia's retention extension only covers kopia's own prefixes and WAL objects otherwise keep only the bucket's default lock from upload

The design is in the plan on bestool card L4.

## Point-in-time restores from the WAL archive in pgro

pgro restores a host's kopia base backup and then replays WAL from its barman-layout archive to a chosen time, or to the end of the archive, using the WAL archive crate from bestool to fetch segments. This is the step exports to a past time and continuous standbys build on.

It depends on the WAL archive crate, and on Canopy granting pgro read access to the archive it restores from.

## Request exports of a backup as a dump

Canopy lets an operator ask for a backup to be exported as a dump, optionally to a point in time, and hands the result back. pgro carries the request out.

Open questions to settle on this card: where the dump is written and pgro's write access to it, an expiring download link with every request and download audited, encryption beyond S3's own, whether role password hashes are kept, packaging, and who may request an export and under which gate.

The design is in the plan on bestool card L4.

## Export a backup as a dump

pgro picks up an export request from Canopy, restores the backup into a PVC as it does for a physical restore, replaying WAL to the requested time when there is one, then runs a throwaway postgres from the official `postgres:<major>` image with archiving and replication settings stripped. It dumps the globals as SQL plus a custom-format dump of every database, uploads the result and tears everything down.

It depends on the export request card in Canopy and, for exports to a time, on point-in-time restores in pgro.

## Continuous standby restores

pgro keeps a restore current for chosen machines: it restores the latest base backup into a PVC and runs postgres as a hot standby that follows the WAL archive through `restore_command`.

- Restoring the machine becomes `pg_promote()` on the standby
- The standby verifies the archive continuously, and Canopy alerts when it falls behind
- An export as of now dumps from the standby with replay paused
- It's rebuilt from the next base backup after an archive gap, a major upgrade or a restore of the source to an earlier point, and follows promotions as long as timeline history files are archived

It depends on point-in-time restores in pgro, and on Canopy giving standbys a standing read grant and a way to choose which machines get one, which may become a Canopy card of its own.
