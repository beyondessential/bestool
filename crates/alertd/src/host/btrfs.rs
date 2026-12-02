//! btrfs filesystem health.
//!
//! Auto-discovers mounted btrfs filesystems and flags the conditions that
//! precede a btrfs outage but stay invisible to plain `df`:
//!
//! - **Unallocated space low** — btrfs carves raw device space into data and
//!   metadata chunks on demand. Once unallocated space runs out it can't make
//!   new metadata chunks and hits ENOSPC even while `df` still shows free
//!   space.
//! - **Metadata allocation near full** — the used fraction of already-allocated
//!   metadata chunks; combined with low unallocated space this is the ENOSPC
//!   trap. (Data exhaustion shows up via the `disk_free` check instead.)
//! - **Unrecorded subvolume count** — a large backlog of subvolumes and
//!   snapshots nobody keeps track of slows commits and balance and eats
//!   metadata. The consumer says which subvolumes it keeps records of; those
//!   are its own to manage and don't count.
//! - **Device error counters** — non-zero `btrfs device stats` counters, an
//!   early sign of failing storage.
//!
//! Linux-only; skips elsewhere or when no btrfs filesystem is mounted, and is
//! broken when btrfs is mounted but the `btrfs` tool isn't installed or no
//! filesystem could be read. A filesystem that could not be read while others
//! could is a warning instance. Thresholds are deliberately conservative
//! starting points (see the consts below).
//!
//! spec: CHK-HST#btrfs

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Stat;
use crate::check::{Check, CheckStatus, Instance};

const NAME: &str = "btrfs";

/// Unallocated-space thresholds. btrfs needs ~1GiB unallocated to carve a new
/// data chunk and ~256MiB for metadata; dropping near that risks ENOSPC.
const UNALLOC_FAIL: u64 = 1 << 30; // 1 GiB
const UNALLOC_WARN: u64 = 3 * (1 << 30); // 3 GiB

/// Used fraction of allocated metadata chunks.
const METADATA_WARN_PCT: f64 = 90.0;
const METADATA_FAIL_PCT: f64 = 95.0;

/// Unrecorded subvolume/snapshot backlog. Tune per deployment if heavy snapshotting is
/// expected; these are starting points.
const SUBVOL_WARN: usize = 100;
const SUBVOL_FAIL: usize = 300;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Sev {
	Warn,
	Fail,
}

/// Gather and grade every mounted btrfs filesystem, counting the subvolumes
/// `is_recorded` does not claim.
pub async fn run(is_recorded: &(dyn Fn(&Path) -> bool + Sync)) -> Check {
	match gather().await {
		Ok(filesystems) => grade(&filesystems, is_recorded),
		Err(outcome) => outcome,
	}
}

/// One btrfs filesystem, as read through one of its mounts.
#[derive(Debug, Clone)]
pub struct Filesystem {
	/// The mount it was read through, which keys its instance.
	pub mount: PathBuf,
	/// What was read, or why it could not be.
	pub reading: Result<Reading, String>,
}

/// What one btrfs filesystem reported.
#[derive(Debug, Clone, Default)]
pub struct Reading {
	pub usage: Usage,
	/// Non-zero device error counters, by name.
	pub device_errors: Vec<(String, u64)>,
	pub subvolumes: Vec<Subvolume>,
}

/// One subvolume or snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Subvolume {
	/// Where it can be reached on this machine: one path per mount that
	/// reaches it, and none when no mount does.
	///
	/// spec: CHK-HST#subvolumes
	pub paths: Vec<PathBuf>,
}

/// Every distinct btrfs filesystem mounted, each read through and keyed by its
/// shortest mount point (see [`known_as`](super::mountinfo::known_as)).
#[cfg(target_os = "linux")]
pub async fn gather() -> Result<Vec<Filesystem>, Check> {
	let mounts = super::mountinfo::read().await.map_err(|err| {
		Check::broken(
			NAME,
			"mount table unreadable",
			format!("could not read /proc/self/mountinfo: {err}"),
		)
	})?;
	let devices = btrfs_devices(&mounts);
	let mut filesystems = Vec::with_capacity(devices.len());
	for device_mounts in devices {
		let Some(mount) =
			super::mountinfo::shortest(device_mounts.iter().map(|m| m.mount_point.as_path()))
		else {
			continue;
		};
		let mount = mount.to_path_buf();
		let reading = match inspect(&mount, &device_mounts).await {
			Ok(reading) => Ok(reading),
			Err(CmdErr::NotInstalled) => {
				return Err(Check::broken(
					NAME,
					"btrfs tool not installed",
					"btrfs filesystems are mounted but `btrfs` is not on PATH",
				));
			}
			Err(CmdErr::Failed(msg)) => Err(msg),
		};
		filesystems.push(Filesystem { mount, reading });
	}
	Ok(filesystems)
}

