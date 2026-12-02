use std::{
	io,
	path::{Path, PathBuf},
	string::FromUtf8Error,
};

use age::{x25519, DecryptError, EncryptError, Identity, IdentityFile, Recipient};
use clap::Parser;
use snafu::{OptionExt as _, ResultExt as _, Snafu};
use tokio::fs::{read, read_to_string};

/// Errors from obtaining keys.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	/// A key was required but neither `--key-path` nor `--key` was given.
	#[snafu(display("one of `--key-path` or `--key` must be provided"))]
	NoKey,

	/// Both `--key-path` and `--key` were given.
	#[snafu(display("one of `--key-path` or `--key` must be provided, not both"))]
	BothKeys,

	/// The value is not a valid secret key.
	#[snafu(display("parsing secret key: {reason}"))]
	ParseSecretKey {
		/// Why the key is invalid.
		reason: &'static str,
	},

	/// The value is not a valid public key.
	#[snafu(display("parsing public key: {reason}"))]
	ParsePublicKey {
		/// Why the key is invalid.
		reason: &'static str,
	},

	/// The value passed to `--key` is neither kind of age key.
	#[snafu(display("value passed to `--key` is not a public or secret age key"))]
	NotAnAgeKey,

	/// The key or identity file could not be read.
	#[snafu(display("reading identity file {}", path.display()))]
	ReadIdentityFile {
		/// The key or identity file.
		path: PathBuf,
		/// The underlying error.
		source: io::Error,
	},

	/// The passphrase for a protected identity file could not be obtained.
	#[snafu(display("obtaining the passphrase for {}", path.display()))]
	IdentityPassphrase {
		/// The protected identity file.
		path: PathBuf,
		/// The underlying error.
		source: crate::passphrases::Error,
	},

	/// A protected identity file could not be decrypted.
	#[snafu(display("revealing identity file {}", path.display()))]
	RevealIdentityFile {
		/// The protected identity file.
		path: PathBuf,
		/// The underlying error.
		source: DecryptError,
	},

	/// A protected identity file decrypted to something other than UTF-8 text.
	#[snafu(display("parsing identity file {} as UTF-8", path.display()))]
	IdentityNotUtf8 {
		/// The protected identity file.
		path: PathBuf,
		/// The underlying error.
		source: FromUtf8Error,
	},

	/// The identity is not in the age identity format.
	#[snafu(display("parsing identity"))]
	ParseIdentity {
		/// The underlying error.
		source: io::Error,
	},

	/// The keys in the identity could not be loaded.
	#[snafu(display("parsing keys from identity"))]
	ParseIdentityKeys {
		/// The underlying error.
		source: DecryptError,
	},

	/// The recipients in the identity could not be loaded.
	#[snafu(display("parsing recipients from identity"))]
	ParseIdentityRecipients {
		/// The underlying error.
		source: EncryptError,
	},

	/// The identity holds no secret key.
	#[snafu(display("no identity available"))]
	NoIdentity,

	/// The identity holds no public key.
	#[snafu(display("no recipient available in identity"))]
	NoRecipient,
}

