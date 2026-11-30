---
base: default
---

# Barman-style live postgres backups: bestool cards

The bestool side of continuous WAL archiving and point-in-time restore, as designed in this card's plan. The Canopy and pgro sides are cards in their own workspaces.

## Barman-layout WAL archive crate

A library crate in this repository that reads and writes barman's WAL layout in S3: segment and timeline history keys under a destination and server name, gzip, put and get, and listing what an archive holds. Requests are signed with the SigV4 signer bestool already carries for the kopia proxy, so no AWS SDK is added.

It is handed a destination and credentials and knows nothing of Canopy, so both bestool and pgro depend on it. Fixture tests against output from real barman-cloud guard the format. Reading CNPG base backups is left to card M4.

## Continuous WAL archiving for postgresql backups

Hosts running the `postgresql` method archive every WAL segment to the destination Canopy hands down, under the cluster's postgres system identifier.

- bestool configures postgres's archiving, including `archive_timeout` from the backup definition with a five-minute default
- `archive_command` hands each segment to the alertd daemon over its loopback HTTP API, and uploads it directly with its own credentials when the daemon is unreachable; a segment counts as archived only once it is offsite
- The heartbeat reports the system identifier, timeline, how far postgres has written WAL and the last segment archived, which Canopy's stalled-archive backstop relies on
- alertd alerts on archive failures from `pg_stat_archiver`
- Linux and Windows alike: on Windows the commands are quoted for `cmd.exe`, the postgres service account is given what it needs to run them, and the VSS end-to-end CI job covers archiving

It depends on the WAL archive crate, and on Canopy issuing the archive destination and WAL credentials.

## Point-in-time restore from the WAL archive

`bestool canopy restore` for the `postgresql` method restores to a chosen time: it picks the newest base backup frozen before that time, restores it, and replays WAL from the archive Canopy names, which may be another machine's, through a `restore_command` that fetches with bestool.

- A time earlier than any base backup can reach is refused up front, and postgres's own refusal is turned into a message naming the snapshot's time
- A restore onto the same host as a running original, such as a restore test, has archiving switched off
- Covers in-place VSS restores on Windows as well as the Linux backends

It depends on the WAL archive crate, and on Canopy issuing restore access to the archive.
