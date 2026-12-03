//! The daemon's end of handing a WAL segment to the archive.
//!
//! The archive command runs as the postgres user, which holds no credentials
//! for the archive, so it asks the daemon, which does. Whoever asks, the daemon
//! stores only what postgres itself would have handed over.

// spec: WARC

use std::{
	path::{Path, PathBuf},
	sync::Arc,
	time::Duration,
};

use bestool_canopy::CanopyClient;
use bestool_kopia::barman::{ArchiveOutcome, ReadProgress, WalFile, archive};
use futures::{FutureExt as _, StreamExt as _, future::BoxFuture, stream::BoxStream};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;
use tracing::{info, warn};

use super::manager::{Known, WalArchiver};
use crate::alertd::{
	BackgroundTask, TaskContext, TaskEndpoint, TaskEndpointResponse, tasks::TaskEndpointHandler,
};

/// How often progress is looked for while a segment uploads.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(500);

/// A segment the daemon will archive, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
	pub system_identifier: String,
	pub base_backup_type: String,
	/// The file's canonical path.
	pub path: PathBuf,
	pub segment: String,
}

/// Whether the daemon archives `path`: only a file in the WAL directory of a
/// cluster a definition names that Canopy has named to archive, whose name is
/// one the library archives, and which postgres has marked ready.
///
/// A symlink is followed before any of this is judged, so one pointing outside
/// the WAL directory is refused.
pub fn accept(path: &Path, known: &[Known]) -> Result<Accepted, String> {
	let path = std::fs::canonicalize(path)
		.map_err(|err| format!("{} cannot be read: {err}", path.display()))?;
	if !path.is_file() {
		return Err(format!("{} is not a file", path.display()));
	}
	let wal_dir = path
		.parent()
		.ok_or_else(|| format!("{} has no directory", path.display()))?;
	let cluster = known
		.iter()
		.find(|cluster| {
			std::fs::canonicalize(cluster.data_dir.join("pg_wal")).is_ok_and(|dir| dir == wal_dir)
		})
		.ok_or_else(|| {
			format!(
				"{} is not in the WAL directory of a cluster a backup definition names",
				path.display()
			)
		})?;
	let name = path
		.file_name()
		.and_then(|name| name.to_str())
		.ok_or_else(|| format!("{} has no usable name", path.display()))?;
	name.parse::<WalFile>()
		.map_err(|_| format!("{name} is not named as a WAL file"))?;
	if !wal_dir
		.join("archive_status")
		.join(format!("{name}.ready"))
		.is_file()
	{
		return Err(format!(
			"postgres has not marked {name} ready for archiving"
		));
	}
	if !cluster.named {
		return Err(format!(
			"Canopy has not named cluster {} to archive",
			cluster.system_identifier
		));
	}
	Ok(Accepted {
		system_identifier: cluster.system_identifier.clone(),
		base_backup_type: cluster.base_backup_type.clone(),
		segment: name.to_owned(),
		path,
	})
}

impl WalArchiver {
	/// Archive `path` as the archive command asks, streaming progress then one
	/// outcome. A second request for a file already being archived joins it.
	pub async fn hand_off(
		self: &Arc<Self>,
		path: &Path,
		canopy: Option<Arc<CanopyClient>>,
	) -> Result<BoxStream<'static, Value>, String> {
		let accepted = accept(path, &self.known.read().await)?;

		let mut flights = self.flights.lock().await;
		let receiver = match flights.get(&accepted.path) {
			Some(sender) => sender.subscribe(),
			None => {
				let (sender, receiver) = broadcast::channel(64);
				flights.insert(accepted.path.clone(), sender.clone());
				tokio::spawn(self.clone().upload(accepted, canopy, sender));
				receiver
			}
		};
		drop(flights);