/// [Clap][clap] arguments for keys (public, secret, and identity).
///
/// ```no_run
/// use clap::Parser;
/// use algae_cli::keys::{Error, KeyArgs};
///
/// /// Your CLI tool
/// #[derive(Parser)]
/// struct Args {
///     #[command(flatten)]
///     key: KeyArgs,
/// }
///
/// #[tokio::main]
/// async fn main() -> Result<(), Error> {
///     let args = Args::parse();
///     let key = args.key.require_secret_key().await?;
///     // use key somehow...
/// # let _key = key;
///     Ok(())
/// }
/// ```
#[derive(Debug, Clone, Parser)]
pub struct KeyArgs {
	/// Path to the key or identity file to use for encrypting/decrypting.
	///
	/// The file can either be:
	/// - an identity file, which contains both a public and secret key, in age format;
	/// - a passphrase-protected identity file;
	/// - a secret key in Bech32 encoding (starts with `AGE-SECRET-KEY`);
	/// - when encrypting, a public key in Bech32 encoding (starts with `age`).
	///
	/// When encrypting and provided with a secret key, the corresponding public key
	/// will be derived first; there is no way to encrypt with a secret key such that
	/// a file is decodable with the public key.
	///
	/// ## Examples
	///
	/// An identity file:
	///
	/// ```identity.txt
	/// # created: 2024-12-20T05:36:10.267871872+00:00
	/// # public key: age1c3jdepjm05aey2dq9dgkfn4utj9a776zwqzqcar3879smuh04ysqttvmyd
	/// AGE-SECRET-KEY-1N84CR29PJTUQA22ALHP4YDL5ZFMXPW5GVETVY3UK58ZD6NPNPDLS4MCZFS
	/// ```
	///
	/// An passphrase-protected identity file:
	///
	/// ```identity.txt.age
	/// age-encryption.org/v1
	/// -> scrypt BIsqC5QmFKsr4IJmVyHovQ 20
	/// GKscLTw0+n/z+vktrgcoW5eCh0qCfTkFnbTFLrhvXrI
	/// --- rFMmV2H+FgP27oaLC6SHQOLy5d5DPGSp2pktFo/AOh8
	/// U�`OZ�rGЕ~N}Ͷ
	/// MbE/2m��`aQfl&$QCx
	/// n:T?#�k!_�ΉIa�Y|�}j[頙߄)JJ{څ1y}cܪB���7�
	/// ```
	///
	/// A public key file:
	///
	/// ```identity.pub
	/// age1c3jdepjm05aey2dq9dgkfn4utj9a776zwqzqcar3879smuh04ysqttvmyd
	/// ```
	///
	/// A secret key file:
	///
	/// ```identity.key
	/// AGE-SECRET-KEY-1N84CR29PJTUQA22ALHP4YDL5ZFMXPW5GVETVY3UK58ZD6NPNPDLS4MCZFS
	/// ```
	#[arg(short, long, verbatim_doc_comment)]
	pub key_path: Option<PathBuf>,

	/// The key to use for encrypting/decrypting as a string.
	///
	/// This does not support the age identity format, only single keys.
	///
	/// When encrypting and provided with a secret key, the corresponding public key
	/// will be derived first; there is no way to encrypt with a secret key such that
	/// a file is decodable with the public key.
	///
	/// There is no support for password-protected secret keys.
	///
	/// ## Examples
	///
	/// With a public key:
	///
	/// ```console
	/// --key age1c3jdepjm05aey2dq9dgkfn4utj9a776zwqzqcar3879smuh04ysqttvmyd
	/// ```
	///
	/// With a secret key:
	///
	/// ```console
	/// --key AGE-SECRET-KEY-1N84CR29PJTUQA22ALHP4YDL5ZFMXPW5GVETVY3UK58ZD6NPNPDLS4MCZFS
	/// ```
	#[arg(short = 'K', verbatim_doc_comment, conflicts_with = "key_path")]
	pub key: Option<String>,

	#[command(flatten)]
	#[allow(missing_docs, reason = "don't interfere with clap")]
	pub pass: crate::passphrases::PassphraseArgs,
}

impl KeyArgs {
	/// Retrieve the secret key from the arguments, if one was provided.
	///
	/// Returns `None` if neither of `--key-path` or `--key` was given.
	///
	/// Use [`Self::require_secret_key`] instead of dealing with the `None` yourself if you need to
	/// have a mandatory interface.
	pub async fn get_secret_key(&self) -> Result<Option<Box<dyn Identity>>, Error> {
		self.secret_key(false).await
	}

	/// Retrieve the secret key from the arguments, and error if none is available.
	///
	/// Use [`Self::get_secret_key`] instead of parsing the error if you need to have optional keys.
	pub async fn require_secret_key(&self) -> Result<Box<dyn Identity>, Error> {
		self.secret_key(true)
			.await
			.transpose()
			.expect("BUG: when required:true, Some must not be produced")
	}

	/// Retrieve the public key from the arguments, if one was provided.
	///
	/// Returns `None` if neither of `--key-path` or `--key` was given.
	///
	/// Use [`Self::require_public_key`] instead of dealing with the `None` yourself if you need to
	/// have a mandatory interface.
	pub async fn get_public_key(&self) -> Result<Option<Box<dyn Recipient + Send>>, Error> {
		self.public_key(false).await
	}

