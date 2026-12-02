//! Where a host keeps the key that decrypts `local_system_secrets`.
//!
//! The key encrypts every value in that table: the settings PSK (and so every
//! secret setting), the device key, and a facility's sync password. A database
//! restored onto a host holding a different key reads none of them, so the key
//! has to be captured with the database it belongs to.
//!
//! Where it lives depends on how the server is installed, and the two shapes
//! are not both files: a bare-metal or Windows install points `crypto.keyFile`
//! at one, while a containerised install holds it as a podman secret, mounted
//! into the containers at the `/run/secrets` path its `crypto.keyFile` names.
//! Either way the key is a single value, readable and writable in both shapes.

use std::path::{Path, PathBuf};

use snafu::{OptionExt as _, ResultExt as _, Snafu, ensure};

use crate::{
	ApiServerKind,
	config::{LoadError, load_config},
	detect_kind,
};

/// Why the key could not be located, read, or written.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("loading the server config"))]
	LoadConfig { source: LoadError },
	#[snafu(display("crypto.keyFile ({}) does not name a podman secret", key_file.display()))]
	NotASecretName { key_file: PathBuf },
	#[snafu(display(
		"no key found: {} does not exist and does not name a podman secret",
		key_file.display()
	))]
	NoKey { key_file: PathBuf },
	#[snafu(display(
		"crypto.keyFile is relative ({key_file}) and there is no {} to resolve it against; \
		 set it to an absolute path",
		base.display()
	))]
	RelativeKeyFile { key_file: String, base: PathBuf },
	#[cfg(target_os = "linux")]
	#[snafu(display("running podman"))]
	RunPodman { source: std::io::Error },
	#[cfg(target_os = "linux")]
	#[snafu(display("podman secret {command} {name} failed: {stderr}"))]
	Podman {
		command: &'static str,
		name: String,
		stderr: String,
	},
	#[cfg(target_os = "linux")]
	#[snafu(display("podman secret {name} holds no data"))]
	EmptySecret { name: String },
	#[cfg(target_os = "linux")]
	#[snafu(display("running podman secret create"))]
	SpawnCreate { source: std::io::Error },
	#[cfg(target_os = "linux")]
	#[snafu(display("podman secret create has no stdin"))]
	CreateStdin,
	#[cfg(target_os = "linux")]
	#[snafu(display("passing the value to podman secret create"))]
	WriteValue { source: std::io::Error },
	#[cfg(target_os = "linux")]
	#[snafu(display("waiting for podman secret create"))]
	WaitCreate { source: std::io::Error },
	#[cfg(not(target_os = "linux"))]
	#[snafu(display(
		"podman secret {name} cannot {action} here: podman secrets are a Linux shape"
	))]
	Unsupported { name: String, action: &'static str },
}

/// The config default when `crypto.keyFile` is unset, from
/// `packages/{central,facility}-server/config/default.json5` in Tamanu.
pub const DEFAULT_KEY_FILE: &str = "config/dev-secret.key";

/// Where podman mounts secrets inside a container. A `crypto.keyFile` under
/// here names a podman secret, not a host path.
pub const PODMAN_SECRETS_MOUNT: &str = "/run/secrets";

/// How a host holds the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretKeyLocation {
	/// A key file on the server's filesystem, at `crypto.keyFile`.
	KeyFile(PathBuf),
	/// A podman secret, named. Only its containers see it as a file; the host
	/// reads and writes the value through podman.
	PodmanSecret(String),
}

impl SecretKeyLocation {
	/// The shape's name, used in diagnostics.
	pub fn shape(&self) -> &'static str {
		match self {
			Self::KeyFile(_) => "key file",
			Self::PodmanSecret(_) => "podman secret",
		}
	}
}

impl std::fmt::Display for SecretKeyLocation {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::KeyFile(path) => write!(f, "{}", path.display()),
			Self::PodmanSecret(name) => write!(f, "podman secret {name}"),
		}
	}
}

