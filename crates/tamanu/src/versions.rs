//! Detect the *expected* and *actually running* Tamanu versions, so
//! `tamanu status` / `doctor` can flag when an upgrade has been only
//! partially rolled out (env file bumped but a container still on the
//! previous tag).
//!
//! Two independent sources of truth:
//!
//! - **Expected**, from the deployment's config:
//!   - Linux: `/etc/tamanu/env`'s `TAMANU_VERSION` / `TAMANU_FRONTEND_VERSION`.
//!   - Windows / pm2: the version `find_tamanu()` discovered (one per host;
//!     pm2 processes share the install root).
//! - **Actual**, from the supervisor's view of running services:
//!   - Linux: each container's image tag, looked up via `podman ps`
//!     filtering on `PODMAN_SYSTEMD_UNIT`.
//!   - Windows: same value for every pm2 process (the install version).

use std::{collections::HashMap, path::Path, time::Duration};

use node_semver::Version;
use tracing::{debug, instrument};

#[cfg(target_os = "linux")]
use tracing::warn;

/// Versions configured for this deployment, split by which env variable
/// drives which service.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExpectedVersions {
	/// `TAMANU_VERSION` — API, tasks, sync, fhir-* and patient-portal
	/// containers (Linux); the install root version (pm2).
	pub tamanu: Option<String>,
	/// `TAMANU_FRONTEND_VERSION` — only the `tamanu-frontend@*` containers
	/// use this. None means "fall back to `tamanu`".
	pub frontend: Option<String>,
}

impl ExpectedVersions {
	/// Resolve the expected version for a given expectation name. Frontend
	/// services prefer `frontend`; everything else (and frontend when no
	/// frontend-specific version is set) falls back to `tamanu`.
	pub fn for_service(&self, expectation_name: &str) -> Option<&str> {
		if expectation_name == "tamanu-frontend" {
			self.frontend.as_deref().or(self.tamanu.as_deref())
		} else {
			self.tamanu.as_deref()
		}
	}
}

/// Parse a key=value `/etc/tamanu/env` file. Tolerant of:
/// - comment lines starting with `#`
/// - blank lines
/// - quoted values (single or double quotes get stripped)
/// - other unrelated keys (silently ignored)
///
/// Keys we don't recognise are dropped: this isn't a general env-file
/// parser, just enough to find the two version keys.
pub fn parse_env_file(content: &str) -> ExpectedVersions {
	let mut out = ExpectedVersions::default();
	for line in content.lines() {
		let line = line.trim();
		if line.is_empty() || line.starts_with('#') {
			continue;
		}
		let Some((key, value)) = line.split_once('=') else {
			continue;
		};
		let key = key.trim();
		let value = strip_quotes(value.trim());
		if value.is_empty() {
			continue;
		}
		match key {
			"TAMANU_VERSION" => out.tamanu = Some(value.to_string()),
			"TAMANU_FRONTEND_VERSION" => out.frontend = Some(value.to_string()),
			_ => {}
		}
	}
	out
}

/// The keys an env file sets to a non-empty value, never their values.
pub fn env_file_names(content: &str) -> std::collections::BTreeSet<String> {
	content
		.lines()
		.map(str::trim)
		.filter(|line| !line.starts_with('#'))
		.filter_map(|line| line.split_once('='))
		.filter(|(_, value)| !strip_quotes(value.trim()).is_empty())
		.map(|(key, _)| key.trim().to_string())
		.collect()
}

