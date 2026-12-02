//! Streaming between the store's async bodies and the synchronous codecs,
//! through bounded channels so memory use does not grow with the file.

// spec: WAL

use std::{
	io::{self, Read, Write},
	pin::Pin,
	task::{Context, Poll},
};

use bytes::Bytes;
use http_body_util::BodyExt as _;
use hyper::body::{Body, Frame, SizeHint};
use sha2::{Digest as _, Sha256};
use tokio::{
	sync::mpsc,
	task::{JoinHandle, spawn_blocking},
};

use super::{
	client::{Client, Error, ObjectBody},
	codec::{DecoderError, decoder},
	layout::Compression,
};

/// Most bytes read or written at a time.
const CHUNK: usize = 64 << 10;
/// Chunks in flight between a blocking task and the async side.
const DEPTH: usize = 4;

type Chunk = io::Result<Bytes>;

/// Why streaming an object through its decoder stopped.
#[derive(Debug)]
pub(super) enum TransferError {
	/// The request, or the download partway, failed.
	Request(Error),
	/// The object does not decompress.
	Decode(io::Error),
	/// Local I/O failed.
	Local(io::Error),
}

impl From<Error> for TransferError {
	fn from(err: Error) -> Self {
		Self::Request(err)
	}
}

/// A request body of known length, fed by a blocking task through [`feed`].
pub(super) struct ChannelBody {
	rx: mpsc::Receiver<Chunk>,
	length: u64,
}

impl ChannelBody {
	pub(super) fn new(length: u64) -> (Self, mpsc::Sender<Chunk>) {
		let (tx, rx) = mpsc::channel(DEPTH);
		(Self { rx, length }, tx)
	}
}

impl Body for ChannelBody {
	type Data = Bytes;
	type Error = io::Error;

	fn poll_frame(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
		self.rx
			.poll_recv(cx)
			.map(|chunk| chunk.map(|chunk| chunk.map(Frame::data)))
	}

	fn size_hint(&self) -> SizeHint {
		SizeHint::with_exact(self.length)
	}
}

