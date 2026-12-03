//! Streaming between the store's async bodies and the synchronous codecs,
//! through bounded channels and bounded parts so memory use does not grow
//! with the file.

// spec: WAL

use std::{
	io::{self, BufReader, Read, Write},
	mem,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

use bytes::Bytes;
use http_body_util::BodyExt as _;
use sha2::{Digest as _, Sha256};
use tokio::{
	sync::mpsc,
	task::{JoinHandle, spawn_blocking},
};

use super::{
	client::{Error, ObjectBody},
	codec::zstd_decoder,
	keys::{Checksummer, Identities, Identity, OpenError},
};

/// Most bytes read or written at a time.
const CHUNK: usize = 64 << 10;
/// Chunks in flight between a blocking task and the async side.
const DEPTH: usize = 4;
/// The size of every part of a multipart upload but the last.
pub(super) const PART_SIZE: usize = 8 << 20;
/// Parts of one upload in flight at a time, so that a part's round trip
/// overlaps the next part's rather than being paid one after another. Memory
/// use stays bounded, by this and the part size rather than by the file.
pub(super) const PART_WINDOW: usize = 4;

type Chunk = io::Result<Bytes>;

/// Why streaming an object through its decoder stopped.
#[derive(Debug)]
pub(super) enum TransferError {
	/// The request, or the download partway, failed.
	Request(Error),
	/// None of the identities opens the object.
	Unopenable,
	/// The object does not decrypt to its end.
	Undecryptable(String),
	/// The object's plaintext does not decompress.
	Decode(io::Error),
	/// Local I/O failed.
	Local(io::Error),
}

impl From<Error> for TransferError {
	fn from(err: Error) -> Self {
		Self::Request(err)
	}
}

/// One part of a multipart upload, with the SHA-256 the store verifies it
/// against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Part {
	pub(super) bytes: Bytes,
	pub(super) sha256: [u8; 32],
}

/// Cuts what is written to it into parts of [`PART_SIZE`] bytes, the last
/// shorter, sending each through `tx` to be uploaded.
///
/// Each part is hashed as it is filled, on the thread filling it, so the
/// uploader never hashes a part itself.
pub(super) struct PartSink {
	tx: mpsc::Sender<Part>,
	part: Vec<u8>,
	hasher: Sha256,
	sent: bool,
}

impl PartSink {
	pub(super) fn new(tx: mpsc::Sender<Part>) -> Self {
		Self {
			tx,
			part: Vec::with_capacity(PART_SIZE),
			hasher: Sha256::new(),
			sent: false,
		}
	}

	fn send(&mut self) -> io::Result<()> {
		let bytes = Bytes::from(mem::replace(&mut self.part, Vec::with_capacity(PART_SIZE)));
		let sha256 = mem::take(&mut self.hasher).finalize().into();
		self.sent = true;
		self.tx
			.blocking_send(Part { bytes, sha256 })
			.map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the upload stopped"))
	}

	/// Send the last part, which is the only one when nothing has been sent.
	pub(super) fn finish(mut self) -> io::Result<()> {
		if !self.part.is_empty() || !self.sent {
			self.send()?;
		}
		Ok(())
	}
}

impl Write for PartSink {
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		let take = buf.len().min(PART_SIZE - self.part.len());
		self.part.extend_from_slice(&buf[..take]);
		self.hasher.update(&buf[..take]);
		if self.part.len() == PART_SIZE {
			self.send()?;
		}
		Ok(take)
	}

	fn flush(&mut self) -> io::Result<()> {
		Ok(())
	}
}

/// Feeds what is read through it to a checksummer.
pub(super) struct Tee<'a, R> {
	pub(super) inner: R,
	pub(super) checksummer: &'a mut Checksummer,
}

impl<R: Read> Read for Tee<'_, R> {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		let read = self.inner.read(buf)?;
		self.checksummer.update(&buf[..read]);
		Ok(read)
	}
}

/// The receiving end of a downloaded body, read from a blocking task.
struct ChannelReader {
	rx: mpsc::Receiver<Chunk>,
	chunk: Bytes,
}

impl Read for ChannelReader {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		if buf.is_empty() {
			return Ok(0);
		}
		while self.chunk.is_empty() {
			match self.rx.blocking_recv() {
				Some(chunk) => self.chunk = chunk?,
				None => return Ok(0),
			}
		}
		let read = buf.len().min(self.chunk.len());
		buf[..read].copy_from_slice(&self.chunk.split_to(read));
		Ok(read)
	}
}

/// Pass a downloaded body's chunks on to a blocking reader until either ends.
///
/// A body that fails partway passes the failure on too, so the reader never
/// takes a cut-short body for a complete one.
async fn pump(mut body: ObjectBody, tx: mpsc::Sender<Chunk>) -> Result<(), Error> {
	while let Some(frame) = body.frame().await {
		let frame = match frame {
			Ok(frame) => frame,
			Err(err) => {
				let _ = tx
					.send(Err(io::Error::other("the download failed partway")))
					.await;
				return Err(err);
			}
		};
		if let Ok(data) = frame.into_data()
			&& !data.is_empty()
			&& tx.send(Ok(data)).await.is_err()
		{
			break;
		}
	}
	Ok(())
}

