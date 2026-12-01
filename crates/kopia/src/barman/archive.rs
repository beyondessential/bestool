//! Archiving a WAL file at its `.zst` key, never replacing an existing object.

// spec: WAL

use std::{
	fs::File,
	io::{self, Read, Write},
	path::{Path, PathBuf},
};

use hyper::StatusCode;
use sha2::{Digest as _, Sha256};
use thiserror::Error;
use tokio::task::spawn_blocking;

use super::{
	client::{Client, Error, PutOutcome, Upload},
	codec::zstd_encoder,
	destination::ServerName,
	layout::{Compression, key},
	name::WalFile,
	transfer::{self, ChannelBody, TransferError},
};

/// What archiving a file found at its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveOutcome {
	/// No object existed at the key, and the file is now stored there.
	Archived,
	/// An object with identical content already exists at the key.
	AlreadyArchived,
	/// An object with different content exists at the key, and was left as it
	/// was. Each checksum is the lowercase hex SHA-256 of the uncompressed
	/// content.
	Conflict {
		key: String,
		ours: String,
		theirs: String,
	},
}

#[derive(Debug, Error)]
pub enum ArchiveError {
	#[error("{} is not named as a WAL file", .0.display())]
	InvalidName(PathBuf),
	#[error("could not read {}", path.display())]
	Read {
		path: PathBuf,
		#[source]
		source: io::Error,
	},
	/// The object already at the key, which records no checksum, could not
	/// be decompressed to compare it.
	#[error("the existing object at {key} does not decompress")]
	Undecodable {
		key: String,
		#[source]
		source: io::Error,
	},
	#[error(transparent)]
	Request(#[from] Error),
}

/// Archive the WAL file at `path` for `server`, named by its file name.
///
/// The file is read twice, once to checksum its compressed form and once to
/// upload it, and nothing is written to local disk.
///
/// When the store refuses the write but the object it refused for is gone by
/// the time it is read back, the write is tried once more; a second such
/// refusal is a store failure.
pub async fn archive(
	client: &Client,
	server: &ServerName,
	path: &Path,
) -> Result<ArchiveOutcome, ArchiveError> {
	let file: WalFile = path
		.file_name()
		.and_then(|name| name.to_str())
		.and_then(|name| name.parse().ok())
		.ok_or_else(|| ArchiveError::InvalidName(path.into()))?;
	let key = key(
		&client.destination().server_root(server),
		&file,
		Compression::Zstd,
	);

	let source = path.to_owned();
	let upload = transfer::joined(spawn_blocking(move || digest(File::open(source)?)))
		.await
		.and_then(|digested| digested)
		.map_err(|source| read_error(path, source))?;
	let ours = hex::encode(upload.uncompressed_sha256);

	for _ in 0..2 {
		if put(client, &key, &upload, path).await? == PutOutcome::Created {
			return Ok(ArchiveOutcome::Archived);
		}
		let theirs = transfer::content_checksum(client, &key, Compression::Zstd)
			.await
			.map_err(|err| match err {
				TransferError::Request(err) => ArchiveError::Request(err),
				TransferError::Decode(source) | TransferError::Local(source) => {
					ArchiveError::Undecodable {
						key: key.clone(),
						source,
					}
				}
			})?;
		match theirs {
			Some(theirs) if theirs == ours => return Ok(ArchiveOutcome::AlreadyArchived),
			Some(theirs) => return Ok(ArchiveOutcome::Conflict { key, ours, theirs }),
			None => tracing::debug!(key, "refused object is gone; writing again"),
		}
	}
	Err(Error::Store {
		status: StatusCode::PRECONDITION_FAILED,
		code: None,
		message: format!("an object at {key} refused the write but could not be read back"),
	}
	.into())
}

fn read_error(path: &Path, source: io::Error) -> ArchiveError {
	ArchiveError::Read {
		path: path.into(),
		source,
	}
}

/// Compress the file at `path` again, streaming it into a conditional PUT.
async fn put(
	client: &Client,
	key: &str,
	upload: &Upload,
	path: &Path,
) -> Result<PutOutcome, ArchiveError> {
	let (body, tx) = ChannelBody::new(upload.length);
	let source = path.to_owned();
	let feeding = spawn_blocking(move || transfer::feed(zstd_encoder(File::open(source)?)?, &tx));
	let put = client.put_if_absent(key, upload, body).await;
	// A refusal can come before the store has taken the whole body, and then
	// the feeding task stops once the body is dropped, with nothing to report.
	// A failed read of the file fails the body, which shows as a transport
	// failure, so only then and on success is the task waited for.
	if matches!(put, Ok(PutOutcome::Created) | Err(Error::Transport(_))) {
		transfer::joined(feeding)
			.await
			.and_then(|fed| fed)
			.map_err(|source| read_error(path, source))?;
	}
	Ok(put?)
}

/// What an upload of `source`, zstd-compressed, declares, from reading it
/// once through the encoder into hashers.
fn digest(source: impl Read) -> io::Result<Upload> {
	let mut uncompressed = Sha256::new();
	let mut compressed = HashingSink::default();
	io::copy(
		&mut zstd_encoder(Tee {
			inner: source,
			hasher: &mut uncompressed,
		})?,
		&mut compressed,
	)?;
	Ok(Upload {
		length: compressed.length,
		sha256: compressed.hasher.finalize().into(),
		uncompressed_sha256: uncompressed.finalize().into(),
	})
}

/// Hashes what is read through it.
struct Tee<'a, R> {
	inner: R,
	hasher: &'a mut Sha256,
}

