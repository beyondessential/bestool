//! Fetching a WAL file to a local path, whole and verified or not at all.

// spec: WAL

use std::{
	ffi::OsString,
	io::{self, Read},
	path::{Path, PathBuf},
};

use tempfile::NamedTempFile;
use thiserror::Error;
use tokio::task::spawn_blocking;

use super::{
	client::{Client, Error, ListedObject, ObjectBody},
	destination::{ServerName, ServerRoot},
	layout::{Classified, Compression, UnsupportedCompression, classify, key},
	name::WalFile,
	transfer::{self, TransferError},
};

/// What fetching a file found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchOutcome {
	/// The file is at the destination path, decompressed from the object at
	/// `key`, and checked where a checksum was known.
	Fetched { key: String },
	/// The archive holds no such file.
	NotFound,
	/// The file is stored under several compressions whose decompressed
	/// contents differ; these are their keys.
	Ambiguous(Vec<String>),
	/// The object at `key` is corrupt.
	Corrupt { key: String, cause: Corruption },
	/// The file is stored under a compression this library does not read.
	Unsupported {
		key: String,
		compression: UnsupportedCompression,
	},
}

/// How an object is corrupt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Corruption {
	/// The decompressed content does not match the object's checksum. Each
	/// checksum is lowercase hex SHA-256.
	ChecksumMismatch { expected: String, actual: String },
	/// The object does not decompress under its key's compression.
	Undecodable { reason: String },
}

impl Corruption {
	fn undecodable(err: &io::Error) -> Self {
		Self::Undecodable {
			reason: err.to_string(),
		}
	}
}

#[derive(Debug, Error)]
pub enum FetchError {
	#[error(transparent)]
	Request(#[from] Error),
	#[error("could not write {}", path.display())]
	Write {
		path: PathBuf,
		#[source]
		source: io::Error,
	},
}

/// An object holding the file asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
	key: String,
	compression: Compression,
}

/// What to do about the objects holding the file asked for.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
	NotFound,
	Unsupported {
		key: String,
		compression: UnsupportedCompression,
	},
	/// One or more objects under compressions this library reads, most
	/// preferred first.
	Read(Vec<Candidate>),
}

/// Fetch `file` from `server`'s archive to `dest`, decompressed.
///
/// The content is written to a temporary file beside `dest` and moved there
/// only once complete and checked, so `dest` is left untouched by anything
/// but [`FetchOutcome::Fetched`].
///
/// Where the file is stored under several compressions, their checksums are
/// compared, from metadata where every copy records one and otherwise by
/// downloading the copies that do not. If any copy is under a compression
/// this library does not read, it cannot be compared, and the fetch reports
/// [`FetchOutcome::Unsupported`] naming it.
pub async fn fetch(
	client: &Client,
	server: &ServerName,
	file: &WalFile,
	dest: &Path,
) -> Result<FetchOutcome, FetchError> {
	let root = client.destination().server_root(server);
	let listing = client
		.list(&key(&root, file, Compression::None), false)
		.await?;
	let candidates = match plan(&root, file, listing.objects) {
		Plan::NotFound => return Ok(FetchOutcome::NotFound),
		Plan::Unsupported { key, compression } => {
			return Ok(FetchOutcome::Unsupported { key, compression });
		}
		Plan::Read(candidates) => candidates,
	};

	let (chosen, agreed) = if let [only] = candidates.as_slice() {
		(only.clone(), None)
	} else {
		let mut checksums = Vec::with_capacity(candidates.len());
		for candidate in candidates {
			match transfer::content_checksum(client, &candidate.key, candidate.compression).await {
				Ok(Some(checksum)) => checksums.push((candidate, checksum)),
				Ok(None) => {}
				Err(TransferError::Decode(err)) => {
					return Ok(FetchOutcome::Corrupt {
						key: candidate.key,
						cause: Corruption::undecodable(&err),
					});
				}
				Err(TransferError::Request(err)) => return Err(err.into()),
				Err(TransferError::Local(source)) => return Err(write_error(dest, source)),
			}
		}
		let Some((first, agreed)) = checksums.first().cloned() else {
			return Ok(FetchOutcome::NotFound);
		};
		if checksums.iter().any(|(_, checksum)| *checksum != agreed) {
			return Ok(FetchOutcome::Ambiguous(
				checksums
					.into_iter()
					.map(|(candidate, _)| candidate.key)
					.collect(),
			));
		}
		(first, Some(agreed))
	};

	let Some(object) = client.get(&chosen.key).await? else {
		return Ok(FetchOutcome::NotFound);
	};
	let expected = object
		.meta
		.uncompressed_sha256
		.map(|checksum| checksum.to_ascii_lowercase())
		.or(agreed);
	write(object.body, chosen.compression, expected, dest)
		.await
		.map(|written| match written {
			Written::Fetched => FetchOutcome::Fetched {
				key: chosen.key.clone(),
			},
			Written::Corrupt(cause) => FetchOutcome::Corrupt {
				key: chosen.key.clone(),
				cause,
			},
		})
}

