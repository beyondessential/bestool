//! The host checks as the alertd daemon and the doctor run them, with the
//! inputs that are particular to a machine running Tamanu.
//!
//! spec: CHK-HST

use std::path::PathBuf;

use super::MachineCx;
use crate::{check::Check, host};

/// The mounts container runtimes make, whose inode counts and filesystems are
/// those of the filesystem beneath them.
///
/// spec: CHK-HST#inodes
pub const EXCLUDED_MOUNTS: &[&str] = &["/var/lib/docker", "/run/containerd"];

/// [`EXCLUDED_MOUNTS`] as paths, as the host checks take them.
pub fn excluded_mounts() -> Vec<PathBuf> {
	EXCLUDED_MOUNTS.iter().map(PathBuf::from).collect()
}

/// The system drive and, where Tamanu's files are on this machine, the mount
/// holding them.
///
/// spec: CHK-HST#disk-space
pub async fn disk_free(ctx: MachineCx) -> Check {
	let mut paths = vec![host::disk_free::system_root()];
	paths.extend(ctx.tamanu.and_then(|tamanu| tamanu.root));
	host::disk_free::run(&paths)
}

/// The same mounts as [`disk_free`] grades.
///
/// spec: CHK-HST#disk-encryption
pub async fn disk_encryption(ctx: MachineCx) -> Check {
	let mut paths = vec![host::disk_free::system_root()];
	paths.extend(ctx.tamanu.and_then(|tamanu| tamanu.root));
	host::disk_encryption::run(&paths).await
}

pub async fn inodes(_ctx: MachineCx) -> Check {
	host::inodes::run(&excluded_mounts()).await
}

/// alertd keeps no records of subvolumes, so every one counts.
///
/// spec: CHK-HST#subvolumes
pub async fn btrfs(_ctx: MachineCx) -> Check {
	host::btrfs::run(&|_| false).await
}

pub async fn memory(_ctx: MachineCx) -> Check {
	host::memory::run()
}

pub async fn load(_ctx: MachineCx) -> Check {
	host::load::run()
}

pub async fn time_sync(_ctx: MachineCx) -> Check {
	host::time_sync::run().await
}

pub async fn distrusted_roots(_ctx: MachineCx) -> Check {
	host::distrusted_roots::run()
}

pub async fn tailscale_config(_ctx: MachineCx) -> Check {
	host::tailscale_config::run().await
}

pub async fn munin(_ctx: MachineCx) -> Check {
	host::munin::run().await
}