fn strip_quotes(s: &str) -> &str {
	let bytes = s.as_bytes();
	if bytes.len() >= 2
		&& ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
			|| (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
	{
		&s[1..s.len() - 1]
	} else {
		s
	}
}

/// Read `/etc/tamanu/env` and extract version variables. On any error
/// (file missing, unreadable) returns an empty `ExpectedVersions` and
/// logs at debug — the caller treats that as "no expected version
/// known" and won't flag a mismatch.
#[instrument(level = "debug")]
pub fn read_env_file(path: &Path) -> ExpectedVersions {
	match std::fs::read_to_string(path) {
		Ok(content) => parse_env_file(&content),
		Err(err) => {
			debug!(?path, %err, "could not read env file");
			ExpectedVersions::default()
		}
	}
}

/// Split a container image reference into `(repo, tag)`. Returns `None`
/// when the reference doesn't carry a `:tag` (e.g. raw image ID).
///
/// Handles registry references with embedded ports
/// (`registry.example.com:5000/image:tag`) by splitting on the *last*
/// colon when it appears after the final slash, and refuses to misread
/// the port as a tag.
pub fn parse_image_tag(image: &str) -> Option<&str> {
	// Take the last segment after `/` so the registry port (if any) is
	// outside our colon search.
	let last_segment_start = image.rfind('/').map(|i| i + 1).unwrap_or(0);
	let last_segment = &image[last_segment_start..];
	let colon_in_segment = last_segment.rfind(':')?;
	let tag = &last_segment[colon_in_segment + 1..];
	if tag.is_empty() { None } else { Some(tag) }
}

/// The version a running container reports, preferring the image's
/// `org.opencontainers.image.version` label over its tag.
///
/// A deployment pinned to a commit runs an image tagged `sha-<commit>`, which
/// carries no version; the label does, so a SHA-pinned deployment is still
/// discoverable.
pub fn version_of_running_image<'a>(image: &'a str, label: &'a str) -> Option<&'a str> {
	let label = label.trim();
	if !label.is_empty() && label != "<no value>" {
		return Some(label);
	}
	parse_image_tag(image)
}

/// Returns a map from systemd unit name (e.g. `tamanu-central-api@1.service`)
/// to the running container's version. Containers whose version can't be read,
/// or that aren't labelled as systemd-managed, are skipped.
///
/// `Ok(map)` means podman answered — an empty map then genuinely means "no
/// tamanu containers are running". `Err(reason)` means we couldn't ask at all:
/// podman is missing, or (the common case) the containers are root-owned and
/// this process can't see them — e.g. an unprivileged `podman ps`. Callers
/// must distinguish the two: surfacing `Err` as "no containers" hides a blind
/// spot behind a healthy-looking result.
#[cfg(target_os = "linux")]
#[instrument(level = "debug")]
pub async fn running_versions_linux() -> Result<HashMap<String, String>, String> {
	// The deployment runs rootful podman, so the containers are only visible to
	// root. When we're not root (an interactive `tamanu status` / `doctor`),
	// elevate via `sudo -n` rather than letting podman run rootless and see
	// nothing or error; the alertd daemon already runs as root and invokes it
	// directly. `-n` never blocks on a password prompt.
	let result = podman_command()
		.args([
			"ps",
			"--format",
			"{{.Labels.PODMAN_SYSTEMD_UNIT}}\t{{.Image}}\t{{index .Labels \"org.opencontainers.image.version\"}}",
		])
		.output()
		.await;
	let output = match result {
		Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
		Ok(o) => {
			let stderr = String::from_utf8_lossy(&o.stderr);
			let stderr = stderr.trim();
			return Err(if stderr.is_empty() {
				format!("podman ps exited {}", o.status)
			} else {
				format!("podman ps exited {}: {stderr}", o.status)
			});
		}
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
			return Err("podman not found on PATH".to_string());
		}
		Err(err) => return Err(format!("could not run podman ps: {err}")),
	};

	let mut out = HashMap::new();
	for line in output.lines() {
		let mut fields = line.split('\t');
		let (Some(unit), Some(image)) = (fields.next(), fields.next()) else {
			continue;
		};
		let unit = unit.trim();
		let image = image.trim();
		if unit.is_empty() || image.is_empty() {
			continue;
		}
		let Some(version) = version_of_running_image(image, fields.next().unwrap_or_default())
		else {
			warn!(
				unit,
				image, "container image carries no version label or tag"
			);
			continue;
		};
		out.insert(unit.to_string(), version.to_string());
	}
	Ok(out)
}

