//! What WAL archiving leaves on disk: the daemon's record of each cluster it
//! prepared, and the record the archive command keeps of segments it gave up.
//!
//! The daemon and the archive check live in different crates, so the shapes
//! they share are defined here.

// spec: WARC

use std::{
	fs, io,
	io::Write as _,
	path::{Path, PathBuf},
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// The file in a cluster's data directory where the archive command records the
/// WAL segments it gave up to keep the volume usable, one JSON line each.
///
/// It describes this cluster's archive and never belongs in a snapshot, or a
/// cluster restored from one would start out with a give-up that never happened
/// to it.
pub const GIVEN_UP_RECORD: &str = "bestool-wal-given-up.jsonl";

/// The directory holding one record per cluster the daemon has prepared.
pub fn state_dir() -> PathBuf {
	#[cfg(unix)]
	{
		PathBuf::from("/var/lib/bestool/wal-archive")
	}
	#[cfg(not(unix))]
	{
		let base = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
		PathBuf::from(base).join("bestool").join("wal-archive")
	}
}

/// A segment the archive command gave up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GivenUp {
	pub segment: String,
	pub at: Timestamp,
}

/// The segment a cluster last archived, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Archived {
	pub segment: String,
	pub at: Timestamp,
}

/// What the daemon keeps about a cluster it has prepared for archiving.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterRecord {
	/// The cluster's system identifier, in decimal.
	pub system_identifier: String,
	/// Where the cluster's data directory is.
	pub data_dir: PathBuf,
	/// The port the cluster answers on, which keys its Postgres application.
	pub port: u16,
	/// Whether the daemon has prepared the cluster's settings, so that taking
	/// it out of archiving means undoing them.
	#[serde(default)]
	pub prepared: bool,
	/// Whether Canopy names the cluster to archive.
	#[serde(default)]
	pub named: bool,
	/// The state last reported to Canopy.
	#[serde(default)]
	pub state: Option<String>,
	/// The last segment the daemon archived.
	#[serde(default)]
	pub last_archived: Option<Archived>,
}

impl ClusterRecord {
	fn path_in(dir: &Path, system_identifier: &str) -> PathBuf {
		dir.join(format!("{system_identifier}.json"))
	}

	/// Write the record, replacing any earlier one whole.
	pub fn write_in(&self, dir: &Path) -> io::Result<()> {
		fs::create_dir_all(dir)?;
		let path = Self::path_in(dir, &self.system_identifier);
		let staged = path.with_extension("json.new");
		fs::write(
			&staged,
			serde_json::to_vec_pretty(self).map_err(io::Error::other)?,
		)?;
		fs::rename(staged, path)
	}

	/// Forget a cluster.
	pub fn remove_in(dir: &Path, system_identifier: &str) -> io::Result<()> {
		match fs::remove_file(Self::path_in(dir, system_identifier)) {
			Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
			_ => Ok(()),
		}
	}

	/// Every record under `dir`. A file that doesn't read or parse is skipped.
	pub fn read_all_in(dir: &Path) -> Vec<Self> {
		let Ok(entries) = fs::read_dir(dir) else {
			return Vec::new();
		};
		let mut records: Vec<Self> = entries
			.filter_map(Result::ok)
			.map(|entry| entry.path())
			.filter(|path| path.extension().is_some_and(|ext| ext == "json"))
			.filter_map(|path| serde_json::from_slice(&fs::read(path).ok()?).ok())
			.collect();
		records.sort_by(|a, b| a.system_identifier.cmp(&b.system_identifier));
		records
	}
}

/// Add a given-up segment to the cluster's record in its data directory.
pub fn record_given_up(data_dir: &Path, given_up: &GivenUp) -> io::Result<()> {
	let mut line = serde_json::to_vec(given_up).map_err(io::Error::other)?;
	line.push(b'\n');
	fs::OpenOptions::new()
		.create(true)
		.append(true)
		.open(data_dir.join(GIVEN_UP_RECORD))?
		.write_all(&line)
}

/// The segments recorded as given up in the cluster's data directory. A line
/// that doesn't parse is skipped.
pub fn read_given_up(data_dir: &Path) -> Vec<GivenUp> {
	let Ok(text) = fs::read_to_string(data_dir.join(GIVEN_UP_RECORD)) else {
		return Vec::new();
	};
	text.lines()
		.filter_map(|line| serde_json::from_str(line).ok())
		.collect()
}

/// Forget the segments recorded as given up, as once the archive takes a
/// segment again they no longer describe its state.
pub fn clear_given_up(data_dir: &Path) {
	let _ = fs::remove_file(data_dir.join(GIVEN_UP_RECORD));
}

#[cfg(test)]
mod tests {
	use super::*;

	fn at(text: &str) -> Timestamp {
		text.parse().unwrap()
	}

	#[test]
	fn records_round_trip_and_forget() {
		let dir = tempfile::tempdir().unwrap();
		let record = ClusterRecord {
			system_identifier: "7312345678901234567".into(),
			data_dir: "/var/lib/postgresql/16/main".into(),
			port: 5432,
			prepared: true,
			named: true,
			state: Some("archiving".into()),
			last_archived: Some(Archived {
				segment: "000000010000000000000003".into(),
				at: at("2026-12-03T00:00:00Z"),
			}),
		};
		record.write_in(dir.path()).unwrap();
		let other = ClusterRecord {
			system_identifier: "1".into(),
			named: false,
			state: None,
			last_archived: None,
			..record.clone()
		};
		other.write_in(dir.path()).unwrap();

		assert_eq!(
			ClusterRecord::read_all_in(dir.path()),
			vec![other.clone(), record.clone()]
		);

		ClusterRecord::remove_in(dir.path(), &other.system_identifier).unwrap();
		ClusterRecord::remove_in(dir.path(), &other.system_identifier).unwrap();
		assert_eq!(ClusterRecord::read_all_in(dir.path()), vec![record]);
	}

	#[test]
	fn an_unreadable_record_is_skipped() {
		let dir = tempfile::tempdir().unwrap();
		fs::write(dir.path().join("1.json"), "not json").unwrap();
		fs::write(dir.path().join("notes.txt"), "{}").unwrap();
		assert!(ClusterRecord::read_all_in(dir.path()).is_empty());
		assert!(ClusterRecord::read_all_in(&dir.path().join("missing")).is_empty());
	}

	#[test]
	fn given_up_segments_accumulate_and_clear() {
		let dir = tempfile::tempdir().unwrap();
		assert!(read_given_up(dir.path()).is_empty());

		let first = GivenUp {
			segment: "000000010000000000000001".into(),
			at: at("2026-12-03T00:00:00Z"),
		};
		let second = GivenUp {
			segment: "000000010000000000000002".into(),
			at: at("2026-12-03T00:01:00Z"),
		};
		record_given_up(dir.path(), &first).unwrap();
		record_given_up(dir.path(), &second).unwrap();
		fs::OpenOptions::new()
			.append(true)
			.open(dir.path().join(GIVEN_UP_RECORD))
			.unwrap()
			.write_all(b"torn line\n")
			.unwrap();
		assert_eq!(read_given_up(dir.path()), vec![first, second]);

		clear_given_up(dir.path());
		assert!(read_given_up(dir.path()).is_empty());
		clear_given_up(dir.path());
	}
}
