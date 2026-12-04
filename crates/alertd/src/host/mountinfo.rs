//! The kernel's mount table for this process, from `/proc/self/mountinfo`.
//!
//! Each line is `id parent major:minor root mount-point options [optional…] -
//! fstype source super-options`, with spaces, tabs, newlines and backslashes
//! in paths written as octal escapes.

use std::path::{Path, PathBuf};

/// One mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mount {
	/// The device the filesystem is on, as `major:minor`; every mount of one
	/// filesystem shares it.
	pub device: String,
	/// Which directory of the filesystem this mount shows: `/` for the whole
	/// of it, a subvolume's path for a BTRFS subvolume mount.
	pub root: PathBuf,
	pub mount_point: PathBuf,
	pub read_only: bool,
	pub fs_type: String,
	/// What the filesystem is mounted from: a device path such as `/dev/sda1`,
	/// or whatever the filesystem names its source, such as `tmpfs`.
	pub source: String,
}

#[cfg(target_os = "linux")]
pub(crate) async fn read() -> std::io::Result<Vec<Mount>> {
	Ok(parse(
		&tokio::fs::read_to_string("/proc/self/mountinfo").await?,
	))
}

pub(crate) fn parse(text: &str) -> Vec<Mount> {
	text.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<Mount> {
	let (before, after) = line.split_once(" - ")?;
	let fields: Vec<&str> = before.split(' ').collect();
	let device = fields.get(2)?;
	let root = fields.get(3)?;
	let mount_point = fields.get(4)?;
	let options = fields.get(5)?;
	let mut after = after.split(' ');
	let fs_type = after.next()?;
	let source = after.next()?;
	Some(Mount {
		device: (*device).to_string(),
		root: PathBuf::from(unescape(root)),
		mount_point: PathBuf::from(unescape(mount_point)),
		read_only: options.split(',').any(|opt| opt == "ro"),
		fs_type: unescape(fs_type),
		source: unescape(source),
	})
}

/// The topmost mount at exactly `point`, which is the one a path there reaches.
pub(crate) fn at<'a>(mounts: &'a [Mount], point: &Path) -> Option<&'a Mount> {
	mounts.iter().rev().find(|m| m.mount_point == point)
}

/// The mount point a filesystem is known by: the shortest of its mounts', ties
/// broken by byte order, so it names the filesystem the same way whatever
/// order the mount table lists its mounts in.
pub(crate) fn known_as<'a>(mounts: &'a [Mount], device: &str) -> Option<&'a Path> {
	shortest(
		mounts
			.iter()
			.filter(|m| m.device == device)
			.map(|m| m.mount_point.as_path()),
	)
}

/// The filesystems mounted from a storage device, each once, as the mount point
/// it is known by among the mounts kept and the first of its mounts, in the
/// order the mount table first lists it. A mount `excluded` names is left out
/// (see [`is_excluded_mount`](super::is_excluded_mount)).
///
/// A storage device is a device node other than a loop device, which serves a
/// file held on another filesystem: a snap package or a disk image.
pub(crate) fn storage_filesystems<'a>(
	mounts: &'a [Mount],
	excluded: &[PathBuf],
) -> Vec<(PathBuf, &'a Mount)> {
	let kept: Vec<&Mount> = mounts
		.iter()
		.filter(|m| m.source.starts_with("/dev/") && !m.source.starts_with("/dev/loop"))
		.filter(|m| !super::is_excluded_mount(&m.mount_point, excluded))
		.collect();
	let mut filesystems: Vec<(PathBuf, &Mount)> = Vec::new();
	for mount in &kept {
		if filesystems.iter().any(|(_, m)| m.device == mount.device) {
			continue;
		}
		let Some(point) = shortest(
			kept.iter()
				.filter(|m| m.device == mount.device)
				.map(|m| m.mount_point.as_path()),
		) else {
			continue;
		};
		filesystems.push((point.to_path_buf(), mount));
	}
	filesystems
}

/// The shortest of `points`, ties broken by byte order.
pub(crate) fn shortest<'a>(points: impl Iterator<Item = &'a Path>) -> Option<&'a Path> {
	points.min_by(|a, b| {
		let (a, b) = (
			a.as_os_str().as_encoded_bytes(),
			b.as_os_str().as_encoded_bytes(),
		);
		a.len().cmp(&b.len()).then_with(|| a.cmp(b))
	})
}

