---
id: WARC
---

# Continuous WAL archiving

Applies to how a host running the alertd daemon archives the WAL of the postgres clusters its `postgresql` backup definitions capture, to the archive Canopy hands down, and what it reports about each cluster's archiving.

## Clusters and their archives

Each backup definition using the `postgresql` method ([BAK](backup.md)) names a cluster, and the definition's type is that cluster's base backup type.
A cluster's archive is named by its postgres system identifier, in decimal: alertd writes the cluster's WAL through the [WAL](wal-archive.md) library to the destination Canopy hands down for the machine, with the system identifier as the server name.
The destination and the credentials to write it are fetched from Canopy and held only in memory, never on disk.
The destination is fetched again each time the credentials are refreshed, so a change Canopy makes to it reaches the device within one credential lifetime, without action on the host.

> [!NOTE]
> The system identifier is kept across physical restores and promotions, so a restored cluster carries on its archive on a new timeline, and a cluster created afresh, by a reinstall or a major upgrade, starts a new archive rather than writing over the old one's segment names.

## Archiving settings

alertd prepares a cluster for archiving as soon as it finds it, unless it is one of the [clusters alertd does not prepare](#clusters-alertd-does-not-prepare), and before Canopy names it: it turns `archive_mode` on, with an `archive_command` that succeeds without uploading.
`archive_mode` takes effect only when postgres restarts, and alertd never restarts postgres itself, so the setting waits for the cluster's next restart.
Once it has taken effect, enabling and disabling archiving changes only `archive_command` and `archive_timeout`, and reloads the cluster's configuration.

alertd writes these settings to the cluster's `postgresql.auto.conf`, and owns `archive_mode`, `archive_command` and `archive_timeout` there.
While Canopy names the cluster, `archive_command` hands each segment to the daemon, and `archive_timeout` is the one the backup definition sets, or five minutes where it sets none.
A change to the definition's `archive_timeout` is applied, with a reload, once alertd picks up the changed definition.
While Canopy does not name it, `archive_command` is the shell's own command for succeeding, which runs nothing of bestool's, and `archive_timeout` is postgres's default.

alertd turns archiving off on a status response that leaves the cluster out of those to archive, and when no `postgresql` definition names the cluster any longer; alertd keeps a record of the clusters it has prepared, so it finds a cluster whose definition has been removed.
A status push that fails or goes unanswered changes nothing.
Turning archiving off leaves `archive_mode` on, so archiving the cluster again is a reload.

> [!NOTE]
> A segment the disabled command accepts is recycled by postgres and never reaches the archive, so turning archiving off on anything short of Canopy's answer would leave gaps in the archive.

> [!NOTE]
> `archive_timeout` bounds how much a quiet server can lose: postgres switches to a new segment once that long has passed since the last switch, if anything was written in between. An idle server writes nothing and switches nothing.

### Clusters alertd does not prepare

A cluster is not ready to archive, with the reason reported, when:

- its `wal_level` is `minimal`;
- it is a standby, in recovery;
- `archive_mode` or `archive_command` is set anywhere other than where alertd writes them, or `archive_library` is set anywhere, since alertd changes no setting it does not own;
- postgres refuses the changes alertd makes to prepare it, the reason carrying postgres's refusal;
- more than one `postgresql` definition captures it, the reason naming their types; its entry in `wal_archives` reports the first of those types in sorted order as its base backup type.

> [!NOTE]
> A setting in `postgresql.auto.conf` overrides the same setting in `postgresql.conf`, so writing over an archiving configuration someone set up there would silently redirect it.

## Handing a segment to the daemon

`archive_command` runs bestool with the path of the file postgres asks to archive, which hands it to the alertd daemon over its loopback HTTP API and waits for the outcome.
The command succeeds only once the file is offsite: when the library reports it archived, or already archived.
A conflict, any failure, and a daemon that cannot be reached all fail the command, so postgres keeps the file and asks again.
The daemon reports progress while it uploads, and the command fails once two minutes pass without any; an upload that keeps making progress is never cut off.

> [!NOTE]
> Postgres archives one file at a time, so a handoff that never returns would stall archiving with no failure for the volume floor or the archive check to act on. Segments can be large, so the bound is on progress rather than on total time.

> [!NOTE]
> Counting a segment archived only once it is offsite keeps postgres's own record of archiving truthful, which is what alertd reports and alerts from.

The daemon archives a file only when it is in the WAL directory of a cluster a `postgresql` definition names, its name is one the library archives, and postgres has marked it ready for archiving; it refuses any other request.

> [!NOTE]
> Only postgres marks a file ready, and only once it is complete, so a request for a segment still being written cannot store a partial copy under the segment's name, which would conflict with the real one and stop archiving.

`archive_command` names the bestool binary the daemon itself runs from, by its full path.
Postgres runs the command through the platform's shell, `/bin/sh` on Linux and `cmd.exe` on Windows, and alertd quotes the binary's path and the file's path for that shell, so a path with spaces in it, such as one under `Program Files`, reaches bestool whole.

### Keeping the database's volume usable

When the handoff fails and the volume holding the cluster's WAL has less than 20% of its space free, `archive_command` succeeds without uploading the file, so postgres recycles it rather than keeping it.
The command checks this itself, so it holds when the daemon is the thing that is down.
While the handoff succeeds, nothing is given up however full the volume is.

> [!NOTE]
> WAL kept for an archive that cannot be reached grows until the volume fills, and the WAL normally shares its volume with the database, so a full volume takes the database down. A segment given up leaves a gap in the archive instead, and Canopy asks for a fresh base backup once archiving resumes after a gap.

> [!NOTE]
> 20% free is where alertd's `disk_free` check starts warning, so WAL kept for the archive never takes the volume past that line on its own.

## Reporting

alertd's status push to Canopy carries `wal_archives`, one entry for every cluster a `postgresql` backup definition names, so a cluster whose definition is removed drops out of the list.
A definition whose cluster's data directory cannot be found or read contributes no entry, since nothing names its archive.
Each entry carries the system identifier, the base backup type, the major version, the WAL segment size in bytes (left out at postgres's 16 MiB default) and the archiving state:

| State | When |
| --- | --- |
| `not-ready` | The cluster is one alertd does not prepare, with the reason in `not_ready_reason`. |
| `ready` | Canopy does not name the cluster, whether or not `archive_mode` has yet taken effect. |
| `waiting-restart` | Canopy names the cluster, and `archive_mode` takes effect at postgres's next restart. |
| `archiving` | Canopy names the cluster, and every segment it completes is handed to the daemon. |

While waiting on a restart or archiving, the entry also carries the cluster's current timeline, how far it has written WAL, the segment it is writing, and the last segment it archived with when it archived it.

While postgres is not running or cannot be reached, alertd reads the cluster's system identifier, timeline and segment size from its data directory and its state from its configuration files, and leaves out the positions only a running server reports.
A stopped cluster whose configuration turns `archive_mode` on reports `archiving` while Canopy names it, since it archives from the moment it starts.

> [!NOTE]
> Canopy stops naming a cluster that reports itself not ready, so a postgres outage reported as not ready would turn archiving off as postgres came back.

## The archive check

Every cluster a `postgresql` definition names is reported as a [Postgres application](../tamanu/subjects.md#identifying-a-subject), and carries the `wal_archive` check.
While Canopy does not name the cluster, the check passes.
While it does, the check reads postgres's archiver statistics, and fails as critical when either:

- every attempt to archive for more than ten minutes has failed, none succeeding;
- a segment has been given up to keep the volume usable since the last segment was archived.

It passes otherwise, including while `archive_mode` waits for a restart.
Where it cannot read the archiver statistics, because postgres is not running or cannot be reached, it reports broken with the reason, unless a segment has been given up, which it still fails as critical.

The check's detail carries the archiver's failure count, the last segment archived and the last that failed with when each happened, and the state reported for the cluster in `wal_archives`.

> [!NOTE]
> Postgres retries a failed segment about once a minute, so a single failed attempt that the next one clears does not raise anything.

> [!NOTE]
> A cluster waiting on a restart is shown as such in Canopy, from the state alertd reports, so the check does not repeat it.