#[cfg(not(target_os = "linux"))]
pub async fn gather() -> Result<Vec<Filesystem>, Check> {
	Err(Check::skip(
		NAME,
		"not supported on this platform",
		"btrfs checks are Linux-only",
	))
}

/// The btrfs mounts, grouped by the filesystem they show (several subvolume
/// mounts of one filesystem are one group), in mount-table order.
#[cfg(any(target_os = "linux", test))]
fn btrfs_devices(mounts: &[super::mountinfo::Mount]) -> Vec<Vec<super::mountinfo::Mount>> {
	let mut devices: Vec<Vec<super::mountinfo::Mount>> = Vec::new();
	for mount in mounts.iter().filter(|m| m.fs_type == "btrfs") {
		match devices.iter_mut().find(|d| d[0].device == mount.device) {
			Some(group) => group.push(mount.clone()),
			None => devices.push(vec![mount.clone()]),
		}
	}
	devices
}

/// One instance per filesystem, keyed by its mount point, so one filling up is
/// graded and silenced without quieting the others. With no filesystem at all
/// the check does not apply to this machine, and skips; when not one of them
/// could be read it could not determine anything, and is broken.
pub fn grade(filesystems: &[Filesystem], is_recorded: &dyn Fn(&Path) -> bool) -> Check {
	if filesystems.is_empty() {
		return Check::skip(
			NAME,
			"no btrfs filesystems mounted",
			"nothing to check on this host",
		);
	}

	let unreadable: Vec<String> = filesystems
		.iter()
		.filter_map(|fs| {
			fs.reading
				.as_ref()
				.err()
				.map(|err| format!("{}: {err}", fs.mount.display()))
		})
		.collect();
	if unreadable.len() == filesystems.len() {
		return Check::broken(
			NAME,
			"no btrfs filesystem could be read",
			unreadable.join("; "),
		);
	}

	let mut instances: Vec<Instance> = Vec::new();
	let mut stats: Vec<Stat> = Vec::new();
	for fs in filesystems {
		let label = fs.mount.display().to_string();
		match &fs.reading {
			Ok(reading) => {
				let (instance, fs_stats) = grade_filesystem(&label, reading, is_recorded);
				instances.push(instance);
				stats.extend(fs_stats);
			}
			// One filesystem that could not be read is not the whole check
			// failing to run.
			Err(msg) => instances.push(
				Instance::warning(&label, msg)
					.with_detail("mountpoint", label.as_str())
					.with_detail("error", msg.as_str()),
			),
		}
	}

	let count = filesystems.len();
	let degraded = instances
		.iter()
		.any(|i| !matches!(i.status, CheckStatus::Pass));
	let summary = if degraded {
		format!("{count} btrfs filesystem(s) checked")
	} else {
		format!("{count} btrfs filesystem(s) healthy")
	};
	Check::instanced(NAME, summary, instances).with_stats(stats)
}

#[cfg_attr(
	not(target_os = "linux"),
	expect(dead_code, reason = "btrfs is only read on Linux")
)]
enum CmdErr {
	NotInstalled,
	Failed(String),
}

#[cfg(target_os = "linux")]
async fn btrfs_cmd(args: &[&str]) -> Result<String, CmdErr> {
	// device stats / subvolume list need CAP_SYS_ADMIN; elevate when not root so
	// an interactive run still collects, matching the root daemon sweep.
	use super::CommandError;

	let mut cmd = super::privileged("btrfs");
	cmd.args(args);
	match super::output(cmd).await {
		Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).into_owned()),
		Ok(o) => Err(CmdErr::Failed(format!(
			"`btrfs {}` exited {}: {}",
			args.join(" "),
			o.status,
			String::from_utf8_lossy(&o.stderr).trim()
		))),
		Err(CommandError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
			Err(CmdErr::NotInstalled)
		}
		Err(e @ CommandError::TimedOut(_)) => {
			Err(CmdErr::Failed(format!("`btrfs {}` {e}", args.join(" "))))
		}
		Err(e @ CommandError::Io(_)) => Err(CmdErr::Failed(format!(
			"could not run `btrfs {}`: {e}",
			args.join(" ")
		))),
	}
}

