use std::{
	fmt::Debug,
	io,
	path::{Path, PathBuf},
};

use node_semver::Version;
use snafu::{OptionExt as _, ResultExt as _, Snafu};
use tracing::{debug, instrument, warn};

pub mod caddy;
pub mod config;
pub mod connection_url;
pub mod pm2;
pub mod roots;
pub mod secret_key;
pub mod seedling;
pub mod server_info;
pub mod services;
pub mod systemd;
pub mod versions;

/// What kind of server to interact with.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ApiServerKind {
	Central,
	Facility,
}

impl ApiServerKind {
	pub fn package_name(&self) -> &'static str {
		match self {
			Self::Central => "central-server",
			Self::Facility => "facility-server",
		}
	}

	pub fn from_str_ci(s: &str) -> Option<Self> {
		match s {
			"central" | "central-server" => Some(Self::Central),
			"facility" | "facility-server" => Some(Self::Facility),
			_ => None,
		}
	}
}

/// Whether this root is a `/etc/tamanu/<version>` config dir, whose name says
/// nothing about the active version (one can be pre-staged ahead of an
/// upgrade or left behind by a rollback).
fn is_config_dir(root: &Path) -> bool {
	cfg!(target_os = "linux") && root.starts_with("/etc/tamanu")
}

pub const ENV_FILE: &str = "/etc/tamanu/env";

/// Why the Tamanu install on this host could not be found.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("reading the Tamanu root {}", root.display()))]
	ReadRoot { root: PathBuf, source: roots::Error },
	#[snafu(display("no tamanu found in --root={root:?}"))]
	NotInRoot { root: PathBuf },
	#[snafu(display("resolving {}", root.display()))]
	Canonicalize { root: PathBuf, source: io::Error },
	#[snafu(display("finding Tamanu roots"))]
	FindRoots { source: roots::Error },
	#[snafu(display(
		"cannot determine the active Tamanu version: no running container, \
		database record, or env file matches a config dir under /etc/tamanu; \
		use --root"
	))]
	ActiveVersionUnknown,
	#[snafu(display("not a Tamanu host: {ENV_FILE} not found (use --root to override)"))]
	NotATamanuHost,
	#[snafu(display("no tamanu discovered, use --root"))]
	NotDiscovered,
}

/// Discover the Tamanu install on this host.
///
/// `Ok(None)` means the host carries no trace of Tamanu: on Linux, no
/// `/etc/tamanu/env` (which every Tamanu deployment has) and no
/// package.json-versioned root (dev checkout, container, bare-metal install);
/// elsewhere, no known root at all. Callers like the doctor treat that as
/// "not a Tamanu host" and skip rather than fail.
///
/// `Err` means there *is* a Tamanu presence but it can't be resolved (invalid
/// `--root`, or an env file whose deployment doesn't match any config dir).
#[instrument(level = "debug")]
pub async fn try_find_tamanu(root: Option<&Path>) -> Result<Option<(Version, PathBuf)>, Error> {
	if let Some(root) = root {
		let version = roots::version_of_root(root)
			.context(ReadRootSnafu { root })?
			.context(NotInRootSnafu { root })?;
		let root = root.canonicalize().context(CanonicalizeSnafu { root })?;
		debug!(?root, ?version, "found Tamanu root");
		return Ok(Some((version, root)));
	}

	let mut candidates = roots::find_versions().context(FindRootsSnafu)?;
	gate_config_dirs(&mut candidates, Path::new(ENV_FILE).exists());

	// Config dirs are only selectable when a live signal corroborates them.
	if candidates.iter().any(|(_, root)| is_config_dir(root)) {
		if let Some((version, root)) = select_active(&candidates).await {
			debug!(?root, ?version, "found active Tamanu root");
			return Ok(Some((version, root)));
		}

		// Other roots carry their version intrinsically (package.json), so
		// they remain selectable without a signal.
		candidates.retain(|(_, root)| !is_config_dir(root));
		return newest_configured(candidates, has_local_config)
			.inspect(|(version, root)| debug!(?root, ?version, "found Tamanu root"))
			.context(ActiveVersionUnknownSnafu)
			.map(Some);
	}

	Ok(newest_configured(candidates, has_local_config)
		.inspect(|(version, root)| debug!(?root, ?version, "found Tamanu root")))
}

