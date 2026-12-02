//! Resolve a postgres cluster's data directory from its `[postgresql]` config.
//!
//! Handles the standard Debian/Ubuntu layout
//! (`/var/lib/postgresql/<version>/<cluster>`) and the Windows installer layout
//! (`%ProgramFiles%\PostgreSQL\<version>\data`, which has no named clusters — the
//! configured `cluster` is then only a label), with explicit overrides
//! (`data_dir`, `version`) for anything non-standard. No Tamanu coupling.

use std::path::{Path, PathBuf};

use bes_errors::Result;
use snafu::{OptionExt as _, ResultExt as _, whatever};

use crate::actions::canopy::backup::method::PostgresqlConfig;

/// The base directory postgres data directories live under: `/var/lib/postgresql`
/// on Debian/Ubuntu, `%ProgramFiles%\PostgreSQL` on Windows.
#[cfg(not(windows))]
pub fn postgres_base() -> PathBuf {
	PathBuf::from("/var/lib/postgresql")
}

#[cfg(windows)]
pub fn postgres_base() -> PathBuf {
	std::env::var_os("ProgramFiles")
		.map(PathBuf::from)
		.unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
		.join("PostgreSQL")
}

/// The data-directory leaf under `<base>/<version>/`. Debian names it after the
/// cluster; the Windows installer always uses `data` (it has no named clusters),
/// so the configured `cluster` is only a label there.
#[cfg(not(windows))]
fn cluster_subdir(config: &PostgresqlConfig) -> &str {
	&config.cluster
}

#[cfg(windows)]
fn cluster_subdir(_config: &PostgresqlConfig) -> &str {
	"data"
}

/// A resolved cluster: where its data directory is, and its version + name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCluster {
	pub data_dir: PathBuf,
	pub version: String,
	pub cluster: String,
}

/// Resolve the cluster against the standard base directory.
pub fn resolve(config: &PostgresqlConfig) -> Result<ResolvedCluster> {
	resolve_in(config, &postgres_base())
}

/// Resolve against a given base directory (the seam tests inject a temp tree at).
fn resolve_in(config: &PostgresqlConfig, base: &Path) -> Result<ResolvedCluster> {
	// An explicit data dir wins; derive version/cluster from it (or the config).
	if let Some(data_dir) = &config.data_dir {
		if !is_data_dir(data_dir) {
			whatever!(
				"{} is not a postgres data dir (no PG_VERSION)",
				data_dir.display()
			);
		}
		let version = config
			.version
			.clone()
			.or_else(|| dir_name(data_dir.parent()))
			.unwrap_or_default();
		return Ok(ResolvedCluster {
			version,
			cluster: config.cluster.clone(),
			data_dir: data_dir.clone(),
		});
	}

	// With a version, the path is fully determined.
	if let Some(version) = &config.version {
		let data_dir = base.join(version).join(cluster_subdir(config));
		if !is_data_dir(&data_dir) {
			whatever!(
				"cluster '{}' version {} not found at {}",
				config.cluster,
				version,
				data_dir.display()
			);
		}
		return Ok(ResolvedCluster {
			version: version.clone(),
			cluster: config.cluster.clone(),
			data_dir,
		});
	}

	// Otherwise scan <base>/<version>/<cluster> for the one matching cluster.
	let mut matches: Vec<(String, PathBuf)> = Vec::new();
	let entries =
		std::fs::read_dir(base).with_whatever_context(|_| format!("reading {}", base.display()))?;
	for entry in entries.flatten() {
		let version_dir = entry.path();
		let candidate = version_dir.join(cluster_subdir(config));
		if is_data_dir(&candidate) {
			matches.push((dir_name(Some(&version_dir)).unwrap_or_default(), candidate));
		}
	}
	matches.sort();
	match matches.len() {
		0 => whatever!(
			"no cluster '{}' found under {}; set `version` or `data_dir`",
			config.cluster,
			base.display()
		),
		1 => {
			let (version, data_dir) = matches.into_iter().next().unwrap();
			Ok(ResolvedCluster {
				version,
				cluster: config.cluster.clone(),
				data_dir,
			})
		}
		_ => whatever!(
			"cluster '{}' is ambiguous across versions {:?}; set `version`",
			config.cluster,
			matches.iter().map(|(v, _)| v).collect::<Vec<_>>()
		),
	}
}

