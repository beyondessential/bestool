//! What each cluster reports to Canopy about its archiving.

// spec: WARC

use bestool_canopy::{
	schema::{ArchiveState, WalArchiveReport},
	wal_archive::{Archived, ClusterRecord},
};

use super::cluster::{Cluster, Observed};

/// The segment size Canopy takes as read when none is given.
const DEFAULT_SEGMENT_SIZE: u64 = 16 << 20;

/// One cluster's entry in `wal_archives`.
///
/// While waiting on a restart or archiving, the entry also carries the
/// cluster's timeline, how far it has written WAL, the segment it is writing,
/// and the last segment it archived. A stopped cluster has no written position
/// or writing segment to give.
pub fn report(
	cluster: &Cluster,
	observed: &Observed,
	state: ArchiveState,
	not_ready_reason: Option<String>,
	last_archived: Option<&Archived>,
) -> WalArchiveReport {
	let reporting_position = matches!(
		state,
		ArchiveState::WaitingRestart | ArchiveState::Archiving
	);
	let position = observed.position.as_ref().filter(|_| reporting_position);

	WalArchiveReport::builder()
		.system_identifier(observed.system_identifier.to_string())
		.base_backup_type(cluster.base_backup_type().to_owned())
		.major_version(observed.major_version)
		.maybe_segment_size(
			(observed.segment_size != DEFAULT_SEGMENT_SIZE).then_some(observed.segment_size as i64),
		)
		.state(state)
		.maybe_not_ready_reason(not_ready_reason)
		.maybe_timeline(reporting_position.then_some(i64::from(observed.timeline)))
		.maybe_written_lsn(position.map(|position| position.written_lsn.clone()))
		.maybe_writing_segment(position.map(|position| position.writing_segment.clone()))
		.maybe_last_archived_segment(
			last_archived
				.filter(|_| reporting_position)
				.map(|archived| archived.segment.clone()),
		)
		.maybe_last_archived_at(
			last_archived
				.filter(|_| reporting_position)
				.map(|archived| archived.at),
		)
		.build()
}

/// The record's last archived segment, when it has one.
pub fn last_archived(record: Option<&ClusterRecord>) -> Option<&Archived> {
	record.and_then(|record| record.last_archived.as_ref())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		actions::canopy::backup::{method::PostgresqlConfig, postgresql::resolve::ResolvedCluster},
		alertd::wal_archive::cluster::{Position, Setting, Source},
	};

	fn cluster(types: &[&str]) -> Cluster {
		Cluster {
			types: types.iter().map(|t| (*t).to_owned()).collect(),
			config: PostgresqlConfig {
				cluster: "main".into(),
				data_dir: None,
				version: None,
				connection_url: None,
				port: None,
				socket: None,
				strategy: None,
				staging_dir: None,
				service_name: None,
				archive_timeout: None,
			},
			resolved: ResolvedCluster {
				data_dir: "/d".into(),
				version: "16".into(),
				cluster: "main".into(),
			},
			data_dir: "/d".into(),
		}
	}

	fn observed(running: bool) -> Observed {
		let default = |value: &str| Setting {
			value: value.into(),
			source: Source::Default,
			pending_restart: false,
		};
		Observed {
			system_identifier: 7312345678901234567,
			major_version: 16,
			segment_size: DEFAULT_SEGMENT_SIZE,
			port: 5432,
			timeline: 2,
			position: running.then(|| Position {
				timeline: 2,
				written_lsn: "0/1A2B3C4D".into(),
				writing_segment: "000000020000000000000001".into(),
			}),
			wal_level: "replica".into(),
			standby: false,
			archive_mode: default("off"),
			archive_command: default(""),
			archive_library: default(""),
			archive_timeout: default("0"),
			running,
		}
	}

	fn archived() -> Archived {
		Archived {
			segment: "000000020000000000000000".into(),
			at: "2026-12-03T00:00:00Z".parse().unwrap(),
		}
	}

	#[test]
	fn an_archiving_cluster_carries_its_position() {
		let report = report(
			&cluster(&["pg-b", "pg-a"]),
			&observed(true),
			ArchiveState::Archiving,
			None,
			Some(&archived()),
		);
		assert_eq!(report.system_identifier, "7312345678901234567");
		assert_eq!(report.base_backup_type, "pg-b");
		assert_eq!(report.major_version, 16);
		assert_eq!(report.segment_size, None, "the default is left out");
		assert_eq!(report.timeline, Some(2));
		assert_eq!(report.written_lsn.as_deref(), Some("0/1A2B3C4D"));
		assert_eq!(
			report.writing_segment.as_deref(),
			Some("000000020000000000000001")
		);
		assert_eq!(
			report.last_archived_segment.as_deref(),
			Some("000000020000000000000000")
		);
		assert!(report.last_archived_at.is_some());
	}

	#[test]
	fn a_stopped_cluster_leaves_out_what_only_a_server_knows() {
		let report = report(
			&cluster(&["pg"]),
			&observed(false),
			ArchiveState::Archiving,
			None,
			Some(&archived()),
		);
		assert_eq!(report.timeline, Some(2));
		assert_eq!(report.written_lsn, None);
		assert_eq!(report.writing_segment, None);
		assert!(report.last_archived_segment.is_some());
	}

	#[test]
	fn a_cluster_not_yet_named_carries_no_position() {
		let report = report(
			&cluster(&["pg"]),
			&observed(true),
			ArchiveState::Ready,
			None,
			Some(&archived()),
		);
		assert_eq!(report.timeline, None);
		assert_eq!(report.written_lsn, None);
		assert_eq!(report.last_archived_segment, None);
	}

	#[test]
	fn a_not_ready_cluster_says_why() {
		let mut o = observed(true);
		o.segment_size = 64 << 20;
		let report = report(
			&cluster(&["pg"]),
			&o,
			ArchiveState::NotReady,
			Some("wal_level is minimal".into()),
			None,
		);
		assert_eq!(
			report.not_ready_reason.as_deref(),
			Some("wal_level is minimal")
		);
		assert_eq!(report.segment_size, Some(64 << 20));
		assert_eq!(report.timeline, None);
	}

	#[test]
	fn a_waiting_cluster_reports_its_position_too() {
		let report = report(
			&cluster(&["pg"]),
			&observed(true),
			ArchiveState::WaitingRestart,
			None,
			None,
		);
		assert_eq!(report.timeline, Some(2));
		assert!(report.written_lsn.is_some());
		assert_eq!(report.last_archived_segment, None);
	}
}