#[cfg(target_os = "linux")]
async fn inspect(mount: &Path, mounts: &[super::mountinfo::Mount]) -> Result<Reading, CmdErr> {
	let mount_str = mount.to_string_lossy().into_owned();
	let usage = parse_usage(&btrfs_cmd(&["filesystem", "usage", "--raw", &mount_str]).await?)
		.map_err(CmdErr::Failed)?;
	let device_errors = parse_device_errors(&btrfs_cmd(&["device", "stats", &mount_str]).await?);
	let subvolumes = parse_subvolumes(&btrfs_cmd(&["subvolume", "list", &mount_str]).await?)
		.into_iter()
		.map(|path| Subvolume {
			paths: reachable_at(&path, mounts),
		})
		.collect();
	Ok(Reading {
		usage,
		device_errors,
		subvolumes,
	})
}

/// Where a subvolume at `path` below the filesystem's top level can be reached:
/// for each mount whose shown directory holds it, that mount's mount point
/// joined to the subvolume's path below that directory.
///
/// A mount of the subvolume itself reaches it at the mount point alone, which
/// is given as the mount point names it: joining the empty remainder would
/// leave a trailing separator, and a consumer comparing the path as text would
/// not recognise its own subvolume.
///
/// spec: CHK-HST#subvolumes
#[cfg(any(target_os = "linux", test))]
fn reachable_at(path: &str, mounts: &[super::mountinfo::Mount]) -> Vec<PathBuf> {
	let in_fs = Path::new("/").join(path);
	mounts
		.iter()
		.filter_map(|mount| {
			in_fs.strip_prefix(&mount.root).ok().map(|below| {
				if below.as_os_str().is_empty() {
					mount.mount_point.clone()
				} else {
					mount.mount_point.join(below)
				}
			})
		})
		.collect()
}

fn grade_filesystem(
	label: &str,
	reading: &Reading,
	is_recorded: &dyn Fn(&Path) -> bool,
) -> (Instance, Vec<Stat>) {
	let Reading {
		usage,
		device_errors: errors,
		subvolumes,
	} = reading;
	let subvols = subvolumes.len();
	let unrecorded = subvolumes
		.iter()
		.filter(|subvolume| !subvolume.paths.iter().any(|path| is_recorded(path)))
		.count();

	let mut findings = Vec::new();

	if usage.device_unallocated < UNALLOC_FAIL {
		findings.push((
			Sev::Fail,
			format!(
				"only {} unallocated (btrfs can't allocate new chunks)",
				gib(usage.device_unallocated)
			),
		));
	} else if usage.device_unallocated < UNALLOC_WARN {
		findings.push((
			Sev::Warn,
			format!("{} unallocated", gib(usage.device_unallocated)),
		));
	}

	let meta_pct = pct(usage.metadata_used, usage.metadata_size);
	if meta_pct >= METADATA_FAIL_PCT {
		findings.push((
			Sev::Fail,
			format!("metadata {meta_pct:.0}% of allocated chunks used"),
		));
	} else if meta_pct >= METADATA_WARN_PCT {
		findings.push((
			Sev::Warn,
			format!("metadata {meta_pct:.0}% of allocated chunks used"),
		));
	}

	if unrecorded > SUBVOL_FAIL {
		findings.push((
			Sev::Fail,
			format!("{unrecorded} unrecorded subvolumes/snapshots"),
		));
	} else if unrecorded > SUBVOL_WARN {
		findings.push((
			Sev::Warn,
			format!("{unrecorded} unrecorded subvolumes/snapshots"),
		));
	}

	if !errors.is_empty() {
		let listed = errors
			.iter()
			.map(|(k, v)| format!("{k}={v}"))
			.collect::<Vec<_>>()
			.join(", ");
		findings.push((Sev::Warn, format!("device errors ({listed})")));
	}

	let device_errors_total: u64 = errors.iter().map(|(_, v)| *v).sum();
	let stats = vec![
		Stat::gauge("device_unallocated_bytes", usage.device_unallocated as f64)
			.label("mount", label.to_string())
			.help("Unallocated btrfs space"),
		Stat::gauge("metadata_percent", meta_pct)
			.label("mount", label.to_string())
			.help("btrfs metadata chunk usage, percent"),
		Stat::gauge("subvolumes", subvols as f64)
			.label("mount", label.to_string())
			.help("btrfs subvolumes/snapshots"),
		Stat::gauge("unrecorded_subvolumes", unrecorded as f64)
			.label("mount", label.to_string())
			.help("btrfs subvolumes/snapshots the consumer keeps no record of"),
		Stat::gauge("device_errors", device_errors_total as f64)
			.label("mount", label.to_string())
			.help("btrfs device error counters (sum)"),
	];

	let detail = json!({
		"mountpoint": label,
		"device_size": usage.device_size,
		"device_unallocated": usage.device_unallocated,
		"metadata_size": usage.metadata_size,
		"metadata_used": usage.metadata_used,
		"metadata_pct": meta_pct,
		"subvolumes": subvols,
		"unrecorded_subvolumes": unrecorded,
		"device_errors": errors
			.iter()
			.map(|(k, v)| json!({ "counter": k, "value": v }))
			.collect::<Vec<_>>(),
	});

	(instance_of(label, &findings, detail), stats)
}