		Ok(BroadcastStream::new(receiver)
			.filter_map(|event| async move { event.ok() })
			.boxed())
	}

	async fn upload(
		self: Arc<Self>,
		accepted: Accepted,
		canopy: Option<Arc<CanopyClient>>,
		events: broadcast::Sender<Value>,
	) {
		let outcome = self.archive_file(&accepted, canopy, &events).await;

		// Out of the flights before the outcome goes out, so a request arriving
		// between the two starts a fresh upload instead of subscribing to a
		// stream that has nothing more to say.
		self.flights.lock().await.remove(&accepted.path);
		let _ = events.send(outcome);
	}

	async fn archive_file(
		&self,
		accepted: &Accepted,
		canopy: Option<Arc<CanopyClient>>,
		events: &broadcast::Sender<Value>,
	) -> Value {
		let failed =
			|message: String| json!({"event": "done", "outcome": "failed", "message": message});

		let Some(canopy) = canopy else {
			return failed("the daemon has no connection to Canopy".into());
		};
		let archive_target = match self
			.archivers
			.archive(
				&canopy,
				&accepted.system_identifier,
				&accepted.base_backup_type,
			)
			.await
		{
			Ok(archive_target) => archive_target,
			Err(message) => return failed(message),
		};

		let Some(recipients) = archive_target.recipients else {
			info!(
				segment = %accepted.segment,
				system_identifier = %accepted.system_identifier,
				"no recipient for the cluster's WAL yet; dropping the segment unuploaded"
			);
			return json!({"event": "done", "outcome": "dropped"});
		};

		let progress = ReadProgress::default();
		let mut running: BoxFuture<'_, _> = archive(
			&archive_target.client,
			&archive_target.server,
			&accepted.path,
			&recipients,
			&progress,
		)
		.boxed();
		let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
		let mut reported = 0;
		let result = loop {
			tokio::select! {
				result = &mut running => break result,
				_ = ticker.tick() => {
					let bytes = progress.bytes();
					if bytes != reported {
						reported = bytes;
						let _ = events.send(json!({"event": "progress", "bytes": bytes}));
					}
				}
			}
		};

		match result {
			Ok(outcome @ (ArchiveOutcome::Archived | ArchiveOutcome::AlreadyArchived)) => {
				info!(
					segment = %accepted.segment,
					system_identifier = %accepted.system_identifier,
					?outcome,
					"archived a WAL segment"
				);
				self.note_archived(&accepted.system_identifier, &accepted.segment)
					.await;
				let outcome = match outcome {
					ArchiveOutcome::Archived => "archived",
					_ => "already-archived",
				};
				json!({"event": "done", "outcome": outcome})
			}
			Ok(ArchiveOutcome::Conflict { key, ours, theirs }) => {
				warn!(
					segment = %accepted.segment,
					%key,
					"the archive holds a different object at the segment's key"
				);
				json!({
					"event": "done",
					"outcome": "conflict",
					"key": key,
					"ours": checksums(&ours),
					"theirs": checksums(&theirs),
				})
			}
			Err(err) => {
				warn!(
					segment = %accepted.segment,
					"could not archive a WAL segment: {}",
					bes_errors::one_line(&err)
				);
				failed(bes_errors::one_line(&err).to_string())
			}
		}
	}
}

/// Checksums as a JSON object keyed by their key ids.
fn checksums(checksums: &bestool_kopia::barman::Checksums) -> Value {
	Value::Object(
		checksums
			.iter()
			.map(|(id, checksum)| (id.to_string(), Value::String(checksum.clone())))
			.collect(),
	)
}

/// The task that keeps the clusters prepared and answers the archive command.
///
/// Serves `POST /tasks/wal-archive/archive?path=<segment>`.
pub struct WalArchiveTask {
	archiver: Arc<WalArchiver>,
}

impl WalArchiveTask {
	pub fn new(archiver: Arc<WalArchiver>) -> Self {
		Self { archiver }
	}
}

impl BackgroundTask for WalArchiveTask {
	fn name(&self) -> &'static str {
		"wal-archive"
	}

	fn interval(&self) -> Duration {
		Duration::from_secs(30)
	}

	fn run<'a>(&'a self, _ctx: &'a TaskContext) -> BoxFuture<'a, bes_errors::Result<()>> {
		Box::pin(async {
			self.archiver.reconcile().await;
			Ok(())
		})
	}

	fn http_endpoints(&self) -> Vec<TaskEndpoint> {
		let archiver = self.archiver.clone();
		let handler: TaskEndpointHandler = Arc::new(move |ctx| {
			let archiver = archiver.clone();
			async move {
				let Some(path) = ctx.query.get("path") else {
					return TaskEndpointResponse::Error {
						status: 400,
						message: "missing ?path= query parameter".into(),
					};
				};
				match archiver
					.hand_off(Path::new(path), ctx.canopy_client.clone())
					.await
				{
					Ok(stream) => TaskEndpointResponse::JsonLines(stream),
					Err(message) => TaskEndpointResponse::Error {
						status: 403,
						message,
					},
				}
			}
			.boxed()
		});
		vec![TaskEndpoint::posted("archive", handler)]
	}
}

