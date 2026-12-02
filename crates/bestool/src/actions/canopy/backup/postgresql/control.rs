//! A cluster's control file, read through `pg_controldata`.
//!
//! The control file holds what a stopped cluster still knows about itself: its
//! system identifier, the timeline and position of its latest checkpoint, and
//! its WAL segment size.

use std::{path::Path, process::Stdio};

use bes_errors::Result;
use snafu::{OptionExt as _, ResultExt as _, whatever};

/// What `pg_controldata` reports that WAL archiving and replay need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlData {
	/// The cluster's system identifier, in decimal.
	pub system_identifier: u64,
	/// The timeline of the latest checkpoint.
	pub timeline: u32,
	/// The WAL position of the latest checkpoint, as postgres prints one.
	pub checkpoint_location: String,
	/// The WAL segment size, in bytes.
	pub segment_size: u64,
}

/// Run `pg_controldata` for the cluster at `data_dir`, of postgres major
/// version `major`, as the postgres user.
pub async fn read(data_dir: &Path, major: &str) -> Result<ControlData> {
	let mut cmd = super::pg_command(&super::postgres_bin_versioned(
		"pg_controldata",
		major,
		data_dir,
	));
	// The keys parsed below are translated by the server's locale.
	cmd.env("LC_ALL", "C").env("LANGUAGE", "C");
	cmd.arg(data_dir).stdin(Stdio::null());
	let output = cmd
		.output()
		.await
		.whatever_context("spawning pg_controldata")?;
	if !output.status.success() {
		whatever!(
			"pg_controldata failed ({}): {}",
			output.status,
			String::from_utf8_lossy(&output.stderr).trim()
		);
	}
	parse(&String::from_utf8_lossy(&output.stdout))
}

/// The value of the line `key: value` in `text`.
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
	text.lines().find_map(|line| {
		let (name, value) = line.split_once(':')?;
		(name.trim() == key).then_some(value.trim())
	})
}

/// Parse `pg_controldata`'s output.
pub fn parse(text: &str) -> Result<ControlData> {
	let system_identifier = field(text, "Database system identifier")
		.and_then(|value| value.parse().ok())
		.whatever_context("pg_controldata reports no database system identifier")?;
	let timeline = field(text, "Latest checkpoint's TimeLineID")
		.and_then(|value| value.parse().ok())
		.whatever_context("pg_controldata reports no checkpoint timeline")?;
	let checkpoint_location = field(text, "Latest checkpoint location")
		.filter(|value| is_lsn(value))
		.whatever_context("pg_controldata reports no checkpoint location")?
		.to_owned();
	let segment_size = field(text, "Bytes per WAL segment")
		.and_then(|value| value.parse().ok())
		.whatever_context("pg_controldata reports no WAL segment size")?;
	Ok(ControlData {
		system_identifier,
		timeline,
		checkpoint_location,
		segment_size,
	})
}

/// Whether `text` is a WAL position as postgres prints one (`0/1A2B3C4D`).
pub fn is_lsn(text: &str) -> bool {
	let hex = |part: &str| {
		!part.is_empty() && part.len() <= 8 && part.chars().all(|c| c.is_ascii_hexdigit())
	};
	text.split_once('/')
		.is_some_and(|(high, low)| hex(high) && hex(low))
}

#[cfg(test)]
mod tests {
	use super::*;

	const OUTPUT: &str = "\
pg_control version number:            1700
Catalog version number:               202406281
Database system identifier:           7312345678901234567
Database cluster state:               in production
pg_control last modified:             Thu 03 Dec 2026 10:00:00 NZDT
Latest checkpoint location:           0/3000060
Latest checkpoint's REDO location:    0/3000028
Latest checkpoint's REDO WAL file:    000000020000000000000003
Latest checkpoint's TimeLineID:       2
Latest checkpoint's PrevTimeLineID:   1
Time of latest checkpoint:            Thu 03 Dec 2026 10:00:00 NZDT
Bytes per WAL segment:                67108864
Maximum data alignment:               8
";

	#[test]
	fn reads_the_fields_wal_archiving_needs() {
		assert_eq!(
			parse(OUTPUT).unwrap(),
			ControlData {
				system_identifier: 7312345678901234567,
				timeline: 2,
				checkpoint_location: "0/3000060".into(),
				segment_size: 67108864,
			}
		);
	}

	#[test]
	fn a_missing_field_is_an_error() {
		for key in [
			"Database system identifier",
			"Latest checkpoint location",
			"Latest checkpoint's TimeLineID",
			"Bytes per WAL segment",
		] {
			let without: String = OUTPUT
				.lines()
				.filter(|line| !line.starts_with(&format!("{key}:")))
				.map(|line| format!("{line}\n"))
				.collect();
			let err = parse(&without).unwrap_err();
			assert!(format!("{err:?}").contains("pg_controldata reports no"));
		}
	}

	#[test]
	fn a_translated_output_is_an_error_rather_than_a_guess() {
		assert!(parse("Numéro d'identifiant du système : 1\n").is_err());
	}

	#[test]
	fn lsns_are_two_hex_halves() {
		assert!(is_lsn("0/3000060"));
		assert!(is_lsn("1A/FFFFFFFF"));
		for bad in ["", "0", "/1", "0/", "0/123456789", "g/1", "0/1/2"] {
			assert!(!is_lsn(bad), "{bad:?}");
		}
	}
}