/// Resolve the *target* data directory for a restore.
///
/// Unlike [`resolve`], the directory need not exist yet (a fresh host): an
/// explicit `data_dir` or `version` fully determines the path. With neither, it
/// falls back to [`resolve`] (restoring over an already-present cluster).
fn resolve_target_in(config: &PostgresqlConfig, base: &Path) -> Result<ResolvedCluster> {
	if let Some(data_dir) = &config.data_dir {
		let version = config
			.version
			.clone()
			.or_else(|| dir_name(data_dir.parent()))
			.unwrap_or_default();
		return Ok(ResolvedCluster {
			version,
			cluster: config.cluster.clone(),
			data_dir: data_dir.clone(),
		});
	}
	if let Some(version) = &config.version {
		return Ok(ResolvedCluster {
			version: version.clone(),
			cluster: config.cluster.clone(),
			data_dir: base.join(version).join(cluster_subdir(config)),
		});
	}
	resolve_in(config, base)
}

/// Find the data directory within a freshly-restored tree.
///
/// kopia restores the snapshot's source — for our backups that's the cluster
/// directory itself (`PG_VERSION` at the root). Older/looser layouts may nest it
/// under `<version>/<cluster>`, so search up to two levels deep.
pub fn locate_pgdata(staging: &Path) -> Result<PathBuf> {
	if is_data_dir(staging) {
		return Ok(staging.to_path_buf());
	}
	for depth1 in read_subdirs(staging) {
		if is_data_dir(&depth1) {
			return Ok(depth1);
		}
		for depth2 in read_subdirs(&depth1) {
			if is_data_dir(&depth2) {
				return Ok(depth2);
			}
		}
	}
	whatever!(
		"no postgres data dir (PG_VERSION) found in restored tree {}",
		staging.display()
	)
}

/// A restore's placement, decided from the restored tree and the config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePlan {
	/// The directory within the staging tree to move into place.
	pub source: PathBuf,
	/// Where it's moved to, keeping any existing dir as `<dest>.old`.
	pub dest: PathBuf,
	/// The cluster's major version, read from the restored `PG_VERSION`.
	pub data_major: String,
	/// Whether the snapshot carries the whole server install (`bin`/`lib` beside
	/// `data`, as the Windows backup now captures) rather than just the data dir.
	/// A whole-install restore brings its own matching binaries, so it needs no
	/// installed-version check.
	pub whole_install: bool,
	/// The target resolved to the snapshot's own major version — the destination,
	/// service, and binaries all match the data being restored.
	pub target: ResolvedCluster,
}

/// Decide how to lay a restored tree (`staging`) down for `config`.
///
/// The target is resolved to the snapshot's *own* major version (from its
/// `PG_VERSION`), not the currently-installed cluster: a physical backup only
/// runs under its own major, so restoring a v17 backup targets the v17 install
/// (`…\17\data` / `/var/lib/postgresql/17/<cluster>`) and its service — keeping
/// the destination, the service stopped/started, and the binaries consistent.
///
/// A whole-install snapshot (the data dir nested under a tree with a sibling
/// `bin`) replaces the whole server install directory, bringing its binaries. A
/// data-only snapshot (the data dir at the tree root) replaces just the cluster
/// data directory.
pub fn plan_restore(staging: &Path, config: &PostgresqlConfig) -> Result<RestorePlan> {
	plan_restore_in(staging, config, &postgres_base())
}

fn plan_restore_in(staging: &Path, config: &PostgresqlConfig, base: &Path) -> Result<RestorePlan> {
	let data = locate_pgdata(staging)?;
	let data_major = read_pg_version(&data)?;
	let target = resolve_target_for_version(config, &data_major, base);

	// Whole-install only when the data dir is nested inside the restored tree and
	// its parent (also inside the tree) holds a `bin` directory — never when the
	// tree root *is* the data dir, where `data.parent()` would be a real host dir.
	let install_root = if data != staging {
		data.parent()
			.filter(|root| root.starts_with(staging) && root.join("bin").is_dir())
	} else {
		None
	};
	if let Some(install_root) = install_root {
		let dest = target.data_dir.parent().with_whatever_context(|| {
			format!(
				"target data dir {} has no parent install directory to restore into",
				target.data_dir.display()
			)
		})?;
		return Ok(RestorePlan {
			source: install_root.to_path_buf(),
			dest: dest.to_path_buf(),
			data_major,
			whole_install: true,
			target,
		});
	}

	Ok(RestorePlan {
		source: data,
		dest: target.data_dir.clone(),
		data_major,
		whole_install: false,
		target,
	})
}