/// Find the key on this host, reading the server config for `crypto.keyFile`.
///
/// `package` picks which server's config to read; when `None` it is detected.
pub async fn locate(root: &Path, package: Option<&str>) -> Result<SecretKeyLocation, Error> {
	let config = load_config(root, package).context(LoadConfigSnafu)?;
	let kind = match package.and_then(ApiServerKind::from_str_ci) {
		Some(kind) => kind,
		None => detect_kind(&config, None, Some(root)).await,
	};
	let key_file = config
		.crypto
		.as_ref()
		.and_then(|crypto| crypto.key_file.as_deref())
		.unwrap_or(DEFAULT_KEY_FILE);
	choose(resolve_key_file(key_file, root, kind)?)
}

/// Classify a resolved `crypto.keyFile` path.
///
/// A file that is there is the key. One under [`PODMAN_SECRETS_MOUNT`] is a
/// containerised install's view of a podman secret: the path only exists
/// inside the containers, and its basename names the secret the host holds.
/// Anything else is an error rather than a guess — a bare-metal host whose
/// named key file is missing has a real problem, and capturing something
/// other than its key would hide it.
fn choose(key_file: PathBuf) -> Result<SecretKeyLocation, Error> {
	if key_file.is_file() {
		return Ok(SecretKeyLocation::KeyFile(key_file));
	}
	if let Ok(name) = key_file.strip_prefix(PODMAN_SECRETS_MOUNT) {
		let name = name
			.to_str()
			.filter(|name| !name.is_empty() && !name.contains('/'))
			.context(NotASecretNameSnafu {
				key_file: &key_file,
			})?;
		return Ok(SecretKeyLocation::PodmanSecret(name.into()));
	}
	NoKeySnafu { key_file }.fail()
}

/// Resolve a relative key file the way the server does: against its working
/// directory, the server package directory under the install root. An absolute
/// path passes through. A relative path with no package directory to resolve
/// against is an error rather than a guess.
pub fn resolve_key_file(
	key_file: &str,
	root: &Path,
	kind: ApiServerKind,
) -> Result<PathBuf, Error> {
	let path = Path::new(key_file);
	if path.is_absolute() {
		return Ok(path.to_path_buf());
	}
	let base = root.join("packages").join(kind.package_name());
	ensure!(base.is_dir(), RelativeKeyFileSnafu { key_file, base });
	Ok(base.join(path))
}

/// Whether a podman secret with this name exists on the host.
#[cfg(target_os = "linux")]
pub async fn podman_secret_exists(name: &str) -> Result<bool, Error> {
	let output = run_podman(&["secret", "exists", name]).await?;
	match output.status.code() {
		Some(0) => Ok(true),
		Some(1) => Ok(false),
		_ => podman_failed("exists", name, &output),
	}
}

#[cfg(target_os = "linux")]
fn podman_failed<T>(
	command: &'static str,
	name: &str,
	output: &std::process::Output,
) -> Result<T, Error> {
	PodmanSnafu {
		command,
		name,
		stderr: String::from_utf8_lossy(&output.stderr).trim(),
	}
	.fail()
}

/// Read a podman secret's value, byte-exact.
///
/// The template form is the one podman output that does not JSON-encode the
/// value, which would mangle a binary key. The report writer appends exactly
/// one newline to the template output, so popping one (and nothing else)
/// recovers the value even when it genuinely ends with a newline itself.
#[cfg(target_os = "linux")]
pub async fn read_podman_secret(name: &str) -> Result<Vec<u8>, Error> {
	let output = run_podman(&[
		"secret",
		"inspect",
		"--showsecret",
		"--format",
		"{{.SecretData}}",
		name,
	])
	.await?;
	if !output.status.success() {
		return podman_failed("inspect", name, &output);
	}
	let mut data = output.stdout;
	if data.last() == Some(&b'\n') {
		data.pop();
	}
	ensure!(!data.is_empty(), EmptySecretSnafu { name });
	Ok(data)
}

