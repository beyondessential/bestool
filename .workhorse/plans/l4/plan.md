# Barman-style live postgres backups through Canopy

Exploration card: how Linux and Windows hosts could get continuous, point-in-time-recoverable postgres backups using barman's model, how that fits Canopy, whether CNPG's barman backups can be brought under Canopy, and whether bestool can restore a CNPG backup onto a plain Linux install.

Bringing CNPG's backups under Canopy, and restoring CNPG backups onto Linux hosts, are set aside from this card and tracked on card M4; the analysis is kept below for it.

## Abbreviations and terms

| Term | Meaning |
| --- | --- |
| BAK | bestool's Canopy backups spec (`.workhorse/specs/canopy/backup.md`) |
| barman | Backup and Recovery Manager, EnterpriseDB's postgres backup tool; barman-cloud is its set of CLIs that back up straight to object storage |
| CNPG | CloudNativePG, the Kubernetes operator that runs BES's postgres clusters on k8s |
| CNPG-I | CNPG's plugin interface: gRPC services a plugin implements to take over WAL archiving, backups and restores |
| EKS OIDC | the OpenID Connect issuer an EKS cluster exposes, which lets outside services verify the cluster's service account tokens |
| LSN | Log Sequence Number, a position in the WAL |
| RBAC | Kubernetes role-based access control |
| GPL | GNU General Public License |
| IAM | AWS Identity and Access Management |
| ICU | International Components for Unicode, a collation library postgres can use |
| IRSA | IAM Roles for Service Accounts: a k8s pod gets AWS credentials by assuming an IAM role tied to its service account |
| k8s | Kubernetes |
| LVM | Linux Logical Volume Manager; thin-LVM is its thinly provisioned volumes, which can take cheap snapshots |
| pgro | postgres-restore-operator, BES's k8s operator that restores kopia snapshots of Linux and Windows host clusters into short-lived postgres pods |
| PVC | PersistentVolumeClaim, a k8s volume |
| PGDATA | a postgres cluster's data directory |
| PGDG | the PostgreSQL Global Development Group's apt repository |
| PITR | point-in-time recovery: restoring a database to any chosen moment, by replaying WAL on top of a base backup up to that moment |
| RPO | recovery point objective: the most recent data a restore can bring back, so how much can be lost |
| S3 | AWS Simple Storage Service, the object store |
| SigV4 | AWS Signature Version 4, how S3 requests are signed |
| STS | AWS Security Token Service, which issues short-lived credentials |
| TLS | Transport Layer Security |
| VSS | Volume Shadow Copy Service, Windows's volume snapshot mechanism |
| WAL | write-ahead log: postgres's journal of every change, written in 16 MiB segment files; archiving them is what makes PITR possible |

## What exists today

### bestool on Linux and Windows hosts (BAK)

- The `postgresql` method takes a crash-consistent volume snapshot (btrfs or thin-LVM on Linux, VSS on Windows) or falls back to `pg_basebackup --wal-method=stream`, then kopia uploads the cluster directory.
- No `backup_label` is written; a restore is plain crash recovery.
- kopia deduplicates the upload, but every changed 1 GiB segment file is read and rechunked in full on every run, and the recovery point is the last scheduled run (daily or whatever interval Canopy holds).
- There is no WAL archiving, so no point-in-time recovery and no RPO below the backup interval.

### Canopy server

- One kopia repository per group, one bucket per group (`bes-canopy-backup-<group>-<random>`), Object Lock GOVERNANCE 30 days plus versioning.
- Device credentials: STS AssumeRole with an inline session policy scoped to `bucket/prefix*`. `backup` grants get/put/delete (delete only writes a marker on the locked bucket); `restore` grants get and list.
- Everything is kopia-shaped: the bucket probe recognises only `kopia.repository`; retention is kopia's `keep-*` policy; inspection reads kopia manifests; the restore worklist hands out a kopia snapshot id; staleness is measured per snapshot run.
- Runs are one-shot, keyed by run id, triggered by `backup_now` in the status response. There is no notion of a continuously running job.
- No notion of a Kubernetes-hosted server: every backup resolves from an authenticated device to its machine to its group. Canopy's own fleet spec defers this to the Kubernetes project.

### CNPG at BES (infra repo)