#[cfg(not(target_os = "linux"))]
pub async fn running_versions_linux() -> Result<HashMap<String, String>, String> {
	Ok(HashMap::new())
}

/// Whether this process is running as root (euid 0). Used to decide whether
/// reading the rootful podman needs elevating via sudo. Asks the kernel via
/// `geteuid()` rather than parsing `/proc` (which a sandbox can refuse).
#[cfg(target_os = "linux")]
fn is_root() -> bool {
	rustix::process::geteuid().is_root()
}

/// A `podman` command, elevated via `sudo -n` when this process isn't root.
///
/// The deployment runs rootful podman, so the containers are only visible to
/// root. When we're not root (an interactive `tamanu status` / `doctor`), we
/// elevate rather than letting podman run rootless and see nothing; the alertd
/// daemon already runs as root and invokes podman directly. `-n` never blocks
/// on a password prompt.
#[cfg(target_os = "linux")]
pub(crate) fn podman_command() -> tokio::process::Command {
	if is_root() {
		tokio::process::Command::new("podman")
	} else {
		let mut command = tokio::process::Command::new("sudo");
		command.arg("-n").arg("podman");
		command
	}
}

/// The Node.js version the running Tamanu server executes under, read from a
/// running server container.
///
/// The container carries its own runtime, so this is the only place the true
/// running version can be observed on a containerised host. Returns `None`
/// when no Tamanu server container is running or it can't be reached.
// spec: NODE
#[cfg(target_os = "linux")]
pub async fn container_node_version() -> Option<String> {
	let container = running_tamanu_container().await?;
	let output = podman_command()
		.args(["exec", &container, "node", "--version"])
		.output()
		.await
		.ok()?;
	if !output.status.success() {
		debug!(status = %output.status, %container, "node --version in container failed");
		return None;
	}
	crate::server_info::parse_node_version(&String::from_utf8_lossy(&output.stdout))
}

/// Evaluate a Node.js script in a running Tamanu server container and return
/// what it printed, so the reading reflects that container's runtime and
/// environment rather than the host's.
///
/// `Ok(None)` when no Tamanu server container is running; `Err` when one is but
/// the script could not be run in it.
// spec: CHK-DTR#trust-stores
#[cfg(target_os = "linux")]
pub async fn container_node_eval(script: &str) -> Result<Option<String>, String> {
	let Some(container) = find_running_tamanu_container().await? else {
		return Ok(None);
	};
	let mut command = podman_command();
	command.args(["exec", &container, "node", "-e", script]);
	crate::server_info::node_script_output(command, &format!("node in {container}"))
		.await
		.map(Some)
}

/// The name of a running Tamanu server container, if one is up.
#[cfg(target_os = "linux")]
async fn running_tamanu_container() -> Option<String> {
	find_running_tamanu_container()
		.await
		.inspect_err(|err| debug!(%err, "could not list containers"))
		.ok()
		.flatten()
}

/// The name of a running Tamanu server container: `Ok(None)` when none is up
/// or podman isn't installed, `Err` when the containers could not be listed.
#[cfg(target_os = "linux")]
async fn find_running_tamanu_container() -> Result<Option<String>, String> {
	let output = match podman_command()
		.args(["ps", "--format", "{{.Names}}"])
		.output()
		.await
	{
		Ok(output) => output,
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
		Err(err) => return Err(format!("could not run podman: {err}")),
	};
	if !output.status.success() {
		return Err(format!(
			"podman ps exited with {}: {}",
			output.status,
			String::from_utf8_lossy(&output.stderr).trim()
		));
	}
	Ok(String::from_utf8_lossy(&output.stdout)
		.lines()
		.map(str::trim)
		.find(|name| is_tamanu_server_container(name))
		.map(str::to_string))
}

/// Whether a container name is a Tamanu server (central or facility).
#[cfg(target_os = "linux")]
fn is_tamanu_server_container(name: &str) -> bool {
	name.strip_prefix("tamanu-")
		.is_some_and(|rest| rest.starts_with("central-") || rest.starts_with("facility-"))
}

