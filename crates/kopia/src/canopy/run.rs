//! One backup run: connect, snapshot, report.

use std::{collections::BTreeMap, path::Path, sync::Arc};

use bes_errors::Result;
use bestool_canopy::{
	CanopyClient, CanopyTransport,
	schema::{BackupPurpose, BackupTarget, ReportArgs, RunOutcome},
};
use jiff::Timestamp;
#[cfg(target_os = "linux")]
use snafu::whatever;
use snafu::{OptionExt as _, ResultExt as _};
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::{
	exec::{ProgressLines, SnapshotResult, parse_snapshot_output, run_kopia, run_kopia_streaming},
	progress::{ProgressCell, ProgressReporter},
	provider::CanopyCredentialProvider,
	retry::RotationRetry,
	transient_config_dir, trim_error,
};
use crate::{
	CacheLimits, CacheProfile, RunAs, S3Connection, S3KopiaEnv, args_policy_set_ignores,
	args_repository_connect_s3, args_snapshot_create, build_kopia_command_with_s3,
	cache_budget_override, cache_root, find_kopia_binary, mark_cache_used,
	proxy::{self, RunningProxy, S3ProxyConfig},
	sweep_caches,
};

/// Who is taking a backup, and which run it is.
#[derive(Debug, Clone, Copy)]
pub struct RunIdentity<'a> {
	/// The Canopy backup type being run.
	pub backup_type: &'a str,
	/// The server identifier, which is the host kopia files snapshots under.
	pub server_id: &'a str,
	/// The device identifier, tagged onto the snapshot when the caller has one.
	///
	/// Canopy authenticates by the device certificate and the report doesn't
	/// carry it, so a caller without one just omits the tag.
	pub device_id: Option<&'a str>,
	/// Identifies this run to Canopy, on every credential issuance, progress
	/// sample and the final report.
	pub run_id: Uuid,
	/// How long to keep retrying while Canopy rotates the repository passphrase.
	pub rotation_retry: RotationRetry,
}

/// What to snapshot, and how.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
	/// The directory (or file) to snapshot.
	pub path: &'a Path,
	/// Tags to put on the snapshot, beyond the `canopy-*` ones, which always win.
	pub tags: &'a BTreeMap<String, String>,
	/// Ignore rules to set on `path` before snapshotting.
	pub ignore: &'a [String],
	/// The account kopia runs as. [`RunAs::KopiaUser`] drops to the `kopia`
	/// account where one exists, which suits a source that account can read;
	/// [`RunAs::CurrentUser`] keeps the calling process's own account, for a
	/// source only that account can read.
	pub run_as: RunAs,
}

/// What starting a run came to.
#[expect(
	clippy::large_enum_variant,
	reason = "one of these exists per run; boxing the run would only burden the caller"
)]
pub enum Start<T: CanopyTransport + 'static> {
	/// The run is under way.
	Started(BackupRun<T>),
	/// Canopy has no backup for this device to take yet.
	Dormant(Dormant),
}

/// Why Canopy declined to hand out a backup target, from its problem details.
///
/// A 412 means the device belongs to no live machine; a 409 means the machine
/// belongs to no group, or the group's backup configuration is missing or not
/// ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dormant {
	/// The HTTP status Canopy answered with.
	pub status: u16,
	/// The problem's short title, where the response carried one.
	pub title: Option<String>,
	/// The problem's detail for this occurrence, where the response carried one.
	pub detail: Option<String>,
}

impl Dormant {
	/// Read a `/backup-target` error as a dormant outcome, or `None` for any
	/// error that isn't one.
	fn from_error(err: &bestool_canopy::Error) -> Option<Self> {
		let http = err.http()?;
		if !matches!(
			http.status,
			bestool_canopy::http::StatusCode::PRECONDITION_FAILED
				| bestool_canopy::http::StatusCode::CONFLICT
		) {
			return None;
		}
		let document: serde_json::Value = serde_json::from_slice(&http.body).unwrap_or_default();
		let text = |key: &str| {
			document
				.get(key)
				.and_then(|v| v.as_str())
				.map(str::trim)
				.filter(|s| !s.is_empty())
				.map(str::to_owned)
		};
		Some(Self {
			status: http.status.as_u16(),
			title: text("title"),
			detail: text("detail"),
		})
	}
}

impl std::fmt::Display for Dormant {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "canopy answered {}", self.status)?;
		if let Some(title) = &self.title {
			write!(f, ": {title}")?;
		}
		if let Some(detail) = &self.detail {
			write!(f, " ({detail})")?;
		}
		Ok(())
	}
}