/// The newest of `candidates` (sorted newest first) that has been configured,
/// or the newest outright when none has.
///
/// A Windows upgrade unpacks the new release next to the running one and only
/// later copies the local config into it. Until then the new release reads as
/// stock defaults, without the database credentials or anything else the
/// install was set up with.
fn newest_configured(
	candidates: Vec<(Version, PathBuf)>,
	is_configured: impl Fn(&Path) -> bool,
) -> Option<(Version, PathBuf)> {
	match candidates.iter().position(|(_, root)| is_configured(root)) {
		Some(index) => {
			if index > 0 {
				debug!(
					skipped = ?candidates[..index].iter().map(|(_, root)| root).collect::<Vec<_>>(),
					"skipping newer Tamanu roots that have no local config"
				);
			}
			candidates.into_iter().nth(index)
		}
		None => candidates.into_iter().next(),
	}
}

fn has_local_config(root: &Path) -> bool {
	config::find_config_dir(root, None, "local.json5").is_some()
}

/// [`try_find_tamanu`], erroring when the host has no Tamanu at all. For
/// commands that can't do anything without an install.
pub async fn find_tamanu(root: Option<&Path>) -> Result<(Version, PathBuf), Error> {
	try_find_tamanu(root).await?.ok_or_else(|| {
		if cfg!(target_os = "linux") && !Path::new(ENV_FILE).exists() {
			Error::NotATamanuHost
		} else {
			Error::NotDiscovered
		}
	})
}

/// A Tamanu host always carries the env file; without it, config dirs under
/// /etc/tamanu don't indicate a deployment at all and are dropped.
fn gate_config_dirs(candidates: &mut Vec<(Version, PathBuf)>, env_present: bool) {
	if env_present {
		return;
	}
	candidates.retain(|(_, root)| {
		let keep = !is_config_dir(root);
		if !keep {
			debug!(
				?root,
				"ignoring config dir: no {ENV_FILE}, not a Tamanu host"
			);
		}
		keep
	});
}

/// Match the deployment's active version to a discovered root.
///
/// Signals, most authoritative first:
/// 1. the running API container's image tag (what is running),
/// 2. the database's `currentVersion` fact (what last ran),
/// 3. `/etc/tamanu/env`'s `TAMANU_VERSION` (what will start).
async fn select_active(candidates: &[(Version, PathBuf)]) -> Option<(Version, PathBuf)> {
	let matching = |version: &Version| candidates.iter().find(|(v, _)| v == version).cloned();

	if let Some(running) = versions::running_version().await {
		match matching(&running) {
			Some(found) => return Some(found),
			None => warn!(%running, "running version has no discovered root"),
		}
	}

	// Reading the DB requires a config, which we don't have a root for yet;
	// DB credentials don't vary between versioned config dirs, so any
	// candidate's config will do.
	if let Some((_, provisional)) = candidates.first()
		&& let Ok(config) = config::load_config(provisional, None)
		&& let Some(last_ran) = versions::db_current_version(&config.database_url()).await
	{
		match matching(&last_ran) {
			Some(found) => return Some(found),
			None => warn!(%last_ran, "database version has no discovered root"),
		}
	}

	if let Some(configured) = versions::env_file_version(Path::new(ENV_FILE)) {
		match matching(&configured) {
			Some(found) => return Some(found),
			None => warn!(%configured, "configured version has no discovered root"),
		}
	}

	None
}

/// Decide whether a Tamanu install is a facility or a central server.
///
/// Signals, most authoritative first:
///
/// 1. **Tamanu's local DB**, when available. The `local_system_facts` table
///    carries `facilityIds` and `syncHost` rows that the application itself
///    only populates on facility servers, so it reflects what the running
///    Tamanu thinks it is.
/// 2. **The install's layout**, when `root` is a release bundle. Central and
///    facility ship as separate bundles: the `pm2.config.cjs` at a bundle's
///    root runs from its own server's package, and only that server is under
///    `packages/`. This is the one positive signal for central, and it holds
///    before the bundle has been configured. A root carrying both servers and
///    no bundle pm2 config (a source checkout) or neither (a container host)
///    says nothing.
/// 3. **The loaded config** (`TamanuConfig::is_facility`): `serverFacilityIds`
///    (plural, new), `serverFacilityId` (singular, legacy, still in real-world
///    facility use), or `sync.host` (only set on facilities).
///
/// With none of these, the install is taken to be central.
#[instrument(level = "debug", skip(config, db_client))]
pub async fn detect_kind(
	config: &config::TamanuConfig,
	db_client: Option<&tokio_postgres::Client>,
	root: Option<&Path>,
) -> ApiServerKind {
	if let Some(client) = db_client
		&& let Some(kind) = detect_kind_from_db(client).await
	{
		return kind;
	}

	if let Some(kind) = root.and_then(detect_kind_from_layout) {
		return kind;
	}

	if config.is_facility() {
		return ApiServerKind::Facility;
	}

	debug!("no facility signal from DB, layout, or config; assuming central");
	ApiServerKind::Central
}

