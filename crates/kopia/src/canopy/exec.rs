//! Running kopia commands and reading what they print.

use std::{
	process::{Command, Stdio},
	sync::Arc,
	time::{Duration, Instant},
};

use bes_errors::Result;
use snafu::{ResultExt as _, whatever};
use tokio::io::AsyncReadExt as _;
use tracing::info;

use super::progress::ProgressCell;

/// Receives kopia's own human-readable progress lines (e.g. "8 hashed (800 MB),
/// uploaded 800 MB, 100%") as a snapshot uploads, so a caller can show them.
///
/// Called from the task reading kopia's output, so it must not block.
pub type ProgressLines = Arc<dyn Fn(&str) + Send + Sync>;

/// Parsed bits of a finished kopia `snapshot create --json` we report to Canopy.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SnapshotResult {
	pub id: Option<String>,
	pub bytes_uploaded: Option<i64>,
}

/// Create a transient directory for a throwaway kopia config (so the bucket and
/// password never persist on the device), ensuring the base temp dir exists
/// first. On Windows `%TEMP%` is often a per-session subdirectory
/// (`…\Temp\<session>`) that may not exist yet, and `tempfile` doesn't create the
/// parent — so create it here, or the tempdir fails with "path not found".
pub fn transient_config_dir() -> Result<tempfile::TempDir> {
	let base = std::env::temp_dir();
	std::fs::create_dir_all(&base)
		.with_whatever_context(|_| format!("creating temp dir {}", base.display()))?;
	tempfile::tempdir_in(&base).whatever_context("creating transient kopia config dir")
}

/// Run a kopia command with its stdout/stderr inherited, so kopia's own
/// progress display reaches the terminal (it stays silent when its output is a
/// pipe, as [`run_kopia`] leaves it). stdin is detached so kopia can't consume
/// the caller's prompts. Errors on a non-zero exit; the output the user already
/// saw stands in for a captured error message.
pub async fn run_kopia_visible(cmd: Command, what: &str) -> Result<()> {
	let status = tokio::process::Command::from(cmd)
		.stdin(Stdio::null())
		.status()
		.await
		.with_whatever_context(|_| format!("spawning kopia {what}"))?;
	if !status.success() {
		whatever!("kopia {what} failed ({status})");
	}
	Ok(())
}

