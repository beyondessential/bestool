//! Inode exhaustion.
//!
//! Fixed-inode filesystems (ext4, xfs, vfat, tmpfs, …) carve a set number of
//! inodes at mkfs time; a workload that creates lots of small files can run out
//! of inodes while `df` still shows free bytes, and writes then fail with
//! ENOSPC. btrfs allocates inodes dynamically and reports no meaningful inode
//! count, so it's excluded here (its space pressure is covered by the `btrfs`
//! check); any filesystem `df` reports with a zero inode total is skipped for
//! the same reason.
//!
//! Linux-only: reads `df -P -i -T -l`, which lists local filesystems alone,
//! and the mount table for which of them are mounted read-only.
//!
//! spec: CHK-HST#inodes

use std::path::PathBuf;

use crate::Stat;
use crate::check::{Check, Instance};

const NAME: &str = "inodes";

const WARN_PCT: f64 = 85.0;
const FAIL_PCT: f64 = 95.0;

/// Gather and grade every inode-counted filesystem not in `excluded`.
pub async fn run(excluded: &[PathBuf]) -> Check {
	match gather(excluded).await {
		Ok(filesystems) => grade(&filesystems),
		Err(outcome) => outcome,
	}
}

/// The local, writable, inode-counted filesystems, less the mounts `excluded`
/// names (see [`is_excluded_mount`](super::is_excluded_mount)).
#[cfg(target_os = "linux")]
pub async fn gather(excluded: &[PathBuf]) -> Result<Vec<FsInodes>, Check> {
	use tokio::process::Command;

	use super::CommandError;

	let mut df = Command::new("df");
	df.args(["-P", "-i", "-T", "-l"]);
	let output = match super::output(df).await {
		Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
		Ok(o) => {
			return Err(Check::broken(
				NAME,
				"df failed",
				format!(
					"`df -PiTl` exited {}: {}",
					o.status,
					String::from_utf8_lossy(&o.stderr).trim()
				),
			));
		}
		Err(e @ CommandError::TimedOut(_)) => {
			return Err(Check::broken(
				NAME,
				"df did not answer",
				format!("`df -PiTl` {e}"),
			));
		}
		Err(e @ CommandError::Io(_)) => {
			return Err(Check::broken(
				NAME,
				"df unavailable",
				format!("could not run df: {e}"),
			));
		}
	};

	let mounts = super::mountinfo::read().await.map_err(|err| {
		Check::broken(
			NAME,
			"mount table unreadable",
			format!("could not read /proc/self/mountinfo: {err}"),
		)
	})?;

	let filesystems = select(parse_df(&output), &mounts, excluded);
	if filesystems.is_empty() {
		return Err(Check::skip(
			NAME,
			"no inode-counted filesystems",
			"no local, writable filesystem with a fixed inode count is mounted",
		));
	}
	Ok(filesystems)
}

#[cfg(not(target_os = "linux"))]
pub async fn gather(_excluded: &[PathBuf]) -> Result<Vec<FsInodes>, Check> {
	Err(Check::skip(
		NAME,
		"not supported on this platform",
		"inode accounting is read from Linux `df`",
	))
}

/// Drop the read-only mounts, whose inodes nothing on this machine can use up,
/// and the ones the consumer leaves out. A mount point mounted over several
/// times is as its topmost mount says, which is the one `df` reports.
#[cfg(any(target_os = "linux", test))]
fn select(
	filesystems: Vec<FsInodes>,
	mounts: &[super::mountinfo::Mount],
	excluded: &[PathBuf],
) -> Vec<FsInodes> {
	filesystems
		.into_iter()
		.filter(|fs| {
			let mount = std::path::Path::new(&fs.mount);
			let read_only = super::mountinfo::at(mounts, mount).is_some_and(|m| m.read_only);
			!read_only && !super::is_excluded_mount(mount, excluded)
		})
		.collect()
}

