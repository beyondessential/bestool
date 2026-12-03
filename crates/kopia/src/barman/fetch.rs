//! Fetching a WAL file to a local path, whole and verified or not at all.

// spec: WAL#fetching-a-file

use std::{
	ffi::OsString,
	io::{self, Read},
	path::{Path, PathBuf},
};

use snafu::{IntoError as _, ResultExt as _, Snafu};
use tempfile::NamedTempFile;
use tokio::task::spawn_blocking;

use super::{
	client::{Client, Error, ObjectBody},
	destination::ServerName,
	keys::{Checksums, Identities, KeyId, Recipients},
	layout::key,
	name::WalFile,
	transfer::{self, TransferError},
};

/// What fetching a file found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchOutcome {
	/// The file is at the destination path, decrypted, decompressed and checked
	/// from the object at `key`.
	Fetched { key: String },
	/// The archive holds no such file.
	NotFound,
	/// None of the identities opens the object at `key`.
	Unopenable { key: String },
	/// The object at `key` is corrupt.
	Corrupt { key: String, cause: Corruption },
}

/// How an object is corrupt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Corruption {
	/// The object does not decrypt to its end: it is truncated, altered, or not
	/// an age file.
	Undecryptable { reason: String },
	/// The decrypted content does not decompress.
	Undecodable { reason: String },
	/// The object records no checksum under the key id of the identity that
	/// opened it.
	MissingChecksum { key_id: KeyId },
	/// The content does not match the object's checksum under the key id of
	/// the identity that opened it. Each checksum is lowercase hex.
	ChecksumMismatch {
		key_id: KeyId,
		expected: String,
		actual: String,
	},
}

#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum FetchError {
	#[snafu(transparent)]
	Request { source: Error },
	#[snafu(display("could not write {}", path.display()))]
	Write { path: PathBuf, source: io::Error },
}

/// Fetch `file` from `server`'s archive to `dest`, opening it with whichever
/// of `identities` it is encrypted to.
///
/// The content is written to a temporary file beside `dest` and moved there
/// only once complete and checked, so `dest` is left untouched by anything
/// but [`FetchOutcome::Fetched`].
pub async fn fetch(
	client: &Client,
	server: &ServerName,
	file: &WalFile,
	identities: &Identities,
	dest: &Path,
) -> Result<FetchOutcome, FetchError> {
	let key = key(&client.destination().server_root(server), file);
	let Some(object) = client.get(&key).await? else {
		return Ok(FetchOutcome::NotFound);
	};
	match write(object.body, object.meta.checksums, identities, dest).await? {
		Written::Fetched => Ok(FetchOutcome::Fetched { key }),
		Written::Unopenable => Ok(FetchOutcome::Unopenable { key }),
		Written::Corrupt(cause) => Ok(FetchOutcome::Corrupt { key, cause }),
	}
}

#[derive(Debug, PartialEq, Eq)]
enum Written {
	Fetched,
	Unopenable,
	Corrupt(Corruption),
}

/// What staging the content found.
enum Staged {
	Ready(NamedTempFile),
	Corrupt(Corruption),
}

/// Decrypt and decompress `body` into a temporary file beside `dest`, and move
/// it to `dest` if its checksum matches the one in `checksums` under the key
/// id of the identity that opened it.
///
/// On any other result, the temporary file is removed.
async fn write(
	body: ObjectBody,
	checksums: Checksums,
	identities: &Identities,
	dest: &Path,
) -> Result<Written, FetchError> {
	let staging = dest.to_owned();
	let staged = transfer::open(body, identities.clone(), move |identity, decoded| {
		let key_id = identity.recipient().key_id();
		let Some(expected) = checksums.get(&key_id).cloned() else {
			return Ok(Staged::Corrupt(Corruption::MissingChecksum { key_id }));
		};
		let recipients = Recipients::new([identity.recipient().clone()])
			.expect("one recipient is not an empty set");
		let (temp, actual) = stage(decoded, &staging, &recipients, key_id)?;
		Ok(if actual == expected {
			Staged::Ready(temp)
		} else {
			Staged::Corrupt(Corruption::ChecksumMismatch {
				key_id,
				expected,
				actual,
			})
		})
	})
	.await;
	let temp = match staged {
		Ok(Staged::Ready(temp)) => temp,
		Ok(Staged::Corrupt(cause)) => return Ok(Written::Corrupt(cause)),
		Err(TransferError::Unopenable) => return Ok(Written::Unopenable),
		Err(TransferError::Undecryptable(reason)) => {
			return Ok(Written::Corrupt(Corruption::Undecryptable { reason }));
		}
		Err(TransferError::Decode(err)) => {
			return Ok(Written::Corrupt(Corruption::Undecodable {
				reason: err.to_string(),
			}));
		}
		Err(TransferError::Request(err)) => return Err(err.into()),
		Err(TransferError::Local(source)) => {
			return Err(WriteSnafu { path: dest }.into_error(source));
		}
	};
	let target = dest.to_owned();
	transfer::joined(spawn_blocking(move || {
		temp.persist(target).map_err(|err| err.error)
	}))
	.await
	.and_then(|persisted| persisted)
	.context(WriteSnafu { path: dest })?;
	Ok(Written::Fetched)
}