	/// Retrieve the public key from the arguments, and error if none is available.
	///
	/// Use [`Self::get_public_key`] instead of parsing the error if you need to have optional keys.
	pub async fn require_public_key(&self) -> Result<Box<dyn Recipient + Send>, Error> {
		self.public_key(true)
			.await
			.transpose()
			.expect("BUG: when required:true, Some must not be produced")
	}

	async fn secret_key(&self, required: bool) -> Result<Option<Box<dyn Identity>>, Error> {
		match self {
			Self {
				key_path: None,
				key: None,
				..
			} => {
				if required {
					NoKeySnafu.fail()
				} else {
					Ok(None)
				}
			}
			Self {
				key_path: Some(_),
				key: Some(_),
				..
			} => BothKeysSnafu.fail(),
			Self { key: Some(key), .. } => {
				parse_secret_key(key).map(|sec| Some(Box::new(sec) as _))
			}
			Self {
				key_path: Some(path),
				pass,
				..
			} if path.extension().unwrap_or_default() == "age" => {
				let id = reveal_identity_file(path, pass).await?;
				parse_id_as_identity(&id).map(Some)
			}
			Self {
				key_path: Some(path),
				..
			} => {
				let key = read_to_string(path)
					.await
					.context(ReadIdentityFileSnafu { path })?;
				parse_id_as_identity(&key).map(Some)
			}
		}
	}

	async fn public_key(&self, required: bool) -> Result<Option<Box<dyn Recipient + Send>>, Error> {
		match self {
			Self {
				key_path: None,
				key: None,
				..
			} => {
				if required {
					NoKeySnafu.fail()
				} else {
					Ok(None)
				}
			}
			Self {
				key_path: Some(_),
				key: Some(_),
				..
			} => BothKeysSnafu.fail(),
			Self { key: Some(key), .. } if key.starts_with("age") => {
				parse_public_key(key).map(|key| Some(Box::new(key) as _))
			}
			Self { key: Some(key), .. } if key.starts_with("AGE-SECRET-KEY") => {
				parse_secret_key(key).map(|sec| Some(Box::new(sec.to_public()) as _))
			}
			Self { key: Some(_), .. } => NotAnAgeKeySnafu.fail(),
			Self {
				key_path: Some(path),
				pass,
				..
			} if path.extension().unwrap_or_default() == "age" => {
				let id = reveal_identity_file(path, pass).await?;
				parse_id_as_recipient(&id).map(Some)
			}
			Self {
				key_path: Some(path),
				..
			} => {
				let key = read_to_string(path)
					.await
					.context(ReadIdentityFileSnafu { path })?;
				parse_id_as_recipient(&key).map(Some)
			}
		}
	}
}

async fn reveal_identity_file(
	path: &Path,
	pass: &crate::passphrases::PassphraseArgs,
) -> Result<String, Error> {
	let key = read(path).await.context(ReadIdentityFileSnafu { path })?;
	let pass = pass
		.require()
		.await
		.context(IdentityPassphraseSnafu { path })?;
	let id = age::decrypt(&pass, &key).context(RevealIdentityFileSnafu { path })?;
	String::from_utf8(id).context(IdentityNotUtf8Snafu { path })
}

fn parse_secret_key(key: &str) -> Result<x25519::Identity, Error> {
	key.parse()
		.map_err(|reason| ParseSecretKeySnafu { reason }.build())
}

fn parse_public_key(key: &str) -> Result<x25519::Recipient, Error> {
	key.parse()
		.map_err(|reason| ParsePublicKeySnafu { reason }.build())
}

fn parse_id_as_identity(id: &str) -> Result<Box<dyn Identity>, Error> {
	if id.starts_with("AGE-SECRET-KEY") {
		parse_secret_key(id).map(|sec| Box::new(sec) as _)
	} else {
		IdentityFile::from_buffer(id.as_bytes())
			.context(ParseIdentitySnafu)?
			.into_identities()
			.context(ParseIdentityKeysSnafu)?
			.pop()
			.map(|identity| identity as _)
			.context(NoIdentitySnafu)
	}
}

