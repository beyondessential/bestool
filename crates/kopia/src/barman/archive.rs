//! Archiving a WAL file at its key, encrypted, never replacing an existing
//! object.

// spec: WAL#archiving-a-file

use std::{
	fs::File,
	io,
	path::{Path, PathBuf},
};

use futures::stream::{self, StreamExt as _};
use hyper::StatusCode;
use snafu::{OptionExt as _, ResultExt as _, Snafu};
use tokio::{sync::mpsc, task::spawn_blocking};

use super::{
	client::{Client, Error, PutOutcome},
	codec::seal,
	destination::ServerName,
	keys::{Checksums, Recipients},
	layout::key,
	name::WalFile,
	transfer::{self, PART_WINDOW, Part, PartSink, Tee},
};

/// What archiving a file found at its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveOutcome {
	/// No object existed at the key, and the file is now stored there.
	Archived,
	/// An object with identical content already exists at the key.
	AlreadyArchived,
	/// An object with different content, or content that cannot be compared,
	/// exists at the key, and was left as it was.
	Conflict {
		key: String,
		/// The file's checksums, by key id.
		ours: Checksums,
		/// The existing object's checksums under the same key ids; empty when
		/// it records none of them.
		theirs: Checksums,
	},
}

#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum ArchiveError {
	#[snafu(display("{} is not named as a WAL file", path.display()))]
	InvalidName { path: PathBuf },
	#[snafu(display("could not read {}", path.display()))]
	Read { path: PathBuf, source: io::Error },
	#[snafu(display("{} changed while it was being archived", path.display()))]
	Changed { path: PathBuf },
	#[snafu(transparent)]
	Request { source: Error },
}

/// Archive the WAL file at `path` for `server`, named by its file name,
/// encrypted to `recipients`.
///
/// The file is read once to checksum it, and an existing object at its key is
/// compared by checksum without being downloaded. Otherwise it is read again
/// to compress, encrypt and upload it in parts, and the upload completes only
/// if no object has appeared at the key meanwhile. Nothing is written to
/// local disk.
///
/// When completing is refused but no object is found at the key afterwards,
/// the upload is tried once more; a second such refusal is a store failure.
pub async fn archive(
	client: &Client,
	server: &ServerName,
	path: &Path,
	recipients: &Recipients,
) -> Result<ArchiveOutcome, ArchiveError> {
	let file: WalFile = path
		.file_name()
		.and_then(|name| name.to_str())
		.and_then(|name| name.parse().ok())
		.context(InvalidNameSnafu { path })?;
	let key = key(&client.destination().server_root(server), &file);

	let ours = checksums(path, recipients).await?;
	for _ in 0..2 {
		if let Some(existing) = client.head(&key).await? {
			return Ok(compare(key, ours, existing.checksums));
		}
		if upload(client, &key, path, recipients, &ours).await? == PutOutcome::Created {
			return Ok(ArchiveOutcome::Archived);
		}
		tracing::debug!(key, "completing the upload was refused; comparing again");
	}
	Err(Error::Store {
		status: StatusCode::PRECONDITION_FAILED,
		code: None,
		message: format!("an object at {key} refused the write but could not be read back"),
	}
	.into())
}

/// The file's checksums under every recipient's checksum key.
async fn checksums(path: &Path, recipients: &Recipients) -> Result<Checksums, ArchiveError> {
	let source = path.to_owned();
	let mut checksummer = recipients.checksummer();
	transfer::joined(spawn_blocking(move || {
		io::copy(
			&mut Tee {
				inner: File::open(source)?,
				checksummer: &mut checksummer,
			},
			&mut io::sink(),
		)?;
		Ok(checksummer.finish())
	}))
	.await
	.and_then(|read| read)
	.context(ReadSnafu { path })
}

/// Compare an existing object's checksums with the file's, under the key ids
/// the file was checksummed under.
fn compare(key: String, ours: Checksums, existing: Checksums) -> ArchiveOutcome {
	let theirs: Checksums = existing
		.into_iter()
		.filter(|(id, _)| ours.contains_key(id))
		.collect();
	if !theirs.is_empty() && theirs.iter().all(|(id, checksum)| ours[id] == *checksum) {
		ArchiveOutcome::AlreadyArchived
	} else {
		ArchiveOutcome::Conflict { key, ours, theirs }
	}
}