/// Resolve the restore target pinned to `major` (the snapshot's own version). An
/// explicit `data_dir` override still wins; otherwise the path is
/// `<base>/<major>/<cluster-subdir>`.
fn resolve_target_for_version(
	config: &PostgresqlConfig,
	major: &str,
	base: &Path,
) -> ResolvedCluster {
	if let Some(data_dir) = &config.data_dir {
		return ResolvedCluster {
			version: major.to_owned(),
			cluster: config.cluster.clone(),
			data_dir: data_dir.clone(),
		};
	}
	ResolvedCluster {
		version: major.to_owned(),
		cluster: config.cluster.clone(),
		data_dir: base.join(major).join(cluster_subdir(config)),
	}
}

/// The cluster's major version from its `PG_VERSION` file (e.g. `18`, or `9.6`).
fn read_pg_version(data_dir: &Path) -> Result<String> {
	let raw = std::fs::read_to_string(data_dir.join("PG_VERSION"))
		.with_whatever_context(|_| format!("reading PG_VERSION in {}", data_dir.display()))?;
	Ok(raw.trim().to_owned())
}

/// The base directory server *binaries* live under, per major version:
/// `/usr/lib/postgresql` on Debian/Ubuntu, `%ProgramFiles%\PostgreSQL` (the same
/// tree as the data) on Windows.
fn server_base() -> PathBuf {
	#[cfg(windows)]
	{
		postgres_base()
	}
	#[cfg(not(windows))]
	{
		PathBuf::from("/usr/lib/postgresql")
	}
}

/// The installed server major versions (each a `<version>` dir with a `bin`
/// subdirectory under [`server_base`]), sorted.
pub fn installed_server_versions() -> Vec<String> {
	versions_under(&server_base())
}

/// The `<version>` dirs (with a `bin` subdirectory) directly under `base`, sorted.
///
/// Only version-shaped names count. On Windows a restore stages into
/// `<base>\.bestool-restore.<pid>`, and a whole-install snapshot puts a full
/// server tree — `bin` included — inside it; without the name check that staging
/// tree reads as an installed version, and quiescing "other versions" then goes
/// looking for a service named after it.
fn versions_under(base: &Path) -> Vec<String> {
	let mut out: Vec<String> = std::fs::read_dir(base)
		.into_iter()
		.flatten()
		.flatten()
		.filter(|entry| entry.path().join("bin").is_dir())
		.filter_map(|entry| entry.file_name().into_string().ok())
		.filter(|name| is_version_name(name))
		.collect();
	out.sort();
	out
}

/// Whether `name` looks like a postgres major-version directory: `18`, or `9.6`
/// under the pre-10 scheme.
fn is_version_name(name: &str) -> bool {
	let mut parts = name.split('.');
	let major = parts.next().unwrap_or_default();
	let minor = parts.next();
	parts.next().is_none() && is_number(major) && minor.is_none_or(is_number)
}

fn is_number(part: &str) -> bool {
	!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
}

/// Error unless server binaries for major `wanted` are installed. A data-only
/// backup doesn't carry binaries, and a physical restore only runs under its own
/// major version (minor differences are fine), so the matching server must be
/// present before the restore.
pub fn ensure_server_version_available(wanted: &str) -> Result<()> {
	ensure_version_present(wanted, &installed_server_versions())
}

fn ensure_version_present(wanted: &str, installed: &[String]) -> Result<()> {
	if installed.iter().any(|version| version == wanted) {
		return Ok(());
	}
	let found = if installed.is_empty() {
		"none found".to_owned()
	} else {
		format!("found {}", installed.join(", "))
	};
	whatever!(
		"PostgreSQL {wanted} server binaries are not installed ({found}); a data-only \
		 backup restores only under its own major version. Install PostgreSQL {wanted} and retry."
	)
}