/// Create or replace a podman secret with this value.
///
/// Containers resolve secrets by name when they are created, so quadlet
/// services pick the new value up on their next start.
#[cfg(target_os = "linux")]
pub async fn write_podman_secret(name: &str, value: &[u8]) -> Result<(), Error> {
	use std::process::Stdio;

	use tokio::io::AsyncWriteExt as _;

	// Clear any existing secret of this name first, rather than asking podman to
	// `--replace`: on podman 4.9 that flag fails with "no secret data with ID"
	// when the name is not already taken, which is the usual case here
	// (containers/podman#21952). A removal that finds nothing is the expected
	// path, so its outcome is deliberately not checked; a podman that cannot run
	// at all surfaces on the create below.
	let _ = run_podman(&["secret", "rm", name]).await;

	let mut child = crate::versions::podman_command()
		.args(["secret", "create", name, "-"])
		.stdin(Stdio::piped())
		.stdout(Stdio::null())
		.stderr(Stdio::piped())
		.spawn()
		.context(SpawnCreateSnafu)?;
	let mut stdin = child.stdin.take().context(CreateStdinSnafu)?;
	stdin.write_all(value).await.context(WriteValueSnafu)?;
	drop(stdin);
	let output = child.wait_with_output().await.context(WaitCreateSnafu)?;
	if !output.status.success() {
		return podman_failed("create", name, &output);
	}
	Ok(())
}

#[cfg(target_os = "linux")]
async fn run_podman(args: &[&str]) -> Result<std::process::Output, Error> {
	crate::versions::podman_command()
		.args(args)
		.output()
		.await
		.context(RunPodmanSnafu)
}

/// A podman secret is a Linux shape; elsewhere these can only fail.
#[cfg(not(target_os = "linux"))]
pub async fn podman_secret_exists(name: &str) -> Result<bool, Error> {
	UnsupportedSnafu {
		name,
		action: "exist",
	}
	.fail()
}

#[cfg(not(target_os = "linux"))]
pub async fn read_podman_secret(name: &str) -> Result<Vec<u8>, Error> {
	UnsupportedSnafu {
		name,
		action: "be read",
	}
	.fail()
}

#[cfg(not(target_os = "linux"))]
pub async fn write_podman_secret(name: &str, _value: &[u8]) -> Result<(), Error> {
	UnsupportedSnafu {
		name,
		action: "be written",
	}
	.fail()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn absolute_key_file_passes_through() {
		let key = if cfg!(windows) {
			r"C:\Tamanu\config\tamanu.key"
		} else {
			"/etc/tamanu/tamanu.key"
		};
		assert_eq!(
			resolve_key_file(key, Path::new("/nonexistent"), ApiServerKind::Central).unwrap(),
			PathBuf::from(key)
		);
	}

	#[test]
	fn relative_key_file_resolves_against_the_package_dir() {
		let tmp = tempfile::tempdir().unwrap();
		let package_dir = tmp.path().join("packages").join("facility-server");
		std::fs::create_dir_all(&package_dir).unwrap();
		assert_eq!(
			resolve_key_file(DEFAULT_KEY_FILE, tmp.path(), ApiServerKind::Facility).unwrap(),
			package_dir.join(DEFAULT_KEY_FILE)
		);
		assert!(matches!(
			resolve_key_file(DEFAULT_KEY_FILE, tmp.path(), ApiServerKind::Central),
			Err(Error::RelativeKeyFile { .. })
		));
	}

	#[test]
	fn an_existing_key_file_is_the_key() {
		let tmp = tempfile::tempdir().unwrap();
		let key = tmp.path().join("tamanu.key");
		std::fs::write(&key, "k").unwrap();
		assert_eq!(
			choose(key.clone()).unwrap(),
			SecretKeyLocation::KeyFile(key)
		);
	}

	#[cfg(unix)]
	#[test]
	fn a_run_secrets_path_names_a_podman_secret() {
		assert_eq!(
			choose(PathBuf::from("/run/secrets/tamanu-config-key")).unwrap(),
			SecretKeyLocation::PodmanSecret("tamanu-config-key".into())
		);
	}

	#[cfg(unix)]
	#[test]
	fn a_nested_run_secrets_path_is_not_a_secret_name() {
		assert!(matches!(
			choose(PathBuf::from("/run/secrets/a/b")),
			Err(Error::NotASecretName { .. })
		));
		assert!(matches!(
			choose(PathBuf::from("/run/secrets")),
			Err(Error::NotASecretName { .. })
		));
	}

	#[test]
	fn a_missing_key_file_elsewhere_is_an_error() {
		let tmp = tempfile::tempdir().unwrap();
		let err = format!("{}", choose(tmp.path().join("absent.key")).unwrap_err());
		assert!(err.contains("absent.key"), "{err}");
	}
}