/// A backup run in flight, over the caller's own Canopy transport `T`: the repository's proxy serving, and progress being
/// sampled to Canopy.
///
/// Start one with [`BackupRun::start`], [`snapshot`](Self::snapshot) a prepared
/// source, then [`finish`](Self::finish) with the outcome so Canopy hears of it.
/// Dropping a run without finishing it stops the sampling and the proxy but
/// reports nothing.
pub struct BackupRun<T: CanopyTransport + 'static> {
	client: Arc<CanopyClient<T>>,
	identity: OwnedIdentity,
	target: BackupTarget,
	proxy: RunningProxy,
	reporter: ProgressReporter,
	cell: Arc<ProgressCell>,
}

struct OwnedIdentity {
	backup_type: String,
	server_id: String,
	device_id: Option<String>,
	run_id: Uuid,
}

impl<T: CanopyTransport + 'static> BackupRun<T> {
	/// Fetch the backup target from Canopy and get ready to snapshot into it.
	///
	/// Returns [`Start::Dormant`] when Canopy says the device isn't authorised for
	/// backups yet: there is nothing to do, and nothing to report. It carries
	/// Canopy's reason, so the caller can show an operator why.
	///
	/// The returned run is already sampling progress, so do this before preparing
	/// the source and a slow preparation shows up in Canopy as a run in flight.
	pub async fn start(
		client: Arc<CanopyClient<T>>,
		identity: RunIdentity<'_>,
	) -> Result<Start<T>> {
		let target = match identity
			.rotation_retry
			.run("backup target", || client.backup_target())
			.await
		{
			Ok(target) => target,
			Err(err) => {
				return match Dormant::from_error(&err) {
					Some(dormant) => Ok(Start::Dormant(dormant)),
					None => Err(err).whatever_context("fetching the backup target from canopy"),
				};
			}
		};

		// The proxy serves for the whole run. The run id is carried on every
		// credential issuance so Canopy can correlate the whole session.
		let proxy = spawn_proxy(
			client.clone(),
			identity.backup_type.to_owned(),
			BackupPurpose::Backup,
			&target.region,
			identity.run_id,
			identity.rotation_retry,
		)
		.await?;

		// Sample this run's progress to Canopy while it's in flight: the kopia engine
		// counters (via the cell the snapshot keeps current) and the proxy's S3
		// tallies. Best-effort — the reporter never fails the run.
		let cell = Arc::new(ProgressCell::default());
		let reporter = ProgressReporter::spawn(
			client.clone(),
			identity.run_id,
			identity.backup_type.to_owned(),
			BackupPurpose::Backup,
			proxy.traffic_handle(),
			Some(cell.clone()),
		);

		Ok(Start::Started(Self {
			client,
			identity: OwnedIdentity {
				backup_type: identity.backup_type.to_owned(),
				server_id: identity.server_id.to_owned(),
				device_id: identity.device_id.map(str::to_owned),
				run_id: identity.run_id,
			},
			target,
			proxy,
			reporter,
			cell,
		}))
	}

	/// Record the instant the source was frozen, where the caller's method has
	/// one. Reported with progress and in the final report, on either outcome.
	/// Write-once: the first value stands, matching Canopy's own rule.
	pub fn set_taken_at(&self, at: Timestamp) {
		self.cell.set_taken_at(at);
	}

	/// Connect kopia to the repository and snapshot `source`.
	///
	/// `lines` receives kopia's own progress lines as the upload proceeds.
	pub async fn snapshot(
		&self,
		source: Source<'_>,
		lines: Option<ProgressLines>,
	) -> Result<SnapshotResult> {
		let kopia = find_kopia_binary(None).whatever_context("could not find the kopia binary")?;

		// A transient kopia config so the bucket/password never persist on the device.
		let config_dir = transient_config_dir()?;
		let config_path = config_dir.path().join("repository.config");

		// When kopia runs as the kopia user (not us), it writes and reads this config
		// itself, so hand the dir to that user. Root-owned 0700 tempdir would deny it.
		#[cfg(target_os = "linux")]
		if source.run_as == RunAs::KopiaUser
			&& let Some(user) = crate::kopia_run_as_user()
		{
			let status = tokio::process::Command::new("chown")
				.arg("-R")
				.arg(format!("{user}:{user}"))
				.arg(config_dir.path())
				.status()
				.await
				.whatever_context("handing the transient kopia config dir to the kopia user")?;
			if !status.success() {
				whatever!("chown of transient kopia config dir to {user} failed ({status})");
			}
		}
		let s3env = S3KopiaEnv {
			password: &self.target.repo_password.0,
			config_path: &config_path,
		};

		connect_repo(
			&kopia,
			&s3env,
			&self.target,
			&self.proxy.endpoint(),
			&self.identity.server_id,
			source.run_as,
			CacheProfile::Push,
		)
		.await?;

		if !source.ignore.is_empty() {
			let mut policy = build_kopia_command_with_s3(&kopia, &s3env, source.run_as)
				.whatever_context("building the kopia command")?;
			args_policy_set_ignores(&mut policy, source.path, source.ignore);
			run_kopia(policy, "policy set").await?;
		}

		let tags = assemble_tags(
			source.tags,
			self.identity.device_id.as_deref(),
			&self.identity.run_id.to_string(),
			&self.identity.backup_type,
		);
		let mut create = build_kopia_command_with_s3(&kopia, &s3env, source.run_as)
			.whatever_context("building the kopia command")?;
		// Force kopia's progress output (it stays silent on a non-TTY otherwise) and
		// stream it: the parsed counters feed the Canopy progress reporter, and the
		// raw lines the caller's display, on every run.
		create.arg("--progress");
		args_snapshot_create(&mut create, source.path, &tags, &self.identity.backup_type);
		let stdout = run_kopia_streaming(create, "snapshot create", lines, &self.cell).await?;
		Ok(parse_snapshot_output(&stdout))
	}

	/// Stop sampling and report the run's outcome to Canopy, with the S3 traffic
	/// the run accounts for.
	///
	/// A failed send loses the report; a caller that must keep it for a later
	/// retry uses [`into_report`](Self::into_report) and sends it itself.
	pub async fn finish<E: std::error::Error + 'static>(
		self,
		outcome: Result<&SnapshotResult, &E>,
	) -> Result<()> {
		let client = self.client.clone();
		let report = self.into_report(outcome).await;
		client
			.backup_report(&report)
			.await
			.whatever_context("reporting backup outcome to canopy")?;
		Ok(())
	}

	/// Stop sampling and build the run's final report without sending it, so the
	/// caller can keep it and send it to `/backup-report` when Canopy can be
	/// contacted, under the run's original identifier.
	///
	/// `outcome` is the whole run's, not only the snapshot's: pass the first error
	/// the caller met, preparation and cleanup included, so Canopy records why a
	/// run failed whichever step it failed in.
	pub async fn into_report<E: std::error::Error + 'static>(
		self,
		outcome: Result<&SnapshotResult, &E>,
	) -> ReportArgs {
		// Stop sampling before the final report, so nothing posts after teardown.
		self.reporter.stop().await;

		// The proxy saw every S3 request this run made (success or failure), so its
		// tallies are a rough measure of the network/S3 traffic this run accounts for.
		let traffic = self.proxy.traffic();
		info!(
			backup_type = %self.identity.backup_type,
			run_id = %self.identity.run_id,
			sent_raw = traffic.sent_raw,
			sent_payload = traffic.sent_payload,
			received_raw = traffic.received_raw,
			received_payload = traffic.received_payload,
			"s3 traffic for this run"
		);

		// The traffic counts go on both outcomes: bytes flow whether or not it succeeds.
		let to_i64 = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
		let s3_sent_raw_bytes = Some(to_i64(traffic.sent_raw));
		let s3_sent_payload_bytes = Some(to_i64(traffic.sent_payload));
		let s3_received_raw_bytes = Some(to_i64(traffic.received_raw));
		let s3_received_payload_bytes = Some(to_i64(traffic.received_payload));
		// The freeze instant, recorded by the method during prepare. Reported on both
		// outcomes (prepare may succeed and the snapshot then fail); Canopy records it
		// write-once, so a value already sent on a progress sample still stands.
		let snapshot_taken_at = self.cell.taken_at();
		match outcome {
			Ok(snapshot) => ReportArgs::builder()
				.run_id(self.identity.run_id)
				.type_(self.identity.backup_type.clone())
				.purpose(BackupPurpose::Backup)
				.outcome(RunOutcome::Success)
				.maybe_bytes_uploaded(snapshot.bytes_uploaded)
				.maybe_snapshot_id(snapshot.id.clone())
				.maybe_snapshot_taken_at(snapshot_taken_at)
				.maybe_s3_sent_raw_bytes(s3_sent_raw_bytes)
				.maybe_s3_sent_payload_bytes(s3_sent_payload_bytes)
				.maybe_s3_received_raw_bytes(s3_received_raw_bytes)
				.maybe_s3_received_payload_bytes(s3_received_payload_bytes)
				.build(),
			Err(err) => ReportArgs::builder()
				.run_id(self.identity.run_id)
				.type_(self.identity.backup_type.clone())
				.purpose(BackupPurpose::Backup)
				.outcome(RunOutcome::Failure)
				.error(trim_error(err))
				.maybe_snapshot_taken_at(snapshot_taken_at)
				.maybe_s3_sent_raw_bytes(s3_sent_raw_bytes)
				.maybe_s3_sent_payload_bytes(s3_sent_payload_bytes)
				.maybe_s3_received_raw_bytes(s3_received_raw_bytes)
				.maybe_s3_received_payload_bytes(s3_received_payload_bytes)
				.build(),
		}
	}
}