/// Decrypt `body` with whichever of `identities` opens it, then decompress
/// it, running `work` over the identity and the plaintext in a blocking task.
///
/// A read error from decryption is reported as [`TransferError::Undecryptable`]
/// over whatever `work` made of it, and a failed download over both.
pub(super) async fn open<T: Send + 'static>(
	body: ObjectBody,
	identities: Identities,
	work: impl FnOnce(&Identity, &mut dyn Read) -> Result<T, TransferError> + Send + 'static,
) -> Result<T, TransferError> {
	let (tx, rx) = mpsc::channel(DEPTH);
	let task = spawn_blocking(move || {
		let reader = BufReader::with_capacity(
			CHUNK,
			ChannelReader {
				rx,
				chunk: Bytes::new(),
			},
		);
		let (identity, plaintext) = identities.open(reader).map_err(|err| match err {
			OpenError::Unopenable => TransferError::Unopenable,
			OpenError::Undecryptable(err) => TransferError::Undecryptable(err.to_string()),
		})?;
		let failed = Arc::new(AtomicBool::new(false));
		let decrypted = Flagged {
			inner: plaintext,
			failed: Arc::clone(&failed),
		};
		let worked = zstd_decoder(decrypted)
			.map_err(TransferError::Decode)
			.and_then(|mut decoded| work(identity, &mut decoded));
		match worked {
			Err(TransferError::Decode(err)) if failed.load(Ordering::Relaxed) => {
				Err(TransferError::Undecryptable(err.to_string()))
			}
			worked => worked,
		}
	});
	let pumped = pump(body, tx).await;
	let worked = joined(task).await.map_err(TransferError::Local);
	pumped?;
	worked?
}

/// Records whether reading through it failed.
struct Flagged<R> {
	inner: R,
	failed: Arc<AtomicBool>,
}

impl<R: Read> Read for Flagged<R> {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		self.inner.read(buf).inspect_err(|err| {
			if err.kind() != io::ErrorKind::Interrupted {
				self.failed.store(true, Ordering::Relaxed);
			}
		})
	}
}

/// Wait for a blocking task, carrying a panic in it on into the caller.
pub(super) async fn joined<T>(task: JoinHandle<T>) -> io::Result<T> {
	task.await.map_err(|err| match err.try_into_panic() {
		Ok(panic) => std::panic::resume_unwind(panic),
		Err(err) => io::Error::other(err),
	})
}

/// Copy `source` into `sink`, feeding what is copied to `checksummer`.
///
/// Read errors are decoding errors, write errors local ones.
pub(super) fn copy_checksumming(
	source: &mut dyn Read,
	sink: &mut impl Write,
	checksummer: &mut Checksummer,
) -> Result<(), TransferError> {
	let mut buf = vec![0; CHUNK];
	loop {
		let read = match source.read(&mut buf) {
			Ok(0) => return Ok(()),
			Ok(read) => read,
			Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
			Err(err) => return Err(TransferError::Decode(err)),
		};
		checksummer.update(&buf[..read]);
		sink.write_all(&buf[..read]).map_err(TransferError::Local)?;
	}
}

/// Whether `source` has nothing more to read, reading at most one byte to find
/// out.
///
/// Read errors are decoding errors.
pub(super) fn ended(source: &mut dyn Read) -> Result<bool, TransferError> {
	let mut byte = [0];
	loop {
		match source.read(&mut byte) {
			Ok(read) => return Ok(read == 0),
			Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
			Err(err) => return Err(TransferError::Decode(err)),
		}
	}
}

#[cfg(test)]
pub(super) mod tests {
	use std::{
		collections::VecDeque,
		pin::Pin,
		task::{Context, Poll},
	};

	use hyper::body::{Body, Frame};

	use super::*;
	use crate::barman::{
		codec::seal,
		keys::{Checksums, Recipients},
	};

	/// A body yielding the given chunks, then ending.
	pub(crate) struct Chunks(pub VecDeque<Result<Bytes, Error>>);

	impl Body for Chunks {
		type Data = Bytes;
		type Error = Error;

		fn poll_frame(
			mut self: Pin<&mut Self>,
			_: &mut Context<'_>,
		) -> Poll<Option<Result<Frame<Bytes>, Error>>> {
			Poll::Ready(self.0.pop_front().map(|chunk| chunk.map(Frame::data)))
		}
	}

	/// `data` split into a body of uneven chunks, optionally failing at the end.
	pub(crate) fn body(data: &[u8], fail: bool) -> ObjectBody {
		let mut chunks: VecDeque<_> = data
			.chunks(7919)
			.map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
			.collect();
		if fail {
			chunks.push_back(Err(Error::Transport {
				source: "connection reset".into(),
			}));
		}
		Chunks(chunks).boxed()
	}

