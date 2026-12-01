//! Free space on the mounts holding the paths a consumer keeps its data under.
//!
//! spec: CHK-HST#disk-space

use std::path::{Path, PathBuf};

use sysinfo::Disks;

use crate::Stat;
use crate::check::{Check, Instance};

const NAME: &str = "disk_free";

const WARN_PCT_USED: f64 = 80.0;
const FAIL_PCT_USED: f64 = 95.0;

/// One mount holding at least one of the paths graded.
#[derive(Debug, Clone)]
pub struct Mount {
	/// Its mount point, which keys its instance.
	pub path: String,
	pub total: u64,
	pub free: u64,
}

/// The root of the system drive: `C:\` on Windows, `/` elsewhere.
pub fn system_root() -> PathBuf {
	if cfg!(windows) {
		PathBuf::from(r"C:\")
	} else {
		PathBuf::from("/")
	}
}

/// Gather and grade the mounts holding `paths`.
pub fn run(paths: &[PathBuf]) -> Check {
	grade(&gather(paths))
}

/// The filesystems holding `paths`, one per filesystem however many paths it
/// holds and through however many of its mounts, in the order the paths are
/// given.
pub fn gather(paths: &[PathBuf]) -> Vec<Mount> {
	let disks = Disks::new_with_refreshed_list();
	let known_as = filesystem_names();
	mounts_holding(paths, |path| {
		best_mount_for(&disks, path).map(|disk| Mount {
			path: known_as(disk.mount_point()).to_string_lossy().into_owned(),
			total: disk.total_space(),
			free: disk.available_space(),
		})
	})
}

/// The mount point each filesystem is known by, given any one of its mount
/// points (see [`known_as`](super::mountinfo::known_as)). Without the mount
/// table, a mount is known by its own mount point.
#[cfg(target_os = "linux")]
fn filesystem_names() -> impl Fn(&Path) -> PathBuf {
	let table = std::fs::read_to_string("/proc/self/mountinfo")
		.map(|text| super::mountinfo::parse(&text))
		.unwrap_or_default();
	move |point| known_by(&table, point)
}

#[cfg(not(target_os = "linux"))]
fn filesystem_names() -> impl Fn(&Path) -> PathBuf {
	Path::to_path_buf
}

#[cfg(any(target_os = "linux", test))]
fn known_by(table: &[super::mountinfo::Mount], point: &Path) -> PathBuf {
	super::mountinfo::at(table, point)
		.and_then(|mount| super::mountinfo::known_as(table, &mount.device))
		.unwrap_or(point)
		.to_path_buf()
}

fn mounts_holding(paths: &[PathBuf], mount_of: impl Fn(&Path) -> Option<Mount>) -> Vec<Mount> {
	let mut mounts: Vec<Mount> = Vec::new();
	for mount in paths.iter().filter_map(|path| mount_of(path)) {
		if !mounts.iter().any(|m| m.path == mount.path) {
			mounts.push(mount);
		}
	}
	mounts
}

/// One instance per mount, keyed by its path and graded on its own use. The
/// headline names the fullest. With no mount at all there is nothing to grade,
/// which is the check failing to determine anything rather than a finding.
pub fn grade(mounts: &[Mount]) -> Check {
	if mounts.is_empty() {
		return Check::broken(
			NAME,
			"no matching mount found",
			"no mount holds any of the paths to check",
		);
	}

	let mut worst_pct: f64 = 0.0;
	let mut worst_summary = String::new();
	let mut instances: Vec<Instance> = Vec::new();
	let mut stats: Vec<Stat> = Vec::new();

	for Mount {
		path: mount,
		total,
		free,
	} in mounts
	{
		let (total, free) = (*total, *free);
		let used = total.saturating_sub(free);
		let pct = if total > 0 {
			(used as f64 / total as f64) * 100.0
		} else {
			0.0
		};
		let reported = pct.round();
		let described = format!(
			"{reported:.0}% used ({} of {} free)",
			human_bytes(free),
			human_bytes(total)
		);
		if pct > worst_pct {
			worst_pct = pct;
			worst_summary = format!("{mount} {described}");
		}
		stats.push(
			Stat::gauge("free_bytes", free as f64)
				.group("bytes")
				.label("mount", mount.clone())
				.help("Free disk space"),
		);
		stats.push(
			Stat::gauge("total_bytes", total as f64)
				.group("bytes")
				.label("mount", mount.clone())
				.help("Total disk space"),
		);
		stats.push(
			Stat::gauge("percent_used", reported)
				.label("mount", mount.clone())
				.help("Disk used, percent"),
		);
		let instance = if pct >= FAIL_PCT_USED {
			Instance::fail(mount, format!("at or above {FAIL_PCT_USED}% used"))
		} else if pct >= WARN_PCT_USED {
			Instance::warning(mount, format!("at or above {WARN_PCT_USED}% used"))
		} else {
			Instance::pass(mount)
		};
		instances.push(
			instance
				.with_detail("mountpoint", mount.as_str())
				.with_detail("free_bytes", free)
				.with_detail("total_bytes", total)
				.with_detail("percent_used", reported),
		);
	}

	Check::instanced(NAME, worst_summary, instances).with_stats(stats)
}

fn best_mount_for<'a>(disks: &'a Disks, path: &Path) -> Option<&'a sysinfo::Disk> {
	disks
		.iter()
		.filter(|d| path.starts_with(d.mount_point()))
		.max_by_key(|d| d.mount_point().as_os_str().len())
}

