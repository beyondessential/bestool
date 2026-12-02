use std::{
	fmt::Debug,
	io::{self, stderr, IsTerminal as _},
	path::{Path, PathBuf},
};

use age::{Identity, Recipient};
use indicatif::{ProgressBar, ProgressBarIter, ProgressStyle};
use snafu::{ResultExt as _, Snafu};
use tokio::{fs::File, io::AsyncRead};
use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};
use tracing::instrument;

use crate::streams::{decrypt_stream, encrypt_stream};

/// Errors from encrypting and decrypting files.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	/// The input file could not be opened.
	#[snafu(display("opening the input file {}", path.display()))]
	OpenInput {
		/// The input file.
		path: PathBuf,
		/// The underlying error.
		source: io::Error,
	},

	/// The input file's length could not be read.
	#[snafu(display("reading the length of {}", path.display()))]
	ReadInputLength {
		/// The input file.
		path: PathBuf,
		/// The underlying error.
		source: io::Error,
	},

	/// The output file could not be created, including when it already exists.
	#[snafu(display("creating the output file {}", path.display()))]
	CreateOutput {
		/// The output file.
		path: PathBuf,
		/// The underlying error.
		source: io::Error,
	},

	/// Encrypting or decrypting the contents failed.
	#[snafu(transparent)]
	Stream {
		/// The underlying error.
		source: crate::streams::Error,
	},
}

async fn open_input(path: &Path) -> Result<(File, u64), Error> {
	let input = File::open(path).await.context(OpenInputSnafu { path })?;
	let length = input
		.metadata()
		.await
		.context(ReadInputLengthSnafu { path })?
		.len();
	Ok((input, length))
}

async fn create_output(path: &Path) -> Result<File, Error> {
	File::create_new(path)
		.await
		.context(CreateOutputSnafu { path })
}

/// Wraps a [`tokio::io::AsyncRead`] with an [`indicatif::ProgressBar`].
///
/// The progress bar outputs to stderr iff that's terminal, and nothing is displayed otherwise.
pub fn with_progress_bar<R: AsyncRead + Unpin>(
	expected_length: u64,
	reader: R,
) -> ProgressBarIter<R> {
	if stderr().is_terminal() {
		let style = ProgressStyle::default_bar()
			.template("[{bar:.green/blue}] {wide_msg} {binary_bytes}/{binary_total_bytes} ({eta})")
			.expect("BUG: progress bar template invalid");
		ProgressBar::new(expected_length).with_style(style)
	} else {
		ProgressBar::hidden()
	}
	.wrap_async_read(reader)
}

/// Encrypt a path to another given a [`Recipient`].
///
/// If stderr is a terminal, this will show a progress bar.
#[instrument(level = "debug", skip(key))]
pub async fn encrypt_file(
	input_path: impl AsRef<Path> + Debug,
	output_path: impl AsRef<Path> + Debug,
	key: Box<dyn Recipient + Send>,
) -> Result<u64, Error> {
	let (input, input_length) = open_input(input_path.as_ref()).await?;
	let output = create_output(output_path.as_ref()).await?;

	Ok(encrypt_stream(
		with_progress_bar(input_length, input),
		output.compat_write(),
		key,
	)
	.await?)
}

/// Decrypt a path to another given an [`Identity`].
///
/// If stderr is a terminal, this will show a progress bar.
#[instrument(level = "debug", skip(key))]
pub async fn decrypt_file(
	input_path: impl AsRef<Path> + Debug,
	output_path: impl AsRef<Path> + Debug,
	key: Box<dyn Identity>,
) -> Result<u64, Error> {
	let (input, input_length) = open_input(input_path.as_ref()).await?;
	let output = create_output(output_path.as_ref()).await?;

	Ok(decrypt_stream(with_progress_bar(input_length, input).compat(), output, key).await?)
}

/// Append `.age` to a file path.
pub fn append_age_ext(path: impl AsRef<Path>) -> PathBuf {
	let mut path = path.as_ref().as_os_str().to_owned();
	path.push(".age");
	path.into()
}

/// Remove the `.age` suffix from a file path, if present.
///
/// Returns `Err(original path)` if the suffix isn't present.
pub fn remove_age_ext<T: AsRef<Path>>(path: T) -> Result<PathBuf, T> {
	if !path.as_ref().extension().is_some_and(|ext| ext == "age") {
		Err(path)
	} else {
		Ok(path.as_ref().with_extension(""))
	}
}

#[cfg(test)]
mod tests {
	use age::x25519;

	use super::*;

	#[tokio::test]
	async fn round_trip() {
		let dir = tempfile::tempdir().unwrap();
		let plain = dir.path().join("data");
		let encrypted = dir.path().join("data.age");
		let decrypted = dir.path().join("data.out");
		tokio::fs::write(&plain, b"some data").await.unwrap();

		let secret = x25519::Identity::generate();
		encrypt_file(&plain, &encrypted, Box::new(secret.to_public()))
			.await
			.unwrap();
		decrypt_file(&encrypted, &decrypted, Box::new(secret))
			.await
			.unwrap();

		assert_eq!(tokio::fs::read(&decrypted).await.unwrap(), b"some data");
	}

	#[tokio::test]
	async fn missing_input() {
		let dir = tempfile::tempdir().unwrap();
		let missing = dir.path().join("data");
		let err = encrypt_file(
			&missing,
			dir.path().join("data.age"),
			Box::new(x25519::Identity::generate().to_public()),
		)
		.await
		.unwrap_err();
		assert!(
			matches!(err, Error::OpenInput { ref path, .. } if *path == missing),
			"{err:?}"
		);
	}

	#[tokio::test]
	async fn existing_output_is_not_overwritten() {
		let dir = tempfile::tempdir().unwrap();
		let plain = dir.path().join("data");
		let existing = dir.path().join("data.age");
		tokio::fs::write(&plain, b"some data").await.unwrap();
		tokio::fs::write(&existing, b"keep me").await.unwrap();

		let err = encrypt_file(
			&plain,
			&existing,
			Box::new(x25519::Identity::generate().to_public()),
		)
		.await
		.unwrap_err();
		assert!(
			matches!(err, Error::CreateOutput { ref path, .. } if *path == existing),
			"{err:?}"
		);
		assert_eq!(tokio::fs::read(&existing).await.unwrap(), b"keep me");
	}

	#[tokio::test]
	async fn wrong_key() {
		let dir = tempfile::tempdir().unwrap();
		let plain = dir.path().join("data");
		let encrypted = dir.path().join("data.age");
		tokio::fs::write(&plain, b"some data").await.unwrap();

		encrypt_file(
			&plain,
			&encrypted,
			Box::new(x25519::Identity::generate().to_public()),
		)
		.await
		.unwrap();
		let err = decrypt_file(
			&encrypted,
			dir.path().join("data.out"),
			Box::new(x25519::Identity::generate()),
		)
		.await
		.unwrap_err();
		assert!(
			matches!(
				err,
				Error::Stream {
					source: crate::streams::Error::UnlockStream { .. }
				}
			),
			"{err:?}"
		);
	}
}