fn parse_id_as_recipient(id: &str) -> Result<Box<dyn Recipient + Send>, Error> {
	if id.starts_with("age") {
		parse_public_key(id).map(|key| Box::new(key) as _)
	} else if id.starts_with("AGE-SECRET-KEY") {
		parse_secret_key(id).map(|sec| Box::new(sec.to_public()) as _)
	} else {
		IdentityFile::from_buffer(id.as_bytes())
			.context(ParseIdentitySnafu)?
			.to_recipients()
			.context(ParseIdentityRecipientsSnafu)?
			.pop()
			.context(NoRecipientSnafu)
	}
}

#[cfg(test)]
mod tests {
	use age::secrecy::{ExposeSecret as _, SecretString};

	use super::*;
	use crate::passphrases::{Passphrase, PassphraseArgs};

	fn args(key_path: Option<PathBuf>, key: Option<&str>) -> KeyArgs {
		KeyArgs {
			key_path,
			key: key.map(Into::into),
			pass: PassphraseArgs {
				passphrase_path: None,
				insecure_passphrase: Some("correct horse".into()),
			},
		}
	}

	#[tokio::test]
	async fn no_key_is_an_error_only_when_required() {
		let args = args(None, None);
		assert!(args.get_public_key().await.unwrap().is_none());
		assert!(matches!(
			args.require_public_key().await.err(),
			Some(Error::NoKey)
		));
		assert!(matches!(
			args.require_secret_key().await.err(),
			Some(Error::NoKey)
		));
	}

	#[tokio::test]
	async fn both_keys_given() {
		let args = args(Some("identity.txt".into()), Some("age1"));
		assert!(matches!(
			args.get_public_key().await.err(),
			Some(Error::BothKeys)
		));
		assert!(matches!(
			args.get_secret_key().await.err(),
			Some(Error::BothKeys)
		));
	}

	#[tokio::test]
	async fn key_that_is_not_an_age_key() {
		let args = args(None, Some("hunter2"));
		assert!(matches!(
			args.get_public_key().await.err(),
			Some(Error::NotAnAgeKey)
		));
		assert!(matches!(
			args.get_secret_key().await.err(),
			Some(Error::ParseSecretKey { .. })
		));
	}

	#[tokio::test]
	async fn malformed_keys() {
		assert!(matches!(
			args(None, Some("age1nope")).get_public_key().await.err(),
			Some(Error::ParsePublicKey { .. })
		));
		assert!(matches!(
			args(None, Some("AGE-SECRET-KEY-1NOPE"))
				.get_public_key()
				.await
				.err(),
			Some(Error::ParseSecretKey { .. })
		));
	}

	#[tokio::test]
	async fn plaintext_identity_file() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("identity.txt");
		let secret = x25519::Identity::generate();
		tokio::fs::write(&path, secret.to_string().expose_secret())
			.await
			.unwrap();

		let args = args(Some(path), None);
		assert!(args.require_secret_key().await.is_ok());
		assert!(args.require_public_key().await.is_ok());
	}

	#[tokio::test]
	async fn missing_identity_file() {
		let dir = tempfile::tempdir().unwrap();
		let missing = dir.path().join("identity.txt");
		let err = args(Some(missing.clone()), None)
			.require_secret_key()
			.await
			.err();
		assert!(
			matches!(err, Some(Error::ReadIdentityFile { ref path, .. }) if *path == missing),
			"{err:?}"
		);
	}

	#[tokio::test]
	async fn protected_identity_file_with_the_wrong_passphrase() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("identity.txt.age");
		let secret = x25519::Identity::generate();
		let protected = age::encrypt(
			&Passphrase::with_work_factor(SecretString::from("battery staple"), 2),
			secret.to_string().expose_secret().as_bytes(),
		)
		.unwrap();
		tokio::fs::write(&path, protected).await.unwrap();

		let err = args(Some(path.clone()), None)
			.require_public_key()
			.await
			.err();
		assert!(
			matches!(err, Some(Error::RevealIdentityFile { path: ref p, .. }) if *p == path),
			"{err:?}"
		);
	}

	#[test]
	fn identity_without_keys() {
		assert!(matches!(
			parse_id_as_identity("# just a comment\n").err(),
			Some(Error::NoIdentity)
		));
		assert!(matches!(
			parse_id_as_recipient("# just a comment\n").err(),
			Some(Error::NoRecipient)
		));
	}
}
