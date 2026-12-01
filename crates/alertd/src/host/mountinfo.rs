//! The kernel's mount table for this process, from `/proc/self/mountinfo`.
//!
//! Each line is `id parent major:minor root mount-point options [optional…] -
//! fstype source super-options`, with spaces, tabs, newlines and backslashes
//! in paths written as octal escapes.

use std::path::PathBuf;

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
	let fs_type = after.split(' ').next()?;
	Some(Mount {
		device: (*device).to_string(),
		root: PathBuf::from(unescape(root)),
		mount_point: PathBuf::from(unescape(mount_point)),
		read_only: options.split(',').any(|opt| opt == "ro"),
		fs_type: unescape(fs_type),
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
	fn skips_malformed_lines() {
		assert!(parse("garbage\n").is_empty());
	}
}