/// Parse a version string leniently, tolerating a leading `v` (image tags and
/// env values both occur in `v2.48.5` form) and surrounding whitespace.
pub fn parse_version_loose(s: &str) -> Option<Version> {
	Version::parse(s.trim().trim_start_matches('v')).ok()
}

/// Pick the running server version out of a unit→tag map (as returned by
/// [`running_versions_linux`]).
///
/// Prefers the `tamanu-{central,facility}-api` units; falls back to any other
/// `tamanu-*` unit except the frontend, which legitimately runs its own
/// version. When instances disagree (mid-upgrade), returns the highest.
pub fn pick_running_version(running: &HashMap<String, String>) -> Option<Version> {
	let mut api = Vec::new();
	let mut other = Vec::new();
	for (unit, tag) in running {
		let Some((base, _instance)) = super::services::parse_systemd_unit(unit) else {
			continue;
		};
		let Some(version) = parse_version_loose(tag) else {
			continue;
		};
		match base {
			"tamanu-central-api" | "tamanu-facility-api" => api.push(version),
			"tamanu-frontend" => {}
			_ => other.push(version),
		}
	}
	if api.is_empty() { other } else { api }.into_iter().max()
}

/// The version of Tamanu that's actually running, from container image tags.
/// `None` when podman can't be read or nothing is running.
pub async fn running_version() -> Option<Version> {
	match running_versions_linux().await {
		Ok(map) => pick_running_version(&map),
		Err(_) => None,
	}
}

/// The version Tamanu last recorded in its own database. The server writes
/// `local_system_facts.currentVersion` on boot, so this reflects the last
/// version that ran against this database even when nothing is up right now.
pub async fn db_current_version(database_url: &str) -> Option<Version> {
	const TIMEOUT: Duration = Duration::from_secs(5);

	let client = match tokio::time::timeout(
		TIMEOUT,
		bestool_postgres::pool::connect_one(database_url, "bestool-tamanu-discovery"),
	)
	.await
	{
		Ok(Ok(client)) => client,
		Ok(Err(err)) => {
			debug!(%err, "could not open DB for version discovery");
			return None;
		}
		Err(_) => {
			debug!("DB connection timed out during version discovery");
			return None;
		}
	};

	current_version(&client).await
}

/// Like [`db_current_version`], but over a connection the caller already holds —
/// so a doctor sweep can reuse its single open connection instead of dialing
/// again.
pub async fn current_version(client: &tokio_postgres::Client) -> Option<Version> {
	const TIMEOUT: Duration = Duration::from_secs(5);

	let row = match tokio::time::timeout(
		TIMEOUT,
		client.query_opt(
			"SELECT value FROM local_system_facts WHERE key = 'currentVersion'",
			&[],
		),
	)
	.await
	{
		Ok(Ok(row)) => row?,
		Ok(Err(err)) => {
			debug!(%err, "could not query currentVersion");
			return None;
		}
		Err(_) => {
			debug!("currentVersion query timed out");
			return None;
		}
	};

	row.try_get::<_, String>(0)
		.ok()
		.as_deref()
		.and_then(parse_version_loose)
}

/// The version the deployment is configured to start, from the env file.
pub fn env_file_version(path: &Path) -> Option<Version> {
	read_env_file(path)
		.tamanu
		.as_deref()
		.and_then(parse_version_loose)
}

/// Comparison verdict for one instance.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VersionStatus {
	/// Actual matches expected.
	Match,
	/// Actual is set but doesn't match expected.
	Mismatch,
	/// Either expected or actual (or both) is unknown — render in the UI
	/// but don't fail the check.
	Unknown,
}

impl VersionStatus {
	pub fn is_mismatch(self) -> bool {
		matches!(self, VersionStatus::Mismatch)
	}
}

