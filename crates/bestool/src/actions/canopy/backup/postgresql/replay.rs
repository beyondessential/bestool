//! Where WAL replay from a capture starts, recorded as kopia snapshot tags.
//!
//! A restore, and Canopy, ask the cluster's WAL archive how far it replays
//! unbroken from a base backup, and start from these.

// spec: BAK

use std::{collections::BTreeMap, path::Path, process::Stdio};

use bes_errors::Result;
use snafu::{OptionExt as _, ResultExt as _, whatever};
use tracing::{debug, warn};

use super::{
	control::{self, ControlData, is_lsn},
	resolve::ResolvedCluster,
};
use crate::actions::canopy::backup::method::PostgresqlConfig;

/// The tag naming the cluster's system identifier.
pub const SYSTEM_IDENTIFIER: &str = "pg-system-identifier";
/// The tag naming the timeline the capture was taken on.
pub const TIMELINE: &str = "pg-timeline";
/// The tag naming the WAL position replay starts at.
pub const WAL_START: &str = "pg-wal-start";
/// The tag naming the cluster's WAL segment size in bytes.
pub const WAL_SEGMENT_SIZE: &str = "pg-wal-segment-size";

/// Where replay from one capture starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayStart {
	/// The cluster's system identifier, in decimal.
	pub system_identifier: u64,
	/// The timeline the capture was taken on.
	pub timeline: u32,
	/// The WAL position replay starts at, as postgres prints one.
	pub wal_start: String,
	/// The cluster's WAL segment size in bytes.
	pub segment_size: u64,
}

impl ReplayStart {
	/// The four snapshot tags that record it.
	pub fn tags(&self) -> BTreeMap<String, String> {
		BTreeMap::from([
			(
				SYSTEM_IDENTIFIER.to_owned(),
				self.system_identifier.to_string(),
			),
			(TIMELINE.to_owned(), self.timeline.to_string()),
			(WAL_START.to_owned(), self.wal_start.clone()),
			(WAL_SEGMENT_SIZE.to_owned(), self.segment_size.to_string()),
		])
	}

	/// A stopped cluster replays from its latest checkpoint.
	fn from_control(control: ControlData) -> Self {
		Self {
			system_identifier: control.system_identifier,
			timeline: control.timeline,
			wal_start: control.checkpoint_location,
			segment_size: control.segment_size,
		}
	}
}

/// Read where replay from a snapshot taken now starts, to be called after the
/// pre-snapshot `CHECKPOINT` and before the freeze, so the position is never
/// past the end of the WAL the snapshot holds.
///
/// The position is the one the running server has written to. Where the server
/// can't be asked, the cluster's control file gives its latest checkpoint
/// instead, which is never later. When neither can be read, the capture goes
/// untagged and a warning says why.
pub async fn before_freeze(
	config: &PostgresqlConfig,
	resolved: &ResolvedCluster,
) -> Option<ReplayStart> {
	match running(config, &resolved.data_dir).await {
		Ok(start) => return Some(start),
		Err(err) => debug!(
			"could not read the replay start from the running server: {}",
			super::super::trim_error(&err)
		),
	}
	match control::read(&resolved.data_dir, &resolved.version).await {
		Ok(control) => Some(ReplayStart::from_control(control)),
		Err(err) => {
			warn!(
				"could not read where WAL replay from this backup starts ({}); \
				 the snapshot is left without replay tags and restores only as itself",
				super::super::trim_error(&err)
			);
			None
		}
	}
}

/// Read where replay from the streamed base backup staged at `staged` starts:
/// the start position and timeline of its `backup_label`, with the identifier
/// and segment size of its control file. Warns and returns `None` when they
/// can't be read.
pub async fn from_staged_backup(
	staged: &Path,
	resolved: &ResolvedCluster,
) -> Option<ReplayStart> {
	match staged_backup(staged, &resolved.version).await {
		Ok(start) => Some(start),
		Err(err) => {
			warn!(
				"could not read where WAL replay from this backup starts ({}); \
				 the snapshot is left without replay tags and restores only as itself",
				super::super::trim_error(&err)
			);
			None
		}
	}
}

async fn staged_backup(staged: &Path, major: &str) -> Result<ReplayStart> {
	let label = tokio::fs::read_to_string(staged.join("backup_label"))
		.await
		.whatever_context("reading backup_label")?;
	let (wal_start, timeline) = parse_backup_label(&label)?;
	let control = control::read(staged, major).await?;
	Ok(ReplayStart {
		system_identifier: control.system_identifier,
		timeline,
		wal_start,
		segment_size: control.segment_size,
	})
}

/// The start position and timeline in a `backup_label`.
fn parse_backup_label(text: &str) -> Result<(String, u32)> {
	let field = |key: &str| {
		text.lines()
			.find_map(|line| line.strip_prefix(key))
			.map(str::trim)
	};
	let wal_start = field("START WAL LOCATION:")
		.and_then(|value| value.split_whitespace().next())
		.filter(|value| is_lsn(value))
		.whatever_context("backup_label has no start position")?;
	let timeline = field("START TIMELINE:")
		.and_then(|value| value.parse().ok())
		.whatever_context("backup_label has no start timeline")?;
	Ok((wal_start.to_owned(), timeline))
}