- CNPG with the Barman Cloud Plugin (not the deprecated in-tree `barmanObjectStore`). Postgres 18 by default.
- One bucket per Kubernetes cluster, `bes-k8s-<cluster>-backups`; objects at `s3://<bucket>/<deployment>/<db-cluster>/<serverName>/{base,wals}`.
- IRSA credentials; gzip for both data and WAL; no client-side encryption; retention by recovery window (3 days for Tamanu deployments, 30 for Canopy's own database).
- Daily scheduled base backup plus continuous WAL archiving. Volume snapshots are deliberately not used for backups.
- Every restore today goes through CNPG recovery in a scratch namespace, then `pg_dump | pg_restore`. Nothing restores a CNPG backup outside Kubernetes.
- postgres-restore-operator restores kopia snapshots from Linux and Windows hosts into k8s; it does not touch barman.

### barman-cloud format and tools

- Layout under `<prefix>/<serverName>/`:
  - `base/<backup_id>/backup.info` (key=value; written `STARTED`, rewritten `DONE`/`FAILED`), `data.tar[.gz|...]` (split as `data_0001.tar...` past the max archive size), one `<oid>.tar` per tablespace. Tar paths are relative to PGDATA; `backup_label` is injected.
  - `wals/<timeline><log-hi>/<segment>[.gz|...]`, with `.backup` and `.partial` alongside; history files directly under `wals/`.
- CNPG (in-tree and plugin) runs the same Python CLIs, so the layout is identical.
- `barman-cloud-backup` uses the concurrent backup API over libpq, walks the local PGDATA, spools tar parts to TMPDIR and uploads with multipart. No incremental base backups: every base backup is a full upload with no dedup.
- `barman-cloud-backup-delete` applies redundancy or recovery-window retention and deletes WALs no remaining backup needs.
- Credentials: plain boto3 chain; `credential_process` refreshes, static env credentials do not.
- Python 3.12+, boto3, psycopg2; packaged as `barman-cli-cloud` in PGDG. GPL-3.0. No non-Python implementation of the format exists.

### Restoring a CNPG backup on a plain host: known hazards

- Major version must match exactly; every extension and `shared_preload_libraries` entry must be installed; glibc/ICU collation versions should match the CNPG image or text indexes need rebuilding.
- CNPG's config lives inside PGDATA and points at `/controller/...` paths (archive command, TLS files, socket dir), `listen_addresses='*'`, `restart_after_crash=false`, `wal_level=logical`. All of it needs rewriting.
- Ownership is uid 26 in the image; needs `chown` to the host's postgres user.
- If the cluster used a separate WAL volume, `pg_wal` is likely absent from the tar and must be recreated.
- A promoted restore starts a new timeline; it must never archive into the source's path.

### How the Barman Cloud Plugin plugs into CNPG

The plugin implements CNPG-I, CNPG's gRPC plugin interface, in two parts:

- **Operator side.** Lifecycle hooks inject a sidecar into every instance pod and every recovery job pod, and a reconciler hook manages the RBAC it needs.
- **Instance side (the sidecar).**
  - WAL `Archive` and `Restore`. CNPG's `archive_command` and `restore_command` call these with the segment path.
  - `Backup`, which runs in the sidecar with PGDATA mounted and returns the backup's begin and end WAL and LSN, timeline and timestamps.
  - Metrics, and a restore job hook that lays down the base backup when a cluster bootstraps from recovery.

Each of these shells out to the barman-cloud CLIs. The plugin sidecar also applies retention and records the recovery window on the `ObjectStore` status. `Status` and `SetFirstRequired` on the WAL service are unimplemented, so CNPG doesn't need them. The plugin is Go and licensed Apache-2.0.

## Decisions

### Goals

All three: point-in-time recovery with a short RPO, base backups that stay deduplicated, and one format shared with CNPG wherever it can be.

### Hybrid: kopia base backups, barman-layout WAL archive

Linux and Windows hosts keep the existing `postgresql` method (volume snapshot or base backup, uploaded by kopia) as their base backups, and gain continuous WAL archiving written in barman's `wals/` layout beside the kopia repository.

- Base backups keep kopia's dedup, which barman-cloud cannot offer: every barman-cloud base backup is a full upload.
- With WAL covering the gaps, base backups can run less often without widening the RPO (see the base backup interval below).
- The shared format is the WAL archive and the restore tooling, not the base backups. A host restore is a kopia base plus barman-layout WAL; a CNPG restore is a barman tar base plus barman-layout WAL; both replay WAL through the same fetcher and the same recovery configuration.
- The `pg_basebackup` fallback writes a `backup_label` and is already a valid PITR base. Snapshot bases carry none, and the spike below shows they are valid PITR bases as they stand.

#### Spike: PITR from a snapshot without `backup_label`

Verified on postgres 12, 13, 14, 15, 16, 17 and 18, with real btrfs snapshots taken while writers were committing, a small `shared_buffers` so that pages changed after the last checkpoint were on disk in the snapshot, and the WAL archived by `archive_command`. Each restore's table fingerprint was compared with one recorded on the primary at the target time, and amcheck run over the result.

- **Restores to a time after the snapshot, and to the end of the archive, matched the primary exactly** with clean amcheck, using only `recovery.signal`, `restore_command` and a target. No `backup_label` is needed.
- **A target before the snapshot is refused** with `requested recovery stop point is before consistent recovery point`, not restored inconsistently. Postgres replays the snapshot's own `pg_wal` before it counts the cluster as consistent, so consistency lands at the end of the WAL the snapshot holds, and then carries on from the archive.
- **Wrapping the snapshot in `pg_backup_start`/`pg_backup_stop` changed nothing** except adding a label to manage. A label put into a restore that has no archive fails with `WAL ends before end of online backup`. Snapshots therefore stay unwrapped.

What this asks of the design:

- The WAL has to be inside the same atomic snapshot as the data, which BAK already requires of the snapshot capture.
- A restore to a time picks the newest base backup taken before that time; there is no earlier consistent point inside a snapshot to stop at. bestool turns postgres's refusal into a message naming the snapshot's time.
- VSS was not exercised; the recovery logic is postgres's own and the same on Windows, and the VSS end-to-end CI job confirms it there.

### Native implementation of the barman layout

bestool reads and writes the barman object layout itself rather than driving the barman-cloud CLIs.

- The CLIs need Python 3.12+, boto3 and psycopg2, which Ubuntu 22.04 hosts don't have, and they bind credentials once per run.
- The surface is small: WAL push is a single PUT of `wals/<dir>/<segment>.gz`, WAL fetch a GET, and a CNPG base backup is `backup.info` plus streamed gzip tars.
- S3 requests are signed with the SigV4 signer bestool already carries for the kopia re-signing proxy, so no AWS SDK is added.
- Format drift is guarded by tests against fixtures produced by real barman-cloud.

### WAL archive placement: a Canopy-issued prefix, keyed by machine and system identifier

The archive is barman's layout for WAL only. Canopy hands down barman's destination, `s3://<group bucket>/barman/<Canopy machine id>`, and bestool uses the cluster's postgres system identifier as barman's server name beneath it. Segments land at `barman/<machine id>/<system identifier>/wals/<timeline + high segment>/<segment>.gz`, the layout barman-cloud and CNPG write, so one reader covers their archives and ours. Base backups stay in kopia, so only the WAL is in barman's layout.

Compatibility runs one way: the archive library reads what barman-cloud and CNPG wrote. barman-cloud reading an archive bestool wrote is not a goal, and a CNPG plugin would read the format through the library rather than through the CLIs.

- The archive belongs to the cluster, not the definition: a cluster has one `archive_command`. The system identifier is set when a cluster is initialised, stamped in every WAL page, and kept across physical restores, replicas and promotions, so a restored or promoted cluster carries on in the same archive on a new timeline, and renaming or moving the definition changes nothing.
- A freshly initialised cluster starts again at segment `000000010000000000000001`. Keyed by anything that outlives the cluster, a rebuilt cluster would put its segments on the old cluster's keys; the versioned bucket keeps the old objects, but the current version of each would be the wrong cluster's WAL. A new system identifier is a new archive, so that can't happen, and `pg_upgrade` starting a new archive costs nothing because PITR can't cross a major upgrade anyway.
- The machine id is Canopy's, from the host's registration record (which still calls it the server id): the same id kopia's snapshots use as their source host, so the archive sits under the same backup subject as the base backups and carries on across a device replacement, as kopia's history does. It stays first because a copy restored onto another host keeps the system identifier; under its own machine id, two copies promoting to the same timeline number can't collide. A restore onto the same host as a running original, such as a restore test, has archiving switched off, since it would share both parts of the key.
- **A restored cluster that will archive is promoted onto a new timeline.** The archive never overwrites a segment: a put whose key already holds different content is reported as a conflict, and archiving fails loudly rather than interleaving two histories under one timeline. Plain crash recovery from a snapshot carries on writing on the original's timeline from the snapshot's position, so its segments would take the keys of the original's later WAL under the same machine id and system identifier. Every restore of a cluster that goes on to archive therefore runs recovery proper, with `recovery.signal` and, where there is no WAL to replay, `recovery_target = 'immediate'`, so that promotion starts a new timeline. A conflict then means a genuine clone, one registration and system identifier live on two hosts, or a bug.
- **Canopy owns the layout.** It reads the archive for retention, inspection and restores, so it decides where the archive lives and hands the destination down beside the repository target, as the existing fetch-target call does for kopia. bestool knows nothing of `barman/` or machine ids, and the layout can move without a bestool release.
- **A restore asks for the source's destination**, which can belong to another machine: a replacement device, or pgro restoring for an export or a replica. Canopy decides whose archive a caller may read.
- **Credentials are scoped to the machine's own archive.** WAL credentials carry a session policy allowing put, get and list under the machine's destination prefix only, with no delete. The kopia `backup` credentials, which cover the bucket because the repository is shared by the group, gain an explicit deny on `barman/`, so no credential a machine holds can write into another machine's archive. Restore credentials get and list only the archive Canopy named.
- **List is part of reading the archive**, not an extra. Without it on the prefix, S3 answers a get for a key that isn't there with a denial rather than a not-found, so a restore can't tell the end of the archive from a credential problem; and a segment is found by listing its name prefix, since the suffix depends on which compression wrote it.
- The system identifier stays bestool's to append, because the device knows it when it archives and Canopy has no need to scope by it; alertd reports it in its status push, so Canopy knows which archives under a machine are current.
- kopia's repository is at the bucket root. In kopia 0.23.1, blob garbage collection deletes only under `p`, `q` and `s`, index and log cleanup work under `x`, `n`, `m`, `l` and `_log`, and Object Lock retention extension lists only `n`, `x`, `p`, `q` and the `kopia.repository` and `kopia.blobcfg` objects. Nothing kopia does reaches `barman/`.
- **Object Lock is left as the bucket sets it.** Canopy sets kopia's repository retention mode to none, so nothing extends a lock on a base backup blob either: every object, WAL and base alike, keeps the bucket's default lock from upload. Canopy card M7 settles WAL retention to follow base backup retention, keeping every segment from the oldest retained base backup of the archive's life, rather than a recovery window of its own.

### The WAL archive is encrypted on the device, to keys Canopy holds

With full-page writes, WAL carries whole data pages as well as every row change, so an unencrypted archive is a plaintext copy of the database sitting beside kopia's encrypted base backups. Every segment and history file bestool archives is compressed, then encrypted, before it leaves the host; the bucket's own at-rest encryption is not relied on.

- **Format: age**, with an X25519 recipient. It streams in 64 KiB authenticated chunks, so it fits the crate's streaming uploads and downloads and multipart, and a truncated or altered object fails to decrypt rather than replaying wrong. Encryption comes after compression, since ciphertext doesn't compress.
- **Encrypted objects carry `.age` after the compression suffix** (`<segment>.zst.age`), so the reader tells them from barman-cloud's and CNPG's unencrypted objects, which it still reads. Compatibility already runs one way, so nothing else has to read ours.
The contract is Canopy's, settled on Canopy card W7 and written into its device backup spec (BAK, "Base keys" and "Archive encryption"); what follows is that contract and what it asks of bestool.

- **One key per base backup run.** Canopy mints an X25519 identity for each run of a cluster's base backup type, and the objects archived from that base's snapshot until the next base's are its *base archive*, encrypted to that key. The archiving device only ever holds recipients (public halves): it can encrypt and never decrypt, so a compromised host can't read the archive back, which is stronger than kopia's shared repository password. Canopy deletes a key once retention has let its base archive go, so there is no rotation and nothing to re-encrypt.
- **The recipient comes with the run's credentials.** The run's `POST /backup-credentials` (purpose `backup`) also names `system_identifier`, and the response carries `Recipient` beside the AWS members. The same run and cluster always get the same recipient. Where Canopy has no archive on record for that cluster under the request's type, it still issues the credentials, with no `Recipient`, so naming the cluster never fails a base backup; the daemon then holds no recipient for it. Naming a different cluster from the one the run's key was already minted for is a 409.
- **Switch before the WAL start is read.** The daemon must be encrypting to the new recipient before the run reads `pg-wal-start`. The segment holding that position is still being written then, so it and everything after it reach the archive encrypted to the new key. Until the run's outcome is reported, the daemon encrypts to both the new recipient and the previous base's; once it is reported, it encrypts to the most recent successful base's recipient alone. A failed run so leaves the previous base archive whole, and the objects written in the overlap can be read by a restore of either base.
- **No recipient, no upload.** A cluster the daemon holds no recipient for has its segments and history files dropped and reported archived to postgres, since WAL from before any base backup restores nothing. Canopy makes the base backup type due at once when a cluster first reports `archiving`, which keeps that stretch short. The daemon keeps each cluster's recipients, and which run they belong to, on disk with the rest of its archiving state, so a restart doesn't drop WAL until the next base backup. A run still marked in progress after a restart has failed, so the daemon goes back to the last successful base's recipient.
- **A restore gets one identity.** A restore names the base backup's snapshot as `archive.snapshot_id` on its restore credentials request and gets that base's identity in `Identity`, and no other. A restore to a point past the base archive takes the later base backup instead.
- **The restore's `restore_command` only serves what the archive must provide.** Postgres asks the archive first for every segment from the snapshot's checkpoint onwards, and for the history file of the snapshot's own timeline, but those predate the switch and are encrypted to the previous base's key. The snapshot's `pg_wal` holds them, so `restore_command` reports them absent without fetching: segments before the one holding `pg-wal-start`, and history files of timelines up to `pg-timeline`. An object it does fetch that won't decrypt or verify is corruption, and it exits so that postgres aborts recovery (above 125) rather than ending replay early as though the archive had stopped.
- **The checksum is keyed, and derived from the recipient.** Each object carries, for each recipient it is encrypted to, an HMAC-SHA-256 of its uncompressed content as user metadata `checksum-<key id>`. The key id is the first 16 lowercase hex characters of the SHA-256 of the recipient's 32-byte public key. The checksum key is HKDF-SHA-256 over that public key, with no salt and info `canopy-wal-checksum-v1`. An age header doesn't name its recipient and the recipient is never in the bucket, so the checksum confirms no guessed segment and needs no further secret handed down. The writer derives it from the recipient and a reader from its identity's public key. A repeat archive and a conflict are told apart by a checksum under a held recipient's key id, and an existing object with none counts as a conflict, since the writer can't decrypt it to check. A reader treats an object with no checksum under its key id, or a wrong one, as unreadable.
- **Nothing archives in the clear.** The crate's writer requires at least one recipient, so bestool never writes an unencrypted segment.
- **Continuous readers follow from base to base.** A pgro replica following the archive past its own base archive asks for each later base's identity by that base's snapshot, and the overlap lets it change keys without a gap. Canopy reads with every key it holds for the archive.

### Base backups record where replay starts

Every `postgresql` base backup records where replay from it starts in four kopia snapshot tags, beside the `pg-version` and `pg-cluster` tags the method already writes. Canopy reads them under these names, written into its device backup spec (BAK, "Base backups"):

| Tag | Value |
| --- | --- |
| `pg-system-identifier` | The cluster's system identifier in decimal, the same value as the archive's server name |
| `pg-timeline` | The timeline the backup was taken on, in decimal |
| `pg-wal-start` | The WAL position replay starts at, as postgres prints it (`0/3000028`): for a snapshot, the position postgres has written to, read just before the snapshot so it is never past the end of the WAL the snapshot holds; for the `pg_basebackup` fallback, its start position |
| `pg-wal-segment-size` | The cluster's WAL segment size in bytes, in decimal |

- A snapshot that lacks any of the four, or has one that doesn't parse, is not a base backup of any archive. Until bestool writes them, Canopy shows nothing as recoverable, and prunes nothing from an archive whose cluster is still archiving.

- Every question asked of the archive starts from a base backup: how far the archive replays unbroken from here, which a restore uses to check a target time before replaying, and which Canopy uses for the recoverable window, gap reporting and the retention cut-off. The starting segment name follows from the timeline and the WAL position.
- The segment size is needed to tell a gap from the ordinary step to the next log id: a segment name alone does not say how many segments make up one log id, 256 at the default 16 MiB and fewer with a larger `--wal-segsize`.
- These belong on the base backup rather than in the status push, because they describe one backup rather than the machine's current state, and a restore asks them of a backup that may be weeks old.

### Base backup interval: weekly by default

Once a cluster reports that it is archiving WAL, its base backups default to weekly, set through Canopy's existing per-type interval so a machine can be tuned without new mechanism.

- The saving is snapshot I/O. kopia already uploads only what changed, but each run takes a snapshot and re-reads every changed 1 GiB segment file.
- Worst-case restore replays up to seven days of WAL on top of downloading the base backup. Replay is single-threaded, so on a busy server this is long. Where that matters, a server's interval is shortened, judged from its WAL volume (`pg_stat_wal`) and a timed replay.
- A lost or corrupt WAL segment makes everything after it unrecoverable. The kopia base backups restore without WAL, so a gap falls back to the last base backup, which can be up to a week old. Alerting on archive failures and gaps in the archive therefore carries more weight than it would with daily bases.
- WAL is retained from the oldest base backup still inside the recovery window, so up to a week more WAL than the window itself.

#### Backstop when archiving stalls

Canopy controls the cadence, so it narrows the week-old fallback itself. When a machine's WAL archive has stalled for more than 12 hours, Canopy asks for a base backup at once and then daily, until archiving resumes.

- **Stalled is not the same as quiet.** An idle server writes no WAL, and has nothing to lose. So no new segment arriving is not enough on its own. alertd reports, in its status push, the segment postgres is writing and the last segment postgres archived (from `pg_stat_archiver`). The archive has stalled when a completed segment has stayed unarchived for the threshold.
- **When archiving resumes,** the archive has a hole. Point-in-time recovery can't cross it, so Canopy asks for one more base backup straight away to start a recoverable chain again, then returns to weekly.
- **A new timeline** gets an immediate base backup for the same reason. That means a host that was restored or promoted.
- **A device that has stopped heartbeating** can't be told to back up. That case belongs to the existing staleness alerts, not to this backstop.

### Canopy turns archiving on per cluster

Canopy names the clusters to archive, by system identifier, and the device learns it from its status response as it does which backup types are enabled. Canopy owns the switch because the same moment moves the cluster's base backups to weekly and starts tracking archive health.

- `archive_mode` needs a postgres restart, so bestool sets it on once and flags a restart that is still pending (`pg_settings.pending_restart`) rather than restarting postgres itself.
- From then on, enabling and disabling is a reload: while a cluster isn't named, `archive_command` succeeds without uploading, so WAL doesn't pile up.
- alertd reports each cluster's effective state in its status push: not ready (with the reason), ready, waiting on a postgres restart, or archiving. Canopy acts on the reported state, not on what it asked for: the weekly base backup cadence and archive health tracking start only once the cluster reports archiving, and a cluster stuck waiting on a restart shows as such.

### Canopy's device API for the archive

Canopy card M7 built these; the shapes are in Canopy's public-server OpenAPI document and the `bes-canopy-api` client.

- **Status push, from alertd only.** An optional `wal_archives` list, the machine's whole set of clusters: a cluster left out of a later push is no longer archivable, and a push without the field leaves the set as it was. Each entry has `system_identifier` (a decimal string), `base_backup_type` (the backup type whose runs are its base backups), `major_version`, `state` (`not-ready`, `ready`, `waiting-restart` or `archiving`), `not_ready_reason` when not ready, and `segment_size` in bytes, left out at the 16 MiB default. While waiting or archiving it adds `timeline`, `written_lsn`, `writing_segment`, `last_archived_segment` and `last_archived_at`. Canopy refuses unknown fields with a 400.
- **Status response.** `wal_archive` lists the system identifiers to archive. It goes only to alertd, and only while the group's backup configuration is ready.
- **Destination.** `GET /wal-archive-target` returns `storage`, `bucket`, `region` and `prefix` (`barman/<machine id>/`) for the machine's own archive, and 409 while no cluster is named. With `?machine_id=…&system_identifier=…` it names an archive to read for a restore, which may be another machine's in the same group, and needs the restore window open.
- **Archive credentials.** `POST /wal-archive-credentials` with `{type}`, the base backup type of a named cluster, returns credentials for put, get and multipart upload under `barman/<machine id>/*` and list on that prefix, with no delete. They last up to an hour, and no run is reported for them.
- **Restore credentials.** `POST /backup-credentials` with purpose `restore` and `archive: {machine_id, system_identifier}` returns credentials that get and list only `barman/<machine id>/<system identifier>/`. kopia's own backup and restore credentials deny `barman/`.
- **Base keys (Canopy card W7).** A base backup run's `POST /backup-credentials` (purpose `backup`, with `run_id`) may name `system_identifier`, and the response then carries `Recipient`. A restore's `archive` may name `snapshot_id`, and the response then carries `Identity`. A `system_identifier` without `run_id` or on a restore is a 400. A `system_identifier` with no archive on record under the type gets credentials without `Recipient`. One naming another cluster than the run's key was minted for, or a `snapshot_id` that isn't a base backup of the archive, is a 409. Both members are optional, so the client stays semver-compatible.

### WAL transport: `archive_command` hands off to the daemon

Postgres's `archive_command` invokes bestool with the segment path, which hands it to the alertd daemon through its loopback HTTP API, which already runs on both platforms; the daemon holds Canopy credentials and uploads it.

- A segment counts as archived only once it is offsite, so postgres retains WAL until then and `pg_stat_archiver` tells the truth; alertd alerts on archive failures.
- There is no fallback: when the daemon can't be reached, the command fails and postgres keeps the WAL until the daemon is back, so the postgres service account never holds Canopy credentials.
- To keep the disk from filling, once the volume holding the WAL falls below a free-space floor while the handoff is failing, the command succeeds without uploading and alertd alerts. The command checks the floor itself, so it holds when the daemon is the thing that is down, and Canopy's stalled-archive backstop covers the gap this leaves.
- The daemon never depends on postgres to start; postgres depends on the daemon only for archiving.

### `archive_timeout`: per definition, defaulting to five minutes

A backup definition sets `archive_timeout`, and bestool supplies a five-minute default where it doesn't, matching CNPG's default.

- It bounds the RPO on a quiet server: postgres switches to a new segment once this long has passed since the last switch, if anything was written in between. A busy server fills segments faster than that and is unaffected.
- An idle server writes no WAL and so switches nothing; each forced switch on a lightly loaded server archives a mostly empty 16 MiB segment, which compresses to almost nothing.

### Windows hosts

The design carries over to Windows unchanged. The barman tools themselves don't: EDB supports barman only on Linux and Unix, and barman-cloud would need Python 3.12+ and its dependencies on every host, which the native implementation avoids anyway.

- **Base backups** are the existing VSS method: a crash-consistent shadow copy uploaded by kopia, with no `backup_label`, so the snapshot-recovery premise above is verified on VSS as well as btrfs and thin-LVM. On the EDB layout the snapshot carries the server's binaries too.
- **Restore** is the existing in-place VSS restore, plus `recovery.signal` and a `restore_command` that fetches WAL through bestool.
- **Commands run through `cmd.exe`.** `archive_command` and `restore_command` quote the bestool path (often under `Program Files`) and `%p` the `cmd.exe` way, and bestool writes them rather than leaving the quoting to whoever configures the host.
- **The postgres service account** (NETWORK SERVICE on many EDB installs) runs the commands, so it needs to execute bestool and reach the daemon on loopback, and nothing more.
- **Testing:** archiving and PITR join the existing VSS end-to-end CI job on a real Windows host.

### Exporting a backup as a dump, Canopy-side through pgro

Backups are physical (volume snapshots, base backups, WAL), so none is directly usable as a logical export. The blessed path replaces "stand up a server, restore it from Canopy, `pg_dump` by hand" with a Canopy action that pgro carries out.

- An operator asks Canopy to export a given backup (type and snapshot id, and once a WAL archive exists, an optional target time). Canopy queues it as a request; pgro picks it up the way it already picks up restore-verification work.
- pgro restores into a PVC exactly as it does for a `PostgresPhysicalRestore`, starts a throwaway postgres with archiving and replication settings stripped, dumps, uploads, and tears everything down. Most of this exists in pgro; the dump and upload are the new steps, plus WAL replay to a target time once the archive exists.
- The postgres always runs in a container whose image matches the backup's major version: the official `postgres:<major>` image for host backups, Windows ones included, as pgro does now; pgro already handles the Windows-to-Linux differences. If card M4 brings CNPG backups under Canopy, those would use the CNPG image so their extensions are present. Nothing has to be installed on any host.
- The export holds every database in the cluster: the globals (roles, tablespaces) as SQL, plus one custom-format dump per database, so a single database can be restored selectively with `pg_restore`.
- Reading barman-layout objects (WAL for PITR, CNPG base backups) is needed by both bestool and pgro, so that code lives in a crate both depend on, as the Canopy client already does.

### Continuous replicas in pgro, for analytics and tests

pgro is for analytics and test workloads, and is never on the recovery path: nothing it runs is promoted to stand in for a production server. Once the WAL archive exists, pgro can keep a restore current for those workloads instead of restoring from scratch each time. It restores the latest base backup into a PVC and starts postgres as a log-shipping replica: `standby.signal`, `hot_standby = on`, and a `restore_command` that fetches from the archive through the shared barman-layout reader. Postgres replays each segment and retries until the next one arrives, so the replica follows the archive indefinitely and is never promoted.

- **Current data for analytics and tests**, a few minutes behind the source, without a fresh restore per run.
- **Continuous archive verification** as a side effect: the replica is a restore that never stops, so a missing or corrupt segment stalls it within minutes rather than surfacing at restore time. Canopy alerts on a replica that falls behind the archive.
- **Current exports.** An export as of now runs `pg_dump` on the replica, with replay paused by `pg_wal_replay_pause()` for the dump's duration so replay neither conflicts with it nor cancels it. An export to a past time still restores afresh.
- **Opt-in per machine.** Each replica is a running postgres plus a PVC the size of the database, so it runs for the machines that warrant it, not the whole fleet.
- **Rebuilds** come from the next base backup, which the stalled-archive backstop takes promptly after:
  - a gap in the archive, which stalls replay
  - a major version upgrade of the source
  - the source being restored to an earlier point, since the replica is already past the new timeline's branch point
- **Timeline changes** on the source without a rewind, such as a promotion there, are followed with `recovery_target_timeline = 'latest'`, as long as timeline `.history` files are archived alongside the segments.

## Set aside: a Canopy CNPG-I plugin in place of the Barman Cloud Plugin

Out of scope for this card and left open, to be decided on card M4 once Canopy has a way to identify Kubernetes-hosted servers.

A plugin implementing the same CNPG-I services could write the hosts' format instead: kopia base backups plus a barman-layout WAL archive, with credentials issued by Canopy.

What it would give:

- **WAL archiving** that matches the host design: CNPG's `archive_command` already hands each segment to a sidecar over a socket, which is the shape chosen for hosts.
- **Base backups with dedup.** `Backup` would run `pg_backup_start`, snapshot PGDATA with kopia (adding `backup_label` and `tablespace_map`), then `pg_backup_stop`. This is a standard online backup made valid by its label plus WAL, and kopia's dedup replaces barman-cloud's nightly full upload.
- **One restore path.** Base backups from CNPG and from hosts would be the same kopia snapshot plus barman-layout WAL. pgro exports, the restore job hook and bestool would all restore the same way.
- **CNPG-to-Linux restore** reduces to the ordinary bestool restore plus the CNPG config rewrite and ownership fixes listed under the known hazards.
- **Retention** moves from the sidecar to Canopy maintenance, which fits Canopy's rule that writers never delete.

What it costs:

- **Identity.** Canopy has no notion of a Kubernetes-hosted server, so each CNPG cluster needs a Canopy identity. That could be a per-cluster registration held in a Secret, or Canopy accepting the cluster's k8s service account tokens (EKS OIDC) and mapping them to a machine. Either way it depends on the Kubernetes work in Canopy.
- **Availability coupling.** Today archiving needs only IRSA. Through Canopy, a Canopy outage longer than a credential lifetime stops archiving, WAL piles up on the PVC, and a full PVC takes the cluster down. Canopy's own `meta-db` runs on CNPG, so it can't archive through Canopy at all. Either it stays on the Barman Cloud Plugin, or the plugin falls back to IRSA when Canopy is unreachable.
- **CNPG-I surface.** Parity is needed for the parts BES clusters use or may use:
  - sidecar and job injection, and RBAC
  - parallel WAL prefetch on restore
  - the end-of-WAL-stream flag that hands replicas over to streaming
  - `pg_rewind` mode
  - the empty-archive check at bootstrap
  - replica clusters restoring from another cluster's archive
  - backup status fields and metrics

  The machinery libraries are Go. A Rust plugin means implementing the protos with tonic plus the pod-mutation hooks; a Go plugin could start as a fork of the Barman Cloud Plugin with its barman calls swapped out.
- **Sidecar weight.** kopia plus its cache in every instance pod needs more than the current 10m CPU and 128Mi memory, and ephemeral storage for the cache.

The cheaper alternative is to keep the Barman Cloud Plugin as it is and have Canopy read its archives without writing them. That would cover inspection, staleness and alerting, and pgro exports from barman tar bases. The cost is that CNPG base backups stay full uploads, and restore keeps two base formats.

## Open design questions

- How Canopy represents a continuous archive: staleness of the newest WAL, recoverable window, gaps.
- Replica credentials: a pgro replica needs standing read access to its source's archive and base backups, which the 24-hour restore window doesn't give. That means a grant of its own in Canopy, and a way to choose which machines get a replica.
- How a replica serves analytics that write, such as dbt models, when a hot replica is read-only.
- Exports:
  - Where the dump is written: an exports prefix in the group bucket, or a separate exports bucket. Either way it needs write access pgro's read-only restore credentials don't grant, and an expiry lifecycle.
  - How the operator gets it: an expiring presigned download link from Canopy, with every request and download in the audit log.
  - Whether the export is encrypted beyond S3's own at-rest encryption, given it is patient data leaving the backup system.
  - Whether the globals include role password hashes or are dumped with them stripped.
  - Packaging: one archive object, or a prefix of objects with a manifest.
  - Who may request an export, and whether it rides the existing 24-hour restore window or has its own gate.
