//! Whether a cluster's WAL is reaching its archive.
//!
//! The archive only helps if every segment gets there, so this is the alert
//! for it failing. Postgres retries a segment about once a minute, so one
//! failed attempt that the next clears is not worth raising; what is, is an
//! archive that has taken nothing for ten minutes, and a segment the archive
//! command gave up to keep the database's volume from filling, which leaves a
//! gap that no later success closes.
//!
//! The daemon keeps a record of each cluster it has prepared, and the
//! archive command records the segments it gives up in the cluster's data
//! directory; both are read from the layout in [`bestool_canopy::wal_archive`],
//! the way the held-captures check reads the backup driver's records.
//!
//! While Canopy does not name the cluster nothing is archived, so there is
//! nothing to fail, and the check passes. A cluster waiting on a restart is
//! shown as such in Canopy from the state alertd reports, so it is not repeated
//! here.

// spec: WARC

use std::path::Path;

use bestool_canopy::wal_archive::{Archived, ClusterRecord, GivenUp, read_given_up, state_dir};
use jiff::{SignedDuration, Timestamp};

use super::PgCx;
use crate::{
	Stat,
	check::Check,
	store::{CheckStore, Lifetime},
};

const NAME: &str = "wal_archive";

/// How long every attempt may have failed before it is raised.
const FAILING_FOR: SignedDuration = SignedDuration::from_mins(10);

/// Where the time archiving started failing is kept between sweeps.
const FAILING_SINCE: &str = "failing-since";

const ARCHIVER_QUERY: &str = "
	SELECT
		archived_count,
		failed_count,
		last_archived_wal,
		last_archived_time,
		last_failed_wal,
		last_failed_time
	FROM pg_stat_archiver
";

/// What `pg_stat_archiver` says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Archiver {
	archived_count: i64,
	failed_count: i64,
	last_archived_wal: Option<String>,
	last_archived_time: Option<Timestamp>,
	last_failed_wal: Option<String>,
	last_failed_time: Option<Timestamp>,
}

impl Archiver {
	/// Whether the most recent attempt failed: something failed, and nothing
	/// has succeeded since.
	fn failing(&self) -> bool {
		match (self.last_failed_time, self.last_archived_time) {
			(Some(failed), Some(archived)) => failed > archived,
			(Some(_), None) => true,
			(None, _) => false,
		}
	}
}

pub async fn run(ctx: PgCx) -> Check {
	let records = ClusterRecord::read_all_in(&state_dir());
	run_with(ctx, &records, Timestamp::now()).await
}

async fn run_with(ctx: PgCx, records: &[ClusterRecord], now: Timestamp) -> Check {
	let Some(port) = ctx.app.local_postgres_port() else {
		return Check::pass(NAME, "not archiving");
	};
	let Some(record) = records
		.iter()
		.find(|record| record.port == port && record.named)
	else {
		return Check::pass(NAME, "not archiving").with_detail("archiving", false);
	};

	let given_up = given_up_since_last_archived(
		&read_given_up(&record.data_dir),
		record.last_archived.as_ref(),
	);

	let archiver = match ctx.db().await {
		Some(client) => match client.query_one(ARCHIVER_QUERY, &[]).await {
			Ok(row) => read_archiver(&row).map_err(|err| format!("unreadable result: {err}")),
			Err(err) => Err(super::fmt_db_error(&err)),
		},
		None => Err("postgres is not running or cannot be reached".to_owned()),
	};

	let failing_since = match &archiver {
		Ok(archiver) => track_failing(ctx.store.as_ref(), archiver, now).await,
		Err(_) => None,
	};

	grade(record, &archiver, &given_up, failing_since, now)
}

/// The given-up segments that came after the last one the daemon archived.
fn given_up_since_last_archived(given_up: &[GivenUp], archived: Option<&Archived>) -> Vec<GivenUp> {
	given_up
		.iter()
		.filter(|given_up| archived.is_none_or(|archived| given_up.at > archived.at))
		.cloned()
		.collect()
}

fn read_archiver(row: &tokio_postgres::Row) -> Result<Archiver, tokio_postgres::Error> {
	Ok(Archiver {
		archived_count: row.try_get("archived_count")?,
		failed_count: row.try_get("failed_count")?,
		last_archived_wal: row.try_get("last_archived_wal")?,
		last_archived_time: row.try_get("last_archived_time")?,
		last_failed_wal: row.try_get("last_failed_wal")?,
		last_failed_time: row.try_get("last_failed_time")?,
	})
}

/// When archiving started failing, kept across sweeps because postgres only
/// gives the latest failure and not the first.
///
/// The first sweep to see archiving fail takes the failure's own time, and
/// every later one keeps it until an attempt succeeds.
async fn track_failing(
	store: &dyn CheckStore,
	archiver: &Archiver,
	now: Timestamp,
) -> Option<Timestamp> {
	if !archiver.failing() {
		store.clear(FAILING_SINCE).await;
		return None;
	}
	if let Some(since) = store
		.get(FAILING_SINCE)
		.await
		.and_then(|bytes| String::from_utf8(bytes).ok())
		.and_then(|text| text.parse::<Timestamp>().ok())
	{
		return Some(since);
	}
	let since = archiver.last_failed_time.unwrap_or(now);
	store
		.put(
			FAILING_SINCE,
			since.to_string().as_bytes(),
			Lifetime::UntilCompute,
		)
		.await;
	Some(since)
}