fn human_bytes(b: u64) -> String {
	const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB", "PB"];
	let mut value = b as f64;
	let mut unit = 0;
	while value >= 1024.0 && unit < UNITS.len() - 1 {
		value /= 1024.0;
		unit += 1;
	}
	format!("{value:.1}{}", UNITS[unit])
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::check::CheckStatus;

	const GB: u64 = 1 << 30;

	fn mount(path: &str, used_pct: u64) -> Mount {
		Mount {
			path: path.into(),
			total: 100 * GB,
			free: (100 - used_pct) * GB,
		}
	}

	#[test]
	fn each_mount_is_graded_as_its_own_instance() {
		let check = grade(&[
			mount("/", 50),
			mount("/var/lib/tamanu", 82),
			mount("/srv", 96),
		]);
		let instances = check.instances.as_ref().expect("instanced");

		let status = |key: &str| &instances.iter().find(|i| i.key == key).unwrap().status;
		assert!(matches!(status("/"), CheckStatus::Pass));
		assert!(matches!(status("/var/lib/tamanu"), CheckStatus::Warning(_)));
		assert!(matches!(status("/srv"), CheckStatus::Fail(_)));

		assert!(matches!(check.status, CheckStatus::Fail(_)));
		assert!(
			check.summary.starts_with("/srv 96% used"),
			"{}",
			check.summary
		);

		let tamanu = instances
			.iter()
			.find(|i| i.key == "/var/lib/tamanu")
			.unwrap();
		assert_eq!(tamanu.detail["percent_used"], 82.0);
		assert_eq!(tamanu.detail["total_bytes"], 100 * GB);
	}

	#[test]
	fn no_mount_is_broken() {
		let check = grade(&[]);
		assert!(
			matches!(check.status, CheckStatus::Broken(_)),
			"{:?}",
			check.status
		);
	}

	#[test]
	fn paths_on_one_mount_make_one_instance() {
		let paths = [
			PathBuf::from("/"),
			PathBuf::from("/var/lib/seedling"),
			PathBuf::from("/srv/data"),
		];
		let mounts = mounts_holding(&paths, |path| {
			let on = if path.starts_with("/srv") {
				"/srv"
			} else {
				"/"
			};
			Some(mount(on, 10))
		});
		let keys: Vec<&str> = mounts.iter().map(|m| m.path.as_str()).collect();
		assert_eq!(keys, ["/", "/srv"]);
	}

	#[test]
	fn grades_on_the_unrounded_percentage() {
		let check = grade(&[Mount {
			path: "/".into(),
			total: 1000,
			free: 205,
		}]);
		assert!(
			matches!(check.status, CheckStatus::Pass),
			"{:?}",
			check.status
		);
		assert_eq!(check.instances.unwrap()[0].detail["percent_used"], 80.0);
	}

	#[test]
	fn a_filesystem_mounted_twice_is_known_by_its_shortest_mount_point() {
		let table = crate::host::mountinfo::parse(
			"1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
			 2 1 8:1 /var/lib/seedling /var/lib/seedling rw - ext4 /dev/sda1 rw\n\
			 3 1 8:2 / /srv rw - ext4 /dev/sdb1 rw\n",
		);
		assert_eq!(
			known_by(&table, Path::new("/var/lib/seedling")),
			Path::new("/")
		);
		assert_eq!(known_by(&table, Path::new("/srv")), Path::new("/srv"));
		assert_eq!(
			known_by(&table, Path::new("/unknown")),
			Path::new("/unknown")
		);
	}

	#[test]
	fn mounts_under_the_warning_line_pass() {
		let check = grade(&[mount("/", 10), mount("/data", 79)]);
		assert!(matches!(check.status, CheckStatus::Pass));
		assert_eq!(check.instances.unwrap().len(), 2);
	}
}