/// A filesystem's instance: the worst of its findings, all of them as the
/// reason.
fn instance_of(mount: &str, findings: &[(Sev, String)], detail: Value) -> Instance {
	let reasons = findings
		.iter()
		.map(|(_, m)| m.as_str())
		.collect::<Vec<_>>()
		.join("; ");
	match findings.iter().map(|(s, _)| *s).max() {
		Some(Sev::Fail) => Instance::fail(mount, reasons),
		Some(Sev::Warn) => Instance::warning(mount, reasons),
		None => Instance::pass(mount),
	}
	.with_details(detail)
}

fn pct(used: u64, size: u64) -> f64 {
	if size == 0 {
		0.0
	} else {
		used as f64 / size as f64 * 100.0
	}
}

fn gib(bytes: u64) -> String {
	format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
}

/// The space figures of one filesystem, in bytes.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Usage {
	pub device_size: u64,
	pub device_unallocated: u64,
	pub metadata_size: u64,
	pub metadata_used: u64,
}

/// Parse the relevant figures out of `btrfs filesystem usage --raw`. With
/// `--raw`, every value is a plain byte count, so we just pull the labelled
/// numbers; the overall block is `Label: <bytes>` and the block-group lines are
/// `Metadata,<profile>: Size:<bytes>, Used:<bytes>`. A figure that is missing
/// or not a number makes the output unreadable, rather than reading as zero.
#[cfg(any(target_os = "linux", test))]
fn parse_usage(out: &str) -> Result<Usage, String> {
	let (mut size, mut unallocated, mut metadata) = (None, None, None);
	for line in out.lines() {
		let line = line.trim();
		if let Some(rest) = line.strip_prefix("Device size:") {
			size = first_u64(rest);
		} else if let Some(rest) = line.strip_prefix("Device unallocated:") {
			unallocated = first_u64(rest);
		} else if line.starts_with("Metadata,") {
			metadata = field_u64(line, "Size:").zip(field_u64(line, "Used:"));
		}
	}
	let missing = |what: &str| format!("`btrfs filesystem usage` gave no {what}");
	let (metadata_size, metadata_used) = metadata.ok_or_else(|| missing("metadata figures"))?;
	Ok(Usage {
		device_size: size.ok_or_else(|| missing("device size"))?,
		device_unallocated: unallocated.ok_or_else(|| missing("unallocated space"))?,
		metadata_size,
		metadata_used,
	})
}

/// First whitespace-separated integer in `s` (trailing comma tolerated).
#[cfg(any(target_os = "linux", test))]
fn first_u64(s: &str) -> Option<u64> {
	s.split_whitespace()
		.next()
		.map(|t| t.trim_end_matches(','))
		.and_then(|t| t.parse().ok())
}

/// Integer immediately following `key` in `line` (e.g. `Size:` → the bytes).
#[cfg(any(target_os = "linux", test))]
fn field_u64(line: &str, key: &str) -> Option<u64> {
	line.find(key)
		.map(|i| &line[i + key.len()..])
		.and_then(|rest| {
			rest.trim_start()
				.split(|c: char| c == ',' || c.is_whitespace())
				.next()
				.filter(|t| !t.is_empty())
				.and_then(|t| t.parse().ok())
		})
}

/// Non-zero counters from `btrfs device stats`, lines like
/// `[/dev/sdb].write_io_errs    0`.
#[cfg(any(target_os = "linux", test))]
fn parse_device_errors(out: &str) -> Vec<(String, u64)> {
	let mut found = Vec::new();
	for line in out.lines() {
		let mut parts = line.split_whitespace();
		if let (Some(name), Some(value)) = (parts.next(), parts.next())
			&& let Ok(v) = value.parse::<u64>()
			&& v > 0
		{
			found.push((name.to_string(), v));
		}
	}
	found
}