/// Send `source` to its end through `tx`, from a blocking task.
///
/// A read error is passed on as well as returned, so the body fails rather
/// than ending short. Stops without error once the receiver is gone.
pub(super) fn feed(mut source: impl Read, tx: &mpsc::Sender<Chunk>) -> io::Result<()> {
	let mut buf = vec![0; CHUNK];
	loop {
		let read = match source.read(&mut buf) {
			Ok(0) => return Ok(()),
			Ok(read) => read,
			Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
			Err(err) => {
				let _ = tx.blocking_send(Err(io::Error::new(err.kind(), err.to_string())));
				return Err(err);
			}
		};
		if tx
			.blocking_send(Ok(Bytes::copy_from_slice(&buf[..read])))
			.is_err()
		{
			return Ok(());
		}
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

/// Decompress `body`, stored under `compression`, running `work` over the
/// decompressed bytes in a blocking task.
///
/// A failed download is reported over whatever `work` made of the cut-short
/// stream.
pub(super) async fn decode<T: Send + 'static>(
	body: ObjectBody,
	compression: Compression,
	work: impl FnOnce(&mut dyn Read) -> Result<T, TransferError> + Send + 'static,
) -> Result<T, TransferError> {
	let (tx, rx) = mpsc::channel(DEPTH);
	let task = spawn_blocking(move || {
		let reader = ChannelReader {
			rx,
			chunk: Bytes::new(),
		};
		let mut decoded = decoder(compression, reader).map_err(|err| match err {
			DecoderError::Io { source } => TransferError::Decode(source),
			DecoderError::Unsupported { source } => {
				TransferError::Decode(io::Error::new(io::ErrorKind::Unsupported, source))
			}
		})?;
		work(&mut decoded)
	});
	let pumped = pump(body, tx).await;
	let worked = joined(task).await.map_err(TransferError::Local);
	pumped?;
	worked?
}

/// Wait for a blocking task, carrying a panic in it on into the caller.
pub(super) async fn joined<T>(task: JoinHandle<T>) -> io::Result<T> {
	task.await.map_err(|err| match err.try_into_panic() {
		Ok(panic) => std::panic::resume_unwind(panic),
		Err(err) => io::Error::other(err),
	})
}

/// Copy `source` into `sink`, returning the SHA-256 of what was copied.
///
/// Read errors are decoding errors, write errors local ones.
pub(super) fn copy_hashing(
	source: &mut dyn Read,
	sink: &mut impl Write,
) -> Result<[u8; 32], TransferError> {
	let mut hasher = Sha256::new();
	let mut buf = vec![0; CHUNK];
	loop {
		let read = match source.read(&mut buf) {
			Ok(0) => return Ok(hasher.finalize().into()),
			Ok(read) => read,
			Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
			Err(err) => return Err(TransferError::Decode(err)),
		};
		hasher.update(&buf[..read]);
		sink.write_all(&buf[..read]).map_err(TransferError::Local)?;
	}
}

/// The SHA-256 of an object's uncompressed content, as lowercase hex: from
/// its metadata where it records one, or else by downloading and
/// decompressing it. `None` if there is no object at `key`.
pub(super) async fn content_checksum(
	client: &Client,
	key: &str,
	compression: Compression,
) -> Result<Option<String>, TransferError> {
	let Some(meta) = client.head(key).await? else {
		return Ok(None);
	};
	if let Some(checksum) = meta.uncompressed_sha256 {
		return Ok(Some(checksum.to_ascii_lowercase()));
	}
	let Some(object) = client.get(key).await? else {
		return Ok(None);
	};
	let checksum = decode(object.body, compression, |decoded| {
		copy_hashing(decoded, &mut io::sink())
	})
	.await?;
	Ok(Some(hex::encode(checksum)))
}

#[cfg(test)]
pub(super) mod tests {
	use std::collections::VecDeque;

	use super::*;
	use crate::barman::codec::zstd_encoder;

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

	pub(crate) fn zstd(input: &[u8]) -> Vec<u8> {
		let mut out = Vec::new();
		zstd_encoder(input).unwrap().read_to_end(&mut out).unwrap();
		out
	}

	#[tokio::test]
	async fn fed_body_carries_the_source() {
		let compressed = zstd(&sample());
		let (body, tx) = ChannelBody::new(compressed.len() as u64);
		assert_eq!(body.size_hint().exact(), Some(compressed.len() as u64));
		let source = compressed.clone();
		let feeding = spawn_blocking(move || feed(source.as_slice(), &tx));
		let sent = body.collect().await.unwrap().to_bytes();
		joined(feeding).await.unwrap().unwrap();
		assert_eq!(sent, compressed);
	}

	#[tokio::test]
	async fn fed_body_fails_on_a_read_error() {
		struct Failing(usize);
		impl Read for Failing {
			fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
				if self.0 == 0 {
					return Err(io::Error::other("disk on fire"));
				}
				self.0 -= 1;
				buf[0] = 1;
				Ok(1)
			}
		}

		let (body, tx) = ChannelBody::new(10);
		let feeding = spawn_blocking(move || feed(Failing(3), &tx));
		assert!(body.collect().await.is_err());
		assert!(joined(feeding).await.unwrap().is_err());
	}

	#[tokio::test]
	async fn feeding_stops_when_the_body_is_dropped() {
		let (body, tx) = ChannelBody::new(1 << 30);
		drop(body);
		let feeding = spawn_blocking(move || feed(io::repeat(0).take(1 << 30), &tx));
		joined(feeding).await.unwrap().unwrap();
	}

	#[tokio::test]
	async fn decode_hashes_the_decompressed_body() {
		let input = sample();
		let checksum = decode(body(&zstd(&input), false), Compression::Zstd, |decoded| {
			copy_hashing(decoded, &mut io::sink())
		})
		.await
		.unwrap();
		assert_eq!(checksum, <[u8; 32]>::from(Sha256::digest(&input)));
	}

	#[tokio::test]
	async fn decode_reports_a_failed_download_first() {
		let result = decode(body(&zstd(&sample()), true), Compression::Zstd, |decoded| {
			copy_hashing(decoded, &mut io::sink())
		})
		.await;
		assert!(matches!(
			result,
			Err(TransferError::Request(Error::Transport { .. }))
		));
	}

	#[tokio::test]
	async fn decode_reports_undecodable_content() {
		let mut compressed = zstd(&sample());
		let middle = compressed.len() / 2;
		compressed[middle] ^= 0xFF;
		let result = decode(body(&compressed, false), Compression::Zstd, |decoded| {
			copy_hashing(decoded, &mut io::sink())
		})
		.await;
		assert!(matches!(result, Err(TransferError::Decode(_))));
	}
}