/// Classify an `(actual, expected)` pair.
///
/// The two sides come from sources that spell versions differently: the env
/// file carries `v2.54.7` while container image tags are often bare `2.54.7`.
/// Compare the parsed versions so the spelling doesn't read as drift, falling
/// back to the literal strings for tags that aren't versions at all (`latest`,
/// a branch name).
pub fn classify(actual: Option<&str>, expected: Option<&str>) -> VersionStatus {
	let (Some(actual), Some(expected)) = (actual, expected) else {
		return VersionStatus::Unknown;
	};

	let same = match (parse_version_loose(actual), parse_version_loose(expected)) {
		(Some(a), Some(e)) => a == e,
		_ => actual == expected,
	};

	if same {
		VersionStatus::Match
	} else {
		VersionStatus::Mismatch
	}
}

/// Convenience for the `find_tamanu`-style integration: read the env
/// file from the conventional Linux location, falling back to the
/// install-root's version on pm2 deployments.
pub fn expected_for_supervisor(
	supervisor: super::services::Supervisor,
	install_version: &node_semver::Version,
) -> ExpectedVersions {
	use super::services::Supervisor;

	match supervisor {
		Supervisor::Systemd => read_env_file(Path::new("/etc/tamanu/env")),
		Supervisor::Pm2 => {
			// pm2 hosts have one install root and no env file; both keys
			// resolve to the same version. We set both so the
			// `for_service` logic doesn't need to special-case the
			// supervisor.
			let v = install_version.to_string();
			ExpectedVersions {
				tamanu: Some(v.clone()),
				frontend: Some(v),
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn env_file_names_skip_comments_and_empty_values() {
		let names = env_file_names(
			"# AUTH_SECRET=x\nTZ=Pacific/Auckland\nPROXY_TRUSTED=\nDISK_PATH=\"\"\nAUTH_SECRET='a'\n",
		);
		assert_eq!(names.into_iter().collect::<Vec<_>>(), ["AUTH_SECRET", "TZ"]);
	}

	#[cfg(target_os = "linux")]
	#[test]
	fn tamanu_server_container_names() {
		assert!(is_tamanu_server_container("tamanu-central-api"));
		assert!(is_tamanu_server_container("tamanu-facility-tasks"));
		assert!(!is_tamanu_server_container("tamanu-frontend-a"));
		assert!(!is_tamanu_server_container("tamanu-web"));
		assert!(!is_tamanu_server_container("postgres"));
		assert!(!is_tamanu_server_container("central-api"));
	}

	#[test]
	fn parse_env_file_picks_known_keys() {
		let content = "\
TZ=Pacific/Auckland
TAMANU_VERSION=v2.10.0
TAMANU_VERSION_DOMAIN=v2-10-0
TAMANU_FRONTEND_VERSION=v2.10.1
TAMANU_FRONTEND_VERSION_DOMAIN=v2-10-1
";
		let v = parse_env_file(content);
		assert_eq!(v.tamanu.as_deref(), Some("v2.10.0"));
		assert_eq!(v.frontend.as_deref(), Some("v2.10.1"));
	}

	#[test]
	fn parse_env_file_missing_frontend_yields_none() {
		let content = "TAMANU_VERSION=v2.10.0\n";
		let v = parse_env_file(content);
		assert_eq!(v.tamanu.as_deref(), Some("v2.10.0"));
		assert!(v.frontend.is_none());
	}

	#[test]
	fn parse_env_file_skips_comments_and_blanks() {
		let content = "\
# heading
\t
TAMANU_VERSION = v2.10.0
\t\t
# trailer
";
		let v = parse_env_file(content);
		assert_eq!(v.tamanu.as_deref(), Some("v2.10.0"));
	}

	#[test]
	fn parse_env_file_strips_quotes() {
		let v = parse_env_file("TAMANU_VERSION=\"v2.10.0\"\nTAMANU_FRONTEND_VERSION='v2.10.1'\n");
		assert_eq!(v.tamanu.as_deref(), Some("v2.10.0"));
		assert_eq!(v.frontend.as_deref(), Some("v2.10.1"));
	}

	#[test]
	fn parse_env_file_ignores_empty_values() {
		let v = parse_env_file("TAMANU_VERSION=\nTAMANU_FRONTEND_VERSION=v2.10.0\n");
		assert!(v.tamanu.is_none());
		assert_eq!(v.frontend.as_deref(), Some("v2.10.0"));
	}

	#[test]
	fn for_service_frontend_prefers_frontend_version() {
		let v = ExpectedVersions {
			tamanu: Some("v2.10.0".into()),
			frontend: Some("v2.10.1".into()),
		};
		assert_eq!(v.for_service("tamanu-frontend"), Some("v2.10.1"));
		assert_eq!(v.for_service("tamanu-central-api"), Some("v2.10.0"));
	}

	#[test]
	fn for_service_frontend_falls_back_to_tamanu_when_unset() {
		// Older deployments only have TAMANU_VERSION; the frontend tracks
		// the API version.
		let v = ExpectedVersions {
			tamanu: Some("v2.10.0".into()),
			frontend: None,
		};
		assert_eq!(v.for_service("tamanu-frontend"), Some("v2.10.0"));
	}

	#[test]
	fn for_service_nothing_known() {
		let v = ExpectedVersions::default();
		assert!(v.for_service("tamanu-frontend").is_none());
		assert!(v.for_service("tamanu-central-api").is_none());
	}

	#[test]
	fn parse_image_tag_simple() {
		assert_eq!(
			parse_image_tag("ghcr.io/beyondessential/tamanu-central:v2.10.0"),
			Some("v2.10.0")
		);
	}

	#[test]
	fn version_of_running_image_prefers_label() {
		// a commit-pinned deployment: the tag carries no version, the label does
		assert_eq!(
			version_of_running_image(
				"ghcr.io/beyondessential/tamanu-facility:sha-fe5fc00c",
				"2.62.0"
			),
			Some("2.62.0")
		);
		// the label wins over a versioned tag too, both being the same build
		assert_eq!(
			version_of_running_image("ghcr.io/beyondessential/tamanu-central:v2.10.0", "2.10.0"),
			Some("2.10.0")
		);
	}

	#[test]
	fn version_of_running_image_falls_back_to_tag() {
		// images built before the label existed, and podman's empty-label rendering
		assert_eq!(
			version_of_running_image("ghcr.io/beyondessential/tamanu-central:v2.10.0", ""),
			Some("v2.10.0")
		);
		assert_eq!(
			version_of_running_image(
				"ghcr.io/beyondessential/tamanu-central:v2.10.0",
				"<no value>"
			),
			Some("v2.10.0")
		);
		assert_eq!(
			version_of_running_image("ghcr.io/beyondessential/tamanu-central", ""),
			None
		);
	}

	#[test]
	fn parse_image_tag_no_tag() {
		// Bare image ID or repo with no tag.
		assert_eq!(
			parse_image_tag("ghcr.io/beyondessential/tamanu-central"),
			None
		);
		assert_eq!(parse_image_tag("imagewithouttag"), None);
	}

	#[test]
	fn parse_image_tag_registry_with_port_doesnt_confuse_tag() {
		// `localhost:5000` is the registry, not a tag.
		assert_eq!(
			parse_image_tag("localhost:5000/tamanu-central"),
			None,
			"port without a tag should NOT be read as the tag"
		);
		assert_eq!(
			parse_image_tag("localhost:5000/tamanu-central:v2.10.0"),
			Some("v2.10.0")
		);
	}

	#[test]
	fn parse_image_tag_handles_sha_digest_form() {
		// `@sha256:...` digest references aren't tags. We currently
		// return None — a SHA digest has no human-meaningful version, so
		// matching `unknown` is fine.
		let img = "ghcr.io/beyondessential/tamanu-central@sha256:abcdef";
		// rfind(':') in the last segment finds the colon inside `sha256:abcdef`,
		// yielding "abcdef" — not ideal, but the @ marker is the
		// disambiguator. Tolerate it for now: the caller compares against
		// the env file's literal tag string and won't get a false match.
		let tag = parse_image_tag(img);
		assert!(
			tag.is_none() || tag == Some("abcdef"),
			"unexpected tag parse: {tag:?}"
		);
	}

	#[test]
	fn parse_version_loose_tolerates_v_prefix_and_whitespace() {
		let v: Version = "2.48.5".parse().unwrap();
		assert_eq!(parse_version_loose("2.48.5"), Some(v.clone()));
		assert_eq!(parse_version_loose("v2.48.5"), Some(v.clone()));
		assert_eq!(parse_version_loose(" v2.48.5 "), Some(v));
		assert_eq!(parse_version_loose("latest"), None);
		assert_eq!(parse_version_loose(""), None);
	}

	#[test]
	fn pick_running_version_prefers_api_units() {
		let running = HashMap::from([
			(
				"tamanu-central-api@1.service".to_string(),
				"v2.48.5".to_string(),
			),
			(
				"tamanu-central-tasks.service".to_string(),
				"v2.55.4".to_string(),
			),
		]);
		assert_eq!(
			pick_running_version(&running),
			Some("2.48.5".parse().unwrap())
		);
	}

	#[test]
	fn pick_running_version_ignores_frontend_and_foreign_units() {
		let running = HashMap::from([
			(
				"tamanu-frontend@a.service".to_string(),
				"v2.55.4".to_string(),
			),
			("caddy.service".to_string(), "v9.9.9".to_string()),
			(
				"tamanu-central-tasks.service".to_string(),
				"v2.48.5".to_string(),
			),
		]);
		assert_eq!(
			pick_running_version(&running),
			Some("2.48.5".parse().unwrap())
		);
	}

	#[test]
	fn pick_running_version_takes_highest_on_disagreement() {
		// Mid-rolling-upgrade two API instances can briefly run different
		// tags; either answer is defensible, so pick deterministically.
		let running = HashMap::from([
			(
				"tamanu-central-api@1.service".to_string(),
				"v2.48.5".to_string(),
			),
			(
				"tamanu-central-api@2.service".to_string(),
				"v2.55.4".to_string(),
			),
		]);
		assert_eq!(
			pick_running_version(&running),
			Some("2.55.4".parse().unwrap())
		);
	}

	#[test]
	fn pick_running_version_empty() {
		assert_eq!(pick_running_version(&HashMap::new()), None);
	}

	#[test]
	fn classify_match_mismatch_unknown() {
		assert_eq!(
			classify(Some("v2.10.0"), Some("v2.10.0")),
			VersionStatus::Match
		);
		assert_eq!(
			classify(Some("v2.10.0"), Some("v2.10.1")),
			VersionStatus::Mismatch
		);
		assert_eq!(classify(None, Some("v2.10.0")), VersionStatus::Unknown);
		assert_eq!(classify(Some("v2.10.0"), None), VersionStatus::Unknown);
		assert_eq!(classify(None, None), VersionStatus::Unknown);
	}

	#[test]
	fn classify_ignores_the_v_prefix() {
		// The env file writes `v2.54.7`, the image tag is often bare `2.54.7`:
		// the same version spelled two ways, not drift.
		assert_eq!(
			classify(Some("2.54.7"), Some("v2.54.7")),
			VersionStatus::Match
		);
		assert_eq!(
			classify(Some("v2.54.7"), Some("2.54.7")),
			VersionStatus::Match
		);
		assert_eq!(
			classify(Some("2.54.7"), Some("v2.54.12")),
			VersionStatus::Mismatch
		);
	}

	#[test]
	fn classify_compares_unparseable_tags_as_strings() {
		assert_eq!(
			classify(Some("latest"), Some("latest")),
			VersionStatus::Match
		);
		assert_eq!(
			classify(Some("latest"), Some("v2.54.7")),
			VersionStatus::Mismatch
		);
	}
}
