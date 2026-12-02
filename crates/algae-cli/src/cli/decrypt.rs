use std::{fmt::Debug, path::PathBuf};

use bes_errors::Result;
use clap::Parser;
use snafu::{OptionExt as _, ResultExt as _};

use crate::{
	files::{decrypt_file, remove_age_ext},
	keys::KeyArgs,
};

/// Decrypt a file using a secret key or an identity.
///
/// Either of `--key-path` or `--key` must be provided.
///
/// For symmetric cryptography (using a passphrase), see `protect`/`reveal`.
#[derive(Debug, Clone, Parser)]
pub struct DecryptArgs {
	/// File to be decrypted.
	pub input: PathBuf,

	/// Path or filename to write the decrypted file to.
	///
	/// If the input file has a `.age` extension, this can be automatically
	/// derived (by removing the `.age`). Otherwise, this option is required.
	#[arg(short, long)]
	pub output: Option<PathBuf>,

	#[command(flatten)]
	#[allow(missing_docs, reason = "don't interfere with clap")]
	pub key: KeyArgs,
}

/// CLI command for the `decrypt` operation (secret key decryption).
pub async fn run(
	DecryptArgs {
		ref input,
		output,
		key,
	}: DecryptArgs,
) -> Result<()> {
	let secret_key = key
		.require_secret_key()
		.await
		.whatever_context("obtaining the secret key")?;
	let output = if let Some(ref path) = output {
		path.to_owned()
	} else {
		remove_age_ext(input).ok().with_whatever_context(|| {
			format!(
				"cannot guess the output path for {}, use --output to set one",
				input.display()
			)
		})?
	};

	decrypt_file(input, &output, secret_key)
		.await
		.with_whatever_context(|_| {
			format!("decrypting {} to {}", input.display(), output.display())
		})?;
	Ok(())
}
