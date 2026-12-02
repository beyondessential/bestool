//! The checks that grade the machine itself, usable without the daemon.
//!
//! Each check splits into a `gather` step, which reads the machine, and a
//! `grade` step, which turns the readings into a [`Check`]; `run` does both.
//! What depends on the consumer's own software (the paths it keeps data under,
//! the mounts it makes for containers, the subvolumes it keeps records of) is
//! passed in rather than chosen here, so every consumer grades the same way.
//!
//! A gather that cannot produce readings returns the check's outcome instead:
//! skipped when the check does not apply to this machine, broken when it does
//! but the readings could not be taken.
//!
//! spec: CHK-HST
//!
//! [`Check`]: crate::check::Check

#![expect(
	clippy::result_large_err,
	reason = "a gather that cannot take its readings returns the check's own outcome, once per sweep"
)]

use std::{
	fmt, io,
	path::{Path, PathBuf},
	process::Output,
	time::Duration,
};

use tokio::process::Command;

pub mod btrfs;
pub mod disk_encryption;
pub mod disk_free;
pub mod distrusted_roots;
pub mod inodes;
pub mod load;
pub mod memory;
pub mod munin;
pub mod tailscale_config;
pub mod time_sync;

#[cfg(any(target_os = "linux", test))]
pub(crate) mod mountinfo;
#[cfg(any(target_os = "linux", test))]
mod unit_file;

/// Whether `mount` is one of the mounts a consumer leaves out: it is named in
/// `excluded`, or sits under a directory named there.
///
/// spec: CHK-HST#inodes
pub fn is_excluded_mount(mount: &Path, excluded: &[PathBuf]) -> bool {
	excluded.iter().any(|dir| mount.starts_with(dir))
}

/// Whether this process is root (euid 0).
///
/// Asks the kernel via `geteuid()` rather than parsing `/proc/self/status`: the
/// daemon runs under a sandbox that can refuse `/proc`, and a failed read there
/// would wrongly read as "not root" — making the root daemon try to `sudo`.
#[cfg(target_os = "linux")]
fn is_root() -> bool {
	rustix::process::geteuid().is_root()
}

/// Build a command that runs `program` as root: directly when we already are,
/// else via `sudo -n`. Some checks read root-only interfaces — btrfs ioctls
/// (`device stats`), and the like — that see nothing as a normal user. The
/// alertd daemon runs the sweep as root (direct); an interactive `bestool tamanu
/// doctor` elevates instead of reporting blind. `-n` means it never waits on a
/// password prompt — with passwordless sudo it works, otherwise it fails fast
/// (and the check reports broken) rather than blocking on a tty the daemon
/// hasn't got.
#[cfg(target_os = "linux")]
fn privileged(program: &str) -> tokio::process::Command {
	if is_root() {
		tokio::process::Command::new(program)
	} else {
		let mut cmd = tokio::process::Command::new("sudo");
		cmd.arg("-n").arg(program);
		cmd
	}
}

/// How long a command a host check reads from has to answer. Generous against
/// the second or so a healthy `df` or `btrfs` takes; what it guards against is
/// a command that never answers, such as `df` on a stale network mount.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a timed-out command has to exit once asked to stop, before it is
/// killed.
const COMMAND_GRACE: Duration = Duration::from_secs(2);

/// Why [`output`] has no output to give.
#[derive(Debug)]
pub(crate) enum CommandError {
	/// The command could not be started, or its output could not be read.
	Io(io::Error),
	/// The command did not exit within its time, and was stopped.
	TimedOut(Duration),
}

impl fmt::Display for CommandError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Io(err) => err.fmt(f),
			Self::TimedOut(after) => write!(f, "did not answer within {}s", after.as_secs()),
		}
	}
}

/// Run `cmd` to completion and collect its output, stopping it if it has not
/// exited within [`COMMAND_TIMEOUT`], so a command that hangs cannot hold the
/// check (and with it the sweep) that asked.
pub(crate) async fn output(cmd: Command) -> Result<Output, CommandError> {
	output_within(cmd, COMMAND_TIMEOUT, COMMAND_GRACE).await
}