/// The server a release bundle ships: the package its pm2 config runs from, or
/// else the only server under `packages/`.
fn detect_kind_from_layout(root: &Path) -> Option<ApiServerKind> {
	if let Some(kind) = ["pm2.config.cjs", "pm2.config.js"]
		.iter()
		.find_map(|name| std::fs::read_to_string(root.join(name)).ok())
		.and_then(|config| kind_from_pm2_config(&config))
	{
		return Some(kind);
	}

	let has = |kind: ApiServerKind| root.join("packages").join(kind.package_name()).is_dir();
	match (has(ApiServerKind::Central), has(ApiServerKind::Facility)) {
		(true, false) => Some(ApiServerKind::Central),
		(false, true) => Some(ApiServerKind::Facility),
		_ => None,
	}
}

/// The server a bundle's pm2 config runs from, by its `cwd`. Release packaging
/// sets it to `packages/<kind>-server`; the source tree's copy leaves it `.`.
fn kind_from_pm2_config(config: &str) -> Option<ApiServerKind> {
	static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
		regex::Regex::new(r#"const\s+cwd\s*=\s*['"`]packages/([a-z]+-server)['"`]"#).unwrap()
	});
	RE.captures(config)
		.and_then(|captures| ApiServerKind::from_str_ci(&captures[1]))
}