/// Write `decoded` to a new temporary file in `dest`'s directory, synced to
/// disk, returning it with its checksum under `key_id`, one of `recipients`.
fn stage(
	decoded: &mut dyn Read,
	dest: &Path,
	recipients: &Recipients,
	key_id: KeyId,
) -> Result<(NamedTempFile, String), TransferError> {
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
	let mut checksummer = recipients.checksummer();
	transfer::copy_checksumming(decoded, temp.as_file_mut(), &mut checksummer)?;
	temp.as_file().sync_all().map_err(TransferError::Local)?;
	let mut checksums = checksummer.finish();
	let checksum = checksums
		.remove(&key_id)
		.expect("the checksummer covers the key id it was made for");
	Ok((temp, checksum))
}

#[cfg(test)]
mod tests {
	use std::fs;

	use super::*;
	use crate::barman::{
		keys::Identity,
		transfer::tests::{body, checksums, identity as fresh, sample, sealed},
	};

	fn entries(dir: &Path) -> Vec<OsString> {
		let mut names: Vec<_> = fs::read_dir(dir)
			.unwrap()
			.map(|entry| entry.unwrap().file_name())
			.collect();
		names.sort();
		names
	}

	fn only(identity: &Identity) -> Identities {
		Identities::new([identity.clone()]).unwrap()
	}

	#[tokio::test]
	async fn writes_the_opened_content() {
		let identity = fresh();
		let input = sample();
		let dir = tempfile::tempdir().unwrap();
		let dest = dir.path().join("RECOVERYXLOG");
		let written = write(
			body(&sealed(&identity, &input), false),
			checksums(&identity, &input),
			&Identities::new([fresh(), identity.clone()])
				.unwrap(),
			&dest,
		)
		.await
		.unwrap();
		assert_eq!(written, Written::Fetched);
		assert_eq!(fs::read(&dest).unwrap(), input);
		assert_eq!(entries(dir.path()), vec![OsString::from("RECOVERYXLOG")]);
	}

	#[tokio::test]
	async fn mismatch_leaves_nothing() {
		let identity = fresh();
		let input = sample();
		let dir = tempfile::tempdir().unwrap();
		let dest = dir.path().join("RECOVERYXLOG");
		let key_id = identity.recipient().key_id();
		let expected = checksums(&identity, b"something else")[&key_id].clone();
		let written = write(
			body(&sealed(&identity, &input), false),
			[(key_id, expected.clone())].into(),
			&only(&identity),
			&dest,
		)
		.await
		.unwrap();
		assert_eq!(
			written,
			Written::Corrupt(Corruption::ChecksumMismatch {
				key_id,
				expected,
				actual: checksums(&identity, &input)[&key_id].clone(),
			})
		);
		assert!(entries(dir.path()).is_empty());
	}

	#[tokio::test]
	async fn missing_checksum_leaves_nothing() {
		let identity = fresh();
		let other = fresh();
		let input = sample();
		let dir = tempfile::tempdir().unwrap();
		let dest = dir.path().join("RECOVERYXLOG");
		let written = write(
			body(&sealed(&identity, &input), false),
			checksums(&other, &input),
			&only(&identity),
			&dest,
		)
		.await
		.unwrap();
		assert_eq!(
			written,
			Written::Corrupt(Corruption::MissingChecksum {
				key_id: identity.recipient().key_id()
			})
		);
		assert!(entries(dir.path()).is_empty());
	}

	#[tokio::test]
	async fn unopenable_leaves_nothing() {
		let identity = fresh();
		let input = sample();
		let dir = tempfile::tempdir().unwrap();
		let dest = dir.path().join("RECOVERYXLOG");
		let written = write(
			body(&sealed(&identity, &input), false),
			checksums(&identity, &input),
			&only(&fresh()),
			&dest,
		)
		.await
		.unwrap();
		assert_eq!(written, Written::Unopenable);
		assert!(entries(dir.path()).is_empty());
	}

	#[tokio::test]
	async fn failed_download_leaves_nothing() {
		let identity = fresh();
		let input = sample();
		let dir = tempfile::tempdir().unwrap();
		let dest = dir.path().join("RECOVERYXLOG");
		let result = write(
			body(&sealed(&identity, &input), true),
			checksums(&identity, &input),
			&only(&identity),
			&dest,
		)
		.await;
		assert!(matches!(
			result,
			Err(FetchError::Request {
				source: Error::Transport { .. }
			})
		));
		assert!(entries(dir.path()).is_empty());
	}

	#[tokio::test]
	async fn truncated_leaves_nothing() {
		let identity = fresh();
		let input = sample();
		let dir = tempfile::tempdir().unwrap();
		let dest = dir.path().join("RECOVERYXLOG");
		let object = sealed(&identity, &input);
		let written = write(
			body(&object[..object.len() - 1], false),
			checksums(&identity, &input),
			&only(&identity),
			&dest,
		)
		.await
		.unwrap();
		assert!(
			matches!(
				written,
				Written::Corrupt(Corruption::Undecryptable { .. })
			),
			"{written:?}"
		);
		assert!(entries(dir.path()).is_empty());
	}

	#[tokio::test]
	async fn missing_directory_is_a_local_failure() {
		let identity = fresh();
		let dir = tempfile::tempdir().unwrap();
		let dest = dir.path().join("absent").join("RECOVERYXLOG");
		let result = write(
			body(&sealed(&identity, b"wal"), false),
			checksums(&identity, b"wal"),
			&only(&identity),
			&dest,
		)
		.await;
		assert!(matches!(result, Err(FetchError::Write { path, .. }) if path == dest));
	}
}