/// One instance per filesystem, keyed by its mount point, each graded on its own
/// inode use. The headline names the fullest.
pub fn grade(filesystems: &[FsInodes]) -> Check {
	let mut worst_pct = 0.0_f64;
	let mut worst: Option<String> = None;
	let mut instances = Vec::new();
	let mut stats = Vec::new();
	for fs in filesystems {
		let pct = fs.pct_used();
		let described = format!(
			"{pct:.0}% inodes used ({} of {} free) on {}",
			fs.total - fs.used,
			fs.total,
			fs.fstype,
		);
		if pct > worst_pct {
			worst_pct = pct;
			worst = Some(format!("{} {described}", fs.mount));
		}
		stats.push(
			Stat::gauge("percent_used", pct.round())
				.label("mount", fs.mount.clone())
				.help("Inodes used, percent"),
		);
		stats.push(
			Stat::gauge("inodes_used", fs.used as f64)
				.label("mount", fs.mount.clone())
				.help("Inodes in use"),
		);
		let instance = if pct >= FAIL_PCT {
			Instance::fail(&fs.mount, described)
		} else if pct >= WARN_PCT {
			Instance::warning(&fs.mount, described)
		} else {
			Instance::pass(&fs.mount)
		};
		instances.push(
			instance
				.with_detail("mountpoint", fs.mount.as_str())
				.with_detail("fstype", fs.fstype.as_str())
				.with_detail("inodes_total", fs.total)
				.with_detail("inodes_used", fs.used)
				.with_detail("percent_used", pct.round()),
		);
	}

	let summary = worst.unwrap_or_else(|| format!("{} filesystem(s) OK", filesystems.len()));
	Check::instanced(NAME, summary, instances).with_stats(stats)
}

/// One filesystem's inode use.
#[derive(Debug, Clone)]
pub struct FsInodes {
	/// Its mount point, which keys its instance.
	pub mount: String,
	pub fstype: String,
	pub total: u64,
	pub used: u64,
}

impl FsInodes {
	fn pct_used(&self) -> f64 {
		if self.total == 0 {
			0.0
		} else {
			self.used as f64 / self.total as f64 * 100.0
		}
	}
}

