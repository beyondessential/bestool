//! Driving kopia against the Canopy-managed backup repository.
//!
//! Everything an agent needs to file a snapshot the way every other Canopy
//! agent does: connecting kopia to the group's repository through the
//! credential-refreshing proxy, tagging the snapshot, sampling progress to
//! Canopy while it runs, and reporting the outcome.
//!
//! A run is a [`BackupRun`]: the caller starts one over its own Canopy
//! connection, prepares whatever it wants to snapshot, hands the source to
//! [`BackupRun::snapshot`], cleans up, and reports with [`BackupRun::finish`].
//! How the source is prepared (hooks, database methods, holds) is the caller's.
//!
//! spec: BAK

pub use self::{
	exec::{ProgressLines, SnapshotResult, run_kopia, run_kopia_visible, transient_config_dir},
	progress::{ProgressCell, ProgressReporter},
	provider::CanopyCredentialProvider,
	retry::{RotationRetry, is_rotation_in_progress},
	run::{
		BackupRun, Dormant, RunIdentity, Source, Start, connect_repo, spawn_proxy,
		upstream_host_for,
	},
};

mod exec;
pub mod progress;
pub mod provider;
mod retry;
mod run;

/// Cap a kopia error to a length that fits a log line and a canopy report field.
const MAX_ERROR_LEN: usize = 1500;

/// Render an error for a log line or a Canopy report.
///
/// The text goes into the report Canopy receives, so it leaves out where each
/// error was raised: a source position in this binary means nothing to whoever
/// reads the report.
pub fn trim_error(err: &(dyn std::error::Error + 'static)) -> String {
	let msg = bes_errors::one_line(err).without_locations().to_string();
	let len = msg.chars().count();
	if len <= MAX_ERROR_LEN {
		return msg;
	}
	// kopia leads with warnings ("too many index blobs …") and progress lines and
	// prints the operative error last, so keep the tail rather than the head.
	let tail: String = msg.chars().skip(len - MAX_ERROR_LEN).collect();
	format!("…{tail}")
}

#[cfg(test)]
mod tests {
	use snafu::ResultExt as _;

	use super::*;

	#[test]
	fn trim_error_renders_the_cause_chain() {
		let err = Err::<(), _>(std::io::Error::new(
			std::io::ErrorKind::NotFound,
			"No such file or directory",
		))
		.whatever_context::<_, bes_errors::AppError>("spawning pg_basebackup")
		.unwrap_err();
		assert_eq!(
			trim_error(&err),
			"spawning pg_basebackup: No such file or directory"
		);
	}

	#[test]
	fn trim_error_keeps_the_operative_tail() {
		let head = "Found too many index blobs (1256), …\n".repeat(100);
		let msg = format!("{head}not authorized to perform: s3:PutObjectRetention");
		let trimmed = trim_error(&std::io::Error::other(msg));
		assert!(trimmed.chars().count() <= MAX_ERROR_LEN + 1);
		assert!(trimmed.contains("s3:PutObjectRetention"));
		assert!(trimmed.starts_with('…'));
	}
}
