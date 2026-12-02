//! Retrying the refusals Canopy sends while it rotates a repository passphrase.
//!
//! While a group's passphrase rotates, Canopy refuses `/backup-target` and
//! `/backup-credentials` with a 503 whose problem type is
//! `/errors/backup-rotation-in-progress`, and a machine agent is expected to
//! wait and try again rather than fail its run.
//!
//! spec: BAK

use std::{future::Future, time::Duration};

use bestool_canopy::Error;
use tokio::time::{Instant, sleep};
use tracing::info;

/// The problem type Canopy answers with while a passphrase rotation is under way.
const ROTATION_PROBLEM: &str = "backup-rotation-in-progress";

/// How long to keep retrying a rotation refusal, and how long to wait between tries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RotationRetry {
	/// Give up, surfacing the refusal, once Canopy has answered this way for this long.
	pub give_up_after: Duration,
	/// The wait before the first retry. Each later wait is double the last.
	pub first_wait: Duration,
	/// The longest single wait.
	pub max_wait: Duration,
}

impl Default for RotationRetry {
	fn default() -> Self {
		Self {
			give_up_after: Duration::from_secs(60 * 60),
			first_wait: Duration::from_secs(5),
			max_wait: Duration::from_secs(5 * 60),
		}
	}
}

/// Whether `err` is Canopy refusing because a passphrase rotation is in progress.
pub fn is_rotation_in_progress(err: &Error) -> bool {
	let Some(http) = err.http() else {
		return false;
	};
	if http.status.as_u16() != 503 {
		return false;
	}
	serde_json::from_slice::<serde_json::Value>(&http.body)
		.ok()
		.and_then(|doc| doc.get("type")?.as_str().map(str::to_owned))
		.is_some_and(|ty| ty.ends_with(ROTATION_PROBLEM))
}

impl RotationRetry {
	/// Run `op`, retrying it while Canopy refuses it for a rotation in progress.
	///
	/// Any other error is returned at once, and so is a rotation refusal once
	/// `give_up_after` has passed since the first one.
	pub async fn run<T, F, Fut>(&self, what: &str, mut op: F) -> Result<T, Error>
	where
		F: FnMut() -> Fut,
		Fut: Future<Output = Result<T, Error>>,
	{
		let mut wait = self.first_wait;
		let mut first_refused: Option<Instant> = None;
		loop {
			let err = match op().await {
				Ok(value) => return Ok(value),
				Err(err) if is_rotation_in_progress(&err) => err,
				Err(err) => return Err(err),
			};
			let since = *first_refused.get_or_insert_with(Instant::now);
			let remaining = self.give_up_after.saturating_sub(since.elapsed());
			if remaining.is_zero() {
				return Err(err);
			}
			let pause = wait.min(remaining);
			info!(what, wait = ?pause, "canopy is rotating the repository passphrase; retrying");
			sleep(pause).await;
			wait = (wait * 2).min(self.max_wait);
		}
	}
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicUsize, Ordering};

	use bestool_canopy::CanopyHttpError;

	use super::*;

	fn refusal(status: u16, ty: &str) -> Error {
		Error::Http(CanopyHttpError {
			status: http_status(status),
			path: "/backup-target".into(),
			body: format!(r#"{{"type":"{ty}","title":"t","status":{status}}}"#).into(),
		})
	}

	fn http_status(code: u16) -> bestool_canopy::http::StatusCode {
		bestool_canopy::http::StatusCode::from_u16(code).unwrap()
	}

	fn rotating() -> Error {
		refusal(503, "/errors/backup-rotation-in-progress")
	}

	#[test]
	fn recognises_only_the_rotation_refusal() {
		assert!(is_rotation_in_progress(&rotating()));
		assert!(!is_rotation_in_progress(&refusal(503, "/errors/other")));
		assert!(!is_rotation_in_progress(&refusal(
			500,
			"/errors/backup-rotation-in-progress"
		)));
	}

	#[tokio::test(start_paused = true)]
	async fn retries_a_rotation_refusal_until_it_clears() {
		let calls = AtomicUsize::new(0);
		let out = RotationRetry::default()
			.run("test", || async {
				if calls.fetch_add(1, Ordering::SeqCst) < 3 {
					Err(rotating())
				} else {
					Ok(7)
				}
			})
			.await
			.unwrap();
		assert_eq!(out, 7);
		assert_eq!(calls.load(Ordering::SeqCst), 4);
	}

	#[tokio::test(start_paused = true)]
	async fn gives_up_after_the_bound() {
		let calls = AtomicUsize::new(0);
		let policy = RotationRetry {
			give_up_after: Duration::from_secs(60),
			first_wait: Duration::from_secs(10),
			max_wait: Duration::from_secs(20),
		};
		let err = policy
			.run::<(), _, _>("test", || async {
				calls.fetch_add(1, Ordering::SeqCst);
				Err(rotating())
			})
			.await
			.unwrap_err();
		assert!(is_rotation_in_progress(&err));
		// Waits of 10, 20, 20, 10 fill the minute.
		assert_eq!(calls.load(Ordering::SeqCst), 5);
	}

	#[tokio::test(start_paused = true)]
	async fn other_errors_return_at_once() {
		let calls = AtomicUsize::new(0);
		let err = RotationRetry::default()
			.run::<(), _, _>("test", || async {
				calls.fetch_add(1, Ordering::SeqCst);
				Err(refusal(500, "/errors/boom"))
			})
			.await
			.unwrap_err();
		assert_eq!(err.status().map(|s| s.as_u16()), Some(500));
		assert_eq!(calls.load(Ordering::SeqCst), 1);
	}
}