#[cfg(all(test, unix))]
mod tests {
	use std::{fs, os::unix::fs::symlink};

	use super::*;

	const SEGMENT: &str = "000000010000000000000001";

	/// A data directory with a WAL directory holding one segment marked ready.
	fn data_dir() -> tempfile::TempDir {
		let dir = tempfile::tempdir().unwrap();
		fs::create_dir_all(dir.path().join("pg_wal/archive_status")).unwrap();
		fs::write(dir.path().join("pg_wal").join(SEGMENT), b"wal").unwrap();
		fs::write(
			dir.path()
				.join("pg_wal/archive_status")
				.join(format!("{SEGMENT}.ready")),
			b"",
		)
		.unwrap();
		dir
	}

	fn known(dir: &tempfile::TempDir, named: bool) -> Vec<Known> {
		vec![Known {
			system_identifier: "7312345678901234567".into(),
			data_dir: dir.path().to_owned(),
			base_backup_type: "pg".into(),
			named,
		}]
	}

	#[test]
	fn a_ready_segment_in_a_named_clusters_wal_directory_is_accepted() {
		let dir = data_dir();
		let accepted =
			accept(&dir.path().join("pg_wal").join(SEGMENT), &known(&dir, true)).unwrap();
		assert_eq!(accepted.system_identifier, "7312345678901234567");
		assert_eq!(accepted.base_backup_type, "pg");
		assert_eq!(accepted.segment, SEGMENT);
	}

	#[test]
	fn a_relative_path_resolves_against_the_working_directory() {
		let dir = data_dir();
		let relative = Path::new("pg_wal").join(SEGMENT);
		let absolute = dir.path().join(&relative);
		assert!(accept(&absolute, &known(&dir, true)).is_ok());
		assert!(
			accept(&relative, &known(&dir, true)).is_err(),
			"a relative path is judged where the daemon is, not where the command was"
		);
	}

	#[test]
	fn a_wal_directory_that_is_a_symlink_is_followed() {
		let dir = tempfile::tempdir().unwrap();
		let elsewhere = tempfile::tempdir().unwrap();
		fs::create_dir_all(elsewhere.path().join("archive_status")).unwrap();
		fs::write(elsewhere.path().join(SEGMENT), b"wal").unwrap();
		fs::write(
			elsewhere
				.path()
				.join("archive_status")
				.join(format!("{SEGMENT}.ready")),
			b"",
		)
		.unwrap();
		symlink(elsewhere.path(), dir.path().join("pg_wal")).unwrap();

		assert!(accept(&dir.path().join("pg_wal").join(SEGMENT), &known(&dir, true)).is_ok());
	}

	#[test]
	fn each_way_to_be_refused() {
		let dir = data_dir();
		let known_named = known(&dir, true);
		let wal = dir.path().join("pg_wal");

		let outside = tempfile::tempdir().unwrap();
		fs::write(outside.path().join(SEGMENT), b"x").unwrap();
		assert!(
			accept(&outside.path().join(SEGMENT), &known_named).is_err(),
			"a file outside pg_wal"
		);

		fs::write(wal.join("000000010000000000000002"), b"x").unwrap();
		assert!(
			accept(&wal.join("000000010000000000000002"), &known_named)
				.unwrap_err()
				.contains("not marked"),
			"no .ready marker"
		);

		fs::write(wal.join("postmaster.opts"), b"x").unwrap();
		fs::write(wal.join("archive_status/postmaster.opts.ready"), b"").unwrap();
		assert!(
			accept(&wal.join("postmaster.opts"), &known_named)
				.unwrap_err()
				.contains("not named as a WAL file"),
			"a name that isn't a WAL file"
		);

		assert!(
			accept(&wal.join(SEGMENT), &[]).is_err(),
			"a cluster no definition names"
		);
		assert!(
			accept(&wal.join(SEGMENT), &known(&dir, false))
				.unwrap_err()
				.contains("has not named"),
			"a cluster Canopy does not name"
		);

		symlink(
			outside.path().join(SEGMENT),
			wal.join("000000010000000000000003"),
		)
		.unwrap();
		fs::write(
			wal.join("archive_status/000000010000000000000003.ready"),
			b"",
		)
		.unwrap();
		assert!(
			accept(&wal.join("000000010000000000000003"), &known_named).is_err(),
			"a symlink pointing outside pg_wal"
		);

		assert!(accept(&wal.join("missing"), &known_named).is_err());
		assert!(accept(&wal, &known_named).is_err(), "a directory");
	}
}