/// What the running server says about where it is writing.
const RUNNING_QUERY: &str = "SELECT s.system_identifier, c.timeline_id, \
	pg_current_wal_lsn(), pg_size_bytes(current_setting('wal_segment_size')) \
	FROM pg_control_system() s, pg_control_checkpoint() c";

async fn running(config: &PostgresqlConfig, data_dir: &Path) -> Result<ReplayStart> {
	let mut cmd = super::pg_command(&super::postgres_bin("psql", data_dir));
	// -w: never prompt for a password, as for the CHECKPOINT.
	cmd.args(["-X", "-q", "-w", "-tA", "-F", "|"]);
	super::apply_connection(&mut cmd, config);
	cmd.args(["-c", RUNNING_QUERY]);
	cmd.stdin(Stdio::null());
	let output = cmd.output().await.whatever_context("spawning psql")?;
	if !output.status.success() {
		whatever!(
			"psql failed ({}): {}",
			output.status,
			String::from_utf8_lossy(&output.stderr).trim()
		);
	}
	parse_running(&String::from_utf8_lossy(&output.stdout))
}

/// Parse the row [`RUNNING_QUERY`] returns, `psql -tA -F '|'` formatted.
fn parse_running(text: &str) -> Result<ReplayStart> {
	let row = text.trim();
	let mut columns = row.split('|');
	let (Some(identifier), Some(timeline), Some(position), Some(size), None) = (
		columns.next(),
		columns.next(),
		columns.next(),
		columns.next(),
		columns.next(),
	) else {
		whatever!("unexpected replay start row {row:?}");
	};
	Ok(ReplayStart {
		system_identifier: identifier
			.parse()
			.whatever_context("unreadable system identifier")?,
		timeline: timeline.parse().whatever_context("unreadable timeline")?,
		wal_start: Some(position)
			.filter(|position| is_lsn(position))
			.whatever_context("unreadable WAL position")?
			.to_owned(),
		segment_size: size.parse().whatever_context("unreadable segment size")?,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn tags_name_the_four_values() {
		let start = ReplayStart {
			system_identifier: 7312345678901234567,
			timeline: 2,
			wal_start: "0/3000060".into(),
			segment_size: 67108864,
		};
		assert_eq!(
			start.tags(),
			BTreeMap::from([
				("pg-system-identifier".into(), "7312345678901234567".into()),
				("pg-timeline".into(), "2".into()),
				("pg-wal-start".into(), "0/3000060".into()),
				("pg-wal-segment-size".into(), "67108864".into()),
			])
		);
	}

	#[test]
	fn a_running_server_gives_its_written_position() {
		assert_eq!(
			parse_running("7312345678901234567|1|0/1A2B3C4D|16777216\n").unwrap(),
			ReplayStart {
				system_identifier: 7312345678901234567,
				timeline: 1,
				wal_start: "0/1A2B3C4D".into(),
				segment_size: 16777216,
			}
		);
	}

	#[test]
	fn an_odd_running_row_is_an_error() {
		for bad in [
			"",
			"1|1|0/1",
			"1|1|0/1|16777216|extra",
			"x|1|0/1|16777216",
			"1|x|0/1|16777216",
			"1|1|nowhere|16777216",
			"1|1|0/1|big",
		] {
			assert!(parse_running(bad).is_err(), "{bad:?}");
		}
	}

	#[test]
	fn a_stopped_cluster_replays_from_its_latest_checkpoint() {
		let start = ReplayStart::from_control(ControlData {
			system_identifier: 5,
			timeline: 3,
			checkpoint_location: "0/9000028".into(),
			segment_size: 16777216,
		});
		assert_eq!(start.wal_start, "0/9000028");
		assert_eq!(start.timeline, 3);
		assert_eq!(start.system_identifier, 5);
		assert_eq!(start.segment_size, 16777216);
	}

	#[test]
	fn a_streamed_backup_starts_where_its_label_says() {
		let label = "\
START WAL LOCATION: 0/2000028 (file 000000030000000000000002)
CHECKPOINT LOCATION: 0/2000060
BACKUP METHOD: streamed
BACKUP FROM: primary
START TIME: 2026-12-03 10:00:00 NZDT
LABEL: pg_basebackup base backup
START TIMELINE: 3
";
		assert_eq!(
			parse_backup_label(label).unwrap(),
			("0/2000028".to_owned(), 3)
		);
	}

	#[test]
	fn a_label_missing_either_value_is_an_error() {
		assert!(parse_backup_label("START TIMELINE: 1\n").is_err());
		assert!(parse_backup_label("START WAL LOCATION: 0/2000028 (file x)\n").is_err());
		assert!(
			parse_backup_label("START WAL LOCATION: nowhere\nSTART TIMELINE: 1\n").is_err()
		);
	}
}