/// Parse `df -P -i -T`. Columns are
/// `Filesystem Type Inodes IUsed IFree IUse% Mounted on`; the mountpoint is
/// last and may contain spaces, so it's rejoined from the remaining fields.
/// btrfs and any filesystem reporting a zero inode total are dropped.
///
/// `df` prints a mount point as it reads, undoing the octal escapes the kernel
/// writes it with, so a path here holds its spaces literally and matches one
/// from the mount table, which [`mountinfo`](super::mountinfo) unescapes to the
/// same form.
#[cfg(any(target_os = "linux", test))]
fn parse_df(output: &str) -> Vec<FsInodes> {
	let mut out = Vec::new();
	for line in output.lines().skip(1) {
		let fields: Vec<&str> = line.split_whitespace().collect();
		if fields.len() < 7 {
			continue;
		}
		let fstype = fields[1];
		let (Ok(total), Ok(used)) = (fields[2].parse::<u64>(), fields[3].parse::<u64>()) else {
			continue;
		};
		if fstype.eq_ignore_ascii_case("btrfs") || total == 0 {
			continue;
		}
		out.push(FsInodes {
			mount: fields[6..].join(" "),
			fstype: fstype.to_string(),
			total,
			used,
		});
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::check::CheckStatus;

	const DF: &str = "Filesystem     Type     Inodes   IUsed     IFree IUse% Mounted on\n/dev/sda1      ext4    6553600  250000   6303600    4% /\ntmpfs          tmpfs   2048000     120   2047880    1% /run\n/dev/sdb1      btrfs         0       0         0     - /data\n/dev/sdc1      ext4    1310720 1245000     65720   95% /var\nstore          xfs     5000000 4600000    400000   92% /srv/with space\n";

	#[test]
	fn parses_and_excludes_btrfs_and_zero() {
		let fs = parse_df(DF);
		let mounts: Vec<&str> = fs.iter().map(|f| f.mount.as_str()).collect();
		assert_eq!(mounts, vec!["/", "/run", "/var", "/srv/with space"]);
		// btrfs row (zero total) excluded.
		assert!(!mounts.contains(&"/data"));
	}

	#[test]
	fn mountpoint_with_spaces_rejoined() {
		let fs = parse_df(DF);
		let srv = fs.iter().find(|f| f.fstype == "xfs").unwrap();
		assert_eq!(srv.mount, "/srv/with space");
	}

	#[test]
	fn pct_used_computed() {
		let fs = parse_df(DF);
		let var = fs.iter().find(|f| f.mount == "/var").unwrap();
		assert!((var.pct_used() - 95.0).abs() < 0.5);
	}

	#[test]
	fn each_filesystem_is_graded_as_its_own_instance() {
		let check = grade(&parse_df(DF));
		let instances = check.instances.as_ref().expect("instanced");
		assert_eq!(instances.len(), 4);

		let status = |key: &str| &instances.iter().find(|i| i.key == key).unwrap().status;
		assert!(matches!(status("/"), CheckStatus::Pass));
		assert!(matches!(status("/run"), CheckStatus::Pass));
		// 94.99% and 92% are past the warning line and short of the failing one.
		assert!(matches!(status("/var"), CheckStatus::Warning(_)));
		assert!(matches!(status("/srv/with space"), CheckStatus::Warning(_)));

		assert!(matches!(check.status, CheckStatus::Warning(_)));
		assert!(check.summary.starts_with("/var "), "{}", check.summary);
		let var = instances.iter().find(|i| i.key == "/var").unwrap();
		assert_eq!(var.detail["fstype"], "ext4");
		assert_eq!(var.detail["inodes_used"], 1245000);
	}

	#[test]
	fn one_filesystem_past_the_failing_line_fails_the_check() {
		let mut fs = parse_df(DF);
		fs[0].used = fs[0].total * 97 / 100;
		let check = grade(&fs);
		assert!(matches!(check.status, CheckStatus::Fail(_)));
		let root = check
			.instances
			.unwrap()
			.into_iter()
			.find(|i| i.key == "/")
			.unwrap();
		assert!(root.status.is_fatal());
	}

	#[test]
	fn read_only_and_excluded_mounts_are_left_out() {
		let mounts = crate::host::mountinfo::parse(
			"1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
			 2 1 0:5 / /run rw - tmpfs tmpfs rw\n\
			 3 1 8:3 / /var rw - ext4 /dev/sdc1 rw\n\
			 4 1 8:3 / /var ro - ext4 /dev/sdc1 rw\n\
			 5 1 9:1 / /srv/with\\040space rw - xfs store rw\n",
		);
		let kept = select(parse_df(DF), &mounts, &[PathBuf::from("/run")]);
		let kept: Vec<&str> = kept.iter().map(|f| f.mount.as_str()).collect();
		assert_eq!(kept, vec!["/", "/srv/with space"]);
	}

	#[test]
	fn a_snap_mount_reporting_no_free_inodes_is_left_out() {
		let df = "Filesystem Type Inodes IUsed IFree IUse% Mounted on\n\
		          /dev/loop1 squashfs 1200 1200 0 100% /snap/core/123\n";
		let mounts = crate::host::mountinfo::parse(
			"24 22 7:1 / /snap/core/123 ro,nodev - squashfs /dev/loop1 ro\n",
		);
		assert!(select(parse_df(df), &mounts, &[]).is_empty());
	}

	#[test]
	fn pct_zero_total_is_zero() {
		let fs = FsInodes {
			mount: "/x".into(),
			fstype: "ext4".into(),
			total: 0,
			used: 0,
		};
		assert_eq!(fs.pct_used(), 0.0);
	}
}