/// Merge the caller's tags with the canopy-* tags.
///
/// The canopy-* tags take precedence so a caller can't accidentally override them.
fn assemble_tags(
	tags: &BTreeMap<String, String>,
	device_id: Option<&str>,
	run_id: &str,
	backup_type: &str,
) -> BTreeMap<String, String> {
	let mut tags = tags.clone();
	if let Some(device_id) = device_id {
		tags.insert("canopy-device".to_owned(), device_id.to_owned());
	}
	tags.insert("canopy-run".to_owned(), run_id.to_owned());
	tags.insert("canopy-type".to_owned(), backup_type.to_owned());
	tags
}

/// Spawn the loopback re-signing proxy for `(backup_type, purpose)`, drawing
/// live credentials from Canopy. The returned proxy serves until dropped.
pub async fn spawn_proxy<T: CanopyTransport + 'static>(
	client: Arc<CanopyClient<T>>,
	backup_type: String,
	purpose: BackupPurpose,
	region: &str,
	run_id: Uuid,
	retry: RotationRetry,
) -> Result<RunningProxy> {
	let provider = Arc::new(CanopyCredentialProvider::new(
		client,
		backup_type,
		purpose,
		run_id,
		retry,
	));
	let upstream_host = upstream_host_for(region).await;
	let config = S3ProxyConfig {
		upstream: format!("https://{upstream_host}"),
		upstream_host,
		region: region.to_owned(),
	};
	proxy::spawn(config, provider)
		.await
		.whatever_context("starting the S3 re-signing proxy")
}

