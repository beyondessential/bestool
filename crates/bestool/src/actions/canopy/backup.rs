//! Config-driven, canopy-managed backups.
//!
//! A backup def (`/etc/bestool/backups/*.toml`) names a `type` (the Canopy
//! label), optional `pre`/`post` hooks and `tags`, and exactly one method
//! ([`method::Method`]). The driver fetches creds + target from Canopy, runs the
//! `pre` hooks, [`method::Method::prepare`]s a source, kopia-snapshots it with
//! the canopy-* tags, cleans up (always), runs `post`, and reports the outcome.
//!
//! The kopia side of a run (connecting to the repository, snapshotting, and
//! reporting to Canopy) is [`bestool_kopia::canopy`]; this module owns what
//! surrounds it: the defs, hooks, preparing the source, and chaining.
//!
//! The run logic lives in [`run_backup`] so the standalone `bestool canopy
//! backup` subcommand and (later) the in-process alertd trigger drive the same
//! code.

pub mod config;
pub mod hold;
pub mod method;
pub mod postgresql;
mod secret_key;
mod simple;

use std::{
	path::Path,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

use bes_errors::Result;
use bestool_canopy::{CanopyClient, DEFAULT_CANOPY_URL, ReqwestTransport, connect_to, registration::Registration};
use bestool_kopia::RunAs;
use bestool_kopia::canopy::{
	BackupRun, ProgressLines, RotationRetry, RunIdentity, Start, SnapshotResult, Source, trim_error,
};
use clap::Parser;
use reqwest::Url;
use snafu::{OptionExt as _, ResultExt as _, whatever};
use tracing::{error, info, warn};
use uuid::Uuid;

use self::config::{BackupDef, Hook};
use crate::actions::Context;

/// Run a configured backup, driving kopia and reporting to Canopy.
#[derive(Debug, Clone, Parser)]
pub struct BackupArgs {
	/// The backup type to run.
	///
	/// Must have a definition in the backups directory (a `*.toml` whose `type`
	/// matches).
	#[arg(long = "type", value_name = "TYPE")]
	pub backup_type: String,

	/// Override the registration directory (matching `register`/`export`).
	#[arg(long, value_name = "DIR")]
	pub config: Option<std::path::PathBuf>,

	/// Override the backups definition directory.
	#[arg(long, value_name = "DIR")]
	pub backups_dir: Option<std::path::PathBuf>,

	/// Run the backup in this process instead of delegating to the alertd daemon.
	///
	/// By default, when the daemon is running, the backup is run by it and its
	/// progress is streamed here; this forces a local run.
	#[arg(long)]
	pub no_daemon: bool,

	/// Keep the capture on this device after the run, as a local rollback point.
	///
	/// The run is otherwise an ordinary backup. Restoring from the kept capture
	/// costs a local copy instead of a full download, which is what makes it
	/// useful across an upgrade window that outlasts the upload.
	///
	/// A kept capture is released only by `bestool canopy hold drop`.
	#[arg(long)]
	pub hold: bool,

	/// Take the capture and stop there, without a repository.
	///
	/// Fetches no credentials, contacts no repository, and reports no run; the
	/// definition's pre/post hooks and the capture itself are as they would be for
	/// an uploading run. Runs in this process, since it needs no daemon.
	#[arg(long, requires = "hold")]
	pub no_upload: bool,
}

pub async fn run(args: BackupArgs, _ctx: Context) -> Result<()> {
	let run_local = || {
		run_backup(
			&args.backup_type,
			args.config.as_deref(),
			args.backups_dir.as_deref(),
			None,
			Arc::new(AtomicBool::new(args.hold)),
		)
	};

	// A capture-only run has nothing for the daemon to host — no credentials, no
	// transfer, no reporting — so it runs here. It still takes the per-type lock,
	// so it can't capture alongside a run the daemon is already driving.
	if args.no_upload {
		return capture_only(&args.backup_type, args.backups_dir.as_deref()).await;
	}

	if args.no_daemon {
		return run_local().await;
	}

	match run_via_daemon(&args.backup_type, args.hold).await {
		Ok(()) => Ok(()),
		Err(DaemonError::Failed(message)) => whatever!("backup failed: {message}"),
		Err(DaemonError::Unreachable(err)) => {
			info!(%err, "alertd daemon not reachable; running the backup locally");
			run_local().await
		}
	}
}

/// Why a delegated run didn't yield a clean success.
pub(super) enum DaemonError {
	/// The daemon couldn't be reached (or doesn't expose the endpoint); the
	/// caller should run locally.
	Unreachable(String),
	/// The daemon ran the backup and it failed, or the stream was lost mid-run.
	Failed(String),
}

/// Tell the daemon's in-flight run of `backup_type` to keep its capture.
///
/// Reports whether there was a run to tell — a type with nothing in flight is a
/// plain "no", not a failure, since the operator's next move depends on which it
/// is.
pub(super) async fn request_daemon_hold(
	backup_type: &str,
) -> std::result::Result<bool, DaemonError> {
	let response = crate::http::daemon_get(
		&crate::http::client(),
		&format!("/tasks/backup/hold?type={backup_type}"),
		|r| r,
	)
	.await
	.map_err(|err| DaemonError::Unreachable(bes_errors::one_line(&err).to_string()))?;
	if !response.status().is_success() {
		return Err(DaemonError::Unreachable(format!(
			"alertd returned {}",
			response.status()
		)));
	}
	let body: serde_json::Value = response
		.json()
		.await
		.map_err(|err| DaemonError::Failed(bes_errors::one_line(&err).to_string()))?;
	Ok(body
		.get("held")
		.and_then(serde_json::Value::as_bool)
		.unwrap_or(false))
}

/// Ask the running daemon to run the backup (starting a run or attaching to one
/// already in flight) and render its streamed status. Returns `Unreachable` if
/// the daemon isn't there, so the caller can fall back to a local run.
async fn run_via_daemon(backup_type: &str, hold: bool) -> std::result::Result<(), DaemonError> {
	use futures::StreamExt as _;

	let response = crate::http::daemon_get(
		&crate::http::client(),
		&format!("/tasks/backup/run?type={backup_type}&hold={hold}"),
		|r| r,
	)
	.await
	.map_err(|err| DaemonError::Unreachable(bes_errors::one_line(&err).to_string()))?;
	if !response.status().is_success() {
		return Err(DaemonError::Unreachable(format!(
			"alertd returned {}",
			response.status()
		)));
	}

	let mut stream = response.bytes_stream();
	let mut buffer = Vec::<u8>::new();
	let mut terminal: Option<std::result::Result<(), String>> = None;
	let mut on_progress_line = false;
	while let Some(chunk) = stream.next().await {
		let chunk = chunk.map_err(|err| {
			DaemonError::Failed(format!("daemon stream: {}", bes_errors::one_line(&err)))
		})?;
		buffer.extend_from_slice(&chunk);
		while let Some(nl) = buffer.iter().position(|&b| b == b'\n') {
			let line: Vec<u8> = buffer.drain(..=nl).collect();
			let Ok(event) = serde_json::from_slice::<serde_json::Value>(&line) else {
				continue;
			};
			if event.get("event").and_then(serde_json::Value::as_str) == Some("progress") {
				if let Some(status) = event.get("status").and_then(serde_json::Value::as_str) {
					render_progress(status, &mut on_progress_line);
				}
				continue;
			}
			// Finish the in-place progress line before logging the next event.
			if std::mem::take(&mut on_progress_line) {
				eprintln!();
			}
			// A chained run streams a terminal event per backup; a later
			// follower's success must not mask an earlier failure.
			if let Some(outcome) = render_daemon_event(backup_type, &event)
				&& !matches!(terminal, Some(Err(_)))
			{
				terminal = Some(outcome);
			}
		}
	}
	if on_progress_line {
		eprintln!();
	}

	match terminal {
		Some(Ok(())) => Ok(()),
		Some(Err(message)) => Err(DaemonError::Failed(message)),
		None => Err(DaemonError::Failed(
			"lost the connection to the daemon; the backup may still be running".into(),
		)),
	}
}

/// Render a live progress line: in place (overwriting) on a terminal, or as a
/// log line otherwise.
fn render_progress(status: &str, on_progress_line: &mut bool) {
	use std::io::{IsTerminal as _, Write as _};

	let mut stderr = std::io::stderr();
	if stderr.is_terminal() {
		// Carriage return + clear-to-end-of-line: overwrite the previous update.
		let _ = write!(stderr, "\r{status}\x1b[K");
		let _ = stderr.flush();
		*on_progress_line = true;
	} else {
		info!(%status, "backup progress");
	}
}

/// Render one streamed status event; returns `Some` for a terminal event.
fn render_daemon_event(
	backup_type: &str,
	event: &serde_json::Value,
) -> Option<std::result::Result<(), String>> {
	let field = |key| event.get(key).and_then(serde_json::Value::as_str);
	match field("event") {
		Some("started") => {
			info!(
				backup_type,
				run_id = field("runId"),
				"daemon started the backup"
			);
			None
		}
		Some("attached") => {
			info!(
				backup_type,
				run_id = field("runId"),
				started_at = field("startedAt"),
				"attached to a backup already running on the daemon"
			);
			None
		}
		Some("phase") => {
			info!(backup_type, phase = field("phase"), "backup phase");
			None
		}
		Some("follower") => {
			info!(
				follower_type = field("type"),
				"continuing into follower backup"
			);
			None
		}
		Some("heartbeat") => None,
		Some("done") => {
			info!(
				backup_type,
				snapshot_id = field("snapshotId"),
				"daemon finished the backup"
			);
			Some(Ok(()))
		}
		Some("error") => Some(Err(field("message").unwrap_or("unknown error").to_owned())),
		_ => None,
	}
}

/// A status event emitted by [`run_backup`] when it's given a progress sink, so
/// the daemon's backup task can stream a run's progress to an attached client.
#[derive(Debug, Clone)]
pub enum BackupEvent {
	/// The run acquired its per-type lock and started.
	Started { run_id: String },
	/// Entered a named phase: `prepare`, `snapshot`, or `report`.
	Phase(&'static str),
	/// A live progress line from kopia during the snapshot upload (its own
	/// human-readable status, e.g. "8 hashed (800 MB), uploaded 800 MB, 100%").
	Progress(String),
	/// Continuing into a follower backup (a def with `after` naming the type
	/// that just completed).
	Follower { backup_type: String },
	/// The run finished successfully.
	Done {
		snapshot_id: Option<String>,
		bytes_uploaded: Option<i64>,
	},
	/// The run failed.
	Failed { error: String },
}

/// Sink for [`BackupEvent`]s. Unbounded so emitting never blocks the run on a
/// slow consumer; events are best-effort and dropped once the receiver is gone.
pub type BackupProgress = tokio::sync::mpsc::UnboundedSender<BackupEvent>;

fn emit(sink: &Option<BackupProgress>, event: BackupEvent) {
	if let Some(tx) = sink {
		let _ = tx.send(event);
	}
}

/// How a run ended, for the chaining decision: only a completed backup pulls
/// its followers along.
enum RunEnd {
	/// A backup ran and reported.
	Completed,
	/// Nothing ran: the device isn't authorised yet, or another run of this
	/// type already holds the lock.
	Idle,
}

/// Drive a backup end-to-end, then any followers (defs whose `after` names the
/// type that just completed), each a full run of its own.
///
/// On a dormant target (the device isn't authorised for backups yet) this logs
/// and returns `Ok(())` without reporting. Otherwise each run in the chain
/// reports its outcome to Canopy once kopia has started. An idle or failed run
/// chains nothing, but doesn't stop runs already queued behind it; the first
/// failure is returned once the chain is drained.
///
/// spec: BAK#follower-backups
pub async fn run_backup(
	backup_type: &str,
	registration_dir: Option<&Path>,
	backups_dir: Option<&Path>,
	progress: Option<BackupProgress>,
	hold: Arc<AtomicBool>,
) -> Result<()> {
	let dir = backups_dir
		.map(|d| d.to_path_buf())
		.unwrap_or_else(config::backups_dir);

	let mut visited = std::collections::BTreeSet::from([backup_type.to_owned()]);
	let mut queue = std::collections::VecDeque::from([backup_type.to_owned()]);
	let mut lead_type = true;
	let mut first_error = None;
	let mut shared: Option<SharedCapture> = None;
	while let Some(current) = queue.pop_front() {
		if !lead_type {
			info!(backup_type = %current, "continuing into follower backup");
			emit(
				&progress,
				BackupEvent::Follower {
					backup_type: current.clone(),
				},
			);
		}
		lead_type = false;

		let end = match run_one(
			&current,
			registration_dir,
			backups_dir,
			&progress,
			&hold,
			&mut shared,
		)
		.await
		{
			Ok(end) => end,
			Err(err) => {
				first_error.get_or_insert(err);
				continue;
			}
		};
		if !matches!(end, RunEnd::Completed) {
			continue;
		}
		let followers = match config::followers_of(&dir, &current).await {
			Ok(followers) => followers,
			Err(err) => {
				first_error.get_or_insert(err);
				break;
			}
		};
		for follower in followers {
			if visited.insert(follower.r#type.clone()) {
				queue.push_back(follower.r#type);
			}
		}
	}
	release_shared(shared.take()).await;
	match first_error {
		Some(err) => Err(err),
		None => Ok(()),
	}
}

/// Drive one backup run end-to-end.
async fn run_one(
	backup_type: &str,
	registration_dir: Option<&Path>,
	backups_dir: Option<&Path>,
	progress: &Option<BackupProgress>,
	hold: &Arc<AtomicBool>,
	shared: &mut Option<SharedCapture>,
) -> Result<RunEnd> {
	let run_id = Uuid::new_v4();

	// Resolve the def first: fail fast (and without touching the network) if this
	// host has no definition for the requested type.
	let dir = backups_dir
		.map(|d| d.to_path_buf())
		.unwrap_or_else(config::backups_dir);
	let def = config::find_def(&dir, backup_type)
		.await?
		.with_whatever_context(|| {
			format!(
				"no backup def for type '{backup_type}' in {}",
				dir.display()
			)
		})?;

	// Cross-process guard: a run holds an exclusive lock for its type for its
	// whole duration, so a re-emitted "back up now" or a manual run racing the
	// daemon doesn't start a second concurrent kopia. Held until the function
	// returns (the OS releases it if we crash).
	let Some(_lock) = try_acquire_lock(&lock_path(backup_type)).await? else {
		info!(
			backup_type,
			"a backup of this type is already running; skipping"
		);
		return Ok(RunEnd::Idle);
	};
	// A capture that can't be held is refused before anything is captured, so the
	// operator finds out from the flag rather than from a run that took a snapshot
	// and then couldn't keep it.
	if hold.load(Ordering::Relaxed) && !def.method.supports_hold() {
		whatever!(
			"the {} method cannot hold a capture (backup type '{backup_type}')",
			def.method.name()
		);
	}
	info!(backup_type, method = def.method.name(), %run_id, "starting backup");
	emit(
		progress,
		BackupEvent::Started {
			run_id: run_id.to_string(),
		},
	);

	let result = backup_after_start(
		&def,
		backup_type,
		run_id,
		registration_dir,
		progress,
		hold,
		shared,
	)
	.await;
	if let Err(err) = &result {
		error!(backup_type, %run_id, "backup failed: {}", trim_error(err));
	}
	result
}

/// The networked part of a run: resolve the canopy target, snapshot through the
/// proxy, and report the outcome. Separated so [`run_backup`] can log one
/// success/failure line covering every exit path — otherwise an outcome reaches
/// only canopy, never the daemon's own journal.
async fn backup_after_start(
	def: &BackupDef,
	backup_type: &str,
	run_id: Uuid,
	registration_dir: Option<&Path>,
	progress: &Option<BackupProgress>,
	hold: &Arc<AtomicBool>,
	shared: &mut Option<SharedCapture>,
) -> Result<RunEnd> {
	let reg = load_registration(registration_dir)
		.await?
		.whatever_context("not registered with canopy; run `bestool canopy register` first")?;
	let server_id = reg
		.server_id
		.clone()
		.whatever_context("registration has no server id")?;
	// device_id is only a snapshot tag: canopy authenticates by the device cert,
	// the report doesn't carry it, and restore selects by snapshot id + type, not
	// device. Legacy-migrated registrations have no device_id (it's only set by
	// `canopy register` enrolment), so tag the snapshot when we know it and just
	// omit the tag otherwise.
	let device_id = reg.device_id.clone();

	let client = build_client(base_url_of(&reg)?, reg.device_key.as_deref()).await?;

	let run = match BackupRun::start(
		client,
		RunIdentity {
			backup_type,
			server_id: &server_id,
			device_id: device_id.as_deref(),
			run_id,
			rotation_retry: RotationRetry::default(),
		},
	)
	.await?
	{
		Start::Started(run) => run,
		Start::Dormant(dormant) => {
			info!(
				backup_type,
				reason = %dormant,
				"nothing to do: device not yet authorised for backups"
			);
			return Ok(RunEnd::Idle);
		}
	};

	let outcome = run_kopia_backup(def, &run, progress, hold, shared).await;

	emit(progress, BackupEvent::Phase("report"));
	// Report whatever happened, then surface the original error (if any).
	run.finish(outcome.as_ref()).await?;

	match &outcome {
		Ok(snapshot) => {
			info!(
				backup_type,
				%run_id,
				snapshot_id = ?snapshot.id,
				bytes_uploaded = ?snapshot.bytes_uploaded,
				"backup completed"
			);
			emit(
				progress,
				BackupEvent::Done {
					snapshot_id: snapshot.id.clone(),
					bytes_uploaded: snapshot.bytes_uploaded,
				},
			)
		}
		Err(err) => emit(
			progress,
			BackupEvent::Failed {
				error: trim_error(err),
			},
		),
	}

	outcome.map(|_| RunEnd::Completed)
}

/// Snapshot the prepared source through the run's connection.
///
/// Wraps the method's `prepare`/`cleanup` in the def's `pre`/`post` hooks, and
/// always runs cleanup + post even when the snapshot fails.
async fn run_kopia_backup(
	def: &BackupDef,
	run: &BackupRun<ReqwestTransport>,
	progress: &Option<BackupProgress>,
	hold: &Arc<AtomicBool>,
	shared: &mut Option<SharedCapture>,
) -> Result<SnapshotResult> {
	run_hooks(&def.pre, true).await?;

	emit(progress, BackupEvent::Phase("prepare"));
	let within = shared.as_ref().map(|kept| kept.volume.clone());
	let prepared = def.method.prepare(&def.r#type, within.as_ref()).await?;
	// Record the freeze instant (where the method has one) so the reporter and the
	// final report can carry it.
	if let Some(taken_at) = prepared.taken_at {
		run.set_taken_at(taken_at);
	}
	let source_path = prepared.path.clone();
	let mut tags = def.tags.clone();
	tags.extend(prepared.extra_tags.iter().map(|(k, v)| (k.clone(), v.clone())));

	emit(progress, BackupEvent::Phase("snapshot"));
	info!(
		backup_type = %def.r#type,
		source = %source_path.display(),
		"uploading snapshot to kopia repository"
	);
	let lines: ProgressLines = {
		let progress = progress.clone();
		Arc::new(move |line| emit(&progress, BackupEvent::Progress(line.to_owned())))
	};
	let result = run
		.snapshot(
			Source {
				path: &source_path,
				tags: &tags,
				ignore: &prepared.ignore,
				run_as: RunAs::KopiaUser,
			},
			Some(lines),
		)
		.await;

	// Cleanup and post-hooks run regardless of the snapshot outcome — except that
	// a run told to hold keeps its capture instead of releasing it. The
	// instruction is read here rather than at the start because it can arrive at
	// any point up to now, from an operator who decided mid-transfer that they
	// want a local rollback point.
	let cleanup = if hold.load(Ordering::Relaxed) {
		hold_capture(def, prepared, result.is_ok())
			.await
			.map(|_| ())
	} else if let Some(volume) = prepared.volume.clone()
		&& shared.is_none()
	{
		*shared = Some(SharedCapture {
			def: def.clone(),
			prepared,
			volume,
		});
		Ok(())
	} else {
		def.method.cleanup(prepared).await
	};
	run_hooks(&def.post, false).await.ok();

	let snapshot = result?;
	cleanup?;
	Ok(snapshot)
}

/// A leader's whole-volume capture, kept past its own run so followers whose
/// sources sit on that volume read from it instead of taking a second snapshot
/// of data it already froze. Only the first capture in a chain is kept; a
/// follower's own is released with its run.
///
/// spec: BAK#sharing-a-capture
struct SharedCapture {
	def: BackupDef,
	prepared: method::Prepared,
	volume: method::VolumeCapture,
}

/// Release a kept capture. Best-effort: the runs that used it have finished and
/// reported, so failing to tear it down is a leak to warn about, not an error to
/// fail anything with.
async fn release_shared(kept: Option<SharedCapture>) {
	let Some(SharedCapture { def, prepared, .. }) = kept else {
		return;
	};
	if let Err(err) = def.method.cleanup(prepared).await {
		warn!(backup_type = %def.r#type, "releasing the shared capture failed: {}", trim_error(&err));
	}
}

/// Retain this run's capture and record it, so it outlives the process as a
/// local rollback point.
async fn hold_capture(
	def: &BackupDef,
	prepared: method::Prepared,
	uploaded: bool,
) -> Result<hold::HoldRecord> {
	let taken_at = prepared.taken_at;
	let held_at = jiff::Timestamp::now();
	// A capture with no freeze instant (a streamed base backup represents an
	// interval, not a point) is named for when it was kept instead, and records
	// no freeze rather than passing that off as one.
	let id = hold::mint_id(&def.r#type, taken_at.unwrap_or(held_at));

	let (source, capture, diverged_since) = def
		.method
		.hold(prepared, &id)
		.await
		.whatever_context("holding the capture")?;

	let record = hold::HoldRecord {
		id,
		backup_type: def.r#type.clone(),
		taken_at,
		held_at,
		source,
		uploaded,
		capture,
		diverged_since,
	};
	hold::save(&record).await?;
	info!(
		hold = %record.id,
		source = %record.source.display(),
		backend = record.capture.backend(),
		"capture held; release it with `bestool canopy hold drop`"
	);
	Ok(record)
}

/// Take a capture and keep it, without a repository: no credentials, no
/// transfer, no report. The definition's hooks and the capture itself are as
/// they are for an uploading run, so the result is the same artefact.
pub(crate) async fn capture_only(backup_type: &str, backups_dir: Option<&Path>) -> Result<()> {
	let dir = backups_dir
		.map(|d| d.to_path_buf())
		.unwrap_or_else(config::backups_dir);
	let def = config::find_def(&dir, backup_type)
		.await?
		.with_whatever_context(|| {
			format!(
				"no backup def for type '{backup_type}' in {}",
				dir.display()
			)
		})?;

	// The same per-type lock an uploading run takes, so a capture-only run can't
	// start alongside one the daemon is already driving.
	let Some(_lock) = try_acquire_lock(&lock_path(backup_type)).await? else {
		info!(
			backup_type,
			"a backup of this type is already running; skipping"
		);
		return Ok(());
	};
	if !def.method.supports_hold() {
		whatever!(
			"the {} method cannot hold a capture (backup type '{backup_type}')",
			def.method.name()
		);
	}

	info!(
		backup_type,
		method = def.method.name(),
		"capturing without uploading"
	);
	run_hooks(&def.pre, true).await?;
	let held = match def.method.prepare(backup_type, None).await {
		Ok(prepared) => hold_capture(&def, prepared, false).await.map(|_| ()),
		Err(err) => Err(err),
	};
	run_hooks(&def.post, false).await.ok();
	held
}

/// Run a sequence of hooks. `fail_fast` aborts on the first failure (pre-hooks);
/// otherwise failures are logged and the rest still run (post-hooks).
pub(super) async fn run_hooks(hooks: &[Hook], fail_fast: bool) -> Result<()> {
	for hook in hooks {
		if let Err(err) = run_hook(hook).await {
			if fail_fast {
				return Err(err);
			}
			warn!(
				"post-hook failed (continuing): {}",
				bes_errors::one_line(&err)
			);
		}
	}
	Ok(())
}

async fn run_hook(hook: &Hook) -> Result<()> {
	let Some((program, args)) = hook.command.split_first() else {
		whatever!("hook has an empty command");
	};
	let status = tokio::process::Command::new(program)
		.args(args)
		.status()
		.await
		.with_whatever_context(|_| format!("running hook {program}"))?;
	if !status.success() {
		whatever!("hook {program} exited with {status}");
	}
	Ok(())
}

/// Resolve the canopy base URL from the registration (or the default).
pub(super) fn base_url_of(reg: &Registration) -> Result<Url> {
	reg.api_url
		.as_deref()
		.unwrap_or(DEFAULT_CANOPY_URL)
		.parse()
		.whatever_context("parsing canopy api_url")
}

/// Build a canopy client for an already-enrolled host (tailscale, then mTLS).
///
/// The device key is optional: a host on the tailnet authenticates by its
/// tailscale identity, and only needs the key when the tailnet is out of reach.
pub(super) async fn build_client(
	base_url: Url,
	device_key: Option<&str>,
) -> Result<Arc<CanopyClient>> {
	let tailscale_url = bestool_canopy::tailnet_for(&base_url);
	let client =
		connect_to(base_url, tailscale_url, device_key, crate::http::client_builder)
			.await
			.whatever_context("connecting to canopy")?
			.whatever_context("could not build a canopy client: the tailnet is unreachable and the registration has no device key")?;
	Ok(Arc::new(client))
}

/// Load the registration, honouring an explicit `--config` dir.
pub(super) async fn load_registration(config: Option<&Path>) -> Result<Option<Registration>> {
	match config {
		Some(dir) => bestool_canopy::registration::load_from(dir).await,
		None => bestool_canopy::registration::load().await,
	}
	.whatever_context("loading the canopy registration")
}

/// Per-type lockfile path, in a machine-global runtime dir. On Linux that's
/// `/run/bestool` (tmpfs, so it's cleared on reboot and never stale across
/// crashes); on Windows it's under `%ProgramData%` — see [`windows_lock_dir`] for
/// why there rather than the per-user `%TEMP%`.
fn lock_path(backup_type: &str) -> std::path::PathBuf {
	let name = format!("backup-{}.lock", backup_type.replace(['/', '\\'], "_"));
	#[cfg(unix)]
	{
		std::path::PathBuf::from("/run/bestool").join(name)
	}
	#[cfg(not(unix))]
	{
		windows_lock_dir(std::env::var_os("ProgramData").as_deref()).join(name)
	}
}

/// The machine-global directory holding backup lockfiles on Windows:
/// `%ProgramData%\bestool\run`, shared by every account. The daemon runs as
/// LocalSystem and a manual `bestool canopy backup` as an interactive
/// administrator; the per-user `%TEMP%` would give each its own lockfile, so the
/// cross-process guard wouldn't serialise them and two runs could stream a
/// `pg_basebackup` into the one staging dir at once. The advisory lock is released
/// by the OS when the holder exits, so a lockfile persisting between runs is never
/// stale.
#[cfg(any(not(unix), test))]
fn windows_lock_dir(program_data: Option<&std::ffi::OsStr>) -> std::path::PathBuf {
	program_data
		.map(std::path::PathBuf::from)
		.unwrap_or_else(|| std::path::PathBuf::from(r"C:\ProgramData"))
		.join("bestool")
		.join("run")
}

/// Try to take the exclusive per-run lock. `Ok(Some(file))` holds the lock for
/// as long as the returned handle lives; `Ok(None)` means another run holds it.
async fn try_acquire_lock(path: &Path) -> Result<Option<tokio::fs::File>> {
	use fs4::tokio::AsyncFileExt as _;

	if let Some(parent) = path.parent() {
		tokio::fs::create_dir_all(parent).await.ok();
	}
	let file = tokio::fs::OpenOptions::new()
		.create(true)
		.write(true)
		.truncate(false)
		.open(path)
		.await
		.with_whatever_context(|_| format!("opening backup lockfile {}", path.display()))?;
	match file.try_lock() {
		Ok(()) => Ok(Some(file)),
		Err(fs4::TryLockError::WouldBlock) => Ok(None),
		Err(fs4::TryLockError::Error(err)) => Err(err)
			.with_whatever_context(|_| format!("locking backup lockfile {}", path.display())),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn lock_path_names_per_type_and_sanitises_separators() {
		assert!(
			lock_path("tamanu-postgres")
				.to_string_lossy()
				.ends_with("backup-tamanu-postgres.lock")
		);
		assert!(
			lock_path("a/b")
				.to_string_lossy()
				.ends_with("backup-a_b.lock")
		);
	}

	#[test]
	fn windows_lock_dir_is_machine_global_under_programdata() {
		use std::ffi::OsStr;

		// Rooted at %ProgramData% (shared by every account: the LocalSystem daemon and
		// a manual admin run must contend on one file), never a per-user temp dir.
		let base = OsStr::new(r"D:\ProgramData");
		let dir = windows_lock_dir(Some(base));
		assert!(dir.starts_with(std::path::Path::new(base)));
		let last_two: Vec<String> = dir
			.components()
			.rev()
			.take(2)
			.map(|c| c.as_os_str().to_string_lossy().into_owned())
			.collect();
		assert_eq!(last_two, vec!["run".to_owned(), "bestool".to_owned()]);

		// Falls back to the default ProgramData when the env var is unset.
		assert!(windows_lock_dir(None).starts_with(std::path::Path::new(r"C:\ProgramData")));
	}

	#[tokio::test]
	async fn lock_is_exclusive_and_releases_on_drop() {
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("backup-test.lock");
		let held = try_acquire_lock(&path).await.unwrap();
		assert!(held.is_some(), "first acquire takes the lock");
		// A second attempt while the first is held is refused.
		assert!(
			try_acquire_lock(&path).await.unwrap().is_none(),
			"a concurrent run is locked out"
		);
		drop(held);
		// Released → acquirable again.
		assert!(try_acquire_lock(&path).await.unwrap().is_some());
	}

}