/// Run a kopia command, returning its stdout on success.
pub async fn run_kopia(cmd: Command, what: &str) -> Result<String> {
	let output = tokio::process::Command::from(cmd)
		.output()
		.await
		.with_whatever_context(|_| format!("spawning kopia {what}"))?;
	if !output.status.success() {
		let stderr = String::from_utf8_lossy(&output.stderr);
		whatever!("kopia {what} failed: {}", stderr.trim());
	}
	Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Run a kopia command, streaming its progress lines to `lines` as they arrive
/// (kopia writes progress to stderr, `\r`-separated), and returning its stdout.
pub(super) async fn run_kopia_streaming(
	cmd: Command,
	what: &str,
	lines: Option<ProgressLines>,
	cell: &Arc<ProgressCell>,
) -> Result<String> {
	let mut child = tokio::process::Command::from(cmd)
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.spawn()
		.with_whatever_context(|_| format!("spawning kopia {what}"))?;
	let mut stdout = child.stdout.take().expect("piped stdout");
	let mut stderr = child.stderr.take().expect("piped stderr");

	// Read stderr concurrently, splitting on `\r`/`\n` (kopia updates its progress
	// line with carriage returns), forwarding progress lines and keeping the lot
	// for an error message.
	let cell = cell.clone();
	let stderr_task = tokio::spawn(async move {
		let mut captured = String::new();
		let mut buf = [0u8; 4096];
		let mut segment = Vec::new();
		// Throttle journal logging: kopia rewrites its progress line many times a
		// second, but the journal only wants an occasional heartbeat.
		let mut last_log: Option<Instant> = None;
		while let Ok(n) = stderr.read(&mut buf).await {
			if n == 0 {
				break;
			}
			for &byte in &buf[..n] {
				if byte == b'\r' || byte == b'\n' {
					flush_progress_segment(
						&mut segment,
						&mut captured,
						lines.as_deref(),
						&cell,
						&mut last_log,
					);
				} else {
					segment.push(byte);
				}
			}
		}
		flush_progress_segment(
			&mut segment,
			&mut captured,
			lines.as_deref(),
			&cell,
			&mut last_log,
		);
		captured
	});

	let mut out = String::new();
	stdout
		.read_to_string(&mut out)
		.await
		.with_whatever_context(|_| format!("reading kopia {what} stdout"))?;
	let status = child
		.wait()
		.await
		.with_whatever_context(|_| format!("waiting for kopia {what}"))?;
	let captured = stderr_task.await.unwrap_or_default();

	if !status.success() {
		whatever!("kopia {what} failed: {}", captured.trim());
	}
	Ok(out)
}

/// How often a kopia progress line is logged to the journal. Progress also goes
/// to the lines callback unthrottled; this only paces the journal heartbeat.
const PROGRESS_LOG_INTERVAL: Duration = Duration::from_secs(30);

fn flush_progress_segment(
	segment: &mut Vec<u8>,
	captured: &mut String,
	lines: Option<&(dyn Fn(&str) + Send + Sync)>,
	cell: &ProgressCell,
	last_log: &mut Option<Instant>,
) {
	if segment.is_empty() {
		return;
	}
	let line = String::from_utf8_lossy(segment).trim().to_string();
	segment.clear();
	if line.is_empty() {
		return;
	}
	captured.push_str(&line);
	captured.push('\n');
	// kopia's progress line carries these counters; other stderr lines (e.g.
	// maintenance) aren't progress and aren't forwarded. A parseable line also
	// updates the cell the Canopy reporter samples — gated separately so a format
	// drift that defeats the parser still leaves the local display working.
	if line.contains("hashing") || line.contains("hashed") || line.contains("uploaded") {
		if let Some(parsed) = crate::progress::parse_progress(&line) {
			cell.set_kopia(line.clone(), parsed);
		}
		let now = Instant::now();
		if last_log.is_none_or(|prev| now.duration_since(prev) >= PROGRESS_LOG_INTERVAL) {
			info!(progress = %line, "kopia upload progress");
			*last_log = Some(now);
		}
		if let Some(lines) = lines {
			lines(&line);
		}
	}
}

/// Best-effort extraction of the snapshot id and uploaded bytes from
/// `kopia snapshot create --json` output.
pub(super) fn parse_snapshot_output(stdout: &str) -> SnapshotResult {
	let Ok(value) = serde_json::from_str::<serde_json::Value>(stdout.trim()) else {
		return SnapshotResult::default();
	};
	let id = value
		.get("id")
		.and_then(|v| v.as_str())
		.map(|s| s.to_owned());
	// `snapshot create --json` strips the whole `stats` object (kopia only emits it
	// under `--json-verbose`), so the size lives in the root directory summary
	// (`rootEntry.summ.size`), which is always present. It equals `stats.totalSize`
	// for a complete snapshot (both sum every file once); fall back to it for the
	// verbose form.
	let bytes_uploaded = value
		.get("rootEntry")
		.and_then(|r| r.get("summ"))
		.and_then(|s| s.get("size"))
		.and_then(serde_json::Value::as_i64)
		.or_else(|| {
			value
				.get("stats")
				.and_then(|s| s.get("totalSize"))
				.and_then(serde_json::Value::as_i64)
		});
	SnapshotResult { id, bytes_uploaded }
}

#[cfg(test)]
mod tests {
	use std::sync::Mutex;

	use super::*;

	#[test]
	fn flush_forwards_only_progress_lines() {
		let seen = Arc::new(Mutex::new(Vec::<String>::new()));
		let sink = seen.clone();
		let lines: ProgressLines = Arc::new(move |line| sink.lock().unwrap().push(line.to_owned()));
		let cell = ProgressCell::default();
		let mut captured = String::new();
		let mut last_log = None;

		// A kopia progress update is forwarded and updates the cell…
		let mut seg =
			b" * 8 hashing, 8 hashed (800 MB), 0 cached (0 B), uploaded 800 MB, estimating..."
				.to_vec();
		flush_progress_segment(
			&mut seg,
			&mut captured,
			Some(lines.as_ref()),
			&cell,
			&mut last_log,
		);
		// …an ordinary stderr line (e.g. maintenance) is not.
		let mut seg = b"Finished full maintenance.".to_vec();
		flush_progress_segment(
			&mut seg,
			&mut captured,
			Some(lines.as_ref()),
			&cell,
			&mut last_log,
		);

		let seen = seen.lock().unwrap();
		assert_eq!(seen.len(), 1);
		assert!(seen[0].contains("uploaded"));
		// Both lines are retained for error context.
		assert!(captured.contains("Finished full maintenance."));
		// The progress line's counters reached the cell.
		assert_eq!(cell.taken_at(), None);
	}

	#[test]
	fn parse_snapshot_output_extracts_id_and_bytes() {
		let out = r#"{"id":"abc123","stats":{"totalSize":987654},"rootEntry":{}}"#;
		assert_eq!(
			parse_snapshot_output(out),
			SnapshotResult {
				id: Some("abc123".to_owned()),
				bytes_uploaded: Some(987654),
			}
		);
	}

	#[test]
	fn parse_snapshot_output_prefers_root_summary_size() {
		// The real `--json` output has no `stats` (kopia strips it); the size comes
		// from the root summary. When both are present, the root summary wins.
		let out = r#"{"id":"x","stats":{"totalSize":10},"rootEntry":{"summ":{"size":987654}}}"#;
		assert_eq!(
			parse_snapshot_output(out),
			SnapshotResult {
				id: Some("x".to_owned()),
				bytes_uploaded: Some(987654),
			}
		);
	}

	#[test]
	fn parse_snapshot_output_tolerates_missing_fields_and_garbage() {
		assert_eq!(parse_snapshot_output("not json"), SnapshotResult::default());
		assert_eq!(
			parse_snapshot_output(r#"{"id":"x"}"#),
			SnapshotResult {
				id: Some("x".to_owned()),
				bytes_uploaded: None,
			}
		);
	}
}