fn dualstack_host(region: &str) -> String {
	format!("s3.dualstack.{region}.amazonaws.com")
}

fn plain_host(region: &str) -> String {
	format!("s3.{region}.amazonaws.com")
}

/// The S3 host the proxy connects to for `region`.
///
/// Prefer the dualstack endpoint: it carries AAAA records, so the proxy reaches
/// S3 over IPv6 where the host has it (and A records too, so IPv4-only hosts are
/// unaffected). Not every partition/region has a dualstack alias, so fall back
/// to the plain (IPv4-only) endpoint when the dualstack name doesn't resolve.
pub async fn upstream_host_for(region: &str) -> String {
	let dualstack = dualstack_host(region);
	let resolves = match tokio::net::lookup_host((dualstack.as_str(), 443)).await {
		Ok(mut addrs) => addrs.next().is_some(),
		Err(_) => false,
	};
	if resolves {
		debug!(host = %dualstack, "using dualstack S3 endpoint");
		dualstack
	} else {
		let plain = plain_host(region);
		debug!(host = %plain, "dualstack S3 endpoint unavailable; using plain endpoint");
		plain
	}
}

/// Connect kopia to the canopy-managed repo through the proxy (source host =
/// server id), with its cache pinned to the one this repository and profile
/// always use, then sweep away the caches nothing uses any more.
///
/// spec: BAK#local-cache
pub async fn connect_repo(
	kopia: &Path,
	s3env: &S3KopiaEnv<'_>,
	target: &BackupTarget,
	endpoint: &str,
	server_id: &str,
	run_as: RunAs,
	cache: CacheProfile,
) -> Result<()> {
	let cache_root =
		cache_root().whatever_context("could not determine where kopia keeps its cache")?;
	let cache_dir = cache.cache_dir(&cache_root, &target.bucket, &target.prefix);
	let mut connect = build_kopia_command_with_s3(kopia, s3env, run_as)
		.whatever_context("building the kopia command")?;
	args_repository_connect_s3(
		&mut connect,
		&S3Connection {
			bucket: &target.bucket,
			prefix: &target.prefix,
			region: &target.region,
			endpoint,
			username: "canopy",
			hostname: server_id,
			cache_dir: &cache_dir,
			cache: CacheLimits::resolve(cache, cache_budget_override(), &cache_dir),
		},
	);
	run_kopia(connect, "repository connect").await?;

	// After the connect, which is what creates the directory on first use.
	if cache == CacheProfile::Restore
		&& let Err(err) = mark_cache_used(&cache_dir)
	{
		warn!(err = %bes_errors::one_line(&err), dir = %cache_dir.display(), "could not record the restore cache's use; it may be swept early");
	}

	let current_push = CacheProfile::Push.cache_dir(&cache_root, &target.bucket, &target.prefix);
	match tokio::task::spawn_blocking(move || sweep_caches(&cache_root, &current_push)).await {
		Ok(Ok(_)) => {}
		Ok(Err(err)) => {
			warn!(err = %bes_errors::one_line(&err), "could not sweep unused kopia caches")
		}
		Err(err) => warn!(err = %bes_errors::one_line(&err), "the kopia cache sweep panicked"),
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use bestool_canopy::CanopyHttpError;

	use super::*;

	fn http_error(status: u16, body: &str) -> bestool_canopy::Error {
		bestool_canopy::Error::Http(CanopyHttpError {
			status: bestool_canopy::http::StatusCode::from_u16(status).unwrap(),
			path: "/backup-target".into(),
			body: body.to_owned().into(),
		})
	}

	#[test]
	fn dormant_carries_canopys_reason() {
		let err = http_error(
			409,
			r#"{"type":"/errors/x","title":"Machine has no group","detail":"  ","status":409}"#,
		);
		let dormant = Dormant::from_error(&err).unwrap();
		assert_eq!(dormant.status, 409);
		assert_eq!(dormant.title.as_deref(), Some("Machine has no group"));
		assert_eq!(dormant.detail, None);
	}

	#[test]
	fn dormant_tolerates_an_unreadable_body() {
		let dormant = Dormant::from_error(&http_error(412, "not json")).unwrap();
		assert_eq!(dormant.status, 412);
		assert_eq!(dormant.title, None);
	}

	#[test]
	fn other_errors_are_not_dormant() {
		assert!(Dormant::from_error(&http_error(500, "{}")).is_none());
	}

	#[test]
	fn upstream_host_formats() {
		assert_eq!(
			dualstack_host("ap-southeast-2"),
			"s3.dualstack.ap-southeast-2.amazonaws.com"
		);
		assert_eq!(
			plain_host("ap-southeast-2"),
			"s3.ap-southeast-2.amazonaws.com"
		);
	}

	#[test]
	fn assemble_tags_merges_and_canopy_tags_win() {
		let mut tags = BTreeMap::new();
		tags.insert("app".to_owned(), "tamanu".to_owned());
		tags.insert("pg-version".to_owned(), "16".to_owned());
		// A caller must not be able to override the canopy-* tags.
		tags.insert("canopy-type".to_owned(), "spoofed".to_owned());

		let tags = assemble_tags(&tags, Some("device-uuid"), "run-uuid", "tamanu-postgres");

		assert_eq!(tags.get("app").map(String::as_str), Some("tamanu"));
		assert_eq!(tags.get("pg-version").map(String::as_str), Some("16"));
		assert_eq!(
			tags.get("canopy-device").map(String::as_str),
			Some("device-uuid")
		);
		assert_eq!(tags.get("canopy-run").map(String::as_str), Some("run-uuid"));
		assert_eq!(
			tags.get("canopy-type").map(String::as_str),
			Some("tamanu-postgres")
		);
	}

	#[test]
	fn assemble_tags_omits_device_when_absent() {
		// A legacy-migrated host has no device id; the snapshot is still tagged
		// with run and type, just without canopy-device.
		let tags = assemble_tags(&BTreeMap::new(), None, "run-uuid", "tamanu-postgres");

		assert!(!tags.contains_key("canopy-device"));
		assert_eq!(tags.get("canopy-run").map(String::as_str), Some("run-uuid"));
		assert_eq!(
			tags.get("canopy-type").map(String::as_str),
			Some("tamanu-postgres")
		);
	}
}