/// [`output`] with its time and grace given.
///
/// A command that runs out of time is first asked to stop with SIGTERM, which
/// `sudo` relays to the command it runs (see [`privileged`]), and killed if it
/// has still not exited by the end of `grace`. `sudo` cannot relay the kill,
/// which is why it is not the first resort. On Windows the command is
/// terminated at once.
async fn output_within(
	mut cmd: Command,
	timeout: Duration,
	grace: Duration,
) -> Result<Output, CommandError> {
	use std::process::Stdio;

	use tokio::io::{AsyncRead, AsyncReadExt};

	async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
		let mut buf = Vec::new();
		if let Some(mut pipe) = pipe {
			pipe.read_to_end(&mut buf).await?;
		}
		Ok(buf)
	}

	let mut child = cmd
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.kill_on_drop(true)
		.spawn()
		.map_err(CommandError::Io)?;
	let stdout = child.stdout.take();
	let stderr = child.stderr.take();
	let collected = async {
		let (status, stdout, stderr) =
			tokio::try_join!(child.wait(), read_all(stdout), read_all(stderr))?;
		Ok(Output {
			status,
			stdout,
			stderr,
		})
	};
	if let Ok(result) = tokio::time::timeout(timeout, collected).await {
		return result.map_err(CommandError::Io);
	}

	// Only while `try_wait` says the child is still running is it unreaped, and
	// its pid still its own rather than free to be reused.
	#[cfg(unix)]
	if let Ok(None) = child.try_wait()
		&& let Some(pid) = child
			.id()
			.and_then(|pid| rustix::process::Pid::from_raw(pid as _))
	{
		let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
		let _ = tokio::time::timeout(grace, child.wait()).await;
	}
	#[cfg(not(unix))]
	let _ = grace;

	// Dropping the child kills it if it is still running.
	Err(CommandError::TimedOut(timeout))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[cfg(target_os = "linux")]
	fn sh(script: &str) -> Command {
		let mut cmd = Command::new("sh");
		cmd.arg("-c").arg(script);
		cmd
	}

	/// Whether `pid` names a process that has not exited: absent from `/proc`,
	/// or left a zombie for the runtime to reap, both count as exited.
	#[cfg(target_os = "linux")]
	fn still_running(pid: &str) -> bool {
		std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
			!stat
				.rsplit_once(") ")
				.is_some_and(|(_, rest)| rest.starts_with('Z'))
		})
	}

	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn a_command_that_exits_gives_its_output_and_status() {
		let out = output(sh("echo out; echo err >&2; exit 3")).await.unwrap();
		assert_eq!(out.stdout, b"out\n");
		assert_eq!(out.stderr, b"err\n");
		assert_eq!(out.status.code(), Some(3));
	}

	#[tokio::test]
	async fn a_command_that_cannot_start_is_an_io_error() {
		let err = output(Command::new("bestool-no-such-program"))
			.await
			.unwrap_err();
		assert!(
			matches!(&err, CommandError::Io(e) if e.kind() == io::ErrorKind::NotFound),
			"{err:?}"
		);
	}

	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn a_command_that_hangs_is_asked_to_stop_after_its_time() {
		let dir = tempfile::tempdir().unwrap();
		let pidfile = dir.path().join("pid");
		let script = format!("echo $$ > {}; exec sleep 30", pidfile.display());

		let started = std::time::Instant::now();
		let err = output_within(
			sh(&script),
			Duration::from_millis(300),
			Duration::from_secs(10),
		)
		.await
		.unwrap_err();
		assert!(matches!(err, CommandError::TimedOut(_)), "{err:?}");
		assert!(started.elapsed() < Duration::from_secs(5));

		let pid = std::fs::read_to_string(&pidfile).unwrap();
		assert!(!still_running(pid.trim()));
	}

	#[cfg(target_os = "linux")]
	#[tokio::test]
	async fn a_command_that_ignores_being_asked_to_stop_is_killed() {
		let dir = tempfile::tempdir().unwrap();
		let pidfile = dir.path().join("pid");
		let script = format!(
			"trap '' TERM; echo $$ > {}; exec sleep 30",
			pidfile.display()
		);

		let started = std::time::Instant::now();
		let err = output_within(
			sh(&script),
			Duration::from_millis(300),
			Duration::from_millis(300),
		)
		.await
		.unwrap_err();
		assert!(matches!(err, CommandError::TimedOut(_)), "{err:?}");
		assert!(started.elapsed() < Duration::from_secs(5));

		let pid = std::fs::read_to_string(&pidfile).unwrap();
		let pid = pid.trim();
		let deadline = std::time::Instant::now() + Duration::from_secs(5);
		while still_running(pid) {
			assert!(std::time::Instant::now() < deadline, "{pid} still running");
			tokio::time::sleep(Duration::from_millis(20)).await;
		}
	}

	#[test]
	fn a_mount_is_excluded_by_its_own_path_or_a_directory_above_it() {
		let excluded = [
			PathBuf::from("/var/lib/docker"),
			PathBuf::from("/run/containerd"),
		];
		assert!(is_excluded_mount(Path::new("/var/lib/docker"), &excluded));
		assert!(is_excluded_mount(
			Path::new("/var/lib/docker/overlay2/abc/merged"),
			&excluded
		));
		assert!(!is_excluded_mount(
			Path::new("/var/lib/dockerish"),
			&excluded
		));
		assert!(!is_excluded_mount(Path::new("/"), &excluded));
	}
}