/// Undo the kernel's `\ooo` octal escapes.
fn unescape(field: &str) -> String {
	let bytes = field.as_bytes();
	let mut out = Vec::with_capacity(bytes.len());
	let mut i = 0;
	while i < bytes.len() {
		if bytes[i] == b'\\'
			&& let Some(octal) = bytes.get(i + 1..i + 4)
			&& octal.iter().all(|b| (b'0'..=b'7').contains(b))
		{
			out.push(octal.iter().fold(0u8, |acc, b| acc * 8 + (b - b'0')));
			i += 4;
		} else {
			out.push(bytes[i]);
			i += 1;
		}
	}
	String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
	use super::*;

	const MOUNTINFO: &str = "\
22 1 0:21 / / rw,relatime shared:1 - btrfs /dev/sda2 rw,subvol=/@
23 22 0:21 /@home /home rw,relatime shared:2 - btrfs /dev/sda2 rw,subvol=/@home
24 22 7:1 / /snap/core/123 ro,nodev,relatime shared:3 - squashfs /dev/loop1 ro
25 22 0:40 / /mnt/with\\040space rw,relatime shared:4 - ext4 /dev/sdb1 rw
26 22 0:41 / /srv/nfs rw,relatime shared:5 master:1 - nfs4 host:/export rw
";

	#[test]
	fn parses_each_mount() {
		let mounts = parse(MOUNTINFO);
		assert_eq!(mounts.len(), 5);
		assert_eq!(
			mounts[1],
			Mount {
				device: "0:21".into(),
				root: "/@home".into(),
				mount_point: "/home".into(),
				read_only: false,
				fs_type: "btrfs".into(),
				source: "/dev/sda2".into(),
			}
		);
	}

	#[test]
	fn reads_the_read_only_option() {
		let mounts = parse(MOUNTINFO);
		assert!(mounts[2].read_only);
		assert!(!mounts[0].read_only);
	}

	#[test]
	fn unescapes_paths() {
		let mounts = parse(MOUNTINFO);
		assert_eq!(mounts[3].mount_point, PathBuf::from("/mnt/with space"));
	}

	#[test]
	fn optional_fields_do_not_shift_the_filesystem_type() {
		let mounts = parse(MOUNTINFO);
		assert_eq!(mounts[4].fs_type, "nfs4");
	}

	#[test]
	fn a_filesystem_is_known_by_its_shortest_mount_point() {
		let mounts = parse(
			"1 0 8:1 / /srv/b rw - ext4 /dev/sda1 rw\n\
			 2 0 8:1 / /srv/a rw - ext4 /dev/sda1 rw\n\
			 3 0 8:1 / /srv/data/x rw - ext4 /dev/sda1 rw\n\
			 4 0 8:2 / /mnt rw - ext4 /dev/sdb1 rw\n",
		);
		assert_eq!(known_as(&mounts, "8:1"), Some(Path::new("/srv/a")));
		assert_eq!(known_as(&mounts, "8:2"), Some(Path::new("/mnt")));
		assert_eq!(known_as(&mounts, "9:9"), None);
	}

	#[test]
	fn storage_filesystems_are_listed_once_each() {
		let mounts = parse(
			"1 0 0:21 / / rw - btrfs /dev/sda2 rw\n\
			 2 1 0:21 /@home /home rw - btrfs /dev/sda2 rw\n\
			 3 1 7:1 / /snap/core/1 ro - squashfs /dev/loop1 ro\n\
			 4 1 0:5 / /run rw - tmpfs tmpfs rw\n\
			 5 1 0:40 / /var/lib/docker/overlay2/x/merged rw - overlay overlay rw\n\
			 6 1 8:17 / /var/lib/docker/volumes rw - ext4 /dev/sdb1 rw\n\
			 7 1 0:41 / /srv/nfs rw - nfs4 host:/export rw\n\
			 8 1 8:33 / /data rw - xfs /dev/sdc1 rw\n\
			 9 8 0:50 / /data rw - tmpfs tmpfs rw\n",
		);
		let listed: Vec<_> = storage_filesystems(&mounts, &[PathBuf::from("/var/lib/docker")])
			.into_iter()
			.map(|(point, m)| (point, m.device.as_str(), m.fs_type.as_str()))
			.collect();
		assert_eq!(
			listed,
			[
				(PathBuf::from("/"), "0:21", "btrfs"),
				(PathBuf::from("/data"), "8:33", "xfs"),
			]
		);
	}

	#[test]
	fn skips_malformed_lines() {
		assert!(parse("garbage\n").is_empty());
	}
}