fn write_error(dest: &Path, source: io::Error) -> FetchError {
	FetchError::Write {
		path: dest.into(),
		source,
	}
}

/// Pick out the listed objects holding exactly `file`, under any compression.
fn plan(root: &ServerRoot, file: &WalFile, listed: Vec<ListedObject>) -> Plan {
	let mut candidates: Vec<Candidate> = listed
		.into_iter()
		.filter_map(|object| match classify(root, &object.key) {
			Classified::Wal {
				file: listed,
				compression,
			} if listed == *file => Some(Candidate {
				key: object.key,
				compression,
			}),
			_ => None,
		})
		.collect();
	candidates.sort_by_key(|candidate| preference(candidate.compression));

	if let Some(Candidate {
		key,
		compression: Compression::Unsupported(compression),
	}) = candidates
		.iter()
		.find(|candidate| !candidate.compression.is_supported())
	{
		return Plan::Unsupported {
			key: key.clone(),
			compression: *compression,
		};
	}
	if candidates.is_empty() {
		Plan::NotFound
	} else {
		Plan::Read(candidates)
	}
}

fn preference(compression: Compression) -> u8 {
	match compression {
		Compression::Zstd => 0,
		Compression::Gzip => 1,
		Compression::None => 2,
		Compression::Unsupported(_) => 3,
	}
}

#[derive(Debug, PartialEq, Eq)]
enum Written {
	Fetched,
	Corrupt(Corruption),
}

/// Decompress `body` into a temporary file beside `dest`, and move it to
/// `dest` if it decompresses and its checksum matches `expected` (lowercase
/// hex), when given.
///
/// On any other result, the temporary file is removed.
async fn write(
	body: ObjectBody,
	compression: Compression,
	expected: Option<String>,
	dest: &Path,
) -> Result<Written, FetchError> {
	let staging = dest.to_owned();
	let (temp, actual) =
		match transfer::decode(body, compression, move |decoded| stage(decoded, &staging)).await {
			Ok(staged) => staged,
			Err(TransferError::Decode(err)) => {
				return Ok(Written::Corrupt(Corruption::undecodable(&err)));
			}
			Err(TransferError::Request(err)) => return Err(err.into()),
			Err(TransferError::Local(source)) => return Err(write_error(dest, source)),
		};
	let actual = hex::encode(actual);
	if let Some(expected) = expected
		&& expected != actual
	{
		return Ok(Written::Corrupt(Corruption::ChecksumMismatch {
			expected,
			actual,
		}));
	}
	let target = dest.to_owned();
	transfer::joined(spawn_blocking(move || {
		temp.persist(target).map_err(|err| err.error)
	}))
	.await
	.and_then(|persisted| persisted)
	.map_err(|source| write_error(dest, source))?;
	Ok(Written::Fetched)
}

