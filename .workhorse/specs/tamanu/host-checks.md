---
id: CHK-HST
---

# Host checks

Applies to the checks that grade the machine itself (`disk_free`, `disk_encryption`, `inodes`, `memory`, `load`, `btrfs`, `time_sync`, `distrusted_roots`, `tailscale_config` and `munin`), the inputs a consumer supplies to them, and how each grades what it reads.
They follow the conventions in [CHK](healthchecks.md) and report for the machine, as described in [SUBJ](subjects.md).

## Consumers

The host checks are graded by more than one consumer: the alertd daemon and the doctor on a host running Tamanu, and the Seedling orchestrator on a host it manages.
Each consumer reports under the same check names, with the same grading and the same detail fields, so Canopy grades a machine the same whichever consumer reported it.

A host check gathers its readings and grades them as two separate steps, each available to a consumer.
A consumer supplies the inputs that depend on the software it runs, as each check below describes, and every other reading the check gathers for itself.

> [!NOTE]
> Seedling grades its host with these checks rather than its own, so the two consumers cannot drift apart in what counts as a full disk or a misconfigured service.

## Undetermined results

A host check that does not apply to the machine reports skipped: the platform is one it does not run on, or the thing it grades is not present, such as Tailscale not being installed or no BTRFS filesystem being mounted.

A host check that applies but cannot determine its result reports broken, with a reason saying what could not be read.
This includes a source it reads being missing, failing, refusing it for want of privilege, not answering in time, or returning output it cannot interpret.
A command a host check runs that does not answer in time is stopped, so a command that hangs, such as one reading a stale network mount, holds neither the check nor the consumer that asked.

A check that finds a problem in what it could read reports that problem, whatever else it could not read.
One that finds no problem in what it could read, but could not read all it grades, reports broken rather than passed.

An instanced host check that could read some of its occurrences reports each one it could not read as a warning instance with the error in its detail, as [CHK](healthchecks.md#instances) describes.
One that could read none of them reports broken.

> [!NOTE]
> Canopy never clears a check's last definite result on a broken report, and presents the check as broken rather than as a finding about the machine.
> By default Canopy still counts brokenness as a warning, and a policy can grade it up or down.
> A skipped report, by contrast, counts as a recovery, and a warning is read as a problem with the machine, so neither suits a check that could not tell.

## Filesystems mounted more than once

A filesystem mounted at several points, through bind mounts or mounts of its subvolumes, is one filesystem to the `disk_free`, `disk_encryption` and `btrfs` checks and to the machine's [filesystems fact](subjects.md#reported-facts).
Each reports it once, keyed by its shortest mount point, with ties broken by byte order.

> [!NOTE]
> Keying by the shortest mount point rather than the first one listed keeps an instance's key the same however the mount table happens to order the mounts.

## Disk space

The `disk_free` check grades the mounts holding a set of paths the consumer supplies.
The alertd daemon and the doctor supply the root of the system drive and, where a Tamanu install is found on disk, its root.
Seedling supplies the root of the system drive and its data directory.

Each path is graded on the filesystem holding it, as one instance keyed as [a filesystem mounted more than once](#filesystems-mounted-more-than-once) is.
Paths on the same filesystem make one instance, including paths reached through different mounts of it.

When no mount holds any of the paths, the check reports broken.

## Disk encryption

The `disk_encryption` check grades whether the storage beneath the filesystems holding the same paths as [disk space](#disk-space) is encrypted at rest.
Each filesystem is one instance, keyed as [a filesystem mounted more than once](#filesystems-mounted-more-than-once) is.

On Linux, a filesystem counts as encrypted when every device beneath it sits on a LUKS volume, whatever is stacked between them; one spanning an encrypted and a plain device does not.
Its instance carries how that volume is unlocked at boot, as `unlock`: `tpm`, `keyfile`, or `empty` for an empty passphrase, where the machine's crypttab names one, else `unknown`.
The `unlock` is what the crypttab declares; the volume's key slots are not read, so a key left enrolled beside the declared one is not seen.
On Windows, a drive counts as encrypted when BitLocker protection is on; a drive whose protection is suspended, or a machine without BitLocker, counts as not encrypted.

An encrypted filesystem passes, with `encryption` in its detail naming `luks` or `bitlocker`.
One that is not encrypted is a warning.

On an EC2 instance the check skips, since its volumes are encrypted beneath the machine, where it cannot see them.

> [!NOTE]
> Tamanu's device records carry a storage encryption status for mobile devices only.
> A mobile device has no connection to Canopy, so central is the one place it can report.
> A server reads its own disks and reports them here, and its device record stays without a status.

> [!NOTE]
> A keyfile or empty-passphrase unlock still passes, though either leaves the disk readable to whoever holds it.
> The BES Linux images ship with the empty passphrase, so the unlock is reported for Canopy policy to grade and this check leaves it ungraded.

## Inodes

The `inodes` check grades every mounted filesystem that keeps a fixed count of inodes, as one instance per filesystem keyed by its mount point.

It leaves out:

- a filesystem that reports no inode count, such as BTRFS, which allocates inodes as it needs them;
- a filesystem mounted read-only, since nothing on the machine can use up its inodes while it is so mounted;
- a filesystem served from another host, whose inodes are that host's to run out of;
- a mount the consumer names, either by its mount point or by a directory every mount under which is left out.

> [!NOTE]
> Read-only images such as snap packages report no free inodes at all, so counting them would fail the check on every run without anything being wrong.

The alertd daemon and the doctor name the mounts under `/var/lib/docker` and `/run/containerd`.
Seedling names the mounts it makes for its containers.
The machine's [filesystems fact](subjects.md) leaves out the same mounts the consumer names here.

> [!NOTE]
> A container's root is a mount whose inode counts are those of the filesystem beneath it, so counting each container would repeat that filesystem once per container.

## BTRFS

The `btrfs` check grades each mounted BTRFS filesystem as one instance, keyed as [a filesystem mounted more than once](#filesystems-mounted-more-than-once) is.
When BTRFS filesystems are mounted but the tool the check reads them with is missing, the check reports broken.

### Subvolumes

The check counts the subvolumes and snapshots on each filesystem, and grades the filesystem on how many of them are unrecorded.
The consumer says whether a subvolume is recorded, given its absolute path.
A subvolume's absolute path is the mount point of a mount that reaches it, joined to its path below the subvolume that mount is of.
A subvolume no mount reaches has no absolute path and is unrecorded.

The alertd daemon and the doctor treat every subvolume as unrecorded.
Seedling counts as recorded the subvolumes it holds volumes in.

An instance's detail carries both the total count, as `subvolumes`, and the unrecorded count, as `unrecorded_subvolumes`.

> [!NOTE]
> Subvolumes a consumer creates and removes itself are not a backlog left behind, so only those it does not know about count against the filesystem.

## Clock synchronisation

When the machine's time service cannot be queried, or its answer cannot be interpreted, the `time_sync` check reports broken.

## Distrusted roots

The `distrusted_roots` check is specified in [CHK-DTR](distrusted-roots.md).

## Tailscale boot configuration

On Linux, the `tailscale_config` check counts the Tailscale daemon's service as starting at boot only when it is enabled persistently.
A service enabled only until the next reboot does not count, and the check fails as for one not enabled at all.

On Windows, whether Tailscale runs unattended is one of the readings the check grades, so when it cannot be read and nothing else is wrong, the check reports broken.