/// Upload the file at `key` as a multipart upload, aborting the upload unless
/// it completes.
async fn upload(
	client: &Client,
	key: &str,
	path: &Path,
	recipients: &Recipients,
	ours: &Checksums,
) -> Result<PutOutcome, ArchiveError> {
	let upload_id = client.create_multipart_upload(key, ours).await?;
	let outcome = upload_parts(client, key, &upload_id, path, recipients, ours).await;
	if !matches!(outcome, Ok(PutOutcome::Created))
		&& let Err(err) = client.abort_multipart_upload(key, &upload_id).await
	{
		tracing::warn!(key, %err, "could not abort an unfinished upload");
	}
	outcome
}

/// Read the file again, compressing and encrypting it into parts that are
/// uploaded as they fill, then complete the upload if the file read the same
/// as it did when checksummed.
async fn upload_parts(
	client: &Client,
	key: &str,
	upload_id: &str,
	path: &Path,
	recipients: &Recipients,
	ours: &Checksums,
) -> Result<PutOutcome, ArchiveError> {
	let (tx, rx) = mpsc::channel::<Part>(1);
	let source = path.to_owned();
	let sealing_recipients = recipients.clone();
	let sealing = spawn_blocking(move || {
		let mut checksummer = sealing_recipients.checksummer();
		let sink = seal(
			Tee {
				inner: File::open(source)?,
				checksummer: &mut checksummer,
			},
			&sealing_recipients,
			PartSink::new(tx),
		)?;
		sink.finish()?;
		Ok(checksummer.finish())
	});

	// Parts are numbered as they come off the sealing task, and uploaded a
	// window at a time, so each part's round trip overlaps the next's. They
	// complete in any order, and are put back in order to finish the upload.
	let numbered = Box::pin(stream::unfold((rx, 0u32), |(mut rx, last)| async move {
		let part = rx.recv().await?;
		let number = last + 1;
		Some(((number, part), (rx, number)))
	}));
	let mut uploads = numbered
		.map(|(number, part)| client.upload_part(key, upload_id, number, part.bytes, part.sha256))
		.buffer_unordered(PART_WINDOW);

	let mut parts = Vec::new();
	let mut uploading = Ok(());
	while let Some(uploaded) = uploads.next().await {
		match uploaded {
			Ok(uploaded) => parts.push(uploaded),
			Err(err) => {
				uploading = Err(err);
				break;
			}
		}
	}
	// Once the upload has stopped, the sealing task stops at its next part.
	drop(uploads);
	parts.sort_by_key(|part| part.number);
	let sealed = transfer::joined(sealing).await.and_then(|sealed| sealed);
	uploading?;
	let again = sealed.context(ReadSnafu { path })?;
	if again != *ours {
		return ChangedSnafu { path }.fail();
	}
	Ok(client
		.complete_multipart_upload(key, upload_id, &parts)
		.await?)
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use super::*;
	use crate::{
		barman::{Destination, KeyId, transfer::tests::identity},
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

	fn recipients() -> Recipients {
		Recipients::new([identity().recipient().clone()]).unwrap()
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
					archive(&client, &server, &path, &recipients()).await,
					Err(ArchiveError::InvalidName { path: refused }) if refused == path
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
			archive(&client, &server, &path, &recipients()).await,
			Err(ArchiveError::Read { path: unread, .. }) if unread == path
		));
	}

	fn id(n: u8) -> KeyId {
		format!("{n:016x}").parse().unwrap()
	}

	fn sums(pairs: &[(u8, &str)]) -> Checksums {
		pairs
			.iter()
			.map(|(n, checksum)| (id(*n), checksum.to_string()))
			.collect()
	}

	#[test]
	fn compares_under_the_key_ids_held() {
		let ours = sums(&[(1, "aa"), (2, "bb")]);
		for (existing, already) in [
			(sums(&[(1, "aa"), (2, "bb")]), true),
			(sums(&[(1, "aa")]), true),
			(sums(&[(2, "bb"), (3, "zz")]), true),
			(sums(&[(1, "aa"), (2, "xx")]), false),
			(sums(&[(1, "xx")]), false),
			(sums(&[(3, "aa")]), false),
			(sums(&[]), false),
		] {
			let outcome = compare("k".into(), ours.clone(), existing.clone());
			assert_eq!(
				outcome == ArchiveOutcome::AlreadyArchived,
				already,
				"{existing:?}: {outcome:?}"
			);
		}
		assert_eq!(
			compare("k".into(), ours.clone(), sums(&[(2, "xx"), (3, "zz")])),
			ArchiveOutcome::Conflict {
				key: "k".into(),
				ours,
				theirs: sums(&[(2, "xx")]),
			}
		);
	}
}