/// Grade one named cluster's archiving.
fn grade(
	record: &ClusterRecord,
	archiver: &Result<Archiver, String>,
	given_up: &[GivenUp],
	failing_since: Option<Timestamp>,
	now: Timestamp,
) -> Check {
	let long_failing = failing_since.filter(|since| now.duration_since(*since) > FAILING_FOR);

	let check = if let Some(last) = given_up.last() {
		Check::fail(
			NAME,
			format!(
				"{} segment(s) given up to keep the volume usable",
				given_up.len()
			),
			format!(
				"segment {} was not archived and was released so the database's volume would not fill, which leaves a gap in the archive",
				last.segment
			),
		)
	} else if let Some(since) = long_failing {
		Check::fail(
			NAME,
			"archiving has been failing",
			format!(
				"every attempt to archive has failed since {since}, with none succeeding; postgres keeps the WAL until it can"
			),
		)
	} else {
		match archiver {
			Err(reason) => Check::broken(NAME, "cannot read the archiver", reason.clone()),
			Ok(_) => Check::pass(NAME, "archiving"),
		}
	};

	let mut check = check.with_detail("archiving", true);
	if let Some(state) = &record.state {
		check = check.with_detail("state", state.clone());
	}
	if let Some(last) = given_up.last() {
		check = check
			.with_detail("last_given_up_segment", last.segment.clone())
			.with_detail("last_given_up_at", last.at.to_string());
	}
	if let Ok(archiver) = archiver {
		check = check
			.with_detail("failed_count", archiver.failed_count)
			.with_stat(
				Stat::counter("failures", archiver.failed_count as f64).help(
					"WAL segments postgres has failed to archive since the statistics were reset",
				),
			)
			.with_stat(
				Stat::counter("archived", archiver.archived_count as f64)
					.help("WAL segments postgres has archived since the statistics were reset"),
			);
		if let Some(segment) = &archiver.last_archived_wal {
			check = check.with_detail("last_archived_segment", segment.clone());
		}
		if let Some(at) = archiver.last_archived_time {
			check = check.with_detail("last_archived_at", at.to_string());
		}
		if let Some(segment) = &archiver.last_failed_wal {
			check = check.with_detail("last_failed_segment", segment.clone());
		}
		if let Some(at) = archiver.last_failed_time {
			check = check.with_detail("last_failed_at", at.to_string());
		}
	}
	check
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use bestool_tamanu::config::Database;

	use super::*;
	use crate::{
		check::CheckStatus, runtime::fake::FakeRuntime, store::MemoryStore, subject::ApplicationRef,
	};

	fn at(text: &str) -> Timestamp {
		text.parse().unwrap()
	}

	fn record(named: bool) -> ClusterRecord {
		ClusterRecord {
			system_identifier: "7312345678901234567".into(),
			data_dir: "/nonexistent".into(),
			port: 5432,
			prepared: true,
			named,
			state: Some("archiving".into()),
			last_archived: None,
		}
	}

	fn cx() -> PgCx {
		PgCx {
			app: ApplicationRef::local_postgres(5432),
			database: Database::from_url("postgresql://localhost/postgres").unwrap(),
			database_url: String::new(),
			peer: None,
			pool: None,
			runtime: Arc::new(FakeRuntime::empty()),
			store: Arc::new(MemoryStore::new()),
		}
	}

	fn healthy() -> Archiver {
		Archiver {
			archived_count: 12,
			failed_count: 1,
			last_archived_wal: Some("000000010000000000000009".into()),
			last_archived_time: Some(at("2026-12-03T00:09:00Z")),
			last_failed_wal: Some("000000010000000000000008".into()),
			last_failed_time: Some(at("2026-12-03T00:08:00Z")),
		}
	}

	fn failing(since: &str) -> Archiver {
		Archiver {
			last_failed_wal: Some("00000001000000000000000A".into()),
			last_failed_time: Some(at(since)),
			..healthy()
		}
	}

	const NOW: &str = "2026-12-03T01:00:00Z";

	#[tokio::test]
	async fn a_cluster_canopy_does_not_name_passes() {
		for records in [vec![record(false)], vec![]] {
			let check = run_with(cx(), &records, at(NOW)).await;
			assert!(matches!(check.status, CheckStatus::Pass));
		}
	}

	#[test]
	fn archiving_that_keeps_up_passes_even_after_a_failure() {
		let check = grade(&record(true), &Ok(healthy()), &[], None, at(NOW));
		assert!(matches!(check.status, CheckStatus::Pass));
		assert_eq!(check.details["failed_count"], 1);
		assert_eq!(
			check.details["last_archived_segment"],
			"000000010000000000000009"
		);
		assert_eq!(
			check.details["last_failed_segment"],
			"000000010000000000000008"
		);
		assert_eq!(check.details["state"], "archiving");
	}

	#[test]
	fn a_failing_stretch_is_critical_only_after_ten_minutes() {
		let archiver = failing("2026-12-03T00:55:00Z");
		let since = Some(at("2026-12-03T00:55:00Z"));
		let check = grade(&record(true), &Ok(archiver.clone()), &[], since, at(NOW));
		assert!(matches!(check.status, CheckStatus::Pass), "five minutes");

		let since = Some(at("2026-12-03T00:49:00Z"));
		let check = grade(&record(true), &Ok(archiver.clone()), &[], since, at(NOW));
		assert!(
			matches!(check.status, CheckStatus::Fail(_)),
			"eleven minutes"
		);

		let since = Some(at("2026-12-03T00:50:00Z"));
		let check = grade(&record(true), &Ok(archiver), &[], since, at(NOW));
		assert!(
			matches!(check.status, CheckStatus::Pass),
			"exactly ten minutes"
		);
	}

	#[tokio::test]
	async fn the_time_archiving_started_failing_is_kept_until_an_attempt_succeeds() {
		let store = MemoryStore::new();
		let start = failing("2026-12-03T00:30:00Z");
		assert_eq!(
			track_failing(&store, &start, at("2026-12-03T00:31:00Z")).await,
			Some(at("2026-12-03T00:30:00Z"))
		);

		let later = failing("2026-12-03T00:50:00Z");
		assert_eq!(
			track_failing(&store, &later, at("2026-12-03T00:51:00Z")).await,
			Some(at("2026-12-03T00:30:00Z")),
			"a later failure does not move the start"
		);

		let recovered = Archiver {
			last_archived_time: Some(at("2026-12-03T00:52:00Z")),
			..later
		};
		assert_eq!(
			track_failing(&store, &recovered, at("2026-12-03T00:53:00Z")).await,
			None
		);

		let again = failing("2026-12-03T00:55:00Z");
		assert_eq!(
			track_failing(&store, &again, at("2026-12-03T00:56:00Z")).await,
			Some(at("2026-12-03T00:55:00Z")),
			"a new stretch starts afresh"
		);
	}

	#[test]
	fn nothing_ever_archived_and_something_failed_is_failing() {
		let archiver = Archiver {
			last_archived_time: None,
			last_archived_wal: None,
			archived_count: 0,
			..failing("2026-12-03T00:30:00Z")
		};
		assert!(archiver.failing());
		assert!(!Archiver::default().failing());
	}

	#[test]
	fn a_given_up_segment_is_critical_however_the_archiver_looks() {
		let given_up = [GivenUp {
			segment: "000000010000000000000007".into(),
			at: at("2026-12-03T00:58:00Z"),
		}];
		for archiver in [Ok(healthy()), Err("postgres is not running".to_owned())] {
			let check = grade(&record(true), &archiver, &given_up, None, at(NOW));
			assert!(matches!(check.status, CheckStatus::Fail(_)), "{archiver:?}");
			assert_eq!(
				check.details["last_given_up_segment"],
				"000000010000000000000007"
			);
		}
	}

	#[test]
	fn only_segments_given_up_since_the_last_archive_count() {
		let archived = Archived {
			segment: "000000010000000000000009".into(),
			at: at("2026-12-03T00:30:00Z"),
		};
		let before = GivenUp {
			segment: "000000010000000000000005".into(),
			at: at("2026-12-03T00:20:00Z"),
		};
		let after = GivenUp {
			segment: "00000001000000000000000B".into(),
			at: at("2026-12-03T00:40:00Z"),
		};
		assert_eq!(
			given_up_since_last_archived(&[before.clone(), after.clone()], Some(&archived)),
			vec![after.clone()]
		);
		assert_eq!(
			given_up_since_last_archived(&[before.clone(), after.clone()], None),
			vec![before, after]
		);
	}

	#[test]
	fn an_unreadable_archiver_is_broken_with_the_reason() {
		let check = grade(
			&record(true),
			&Err("postgres is not running or cannot be reached".to_owned()),
			&[],
			None,
			at(NOW),
		);
		assert!(
			matches!(&check.status, CheckStatus::Broken(reason) if reason.contains("not running")),
			"{:?}",
			check.status
		);
	}

	#[tokio::test]
	async fn a_named_cluster_that_cannot_be_reached_is_broken() {
		let check = run_with(cx(), &[record(true)], at(NOW)).await;
		assert!(
			matches!(check.status, CheckStatus::Broken(_)),
			"{:?}",
			check.status
		);
	}

	#[test]
	fn reads_the_given_up_record_from_the_data_directory() {
		let dir = tempfile::tempdir().unwrap();
		bestool_canopy::wal_archive::record_given_up(
			dir.path(),
			&GivenUp {
				segment: "000000010000000000000007".into(),
				at: at("2026-12-03T00:58:00Z"),
			},
		)
		.unwrap();
		let from_disk = read_given_up(Path::new(dir.path()));
		assert_eq!(from_disk.len(), 1);
	}
}
