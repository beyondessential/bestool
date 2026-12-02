use std::{io, iter};

use age::{DecryptError, Decryptor, Encryptor, Identity, Recipient};
use snafu::{ResultExt as _, Snafu};
use tokio::io::AsyncWriteExt as _;
use tokio_util::compat::{FuturesAsyncReadCompatExt as _, FuturesAsyncWriteCompatExt as _};
use tracing::trace;

/// Errors from encrypting and decrypting bytestreams.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	/// Writing the age header to the encrypted output failed.
	#[snafu(display("writing the encryption header"))]
	WriteHeader {
		/// The underlying error.
		source: io::Error,
	},

	/// Copying the plaintext through the encryptor failed.
	#[snafu(display("encrypting data in stream"))]
	EncryptData {
		/// The underlying error.
		source: io::Error,
	},

	/// Flushing and closing the encrypted output failed.
	#[snafu(display("closing the encrypted output"))]
	CloseEncrypted {
		/// The underlying error.
		source: io::Error,
	},

	/// The input is not a readable age stream.
	#[snafu(display("reading the encryption header"))]
	ReadHeader {
		/// The underlying error.
		source: DecryptError,
	},

	/// The key could not unlock the stream.
	#[snafu(display("unlocking the stream with the key"))]
	UnlockStream {
		/// The underlying error.
		source: DecryptError,
	},

	/// Copying the ciphertext through the decryptor failed.
	#[snafu(display("decrypting data"))]
	DecryptData {
		/// The underlying error.
		source: io::Error,
	},

	/// Flushing and closing the decrypted output failed.
	#[snafu(display("closing the output stream"))]
	CloseDecrypted {
		/// The underlying error.
		source: io::Error,
	},
}

/// Encrypt a bytestream given a [`Recipient`].
pub async fn encrypt_stream<R: tokio::io::AsyncRead + Unpin, W: futures::AsyncWrite + Unpin>(
	mut reader: R,
	writer: W,
	key: Box<dyn Recipient + Send>,
) -> Result<u64, Error> {
	let mut encrypting_writer = Encryptor::with_recipients(iter::once(&*key as _))
		.expect("BUG: a single recipient is always given")
		.wrap_async_output(writer)
		.await
		.context(WriteHeaderSnafu)?
		.compat_write();

	let bytes = tokio::io::copy(&mut reader, &mut encrypting_writer)
		.await
		.context(EncryptDataSnafu)?;

	encrypting_writer
		.shutdown()
		.await
		.context(CloseEncryptedSnafu)?;

	trace!(?bytes, "bytestream encrypted");

	Ok(bytes)
}

/// Decrypt a bytestream given an [`Identity`].
pub async fn decrypt_stream<R: futures::AsyncRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
	reader: R,
	mut writer: W,
	key: Box<dyn Identity>,
) -> Result<u64, Error> {
	let mut decrypting_reader = Decryptor::new_async(reader)
		.await
		.context(ReadHeaderSnafu)?
		.decrypt_async(iter::once(&*key))
		.context(UnlockStreamSnafu)?
		.compat();

	let bytes = tokio::io::copy(&mut decrypting_reader, &mut writer)
		.await
		.context(DecryptDataSnafu)?;

	writer.shutdown().await.context(CloseDecryptedSnafu)?;

	trace!(?bytes, "bytestream decrypted");

	Ok(bytes)
}