/// The directory a restore stages into: a sibling of what it will replace, on the
/// same filesystem so the swap is a rename. On Windows that's the `PostgreSQL`
/// base (so the whole `PostgreSQL\<version>` install can be replaced); elsewhere
/// the data dir's parent.
///
/// An explicit `staging_dir` in the def wins (the same escape hatch a backup
/// uses). Otherwise the parent is derived from the resolved target. Resolution
/// can fail — an ambiguous multi-version base, or a fresh host with neither
/// `version` nor `data_dir` set — and then it falls back to the postgres base,
/// which is on the data filesystem. It never falls back to the system temp dir:
/// that is often a different mount, which would make the final swap a
/// cross-device move (`EXDEV`) that no retry can clear.
pub fn restore_staging_parent(config: &PostgresqlConfig) -> PathBuf {
	restore_staging_parent_in(config, &postgres_base())
}

fn restore_staging_parent_in(config: &PostgresqlConfig, base: &Path) -> PathBuf {
	if let Some(dir) = &config.staging_dir {
		return dir.clone();
	}
	match resolve_target_in(config, base) {
		Ok(target) => staging_parent_of(&target.data_dir, base),
		Err(_) => base.to_path_buf(),
	}
}

/// The staging parent for a resolved data dir: the install root on Windows (so a
/// whole-install snapshot can replace `PostgreSQL\<version>`), the data dir's
/// parent elsewhere. Falls back to the postgres base if the path has no suitable
/// ancestor, keeping staging on the data filesystem.
fn staging_parent_of(data_dir: &Path, base: &Path) -> PathBuf {
	#[cfg(windows)]
	{
		data_dir
			.parent()
			.and_then(Path::parent)
			.map(Path::to_path_buf)
			.unwrap_or_else(|| base.to_path_buf())
	}
	#[cfg(not(windows))]
	{
		data_dir
			.parent()
			.map(Path::to_path_buf)
			.unwrap_or_else(|| base.to_path_buf())
	}
}

fn read_subdirs(dir: &Path) -> Vec<PathBuf> {
	let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
		.into_iter()
		.flatten()
		.flatten()
		.map(|e| e.path())
		.filter(|p| p.is_dir())
		.collect();
	out.sort();
	out
}

fn is_data_dir(path: &Path) -> bool {
	path.join("PG_VERSION").is_file()
}