/// Look at `local_system_facts` for facility-only keys.
///
/// `facilityIds` and `syncHost` are written by Tamanu's facility codepaths;
/// their presence is a positive "this is a facility" signal. Absence isn't
/// conclusive (the rows might just not have landed yet on a brand-new install),
/// so we return `None` rather than `Some(Central)` when no facility key is
/// found — leaving the caller to fall back to config-based detection.
async fn detect_kind_from_db(client: &tokio_postgres::Client) -> Option<ApiServerKind> {
	match client
		.query_opt(
			"SELECT 1 FROM local_system_facts WHERE key IN ('facilityIds', 'syncHost') LIMIT 1",
			&[],
		)
		.await
	{
		Ok(Some(_)) => Some(ApiServerKind::Facility),
		Ok(None) => None,
		Err(err) => {
			debug!(%err, "could not query local_system_facts for kind detection");
			None
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn newest_configured_skips_unconfigured_newer_release() {
		let dir = tempfile::tempdir().unwrap();
		let old = dir.path().join("release-v2.64.6");
		let new = dir.path().join("release-v2.64.7");
		for root in [&old, &new] {
			let config = root.join("packages/facility-server/config");
			std::fs::create_dir_all(&config).unwrap();
			std::fs::write(config.join("default.json5"), "{}").unwrap();
		}
		std::fs::write(
			old.join("packages/facility-server/config/local.json5"),
			"{}",
		)
		.unwrap();

		let v = |s: &str| Version::parse(s).unwrap();
		let candidates = vec![(v("2.64.7"), new.clone()), (v("2.64.6"), old.clone())];

		assert_eq!(
			newest_configured(candidates.clone(), has_local_config),
			Some((v("2.64.6"), old)),
			"an unpacked but unconfigured release is passed over"
		);

		std::fs::write(
			new.join("packages/facility-server/config/local.json5"),
			"{}",
		)
		.unwrap();
		assert_eq!(
			newest_configured(candidates, has_local_config),
			Some((v("2.64.7"), new)),
			"once configured, the newer release is taken"
		);
	}

	#[tokio::test]
	async fn a_root_without_tamanu_is_refused() {
		let dir = tempfile::tempdir().unwrap();
		assert!(matches!(
			try_find_tamanu(Some(dir.path())).await,
			Err(Error::NotInRoot { root }) if root == dir.path()
		));
	}

	#[test]
	fn newest_configured_falls_back_to_newest() {
		let v = |s: &str| Version::parse(s).unwrap();
		let candidates = vec![
			(v("2.64.7"), PathBuf::from("/Tamanu/release-v2.64.7")),
			(v("2.64.6"), PathBuf::from("/Tamanu/release-v2.64.6")),
		];
		assert_eq!(
			newest_configured(candidates, |_| false),
			Some((v("2.64.7"), PathBuf::from("/Tamanu/release-v2.64.7")))
		);
	}

	#[test]
	#[cfg(target_os = "linux")]
	fn gate_drops_config_dirs_without_env_file() {
		let v = |s: &str| Version::parse(s).unwrap();
		let mut candidates = vec![
			(v("2.55.4"), PathBuf::from("/etc/tamanu/v2.55.4")),
			(v("2.48.5"), PathBuf::from("/etc/tamanu/v2.48.5")),
			(v("2.40.0"), PathBuf::from("/home/dev/tamanu")),
		];

		let mut kept = candidates.clone();
		gate_config_dirs(&mut kept, true);
		assert_eq!(kept.len(), 3, "env file present keeps config dirs");

		gate_config_dirs(&mut candidates, false);
		assert_eq!(
			candidates,
			vec![(v("2.40.0"), PathBuf::from("/home/dev/tamanu"))],
			"no env file drops config dirs but keeps intrinsically-versioned roots"
		);
	}

	fn cfg_from(json: serde_json::Value) -> config::TamanuConfig {
		serde_json::from_value(json).expect("test config should parse")
	}

	#[tokio::test]
	async fn layout_decides_kind_for_a_single_server_bundle() {
		let dir = tempfile::tempdir().unwrap();
		let db = serde_json::json!({ "name": "x", "username": "u", "password": "p" });
		let unconfigured = cfg_from(serde_json::json!({ "db": db }));
		let facility_cfg = cfg_from(serde_json::json!({ "db": db, "serverFacilityIds": ["f1"] }));

		let facility = dir.path().join("facility");
		std::fs::create_dir_all(facility.join("packages/facility-server")).unwrap();
		assert_eq!(
			detect_kind(&unconfigured, None, Some(&facility)).await,
			ApiServerKind::Facility,
			"a facility bundle is a facility before it is configured"
		);

		let central = dir.path().join("central");
		std::fs::create_dir_all(central.join("packages/central-server")).unwrap();
		assert_eq!(
			detect_kind(&unconfigured, None, Some(&central)).await,
			ApiServerKind::Central,
		);

		let both = dir.path().join("both");
		std::fs::create_dir_all(both.join("packages/central-server")).unwrap();
		std::fs::create_dir_all(both.join("packages/facility-server")).unwrap();
		assert_eq!(
			detect_kind(&facility_cfg, None, Some(&both)).await,
			ApiServerKind::Facility,
			"a root with both servers defers to the config"
		);

		std::fs::write(
			both.join("pm2.config.cjs"),
			"const cwd = 'packages/central-server';\nprocess.env.NODE_CONFIG_DIR = cwd + '/config/';\n",
		)
		.unwrap();
		assert_eq!(
			detect_kind(&facility_cfg, None, Some(&both)).await,
			ApiServerKind::Central,
			"the bundle's pm2 config names its server"
		);
	}

	#[test]
	fn pm2_config_cwd() {
		assert_eq!(
			kind_from_pm2_config("const cwd = 'packages/facility-server';"),
			Some(ApiServerKind::Facility)
		);
		assert_eq!(
			kind_from_pm2_config(r#"const cwd = "packages/central-server";"#),
			Some(ApiServerKind::Central)
		);
		assert_eq!(
			kind_from_pm2_config("const cwd = '.'; // IMPORTANT: Leave this as-is"),
			None
		);
	}

	#[tokio::test]
	async fn no_db_no_signal_defaults_to_central() {
		// Config without any facility marker and no DB → central. That's
		// the "fresh empty config" path; we used to return Facility from
		// `find_package` here, which is wrong on container deployments.
		let cfg = cfg_from(serde_json::json!({
			"db": { "name": "x", "username": "u", "password": "p" },
		}));
		assert_eq!(detect_kind(&cfg, None, None).await, ApiServerKind::Central);
	}

	#[tokio::test]
	async fn config_facility_signal_without_db() {
		let cfg = cfg_from(serde_json::json!({
			"db": { "name": "x", "username": "u", "password": "p" },
			"serverFacilityIds": ["f1"],
		}));
		assert_eq!(detect_kind(&cfg, None, None).await, ApiServerKind::Facility);
	}

	#[tokio::test]
	async fn legacy_singular_field_detected_without_db() {
		// The real-world case the user flagged: a facility using the
		// pre-multi-facility singular `serverFacilityId` field was being
		// reported as central. After this change, no DB call needed.
		let cfg = cfg_from(serde_json::json!({
			"db": { "name": "x", "username": "u", "password": "p" },
			"serverFacilityId": "f1",
		}));
		assert_eq!(detect_kind(&cfg, None, None).await, ApiServerKind::Facility);
	}

	#[tokio::test]
	async fn sync_host_detected_without_db() {
		let cfg = cfg_from(serde_json::json!({
			"db": { "name": "x", "username": "u", "password": "p" },
			"sync": { "host": "https://central.example.org" },
		}));
		assert_eq!(detect_kind(&cfg, None, None).await, ApiServerKind::Facility);
	}
}