impl<R: Read> Read for Tee<'_, R> {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		let read = self.inner.read(buf)?;
		self.hasher.update(&buf[..read]);
		Ok(read)
	}
}

/// Hashes and counts what is written to it, keeping nothing.
#[derive(Default)]
struct HashingSink {
	hasher: Sha256,
	length: u64,
}

impl Write for HashingSink {
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		self.hasher.update(buf);
		self.length += buf.len() as u64;
		Ok(buf.len())
	}

	fn flush(&mut self) -> io::Result<()> {
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use super::*;
	use crate::{
		barman::{
			Destination,
			transfer::tests::{sample, zstd},
		},
		proxy::{Credentials, StaticCredentialProvider},
	};

	/// A client for an address nothing listens on, for what fails before any
	/// request.
	fn offline_client() -> Client {
		Client::new(
			Destination {
				bucket: "bucket".into(),
				prefix: "wal".into(),
				region: "us-east-1".into(),
				endpoint: "http://127.0.0.1:9".into(),
				host: "127.0.0.1:9".into(),
			},
			Arc::new(StaticCredentialProvider(Credentials {
				access_key: "access".into(),
				secret_key: "secret".into(),
				session_token: None,
			})),
		)
		.unwrap()
	}

	#[tokio::test]
	async fn refuses_files_not_named_as_wal() {
		let client = offline_client();
		let server = ServerName::new("db").unwrap();
		for name in [
			"0000000100000000000000a3",
			"000000000000000000000001",
			"postmaster.pid",
			"00000001.history.tmp",
		] {
			let path = Path::new("/nonexistent/pg_wal").join(name);
			assert!(
				matches!(
					archive(&client, &server, &path).await,
					Err(ArchiveError::InvalidName(refused)) if refused == path
				),
				"{name}"
			);
		}
	}

	#[tokio::test]
	async fn reports_an_unreadable_file() {
		let client = offline_client();
		let server = ServerName::new("db").unwrap();
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("000000010000000000000001");
		assert!(matches!(
			archive(&client, &server, &path).await,
			Err(ArchiveError::Read { path: unread, .. }) if unread == path
		));
	}

	#[test]
	fn digest_declares_the_compressed_body() {
		let input = sample();
		let compressed = zstd(&input);
		let upload = digest(input.as_slice()).unwrap();
		assert_eq!(upload.length, compressed.len() as u64);
		assert_eq!(upload.sha256, <[u8; 32]>::from(Sha256::digest(&compressed)));
		assert_eq!(
			upload.uncompressed_sha256,
			<[u8; 32]>::from(Sha256::digest(&input))
		);
	}

	#[test]
	fn digest_of_an_empty_file() {
		let upload = digest(io::empty()).unwrap();
		assert_eq!(upload.length, zstd(b"").len() as u64);
		assert_eq!(
			hex::encode(upload.uncompressed_sha256),
			"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
		);
	}
}
