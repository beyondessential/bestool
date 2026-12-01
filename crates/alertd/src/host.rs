//! The checks that grade the machine itself, usable without the daemon.
//!
//! Each check splits into a `gather` step, which reads the machine, and a
//! `grade` step, which turns the readings into a [`Check`]; `run` does both.
//! What depends on the consumer's own software (the paths it keeps data under,
//! the mounts it makes for containers, the subvolumes it keeps records of) is
//! passed in rather than chosen here, so every consumer grades the same way.
//!
//! A gather that cannot produce readings returns the check's outcome instead:
//! skipped when the check does not apply to this machine, broken when it does
//! but the readings could not be taken.
//!
//! spec: CHK-HST
//!
//! [`Check`]: crate::check::Check

#![expect(
	clippy::result_large_err,
	reason = "a gather that cannot take its readings returns the check's own outcome, once per sweep"
)]

use std::path::{Path, PathBuf};

pub mod btrfs;
pub mod disk_free;
pub mod distrusted_roots;
pub mod inodes;
pub mod load;
pub mod memory;
pub mod munin;
pub mod tailscale_config;
pub mod time_sync;

#[cfg(any(target_os = "linux", test))]
pub(crate) mod mountinfo;

/// Whether `mount` is one of the mounts a consumer leaves out: it is named in
/// `excluded`, or sits under a directory named there.
///
/// spec: CHK-HST#inodes
pub fn is_excluded_mount(mount: &Path, excluded: &[PathBuf]) -> bool {
	excluded.iter().any(|dir| mount.starts_with(dir))
}

/// Whether this process is root (euid 0).
///
/// Asks the kernel via `geteuid()` rather than parsing `/proc/self/status`: the
/// daemon runs under a sandbox that can refuse `/proc`, and a failed read there
/// would wrongly read as "not root" — making the root daemon try to `sudo`.
#[cfg(target_os = "linux")]
fn is_root() -> bool {
	rustix::process::geteuid().is_root()
}

/// Build a command that runs `program` as root: directly when we already are,
/// else via `sudo -n`. Some checks read root-only interfaces — btrfs ioctls
/// (`device stats`), and the like — that see nothing as a normal user. The
/// alertd daemon runs the sweep as root (direct); an interactive `bestool tamanu
/// doctor` elevates instead of reporting blind. `-n` means it never waits on a
/// password prompt — with passwordless sudo it works, otherwise it fails fast
/// (and the check reports broken) rather than blocking on a tty the daemon
/// hasn't got.
#[cfg(target_os = "linux")]
fn privileged(program: &str) -> tokio::process::Command {
	if is_root() {
		tokio::process::Command::new(program)
	} else {
		let mut cmd = tokio::process::Command::new("sudo");
		cmd.arg("-n").arg(program);
		cmd
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_mount_is_excluded_by_its_own_path_or_a_directory_above_it() {
		let excluded = [
			PathBuf::from("/var/lib/docker"),
			PathBuf::from("/run/containerd"),
		];
		assert!(is_excluded_mount(Path::new("/var/lib/docker"), &excluded));
		assert!(is_excluded_mount(
			Path::new("/var/lib/docker/overlay2/abc/merged"),
			&excluded
		));
		assert!(!is_excluded_mount(
			Path::new("/var/lib/dockerish"),
			&excluded
		));
		assert!(!is_excluded_mount(Path::new("/"), &excluded));
	}
}