/// The path below the filesystem's top level of each subvolume or snapshot in
/// `btrfs subvolume list`, lines like `ID 256 gen 9 top level 5 path home`.
#[cfg(any(target_os = "linux", test))]
fn parse_subvolumes(out: &str) -> Vec<String> {
	out.lines()
		.filter_map(|line| line.split_once(" path ").map(|(_, path)| path))
		.map(|path| path.strip_prefix("<FS_TREE>/").unwrap_or(path).to_string())
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_filesystem_is_an_instance_keyed_by_its_mount_point() {
		let detail = json!({"mountpoint": "/data", "subvolumes": 7});

		let clean = instance_of("/data", &[], detail.clone());
		assert_eq!(clean.key, "/data");
		assert!(matches!(clean.status, CheckStatus::Pass));
		assert_eq!(clean.detail["subvolumes"], 7);

		let worst = instance_of(
			"/data",
			&[
				(Sev::Warn, "device errors (x=1)".into()),
				(Sev::Fail, "metadata 99% of allocated chunks used".into()),
			],
			detail,
		);
		assert!(matches!(&worst.status, CheckStatus::Fail(r)
			if r == "device errors (x=1); metadata 99% of allocated chunks used"));
	}

	const USAGE: &str = "Overall:\n    Device size:\t\t\t  500107862016\n    Device allocated:\t\t\t  53687091200\n    Device unallocated:\t\t\t  446420770816\n    Device missing:\t\t\t             0\n    Used:\t\t\t\t  50000000000\n    Free (estimated):\t\t\t  448000000000\n\nData,single: Size:50000000000, Used:49000000000\nMetadata,single: Size:3221225472, Used:2000000000\nSystem,single: Size:33554432, Used:16384\n";

	#[test]
	fn parses_usage_raw() {
		let u = parse_usage(USAGE).unwrap();
		assert_eq!(u.device_size, 500107862016);
		assert_eq!(u.device_unallocated, 446420770816);
		assert_eq!(u.metadata_size, 3221225472);
		assert_eq!(u.metadata_used, 2000000000);
	}

	#[test]
	fn metadata_pct_from_usage() {
		let u = parse_usage(USAGE).unwrap();
		// 2.0e9 / 3.22e9 ≈ 62%
		assert!((pct(u.metadata_used, u.metadata_size) - 62.0).abs() < 2.0);
	}

	#[test]
	fn usage_missing_a_figure_is_unreadable() {
		let without_unallocated: String = USAGE
			.lines()
			.filter(|line| !line.contains("Device unallocated"))
			.map(|line| format!("{line}\n"))
			.collect();
		let err = parse_usage(&without_unallocated).unwrap_err();
		assert!(err.contains("unallocated"), "{err}");
		assert!(parse_usage("garbage\n").is_err());
	}

	#[test]
	fn device_errors_only_nonzero() {
		let out = "[/dev/sdb].write_io_errs    0\n[/dev/sdb].read_io_errs     0\n[/dev/sdb].flush_io_errs    0\n[/dev/sdb].corruption_errs  4\n[/dev/sdb].generation_errs  0\n";
		let errs = parse_device_errors(out);
		assert_eq!(errs, vec![("[/dev/sdb].corruption_errs".to_string(), 4)]);
	}

	#[test]
	fn device_errors_all_clean() {
		let out = "[/dev/sdb].write_io_errs    0\n[/dev/sdb].corruption_errs  0\n";
		assert!(parse_device_errors(out).is_empty());
	}

	#[test]
	fn lists_subvolume_paths() {
		let out = "ID 256 gen 9 top level 5 path home\n\
		           ID 257 gen 9 top level 5 path snapshots/a b\n\
		           ID 258 gen 9 top level 5 path <FS_TREE>/@\n\n";
		assert_eq!(parse_subvolumes(out), ["home", "snapshots/a b", "@"]);
	}

	const MOUNTINFO: &str = "\
		22 1 0:21 /@ / rw - btrfs /dev/sda2 rw,subvol=/@\n\
		23 22 0:21 /@data /var/lib/seedling rw - btrfs /dev/sda2 rw,subvol=/@data\n\
		24 22 0:30 / /backup rw - btrfs /dev/sdb1 rw\n\
		25 22 8:1 / /boot rw - ext4 /dev/sda1 rw\n";

	#[test]
	fn groups_mounts_by_filesystem() {
		let mounts = crate::host::mountinfo::parse(MOUNTINFO);
		let devices = btrfs_devices(&mounts);
		let first: Vec<&str> = devices
			.iter()
			.map(|d| d[0].mount_point.to_str().unwrap())
			.collect();
		assert_eq!(first, ["/", "/backup"]);
		assert_eq!(devices[0].len(), 2);
	}

	#[test]
	fn a_subvolume_is_reached_through_each_mount_above_it() {
		let mounts = crate::host::mountinfo::parse(MOUNTINFO);
		let sda = &btrfs_devices(&mounts)[0];
		assert_eq!(
			reachable_at("@data/volumes/pg", sda),
			[PathBuf::from("/var/lib/seedling/volumes/pg")]
		);
		assert_eq!(reachable_at("@/home", sda), [PathBuf::from("/home")]);
		assert!(reachable_at("@snapshots/1", sda).is_empty());
	}

	#[test]
	fn a_subvolume_mounted_at_its_own_root_is_reached_at_the_mount_point() {
		let mounts = crate::host::mountinfo::parse(MOUNTINFO);
		let sda = &btrfs_devices(&mounts)[0];
		// As text, so a trailing separator is caught: comparing as paths would
		// accept one, and a consumer holding its records as strings would not.
		let reached = reachable_at("@data", sda);
		let reached: Vec<&str> = reached.iter().map(|path| path.to_str().unwrap()).collect();
		assert_eq!(reached, ["/var/lib/seedling"]);
	}

	fn filesystem(mount: &str, subvolumes: &[&str]) -> Filesystem {
		Filesystem {
			mount: mount.into(),
			reading: Ok(Reading {
				usage: parse_usage(USAGE).unwrap(),
				device_errors: Vec::new(),
				subvolumes: subvolumes
					.iter()
					.map(|path| Subvolume {
						paths: vec![PathBuf::from(path)],
					})
					.collect(),
			}),
		}
	}

	#[test]
	fn only_unrecorded_subvolumes_count_against_a_filesystem() {
		let paths: Vec<String> = (0..150).map(|i| format!("/data/volumes/{i}")).collect();
		let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
		let fs = [filesystem("/data", &paths)];

		let recorded = grade(&fs, &|path| path.starts_with("/data/volumes"));
		let instance = &recorded.instances.as_ref().unwrap()[0];
		assert!(matches!(instance.status, CheckStatus::Pass));
		assert_eq!(instance.detail["subvolumes"], 150);
		assert_eq!(instance.detail["unrecorded_subvolumes"], 0);

		let unrecorded = grade(&fs, &|_| false);
		let instance = &unrecorded.instances.as_ref().unwrap()[0];
		assert!(matches!(instance.status, CheckStatus::Warning(_)));
		assert_eq!(instance.detail["unrecorded_subvolumes"], 150);
	}

	#[test]
	fn an_unreadable_filesystem_beside_a_readable_one_is_a_warning_instance() {
		let fs = [
			filesystem("/data", &[]),
			Filesystem {
				mount: "/backup".into(),
				reading: Err("`btrfs device stats` exited 1".into()),
			},
		];
		let check = grade(&fs, &|_| false);
		let instances = check.instances.as_ref().unwrap();
		assert!(matches!(instances[0].status, CheckStatus::Pass));
		assert!(matches!(instances[1].status, CheckStatus::Warning(_)));
		assert_eq!(
			instances[1].detail["error"],
			"`btrfs device stats` exited 1"
		);
	}

	#[test]
	fn no_filesystem_at_all_is_skipped() {
		// Not an empty instance set, which Canopy reads as everything having
		// recovered.
		let check = grade(&[], &|_| false);
		assert!(check.status.is_skip());
		assert!(check.instances.is_none());
	}

	#[test]
	fn no_readable_filesystem_is_broken() {
		let fs = [Filesystem {
			mount: "/data".into(),
			reading: Err("`btrfs filesystem usage` exited 1".into()),
		}];
		let check = grade(&fs, &|_| false);
		assert!(matches!(check.status, CheckStatus::Broken(_)));
		assert!(check.instances.is_none());
	}

	#[test]
	fn pct_zero_size_is_zero() {
		assert_eq!(pct(100, 0), 0.0);
	}
}
