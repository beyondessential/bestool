# U4: host checks as a library

Specs: [CHK-HST](../../specs/tamanu/host-checks.md), [CHK-DTR](../../specs/tamanu/distrusted-roots.md), [SUBJ](../../specs/tamanu/subjects.md).

## Technical notes

- Gate the daemon, Postgres and Tamanu parts of `bestool-alertd` behind features so the host checks and the machine facts build without `tokio-postgres`, `bestool-postgres`, `bestool-tamanu` or the daemon runtime.
- `tailscale_config` and `munin` use `bestool_tamanu::systemd`; that module (or the part they need) has to move somewhere the host checks can depend on without `bestool-tamanu`.
- `server_info::gather` returns machine, Tamanu and Postgres facts together and calls `bestool_tamanu::server_info::{detect_node_version, detect_virtualisation}`. Split the machine facts into a gather of their own; `detect_virtualisation` moves with them.
- `MachineInfo::bestool_version` becomes optional and is left out when absent. Its doc comment wrongly says it answers whether the agent needs upgrading; it is information and statistics only.
- `distrusted_roots` reads Tamanu's Node trust stores through `bestool_tamanu`; how those reach the check without `bestool-tamanu` is still open (see below).
- Each host check splits into a public gather step and a public grade step; consumer inputs go to gather (or grade, for the subvolume predicate).
- `inodes`: leave out read-only mounts by the mount's read-only flag (catches squashfs, iso9660, erofs, which the kernel always mounts read-only), and remote mounts by the same test `df --local` applies (source of the form `host:path` or `//host/share`, plus network filesystem types).
- `btrfs`: absolute path of a subvolume = mount point + its path below the subvolume the mount is of (from mountinfo's root field); subvolumes outside every mounted subtree are unrecorded.
- `tailscale_config`: test for `enabled` alone locally; leave `bestool_tamanu::systemd::is_enabled` as it is, since `bestool tamanu status`/`start` rely on its current meaning.
- The broken rule turns these existing outcomes into broken: `disk_free` with no mount; `inodes` with `df` missing or failing to run; `time_sync` with `timedatectl`/`w32tm` failing or unparseable; `btrfs` with the tool missing while BTRFS is mounted, or every filesystem unreadable; `tailscale_config` on Windows with ForceDaemon unreadable and nothing else wrong; `distrusted_roots` with an unreadable store and no distrusted root trusted.

## Open questions

- How `distrusted_roots` gets the Tamanu (or other application) trust stores when built without `bestool-tamanu`.

## Explicitly rejected

- Excluding `inodes` filesystems by a fixed list of filesystem types: the read-only flag detects the read-only kinds.
- Grading an unreadable instance as skipped: Canopy reads a skipped result as a recovery.
- Making an instanced check broken when only some occurrences are unreadable: it would hide fresh grades of the readable ones.
- Seedling reporting under a source of its own, and a `/seedling` endpoint on alertd: alertd never runs on a Seedling host.

## Build steps

- [ ] Move or split the systemd helpers the host checks need out of `bestool-tamanu`
- [ ] Feature-gate the daemon, Postgres and Tamanu parts of `bestool-alertd`
- [ ] Split machine facts out of `server_info::gather`; make `bestool_version` optional
- [ ] Gather/grade split for each host check, with consumer inputs
- [ ] `disk_free`: consumer-supplied paths; broken with no mount
- [ ] `inodes`: leave out read-only, remote and consumer-named mounts; same exclusions in the `filesystems` fact; alertd and the doctor name `/var/lib/docker` and `/run/containerd`
- [ ] `btrfs`: recorded-subvolume predicate, `unrecorded_subvolumes` detail, broken when the tool is missing or nothing is readable
- [ ] `time_sync`, `tailscale_config`, `distrusted_roots`: broken where undetermined
- [ ] `tailscale_config`: only `enabled` counts
- [ ] Check the host-checks build alone (`cargo check -p bestool-alertd --no-default-features --features <host>`), plus a Windows GNU target