/// Write `decoded` to a new temporary file in `dest`'s directory, synced to
/// disk, returning it with the SHA-256 of its content.
fn stage(decoded: &mut dyn Read, dest: &Path) -> Result<(NamedTempFile, [u8; 32]), TransferError> {
	let name = dest.file_name().ok_or_else(|| {
		TransferError::Local(io::Error::new(
			io::ErrorKind::InvalidInput,
			"the destination has no file name",
		))
	})?;
	let dir = dest
		.parent()
		.filter(|dir| !dir.as_os_str().is_empty())
		.unwrap_or(Path::new("."));
	let mut prefix = OsString::from(".");
	prefix.push(name);
	prefix.push(".");

	let mut temp = tempfile::Builder::new()
		.prefix(&prefix)
		.suffix(".tmp")
		.tempfile_in(dir)
		.map_err(TransferError::Local)?;
	let checksum = transfer::copy_hashing(decoded, temp.as_file_mut())?;
	temp.as_file().sync_all().map_err(TransferError::Local)?;
	Ok((temp, checksum))
}

#[cfg(test)]
mod tests {
	use std::{fs, io::Write as _};

	use flate2::{Compression as GzLevel, write::GzEncoder};
	use sha2::{Digest as _, Sha256};

	use super::*;
	use crate::barman::{
		Timeline,
		name::SegmentName,
		transfer::tests::{body, sample, zstd},
	};

	fn root() -> ServerRoot {
		ServerRoot::new("wal", &ServerName::new("db").unwrap())
	}

	fn listed(keys: &[&str]) -> Vec<ListedObject> {
		keys.iter()
			.map(|key| ListedObject {
				key: key.to_string(),
				size: 1,
				last_modified: "2026-12-01T00:00:00Z".parse().unwrap(),
			})
			.collect()
	}

	fn candidate(key: &str, compression: Compression) -> Candidate {
		Candidate {
			key: key.into(),
			compression,
		}
	}

	const DIR: &str = "wal/db/wals/0000000100000000/";

	fn segment() -> WalFile {
		WalFile::Segment(SegmentName {
			timeline: Timeline::FIRST,
			log: 0,
			seg: 1,
		})
	}

	#[test]
	fn plan_keeps_only_the_exact_file() {
		let keys = [
			format!("{DIR}000000010000000000000001.partial.zst"),
			format!("{DIR}000000010000000000000001.00000028.backup.zst"),
			format!("{DIR}000000010000000000000001.gz"),
			format!("{DIR}000000010000000000000001.zst"),
			format!("{DIR}000000010000000000000001"),
			format!("{DIR}000000010000000000000001.zst.tmp"),
		];
		let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
		assert_eq!(
			plan(&root(), &segment(), listed(&keys)),
			Plan::Read(vec![
				candidate(keys[3], Compression::Zstd),
				candidate(keys[2], Compression::Gzip),
				candidate(keys[4], Compression::None),
			])
		);
	}

	#[test]
	fn plan_never_takes_a_partial_for_the_segment() {
		let key = format!("{DIR}000000010000000000000001.partial");
		assert_eq!(plan(&root(), &segment(), listed(&[&key])), Plan::NotFound);
		assert_eq!(plan(&root(), &segment(), Vec::new()), Plan::NotFound);
	}

	#[test]
	fn plan_finds_a_timeline_history_file() {
		let history = WalFile::TimelineHistory(Timeline::new(2).unwrap());
		assert_eq!(
			key(&root(), &history, Compression::None),
			"wal/db/wals/00000002.history"
		);
		let keys = [
			"wal/db/wals/00000002.history.gz",
			"wal/db/wals/00000002.history.tmp",
		];
		assert_eq!(
			plan(&root(), &history, listed(&keys)),
			Plan::Read(vec![candidate(keys[0], Compression::Gzip)])
		);
	}

	#[test]
	fn plan_reports_unsupported_even_beside_a_readable_copy() {
		let keys = [
			format!("{DIR}000000010000000000000001.zst"),
			format!("{DIR}000000010000000000000001.lz4"),
		];
		let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
		assert_eq!(
			plan(&root(), &segment(), listed(&keys)),
			Plan::Unsupported {
				key: keys[1].into(),
				compression: UnsupportedCompression::Lz4,
			}
		);
	}