	pub(crate) fn sample() -> Vec<u8> {
		(0..300_000u32)
			.map(|i| (i % 251) as u8 ^ (i / 1000) as u8)
			.collect()
	}

	pub(crate) fn identity() -> Identity {
		Identity::from(age::x25519::Identity::generate())
	}

	pub(crate) fn sealed(identity: &Identity, input: &[u8]) -> Vec<u8> {
		let recipients = Recipients::new([identity.recipient().clone()]).unwrap();
		seal(input, &recipients, Vec::new()).unwrap()
	}

	pub(crate) fn checksums(identity: &Identity, input: &[u8]) -> Checksums {
		let recipients = Recipients::new([identity.recipient().clone()]).unwrap();
		let mut checksummer = recipients.checksummer();
		checksummer.update(input);
		checksummer.finish()
	}

	async fn checksum_of(
		object: Vec<u8>,
		fail: bool,
		identity: &Identity,
	) -> Result<Checksums, TransferError> {
		let recipients = Recipients::new([identity.recipient().clone()]).unwrap();
		open(
			body(&object, fail),
			Identities::new([identity.clone()]).unwrap(),
			move |_, decoded| {
				let mut checksummer = recipients.checksummer();
				copy_checksumming(decoded, &mut io::sink(), &mut checksummer)?;
				Ok(checksummer.finish())
			},
		)
		.await
	}

	#[tokio::test]
	async fn open_checksums_the_plaintext() {
		let identity = identity();
		let input = sample();
		let got = checksum_of(sealed(&identity, &input), false, &identity)
			.await
			.unwrap();
		assert_eq!(got, checksums(&identity, &input));
	}

	#[tokio::test]
	async fn open_reports_a_failed_download_first() {
		let identity = identity();
		let result = checksum_of(sealed(&identity, &sample()), true, &identity).await;
		assert!(matches!(
			result,
			Err(TransferError::Request(Error::Transport { .. }))
		));
	}

	#[tokio::test]
	async fn open_reports_another_identity_as_unopenable() {
		let result = checksum_of(sealed(&identity(), &sample()), false, &identity()).await;
		assert!(matches!(result, Err(TransferError::Unopenable)));
	}

	#[tokio::test]
	async fn open_reports_truncation_and_tampering_as_undecryptable() {
		let identity = identity();
		let object = sealed(&identity, &sample());
		let mut flipped = object.clone();
		let last = flipped.len() - 1;
		flipped[last] ^= 0x01;
		for (name, broken) in [
			("truncated", object[..object.len() - 1].to_vec()),
			("flipped", flipped),
			("garbage", b"not an age file".to_vec()),
		] {
			let result = checksum_of(broken, false, &identity).await;
			assert!(
				matches!(result, Err(TransferError::Undecryptable(_))),
				"{name}: {result:?}"
			);
		}
	}

	#[tokio::test]
	async fn open_reports_plaintext_that_is_not_zstd_as_undecodable() {
		let identity = identity();
		let recipients = Recipients::new([identity.recipient().clone()]).unwrap();
		let mut writer = recipients.encrypt(Vec::new()).unwrap();
		writer.write_all(&sample()).unwrap();
		let object = writer.finish().unwrap();
		let result = checksum_of(object, false, &identity).await;
		assert!(
			matches!(result, Err(TransferError::Decode(_))),
			"{result:?}"
		);
	}

	#[tokio::test]
	async fn parts_are_cut_at_the_part_size() {
		for (len, expected) in [
			(0, vec![0]),
			(1, vec![1]),
			(PART_SIZE, vec![PART_SIZE]),
			(PART_SIZE + 1, vec![PART_SIZE, 1]),
			(2 * PART_SIZE + 3, vec![PART_SIZE, PART_SIZE, 3]),
		] {
			let (tx, mut rx) = mpsc::channel(1);
			let cutting = spawn_blocking(move || {
				let mut sink = PartSink::new(tx);
				io::copy(&mut io::repeat(7).take(len as u64), &mut sink)?;
				sink.finish()
			});
			let mut sizes = Vec::new();
			while let Some(part) = rx.recv().await {
				assert_eq!(
					part.sha256,
					<[u8; 32]>::from(Sha256::digest(&part.bytes)),
					"the part carries its own checksum"
				);
				sizes.push(part.bytes.len());
			}
			joined(cutting).await.unwrap().unwrap();
			assert_eq!(sizes, expected, "{len}");
		}
	}

	#[tokio::test]
	async fn cutting_stops_when_the_upload_does() {
		let (tx, rx) = mpsc::channel(1);
		drop(rx);
		let cutting = spawn_blocking(move || {
			let mut sink = PartSink::new(tx);
			io::copy(&mut io::repeat(0).take(1 << 30), &mut sink)?;
			sink.finish()
		});
		let err = joined(cutting).await.unwrap().unwrap_err();
		assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
	}
}
