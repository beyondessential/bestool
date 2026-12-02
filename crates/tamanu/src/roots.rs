use std::{
	io,
	path::{Path, PathBuf},
	sync::LazyLock,
};

use leon::Template;
use leon_macros::template;
use regex::Regex;
use semver::Version;
use serde::Deserialize;
use snafu::{ResultExt as _, Snafu};
use tracing::{instrument, trace};

/// Why looking for Tamanu roots failed.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("rendering a known root pattern"))]
	RenderPattern { source: leon::RenderError },
	#[snafu(display("searching {pattern}"))]
	Glob {
		pattern: String,
		source: glob::PatternError,
	},
	#[snafu(display("reading {}", path.display()))]
	ReadPackageJson { path: PathBuf, source: io::Error },
	#[snafu(display("parsing {}", path.display()))]
	ParsePackageJson { path: PathBuf, source: json5::Error },
}

const KNOWN_ROOTS: &[Template<'static>] = &[
	// container
	template!("/app"),
	// linux installs
	template!("/etc/tamanu"),
	template!("/etc/tamanu/*"),
	template!("/opt/bes/tamanu"),
	template!("/var/lib/tamanu"),
	// windows
	template!("/Tamanu/[12].*.*"),
	template!("/Tamanu/release-[12].*.*"),
	template!("/Tamanu/release-v[12].*.*"),
	// dev
	template!("{ home }/tamanu"),
	template!("{ home }/projects/tamanu"),
	template!("{ home }/work/tamanu"),
	template!("{ home }/code/js/tamanu"),
];

#[instrument(level = "debug")]
pub fn find_roots() -> Result<Vec<PathBuf>, Error> {
	let home = dirs::home_dir().map_or("/home".into(), |path| path.to_string_lossy().into_owned());
	trace!(?home, "home directory");

	let mut paths = Vec::new();
	for template in KNOWN_ROOTS {
		let pattern = template
			.render(&[("home", &home)])
			.context(RenderPatternSnafu)?;
		trace!(?pattern, "searching for root in pattern");
		for path in glob::glob(&pattern)
			.context(GlobSnafu { pattern: &pattern })?
			.flatten()
		{
			trace!(?path, "found possible root");
			paths.push(path);
		}
	}

	Ok(paths)
}

#[instrument(level = "trace")]
pub fn version_of_root(root: impl AsRef<Path> + std::fmt::Debug) -> Result<Option<Version>, Error> {
	let root = root.as_ref();

	if let Some(name) = root.file_name().and_then(|name| name.to_str()) {
		static RE: LazyLock<Regex> =
			LazyLock::new(|| Regex::new(r"(release-)?v?(\d+\.\d+\.\d+)($|/)").unwrap());
		if let Some(ver) = RE.captures(name).and_then(|caps| caps.get(2))
			&& let Ok(semver) = Version::parse(ver.as_str())
		{
			trace!(?semver, "parsed version from path");
			return Ok(Some(semver));
		}
	}

	let pkg_file = root.join("package.json");
	if !pkg_file.exists() {
		return Ok(None);
	}
	trace!(?pkg_file, "found package.json");

	let contents =
		std::fs::read_to_string(&pkg_file).context(ReadPackageJsonSnafu { path: &pkg_file })?;
	let pkg_json: PackageJson =
		json5::from_str(&contents).context(ParsePackageJsonSnafu { path: &pkg_file })?;
	trace!(?pkg_json, "read package.json");
	Ok(Some(pkg_json.version.clone()))
}

#[derive(Debug, Clone, Deserialize)]
struct PackageJson {
	pub version: Version,
}

#[instrument(level = "debug")]
pub fn find_versions() -> Result<Vec<(Version, PathBuf)>, Error> {
	let mut roots: Vec<_> = find_roots()?
		.into_iter()
		.filter_map(|root| {
			version_of_root(root.clone())
				.ok()
				.and_then(|v| v.map(|v| (v, root)))
		})
		.collect();

	roots.sort_by_key(|(v, _)| v.clone());
	roots.reverse();
	Ok(roots)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn version_comes_from_the_directory_name() {
		for name in ["2.40.1", "v2.40.1", "release-v2.40.1", "release-2.40.1"] {
			let parent = tempfile::tempdir().unwrap();
			let root = parent.path().join(name);
			std::fs::create_dir(&root).unwrap();
			assert_eq!(
				version_of_root(&root).unwrap(),
				Some(Version::new(2, 40, 1)),
				"{name}"
			);
		}
	}

	#[test]
	fn version_comes_from_package_json() {
		let root = tempfile::tempdir().unwrap();
		std::fs::write(
			root.path().join("package.json"),
			r#"{ "version": "2.40.1" }"#,
		)
		.unwrap();
		assert_eq!(
			version_of_root(root.path()).unwrap(),
			Some(Version::parse("2.40.1").unwrap())
		);
	}

	#[test]
	fn an_unparseable_package_json_is_named() {
		let root = tempfile::tempdir().unwrap();
		let path = root.path().join("package.json");
		std::fs::write(&path, "{ version: ").unwrap();
		assert!(matches!(
			version_of_root(root.path()),
			Err(Error::ParsePackageJson { path: at, .. }) if at == path
		));
	}
}
