use std::{
	fs::File,
	io::{self, Read},
	path::{Path, PathBuf},
};

use snafu::{ResultExt as _, Snafu};
use tracing::{debug, instrument};

use super::container;

/// Why a Tamanu config could not be loaded.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("opening {}", path.display()))]
	Open { path: PathBuf, source: io::Error },
	#[snafu(display("reading {}", path.display()))]
	Read { path: PathBuf, source: io::Error },
	#[snafu(display("parsing {}", path.display()))]
	Parse { path: PathBuf, source: json5::Error },
	#[snafu(display("extracting {file} from container"))]
	ExtractBundled {
		file: String,
		source: container::Error,
	},
	#[snafu(display("deserialising the merged config"))]
	Deserialise { source: serde_json::Error },
}

#[instrument(level = "debug")]
pub fn load_config(
	root: &Path,
	package: Option<&str>,
) -> Result<super::structure::TamanuConfig, Error> {
	serde_json::from_value(load_config_as_object(root, package)?).context(DeserialiseSnafu)
}

#[instrument(level = "debug")]
pub fn load_config_as_object(
	root: &Path,
	package: Option<&str>,
) -> Result<serde_json::Value, Error> {
	let mut config = package_config(root, package, "default.json5")
		.transpose()?
		.unwrap_or_else(|| serde_json::Value::Object(Default::default()));

	if let Some(env_config) = package_config(root, package, &env_config_file()).transpose()? {
		config = merge_json(config, env_config);
	}

	if let Some(local_config) = package_config(root, package, "local.json5").transpose()? {
		config = merge_json(config, local_config);
	}

	Ok(config)
}

pub fn env_config_file() -> String {
	let env_name = std::env::var("NODE_ENV").unwrap_or_else(|_| "production".into());
	format!("{env_name}.json5")
}

#[instrument(level = "debug")]
pub fn find_config_dir(root: &Path, package: Option<&str>, file: &str) -> Option<PathBuf> {
	// Windows installs
	if let Some(package) = package {
		let path = root
			.join("packages")
			.join(package)
			.join("config")
			.join(file);
		if path.exists() {
			return Some(path);
		}
	} else {
		for package in ["central-server", "facility-server"] {
			let path = root
				.join("packages")
				.join(package)
				.join("config")
				.join(file);
			if path.exists() {
				return Some(path);
			}
		}
	}

	// Linux installs
	let path = root.join(file);
	if path.exists() {
		return Some(path);
	}

	None
}

fn read_config_file(path: &Path) -> Result<serde_json::Value, Error> {
	debug!(?path, "opening config file");
	let mut file = File::open(path).context(OpenSnafu { path })?;

	let mut contents = String::new();
	let bytes = file
		.read_to_string(&mut contents)
		.context(ReadSnafu { path })?;
	debug!(%bytes, "read config file");

	json5::from_str(&contents).context(ParseSnafu { path })
}

/// A config file as it sits on this host's disk, never one bundled in a container
/// image.
#[instrument(level = "debug")]
pub fn package_config_on_disk(
	root: &Path,
	package: Option<&str>,
	file: &str,
) -> Option<Result<serde_json::Value, Error>> {
	find_config_dir(root, package, file).map(|path| read_config_file(&path))
}

#[instrument(level = "debug")]
pub fn package_config(
	root: &Path,
	package: Option<&str>,
	file: &str,
) -> Option<Result<serde_json::Value, Error>> {
	if let Some(result) = package_config_on_disk(root, package, file) {
		return Some(result);
	}

	// Linux container deployments only ship operator overrides on disk; the
	// in-image base configs (notably `default.json5`) sit at
	// `/app/packages/{package}/config/<file>` inside the running container.
	// Without this fallback, downstream consumers see partial config.
	if container::root_looks_like_container_host(root)
		&& let Some(result) = container::read_bundled_config(package, file)
	{
		return Some(result.context(ExtractBundledSnafu { file }));
	}

	None
}

#[instrument(level = "trace")]
pub fn merge_json(
	mut base: serde_json::Value,
	mut overlay: serde_json::Value,
) -> serde_json::Value {
	if let (Some(base), Some(overlay)) = (base.as_object_mut(), overlay.as_object_mut()) {
		for (key, value) in overlay {
			if let Some(base_value) = base.get_mut(key) {
				*base_value = merge_json(base_value.clone(), value.clone());
			} else {
				base.insert(key.clone(), value.clone());
			}
		}
	} else {
		// If either or both of `base` and `overlay` are scalar values, it must be safe to simply overwrite the base.
		base = overlay
	}
	base
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_parse_error_names_the_file_without_its_contents() {
		let root = tempfile::tempdir().unwrap();
		let path = root.path().join("local.json5");
		std::fs::write(&path, "{ db: { password: \"hunter2\" ").unwrap();

		let err = package_config_on_disk(root.path(), Some("central-server"), "local.json5")
			.unwrap()
			.unwrap_err();
		assert!(
			matches!(&err, Error::Parse { path: at, .. } if *at == path),
			"{err:?}"
		);
		let reported = bes_errors::one_line(&err).to_string();
		assert!(reported.contains("local.json5"), "{reported}");
		assert!(!reported.contains("hunter2"), "{reported}");
	}
}