	fn gzip(input: &[u8]) -> Vec<u8> {
		let mut encoder = GzEncoder::new(Vec::new(), GzLevel::default());
		encoder.write_all(input).unwrap();
		encoder.finish().unwrap()
	}

	fn entries(dir: &Path) -> Vec<OsString> {
		let mut names: Vec<_> = fs::read_dir(dir)
			.unwrap()
			.map(|entry| entry.unwrap().file_name())
			.collect();
		names.sort();
		names
	}

	#[tokio::test]
	async fn writes_each_compression() {
		let input = sample();
		let checksum = hex::encode(Sha256::digest(&input));
		for (compression, stored) in [
			(Compression::Zstd, zstd(&input)),
			(Compression::Gzip, gzip(&input)),
			(Compression::None, input.clone()),
		] {
			let dir = tempfile::tempdir().unwrap();
			let dest = dir.path().join("RECOVERYXLOG");
			let written = write(
				body(&stored, false),
				compression,
				Some(checksum.clone()),
				&dest,
			)
			.await
			.unwrap();
			assert_eq!(written, Written::Fetched, "{compression:?}");
			assert_eq!(fs::read(&dest).unwrap(), input, "{compression:?}");
			assert_eq!(entries(dir.path()), vec![OsString::from("RECOVERYXLOG")]);
		}
	}

	#[tokio::test]
	async fn writes_without_a_checksum() {
		let dir = tempfile::tempdir().unwrap();
		let dest = dir.path().join("00000002.history");
		let written = write(
			body(b"1\t0/3000000\tno recovery target\n", false),
			Compression::None,
			None,
			&dest,
		)
		.await
		.unwrap();
		assert_eq!(written, Written::Fetched);
		assert_eq!(
			fs::read(&dest).unwrap(),
			b"1\t0/3000000\tno recovery target\n"
		);
	}

	#[tokio::test]
	async fn corrupt_leaves_nothing() {
		let input = sample();
		let dir = tempfile::tempdir().unwrap();
		let dest = dir.path().join("RECOVERYXLOG");
		let expected = hex::encode(Sha256::digest(b"something else"));
		let written = write(
			body(&zstd(&input), false),
			Compression::Zstd,
			Some(expected.clone()),
			&dest,
		)
		.await
		.unwrap();
		assert_eq!(
			written,
			Written::Corrupt(Corruption::ChecksumMismatch {
				expected,
				actual: hex::encode(Sha256::digest(&input)),
			})
		);
		assert!(entries(dir.path()).is_empty());
	}

	#[tokio::test]
	async fn failed_download_leaves_nothing() {
		let dir = tempfile::tempdir().unwrap();
		let dest = dir.path().join("RECOVERYXLOG");
		let result = write(body(&sample(), true), Compression::None, None, &dest).await;
		assert!(matches!(
			result,
			Err(FetchError::Request(Error::Transport(_)))
		));
		assert!(entries(dir.path()).is_empty());
	}

	#[tokio::test]
	async fn undecodable_leaves_nothing() {
		let dir = tempfile::tempdir().unwrap();
		let dest = dir.path().join("RECOVERYXLOG");
		let mut stored = zstd(&sample());
		let middle = stored.len() / 2;
		stored[middle] ^= 0xFF;
		for (compression, stored) in [
			(Compression::Zstd, stored),
			(Compression::Gzip, b"not gzip".to_vec()),
		] {
			let written = write(body(&stored, false), compression, None, &dest)
				.await
				.unwrap();
			assert!(
				matches!(written, Written::Corrupt(Corruption::Undecodable { .. })),
				"{compression:?}"
			);
			assert!(entries(dir.path()).is_empty());
		}
	}

	#[tokio::test]
	async fn missing_directory_is_a_local_failure() {
		let dir = tempfile::tempdir().unwrap();
		let dest = dir.path().join("absent").join("RECOVERYXLOG");
		let result = write(body(b"wal", false), Compression::None, None, &dest).await;
		assert!(matches!(result, Err(FetchError::Write { path, .. }) if path == dest));
	}
}