fn dir_name(path: Option<&Path>) -> Option<String> {
	path.and_then(|p| p.file_name())
		.map(|n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
	use super::*;

	fn config(cluster: &str, version: Option<&str>, data_dir: Option<PathBuf>) -> PostgresqlConfig {
		PostgresqlConfig {
			cluster: cluster.to_owned(),
			data_dir,
			version: version.map(str::to_owned),
			connection_url: None,
			port: None,
			socket: None,
			strategy: None,
			staging_dir: None,
			service_name: None,
			archive_timeout: None,
		}
	}

	fn make_cluster(base: &Path, version: &str, cluster: &str) {
		let dir = base.join(version).join(cluster);
		std::fs::create_dir_all(&dir).unwrap();
		std::fs::write(dir.join("PG_VERSION"), version).unwrap();
	}

	#[test]
	fn resolves_unique_cluster_by_scan() {
		let tmp = tempfile::tempdir().unwrap();
		let cfg = config("main", None, None);
		let leaf = cluster_subdir(&cfg);
		make_cluster(tmp.path(), "16", leaf);
		let resolved = resolve_in(&cfg, tmp.path()).unwrap();
		assert_eq!(resolved.version, "16");
		assert_eq!(resolved.cluster, "main");
		assert_eq!(resolved.data_dir, tmp.path().join("16").join(leaf));
	}

	#[test]
	fn version_pins_the_path() {
		let tmp = tempfile::tempdir().unwrap();
		let cfg = config("main", Some("15"), None);
		let leaf = cluster_subdir(&cfg);
		make_cluster(tmp.path(), "15", leaf);
		make_cluster(tmp.path(), "16", leaf);
		let resolved = resolve_in(&cfg, tmp.path()).unwrap();
		assert_eq!(resolved.version, "15");
		assert_eq!(resolved.data_dir, tmp.path().join("15").join(leaf));
	}

	#[test]
	fn ambiguous_without_version_errors() {
		let tmp = tempfile::tempdir().unwrap();
		let cfg = config("main", None, None);
		let leaf = cluster_subdir(&cfg);
		make_cluster(tmp.path(), "15", leaf);
		make_cluster(tmp.path(), "16", leaf);
		let err = resolve_in(&cfg, tmp.path()).unwrap_err();
		assert!(format!("{err}").contains("ambiguous"));
	}

	// On Debian the cluster name selects the directory; a wrong name finds nothing.
	#[cfg(not(windows))]
	#[test]
	fn missing_cluster_errors() {
		let tmp = tempfile::tempdir().unwrap();
		make_cluster(tmp.path(), "16", "main");
		let err = resolve_in(&config("other", None, None), tmp.path()).unwrap_err();
		assert!(format!("{err}").contains("no cluster"));
	}

	// On Windows there are no named clusters: any label resolves to `<version>\data`.
	#[cfg(windows)]
	#[test]
	fn windows_resolves_data_dir_regardless_of_cluster_label() {
		let tmp = tempfile::tempdir().unwrap();
		make_cluster(tmp.path(), "16", "data");
		let resolved = resolve_in(&config("any-label", None, None), tmp.path()).unwrap();
		assert_eq!(resolved.data_dir, tmp.path().join("16").join("data"));
		assert_eq!(resolved.cluster, "any-label");
	}

	#[test]
	fn resolve_target_allows_missing_dir_with_version() {
		let tmp = tempfile::tempdir().unwrap();
		let cfg = config("main", Some("16"), None);
		let leaf = cluster_subdir(&cfg);
		let resolved = resolve_target_in(&cfg, tmp.path()).unwrap();
		assert_eq!(resolved.version, "16");
		assert_eq!(resolved.data_dir, tmp.path().join("16").join(leaf));
		assert!(!resolved.data_dir.exists());
	}

	#[test]
	fn locate_pgdata_at_root_and_nested() {
		let tmp = tempfile::tempdir().unwrap();
		// Root.
		let root = tmp.path().join("root");
		std::fs::create_dir_all(&root).unwrap();
		std::fs::write(root.join("PG_VERSION"), "16").unwrap();
		assert_eq!(locate_pgdata(&root).unwrap(), root);

		// Nested <version>/<cluster>.
		let nested = tmp.path().join("nested");
		let inner = nested.join("16").join("main");
		std::fs::create_dir_all(&inner).unwrap();
		std::fs::write(inner.join("PG_VERSION"), "16").unwrap();
		assert_eq!(locate_pgdata(&nested).unwrap(), inner);

		// None.
		let empty = tmp.path().join("empty");
		std::fs::create_dir_all(&empty).unwrap();
		assert!(locate_pgdata(&empty).is_err());
	}

	#[test]
	fn explicit_data_dir_derives_version() {
		let tmp = tempfile::tempdir().unwrap();
		make_cluster(tmp.path(), "16", "main");
		let data_dir = tmp.path().join("16").join("main");
		let resolved =
			resolve_in(&config("main", None, Some(data_dir.clone())), tmp.path()).unwrap();
		assert_eq!(resolved.version, "16");
		assert_eq!(resolved.data_dir, data_dir);
	}

	#[test]
	fn plan_restore_data_only_targets_the_snapshots_own_version() {
		let tmp = tempfile::tempdir().unwrap();
		// A data-only snapshot: PG_VERSION at the staging root.
		let staging = tmp.path().join("staging");
		std::fs::create_dir_all(&staging).unwrap();
		std::fs::write(staging.join("PG_VERSION"), "17\n").unwrap();

		let cfg = config("main", None, None);
		let leaf = cluster_subdir(&cfg);
		let plan = plan_restore_in(&staging, &cfg, tmp.path()).unwrap();
		assert!(!plan.whole_install);
		assert_eq!(plan.data_major, "17");
		// Destination and target track the data's own major (17), not any other
		// installed version.
		assert_eq!(plan.target.version, "17");
		assert_eq!(plan.dest, tmp.path().join("17").join(leaf));
		assert_eq!(plan.source, staging);
	}

	#[test]
	fn plan_restore_whole_install_replaces_the_install_root() {
		let tmp = tempfile::tempdir().unwrap();
		// A whole-install snapshot: bin/ beside data/PG_VERSION at the staging root.
		let staging = tmp.path().join("staging");
		std::fs::create_dir_all(staging.join("bin")).unwrap();
		let data = staging.join("data");
		std::fs::create_dir_all(&data).unwrap();
		std::fs::write(data.join("PG_VERSION"), "18").unwrap();

		let cfg = config("main", None, None);
		let plan = plan_restore_in(&staging, &cfg, tmp.path()).unwrap();
		assert!(plan.whole_install);
		assert_eq!(plan.data_major, "18");
		assert_eq!(plan.source, staging);
		// The whole install replaces `<base>/18` (the install root).
		assert_eq!(plan.dest, tmp.path().join("18"));
		assert_eq!(plan.target.version, "18");
	}

	#[test]
	fn versions_under_lists_dirs_with_a_bin() {
		let tmp = tempfile::tempdir().unwrap();
		std::fs::create_dir_all(tmp.path().join("16").join("bin")).unwrap();
		std::fs::create_dir_all(tmp.path().join("18").join("bin")).unwrap();
		// No bin: not a server install.
		std::fs::create_dir_all(tmp.path().join("junk")).unwrap();
		// A whole-install restore stages a full server tree — bin and all — beside
		// the installs it's about to replace; it isn't an installed version.
		std::fs::create_dir_all(tmp.path().join(".bestool-restore.2152").join("bin")).unwrap();
		std::fs::create_dir_all(tmp.path().join("18.old").join("bin")).unwrap();
		assert_eq!(
			versions_under(tmp.path()),
			vec!["16".to_owned(), "18".to_owned()]
		);
	}

	#[test]
	fn version_names_are_numeric() {
		assert!(is_version_name("18"));
		assert!(is_version_name("9.6"));
		assert!(!is_version_name(""));
		assert!(!is_version_name("18.old"));
		assert!(!is_version_name(".bestool-restore.2152"));
		assert!(!is_version_name("pgAdmin 4"));
	}

	#[test]
	fn ensure_version_present_checks_membership() {
		let installed = vec!["16".to_owned(), "18".to_owned()];
		assert!(ensure_version_present("18", &installed).is_ok());
		let err = ensure_version_present("17", &installed).unwrap_err();
		let msg = format!("{err}");
		assert!(msg.contains("PostgreSQL 17"));
		assert!(msg.contains("found 16, 18"));
	}

	#[test]
	fn staging_parent_falls_back_to_base_not_temp_when_ambiguous() {
		// Two versioned clusters under the base and no `version`/`data_dir` set:
		// resolution is ambiguous. The staging parent must still land under the
		// base (the data filesystem), never the system temp dir — the regression
		// that made the final swap a cross-device move.
		let tmp = tempfile::tempdir().unwrap();
		make_cluster(tmp.path(), "16", "main");
		make_cluster(tmp.path(), "18", "main");
		let cfg = config("main", None, None);
		assert!(resolve_target_in(&cfg, tmp.path()).is_err());
		assert_eq!(restore_staging_parent_in(&cfg, tmp.path()), tmp.path());
	}

	#[test]
	fn staging_parent_uses_resolved_target_parent() {
		let tmp = tempfile::tempdir().unwrap();
		make_cluster(tmp.path(), "18", "main");
		let cfg = config("main", Some("18"), None);
		let parent = restore_staging_parent_in(&cfg, tmp.path());
		// Unix stages beside the data dir (`<base>/18`); Windows one level up so the
		// whole install can be replaced (here the injected base, `<base>`).
		#[cfg(not(windows))]
		assert_eq!(parent, tmp.path().join("18"));
		#[cfg(windows)]
		assert_eq!(parent, tmp.path());
	}

	#[test]
	fn staging_dir_override_wins() {
		let tmp = tempfile::tempdir().unwrap();
		make_cluster(tmp.path(), "18", "main");
		let mut cfg = config("main", Some("18"), None);
		cfg.staging_dir = Some(PathBuf::from("/mnt/big/staging"));
		assert_eq!(
			restore_staging_parent_in(&cfg, tmp.path()),
			PathBuf::from("/mnt/big/staging")
		);
	}
}
