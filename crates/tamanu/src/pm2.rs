//! pm2 discovery. pm2 only runs on Windows in our deployments, but this
//! module compiles cross-platform — on non-Windows targets it's effectively
//! dead code, which keeps the doctor check's supervisor switch simple.
//!
//! Two paths into a process list:
//!
//! 1. Invoke the `pm2` CLI (`pm2 jlist`). We prefer deriving the invocation
//!    from the running God daemon — its own `node` plus the same pm2 module's
//!    `bin/pm2` — which works even when the querying process runs as an account
//!    (e.g. the LocalSystem alertd service) with neither pm2 nor node on PATH
//!    and no npm-global install of its own. Otherwise we locate a `pm2.cmd` /
//!    `pm2.bat` launcher: Command::new on Windows doesn't apply PATHEXT, so we
//!    try those explicitly, then probe common npm-global install locations
//!    (including other users' profiles) for hosts where the npm bin directory
//!    isn't on PATH.
//! 2. If the CLI isn't reachable, read `PM2_HOME/dump.pm2` directly and
//!    cross-reference each entry's pid file under `PM2_HOME/pids/` against
//!    the OS process list. This bypasses pm2 entirely.
//!
//! Fallback (2) is degraded vs (1): it only sees processes that were in the
//! list at the last `pm2 save`. Tamanu deployments save their pm2 config at
//! install time and rarely mutate it afterwards, so in practice the dump
//! reflects the current intent.

use std::{
	ffi::OsString,
	io,
	path::{Path, PathBuf},
	process::{Command, ExitStatus},
	sync::atomic::{AtomicBool, Ordering},
};

use serde::Deserialize;
use serde_json::Value;
use snafu::{ResultExt as _, Snafu, ensure};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tracing::debug;

/// Why restarting pm2 processes failed.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("running pm2 stop"))]
	SpawnStop { source: io::Error },
	#[snafu(display("pm2 stop failed: {status}"))]
	Stop { status: ExitStatus },
	#[snafu(display("running pm2 start"))]
	SpawnStart { source: io::Error },
	#[snafu(display("pm2 start failed: {status}"))]
	Start { status: ExitStatus },
}

/// Environment variable override for the pm2 CLI to invoke. If set, this is
/// tried first ahead of any auto-discovery.
const PM2_COMMAND_ENV: &str = "BESTOOL_PM2_COMMAND";

/// Whether pm2 invocations should break out of the calling process's Windows job
/// object. See [`allow_job_breakaway`].
static JOB_BREAKAWAY: AtomicBool = AtomicBool::new(false);

/// Opt every subsequent pm2 invocation out of the caller's Windows job object.
///
/// A host that confines its children to its own lifetime (the alertd daemon puts
/// itself in a kill-on-close job so backup helpers can't outlive it) must not
/// capture pm2: the CLI is connect-or-launch, so a `pm2 jlist` that can't reach
/// the God daemon starts one, and a daemon launched inside that job dies — with
/// every Tamanu process it supervises — the moment the host exits.
///
/// Off by default, and deliberately opt-in: `CREATE_BREAKAWAY_FROM_JOB` fails the
/// spawn outright inside a job that lacks `JOB_OBJECT_LIMIT_BREAKAWAY_OK`, so it
/// is only safe for a caller that set that limit on a job of its own. Callers
/// outside any job (the `bestool tamanu` CLI) leave it alone.
pub fn allow_job_breakaway() {
	JOB_BREAKAWAY.store(true, Ordering::Relaxed);
}

/// `CreateProcess` flag that starts the child outside the parent's job object.
#[cfg(windows)]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Build a command for a pm2 executable, breaking out of the caller's job object
/// when the host opted in via [`allow_job_breakaway`].
fn pm2_command(program: impl AsRef<Path>) -> Command {
	let mut cmd = Command::new(program.as_ref());
	apply_job_breakaway(&mut cmd);
	cmd
}

#[cfg(windows)]
fn apply_job_breakaway(cmd: &mut Command) {
	use std::os::windows::process::CommandExt as _;

	if JOB_BREAKAWAY.load(Ordering::Relaxed) {
		cmd.creation_flags(CREATE_BREAKAWAY_FROM_JOB);
	}
}

#[cfg(not(windows))]
fn apply_job_breakaway(_cmd: &mut Command) {}

#[derive(Clone, Debug)]
pub struct PmProc {
	pub name: String,
	pub pm_id: Option<i64>,
	pub running: bool,
	/// The OS process id, where pm2 knows one. `None` for a stopped process,
	/// and for one whose pid file could not be read on the dump fallback.
	///
	/// Carried so a caller can read the process's own resource usage from the
	/// OS rather than from pm2's `monit` block, which reports an instantaneous
	/// CPU percentage where the OS reports the cumulative time a rate can be
	/// derived from.
	pub pid: Option<u32>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Source {
	Cli,
	Dump,
	/// No pm2 daemon is running: the list is the saved `dump.pm2` with every
	/// entry marked not running. Authoritative, unlike [`Source::Dump`].
	NoDaemon,
}

impl Source {
	pub fn as_str(self) -> &'static str {
		match self {
			Source::Cli => "cli",
			Source::Dump => "dump",
			Source::NoDaemon => "no_daemon",
		}
	}
}

/// Discover pm2-managed processes without ever starting pm2.
///
/// The pm2 CLI is connect-or-launch: any invocation, even `jlist` or the
/// `--version` probe in [`find_command`], starts a God daemon when it can't
/// reach one. Run from the alertd service at boot, that races the pm2 service:
/// concurrent probes can each launch a daemon, the probe that launched one can
/// hang for the daemon's lifetime, and a daemon that wins never resurrects
/// Tamanu. So the CLI is only invoked when a daemon is already running;
/// otherwise the saved `dump.pm2` is returned with everything marked down
/// ([`Source::NoDaemon`]).
///
/// With a daemon running, tries the CLI first and falls back to reading
/// `PM2_HOME/dump.pm2` plus pid files if that fails ([`Source::Dump`]).
pub fn list() -> Result<(Vec<PmProc>, Source), String> {
	list_with(daemon_running(), list_via_cli, list_via_dump)
}

/// [`list`] with its side effects injected: whether a daemon is running, the
/// CLI listing (which launches a daemon if none is running), and the dump
/// listing.
fn list_with(
	daemon_running: bool,
	cli: impl FnOnce() -> Result<Vec<PmProc>, String>,
	dump: impl Fn() -> Result<Vec<PmProc>, String>,
) -> Result<(Vec<PmProc>, Source), String> {
	if !daemon_running {
		debug!("no pm2 daemon running, not invoking the pm2 CLI");
		let procs = dump()
			.map(|procs| {
				procs
					.into_iter()
					.map(|p| PmProc {
						running: false,
						pid: None,
						..p
					})
					.collect()
			})
			.unwrap_or_default();
		return Ok((procs, Source::NoDaemon));
	}

	match cli() {
		Ok(procs) => Ok((procs, Source::Cli)),
		Err(cli_err) => {
			debug!(%cli_err, "pm2 CLI unreachable, falling back to dump.pm2");
			match dump() {
				Ok(procs) => Ok((procs, Source::Dump)),
				Err(dump_err) => Err(format!(
					"could not list pm2 processes: cli: {cli_err}; dump: {dump_err}"
				)),
			}
		}
	}
}

/// A resolved way to invoke the pm2 CLI: a program plus any leading arguments
/// (e.g. `node <module>/bin/pm2`) that precede the pm2 subcommand.
#[derive(Clone, Debug)]
struct Pm2Invocation {
	program: PathBuf,
	prefix_args: Vec<PathBuf>,
}

impl Pm2Invocation {
	fn command(&self) -> Command {
		let mut cmd = pm2_command(&self.program);
		cmd.args(&self.prefix_args);
		cmd
	}

	fn describe(&self) -> String {
		let mut parts = vec![self.program.display().to_string()];
		parts.extend(self.prefix_args.iter().map(|p| p.display().to_string()));
		parts.join(" ")
	}
}

/// Resolve how to invoke pm2. Prefers deriving the invocation from the running
/// God daemon, which yields both a working `node` binary and the exact pm2
/// module — sidestepping PATH and per-user install-location problems. In our
/// Windows deployments pm2 is installed under an operator's per-user npm-global
/// directory, but the alertd service runs as LocalSystem, whose own profile has
/// no such install and whose PATH lacks both pm2 and node; the daemon-derived
/// invocation works regardless. Falls back to a discovered pm2 launcher script.
fn resolve_invocation() -> Option<Pm2Invocation> {
	daemon_derived_invocation().or_else(|| {
		find_command().map(|program| Pm2Invocation {
			program,
			prefix_args: Vec::new(),
		})
	})
}

/// Find the running pm2 God daemon and derive an invocation from it: its own
/// `node` executable plus the `bin/pm2` entry point of the same pm2 module.
/// Because the daemon is already alive, the resulting CLI connects to it rather
/// than risking spawning a competing daemon.
fn daemon_derived_invocation() -> Option<Pm2Invocation> {
	let mut sys = System::new();
	sys.refresh_processes_specifics(
		ProcessesToUpdate::All,
		false,
		ProcessRefreshKind::nothing()
			.with_cmd(UpdateKind::Always)
			.with_exe(UpdateKind::Always),
	);
	for proc in sys.processes().values() {
		let Some(module) = proc.cmd().iter().find_map(pm2_module_from_daemon_arg) else {
			continue;
		};
		let pm2_bin = module.join("bin").join("pm2");
		if !pm2_bin.is_file() {
			continue;
		}
		let node = proc
			.exe()
			.map(Path::to_path_buf)
			.unwrap_or_else(|| PathBuf::from("node"));
		return Some(Pm2Invocation {
			program: node,
			prefix_args: vec![pm2_bin],
		});
	}
	None
}

/// The fixed named pipe every pm2 God daemon on Windows serves its RPC on.
const RPC_PIPE_NAME: &str = "rpc.sock";

/// Whether a pm2 God daemon is running, so a pm2 CLI call would connect to it
/// rather than launch one.
///
/// On Windows every daemon listens on `\\.\pipe\rpc.sock`, whether it is a
/// `Daemon.js` process or hosted inside pm2-windows-service's `service.js` (no
/// `Daemon.js` at all), and the CLI launches a daemon exactly when it can't
/// connect there. So the pipe's presence is the answer, and a stray `Daemon.js`
/// that never bound the pipe correctly counts as not running.
///
/// Where the pipe can't be listed, and on other platforms, falls back to
/// process heuristics: a `<module>/lib/Daemon.js` command line, or a
/// `pm2.pid` under a PM2_HOME candidate naming a live node process.
pub fn daemon_running() -> bool {
	daemon_running_from(rpc_pipe_listed(), daemon_process_running)
}

/// The pipe listing decides whenever it could be read; the process heuristics
/// are consulted only when it couldn't.
fn daemon_running_from(rpc_pipe: Option<bool>, processes: impl FnOnce() -> bool) -> bool {
	rpc_pipe.unwrap_or_else(processes)
}

/// `None` when the pipe namespace can't be listed.
#[cfg(windows)]
fn rpc_pipe_listed() -> Option<bool> {
	// Listing `\\.\pipe\` reads pipe names without connecting to any; opening
	// the pipe to probe it would take one of the daemon's connection instances.
	let entries = std::fs::read_dir(r"\\.\pipe\").ok()?;
	Some(lists_rpc_pipe(
		entries.filter_map(Result::ok).map(|e| e.file_name()),
	))
}

#[cfg(not(windows))]
fn rpc_pipe_listed() -> Option<bool> {
	None
}

#[cfg_attr(
	all(not(windows), not(test)),
	expect(dead_code, reason = "pm2's RPC is a named pipe only on Windows")
)]
fn lists_rpc_pipe(names: impl IntoIterator<Item = OsString>) -> bool {
	names.into_iter().any(|name| {
		name.to_str()
			.is_some_and(|n| n.eq_ignore_ascii_case(RPC_PIPE_NAME))
	})
}

fn daemon_process_running() -> bool {
	let mut sys = System::new();
	sys.refresh_processes_specifics(
		ProcessesToUpdate::All,
		false,
		ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
	);
	let daemon_pids: Vec<u32> = pm2_home_candidates()
		.iter()
		.filter_map(|home| read_daemon_pid(home))
		.collect();
	daemon_process_among(
		sys.processes().values().map(|p| p.cmd()),
		&daemon_pids,
		|pid| {
			sys.process(Pid::from_u32(pid))
				.map(|p| p.name().to_string_lossy().into_owned())
		},
	)
}

/// Whether any command line is a pm2 daemon's, or any `pm2.pid` pid is a live
/// node process (`process_name` gives a live pid's name, `None` if dead).
fn daemon_process_among<'a>(
	cmdlines: impl IntoIterator<Item = &'a [OsString]>,
	daemon_pids: &[u32],
	process_name: impl Fn(u32) -> Option<String>,
) -> bool {
	cmdlines
		.into_iter()
		.any(|cmd| cmd.iter().any(|a| pm2_module_from_daemon_arg(a).is_some()))
		|| daemon_pids
			.iter()
			.any(|&pid| process_name(pid).is_some_and(|n| is_node_process_name(&n)))
}

fn read_daemon_pid(home: &Path) -> Option<u32> {
	std::fs::read_to_string(home.join("pm2.pid"))
		.ok()?
		.trim()
		.parse()
		.ok()
}

/// Guards the pid-file check against a stale `pm2.pid` whose pid has since
/// been reused by an unrelated process.
fn is_node_process_name(name: &str) -> bool {
	let name = name.to_ascii_lowercase();
	name == "node" || name == "node.exe"
}

/// If `arg` is the path of pm2's daemon entry point (`<module>/lib/Daemon.js`),
/// return the pm2 module root (`<module>`). Matches case-insensitively and
/// tolerates either path separator.
fn pm2_module_from_daemon_arg(arg: &OsString) -> Option<PathBuf> {
	const DAEMON_SUFFIX: &str = "/lib/daemon.js";
	let s = arg.to_str()?;
	let normalised = s.to_ascii_lowercase().replace('\\', "/");
	if !normalised.ends_with(&format!("/pm2{DAEMON_SUFFIX}")) {
		return None;
	}
	// Strip the trailing `/lib/Daemon.js` (byte length is preserved by the
	// ASCII-only normalisation) to leave `<module>`, keeping the original
	// separators. Done by string, not `Path`, so a Windows path parses the same
	// regardless of the host OS's separator.
	Some(PathBuf::from(&s[..s.len() - DAEMON_SUFFIX.len()]))
}

/// Locate a usable pm2 CLI executable. Order of probes:
///
/// 1. `BESTOOL_PM2_COMMAND` env var, if set.
/// 2. `pm2.cmd` / `pm2.bat` via PATH (Command::new doesn't expand PATHEXT).
/// 3. Common npm-global install locations.
pub fn find_command() -> Option<PathBuf> {
	if let Ok(p) = std::env::var(PM2_COMMAND_ENV) {
		let path = PathBuf::from(&p);
		if probe(&path) {
			return Some(path);
		}
	}

	for name in ["pm2.cmd", "pm2.bat"] {
		let path = PathBuf::from(name);
		if probe(&path) {
			return Some(path);
		}
	}

	candidate_install_paths().into_iter().find(|c| probe(c))
}

/// Resolve how to invoke pm2, as a program plus any leading arguments that
/// precede the pm2 subcommand (e.g. `node <module>/bin/pm2`). Prefer this over
/// building a command from a bare path: it applies the same daemon-derived
/// resolution as [`list`], so it works from a LocalSystem context where neither
/// pm2 nor node is on PATH. Falls back to bare `pm2` when nothing is found.
///
/// Returned as parts rather than a [`Command`] so callers can build either a
/// [`std::process::Command`] (via [`command`]) or a `tokio::process::Command`.
pub fn invocation() -> (PathBuf, Vec<PathBuf>) {
	resolve_invocation()
		.map(|inv| (inv.program, inv.prefix_args))
		.unwrap_or_else(|| (PathBuf::from("pm2"), Vec::new()))
}

pub fn command() -> Command {
	let (program, prefix_args) = invocation();
	let mut cmd = pm2_command(program);
	cmd.args(prefix_args);
	cmd
}

/// Restart a batch of pm2 processes: stop → brief pause → start.
///
/// `pm2 restart` has been observed to occasionally leak the previous node
/// process — it drops out of `pm2 list` but keeps holding the TCP port, so the
/// replacement fails to bind or runs beside the zombie. An explicit stop, a ~1s
/// pause for the old process to release its handles, then a start avoids that.
/// No-op for an empty slice.
pub fn restart_targets(targets: &[String]) -> Result<(), Error> {
	if targets.is_empty() {
		return Ok(());
	}
	let stop = command()
		.arg("stop")
		.args(targets)
		.status()
		.context(SpawnStopSnafu)?;
	ensure!(stop.success(), StopSnafu { status: stop });
	std::thread::sleep(std::time::Duration::from_secs(1));
	let start = command()
		.arg("start")
		.args(targets)
		.status()
		.context(SpawnStartSnafu)?;
	ensure!(start.success(), StartSnafu { status: start });
	Ok(())
}

fn probe(path: &Path) -> bool {
	pm2_command(path)
		.arg("--version")
		.output()
		.map(|o| o.status.success())
		.unwrap_or(false)
}

fn candidate_install_paths() -> Vec<PathBuf> {
	let mut out = Vec::new();
	let pm2 = |dir: PathBuf| dir.join("pm2.cmd");
	if let Ok(appdata) = std::env::var("APPDATA") {
		out.push(pm2(PathBuf::from(&appdata).join("npm")));
	}
	if let Ok(userprofile) = std::env::var("USERPROFILE") {
		out.push(pm2(PathBuf::from(&userprofile)
			.join("AppData")
			.join("Roaming")
			.join("npm")));
	}
	// The alertd service runs as LocalSystem, whose profile has no npm-global
	// install; scan every user profile's npm-global bin to find the pm2 an
	// operator installed under their own account.
	out.extend(other_user_npm_pm2_cmds());
	if let Ok(pf) = std::env::var("ProgramFiles") {
		out.push(pm2(PathBuf::from(&pf).join("nodejs")));
	}
	if let Ok(pf86) = std::env::var("ProgramFiles(x86)") {
		out.push(pm2(PathBuf::from(&pf86).join("nodejs")));
	}
	// Standalone install layout some Tamanu Windows hosts use:
	out.push(PathBuf::from(r"C:\pm2\pm2.cmd"));
	out
}

/// `pm2.cmd` under each user profile's npm-global bin
/// (`%SystemDrive%\Users\<user>\AppData\Roaming\npm\pm2.cmd`). Lets a process
/// running as one account (e.g. LocalSystem) find a pm2 installed under
/// another's per-user npm-global directory.
fn other_user_npm_pm2_cmds() -> Vec<PathBuf> {
	let drive = std::env::var("SystemDrive").unwrap_or_else(|_| r"C:".to_string());
	let users = PathBuf::from(format!(r"{drive}\Users"));
	let Ok(entries) = std::fs::read_dir(&users) else {
		return Vec::new();
	};
	entries
		.filter_map(Result::ok)
		.map(|e| {
			e.path()
				.join("AppData")
				.join("Roaming")
				.join("npm")
				.join("pm2.cmd")
		})
		.collect()
}

fn list_via_cli() -> Result<Vec<PmProc>, String> {
	let inv = resolve_invocation().ok_or_else(|| "pm2 not found".to_string())?;
	let output = inv
		.command()
		.arg("jlist")
		.output()
		.map_err(|e| format!("running {}: {e}", inv.describe()))?;
	if !output.status.success() {
		return Err(format!(
			"{} jlist failed: {}",
			inv.describe(),
			String::from_utf8_lossy(&output.stderr).trim()
		));
	}
	let parsed: Value =
		serde_json::from_slice(&output.stdout).map_err(|e| format!("parse jlist: {e}"))?;
	let mut out = Vec::new();
	let Some(procs) = parsed.as_array() else {
		return Ok(out);
	};
	for p in procs {
		let Some(name) = p["name"].as_str() else {
			continue;
		};
		let state = p["pm2_env"]["status"].as_str().unwrap_or("unknown");
		let pm_id = p["pm_id"].as_i64();
		out.push(PmProc {
			name: name.to_string(),
			pm_id,
			running: state == "online",
			pid: p["pid"].as_u64().and_then(|p| u32::try_from(p).ok()),
		});
	}
	Ok(out)
}

/// Candidate locations for PM2_HOME, in priority order. The env var wins; then
/// the `C:\pm2` standalone layout some Tamanu Windows hosts use; then the
/// per-user default `$HOME/.pm2` (i.e. `%USERPROFILE%\.pm2` on Windows).
pub fn pm2_home_candidates() -> Vec<PathBuf> {
	let mut out = Vec::new();
	if let Ok(h) = std::env::var("PM2_HOME") {
		out.push(PathBuf::from(h));
	}
	out.push(PathBuf::from(r"C:\pm2"));
	if let Some(home) = dirs::home_dir() {
		out.push(home.join(".pm2"));
	}
	out
}

fn list_via_dump() -> Result<Vec<PmProc>, String> {
	list_via_dump_in(&pm2_home_candidates())
}

fn list_via_dump_in(candidates: &[PathBuf]) -> Result<Vec<PmProc>, String> {
	if candidates.is_empty() {
		return Err("no PM2_HOME candidate locations".to_string());
	}
	let mut errs = Vec::new();
	for home in candidates {
		if !home.join("dump.pm2").is_file() {
			continue;
		}
		match list_via_dump_at(home) {
			Ok(procs) => return Ok(procs),
			Err(e) => errs.push(format!("{}: {e}", home.display())),
		}
	}
	if errs.is_empty() {
		Err(format!(
			"no dump.pm2 found in any of: {}",
			candidates
				.iter()
				.map(|p| p.display().to_string())
				.collect::<Vec<_>>()
				.join(", ")
		))
	} else {
		Err(errs.join("; "))
	}
}

fn list_via_dump_at(home: &Path) -> Result<Vec<PmProc>, String> {
	let entries = read_dump(home)?;
	if entries.is_empty() {
		return Ok(Vec::new());
	}

	let mut sys = System::new();
	sys.refresh_processes_specifics(ProcessesToUpdate::All, false, ProcessRefreshKind::nothing());

	let mut out = Vec::new();
	for entry in entries {
		let pid = read_pid_file(home, &entry.name, entry.pm_id);
		let running = pid
			.map(|p| sys.process(Pid::from_u32(p)).is_some())
			.unwrap_or(false);
		out.push(PmProc {
			name: entry.name,
			pm_id: entry.pm_id,
			running,
			pid: running.then_some(pid).flatten(),
		});
	}
	Ok(out)
}

#[derive(Debug, Clone, Deserialize)]
struct DumpEntry {
	name: String,
	#[serde(default)]
	pm_id: Option<i64>,
	#[serde(default)]
	pm_out_log_path: Option<String>,
	#[serde(default)]
	pm_err_log_path: Option<String>,
	#[serde(default)]
	pm2_env: Option<DumpEntryEnv>,
}

/// pm2 stores log paths under `pm2_env` in jlist output and sometimes also at
/// the top level in `dump.pm2` (varies by version), so we look in both.
#[derive(Debug, Clone, Deserialize)]
struct DumpEntryEnv {
	#[serde(default)]
	pm_out_log_path: Option<String>,
	#[serde(default)]
	pm_err_log_path: Option<String>,
}

impl DumpEntry {
	fn out_log(&self) -> Option<&str> {
		self.pm_out_log_path.as_deref().or_else(|| {
			self.pm2_env
				.as_ref()
				.and_then(|e| e.pm_out_log_path.as_deref())
		})
	}
	fn err_log(&self) -> Option<&str> {
		self.pm_err_log_path.as_deref().or_else(|| {
			self.pm2_env
				.as_ref()
				.and_then(|e| e.pm_err_log_path.as_deref())
		})
	}
}

fn read_dump(home: &Path) -> Result<Vec<DumpEntry>, String> {
	let path = home.join("dump.pm2");
	let bytes = std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
	serde_json::from_slice(&bytes).map_err(|e| format!("parse {}: {e}", path.display()))
}

/// A pm2-managed process's log file (stdout or stderr).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogSource {
	pub name: String,
	pub pm_id: Option<i64>,
	pub stream: LogStream,
	pub path: PathBuf,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LogStream {
	Out,
	Err,
}

impl LogStream {
	pub fn as_str(self) -> &'static str {
		match self {
			LogStream::Out => "out",
			LogStream::Err => "err",
		}
	}
}

/// Resolve log files for pm2 processes whose name is in `names`. Walks the
/// PM2_HOME candidates, reads `dump.pm2`, and returns `out` + `err` entries
/// per matching process instance.
pub fn log_sources(names: &[&str]) -> Result<Vec<LogSource>, String> {
	let candidates = pm2_home_candidates();
	let mut errs = Vec::new();
	for home in &candidates {
		if !home.join("dump.pm2").is_file() {
			continue;
		}
		match read_dump(home) {
			Ok(entries) => return Ok(collect_log_sources(&entries, names)),
			Err(e) => errs.push(format!("{}: {e}", home.display())),
		}
	}
	if errs.is_empty() {
		Err(format!(
			"no dump.pm2 found in any of: {}",
			candidates
				.iter()
				.map(|p| p.display().to_string())
				.collect::<Vec<_>>()
				.join(", ")
		))
	} else {
		Err(errs.join("; "))
	}
}

fn collect_log_sources(entries: &[DumpEntry], names: &[&str]) -> Vec<LogSource> {
	let mut out = Vec::new();
	for entry in entries {
		if !names.contains(&entry.name.as_str()) {
			continue;
		}
		if let Some(p) = entry.out_log() {
			out.push(LogSource {
				name: entry.name.clone(),
				pm_id: entry.pm_id,
				stream: LogStream::Out,
				path: PathBuf::from(p),
			});
		}
		if let Some(p) = entry.err_log() {
			out.push(LogSource {
				name: entry.name.clone(),
				pm_id: entry.pm_id,
				stream: LogStream::Err,
				path: PathBuf::from(p),
			});
		}
	}
	out
}

/// pm2 writes pid files at `${PM2_HOME}/pids/${name}-${pm_id}.pid`. For a
/// singleton (no pm_id in dump), we try `${name}.pid` as a fallback.
fn read_pid_file(home: &Path, name: &str, pm_id: Option<i64>) -> Option<u32> {
	let candidates: Vec<PathBuf> = match pm_id {
		Some(id) => vec![home.join("pids").join(format!("{name}-{id}.pid"))],
		None => vec![
			home.join("pids").join(format!("{name}.pid")),
			home.join("pids").join(format!("{name}-0.pid")),
		],
	};
	for path in candidates {
		if let Ok(contents) = std::fs::read_to_string(&path)
			&& let Ok(pid) = contents.trim().parse::<u32>()
		{
			return Some(pid);
		}
	}
	None
}

#[cfg(test)]
mod tests {
	use std::fs;

	use tempfile::tempdir;

	use super::*;

	fn write_dump(home: &Path, json: &str) {
		fs::write(home.join("dump.pm2"), json).unwrap();
	}

	#[test]
	fn pm2_module_from_daemon_arg_windows_path() {
		let arg = OsString::from(
			r"C:\Users\Administrator\AppData\Roaming\npm\node_modules\pm2\lib\Daemon.js",
		);
		assert_eq!(
			pm2_module_from_daemon_arg(&arg),
			Some(PathBuf::from(
				r"C:\Users\Administrator\AppData\Roaming\npm\node_modules\pm2"
			))
		);
	}

	#[test]
	fn pm2_module_from_daemon_arg_unix_path() {
		let arg = OsString::from("/home/u/.npm-global/lib/node_modules/pm2/lib/Daemon.js");
		assert_eq!(
			pm2_module_from_daemon_arg(&arg),
			Some(PathBuf::from("/home/u/.npm-global/lib/node_modules/pm2"))
		);
	}

	#[test]
	fn pm2_module_from_daemon_arg_rejects_other_args() {
		for arg in [
			"jlist",
			r"C:\Tamanu\node_modules\pm2\lib\ProcessContainerFork.js",
			"--max_old_space_size=2429",
			r"C:\some\other\Daemon.js",
		] {
			assert_eq!(
				pm2_module_from_daemon_arg(&OsString::from(arg)),
				None,
				"{arg}"
			);
		}
	}

	fn write_pid(home: &Path, name: &str, pm_id: Option<i64>, pid: u32) {
		let pids = home.join("pids");
		fs::create_dir_all(&pids).unwrap();
		let file = match pm_id {
			Some(id) => pids.join(format!("{name}-{id}.pid")),
			None => pids.join(format!("{name}.pid")),
		};
		fs::write(file, pid.to_string()).unwrap();
	}

	#[test]
	fn read_daemon_pid_parses_pid_file() {
		let tmp = tempdir().unwrap();
		fs::write(tmp.path().join("pm2.pid"), "4242\r\n").unwrap();
		assert_eq!(read_daemon_pid(tmp.path()), Some(4242));
	}

	#[test]
	fn read_daemon_pid_missing_or_garbage_is_none() {
		let tmp = tempdir().unwrap();
		assert_eq!(read_daemon_pid(tmp.path()), None);
		fs::write(tmp.path().join("pm2.pid"), "not a pid").unwrap();
		assert_eq!(read_daemon_pid(tmp.path()), None);
	}

	fn names(names: &[&str]) -> Vec<OsString> {
		names.iter().map(OsString::from).collect()
	}

	#[test]
	fn rpc_pipe_listed_among_other_pipes() {
		assert!(lists_rpc_pipe(names(&[
			"InitShutdown",
			"pub.sock",
			"rpc.sock"
		])));
		assert!(lists_rpc_pipe(names(&["RPC.SOCK"])));
	}

	#[test]
	fn rpc_pipe_absent() {
		assert!(!lists_rpc_pipe(names(&[])));
		// pub.sock alone is not the RPC endpoint the CLI connects to.
		assert!(!lists_rpc_pipe(names(&["pub.sock", "interactor.sock"])));
		assert!(!lists_rpc_pipe(names(&["rpc.sock.old", "xrpc.sock"])));
	}

	#[test]
	fn no_rpc_pipe_means_not_running_despite_a_stray_daemon_process() {
		// A stray Daemon.js that never bound the pipe (left behind by a boot
		// race) doesn't stop the CLI launching another daemon.
		assert!(!daemon_running_from(Some(false), || panic!(
			"the process heuristics must not override a readable pipe listing"
		)));
	}

	#[test]
	fn rpc_pipe_means_running_without_a_daemon_process() {
		// pm2-windows-service hosts the daemon inside service.js: no Daemon.js.
		assert!(daemon_running_from(Some(true), || panic!(
			"the process heuristics must not override a readable pipe listing"
		)));
	}

	#[test]
	fn unreadable_pipe_listing_falls_back_to_processes() {
		assert!(daemon_running_from(None, || true));
		assert!(!daemon_running_from(None, || false));
	}

	#[test]
	fn daemon_process_found_by_command_line() {
		let daemon = names(&[
			"node",
			r"C:\Users\Administrator\AppData\Roaming\npm\node_modules\pm2\lib\Daemon.js",
		]);
		let other = names(&["node", r"C:\Tamanu\packages\central-server\app\index.js"]);
		assert!(daemon_process_among(
			[other.as_slice(), daemon.as_slice()],
			&[],
			|_| None
		));
	}

	#[test]
	fn daemon_process_found_by_live_node_pid_file() {
		assert!(daemon_process_among(
			std::iter::empty::<&[OsString]>(),
			&[4242],
			|pid| (pid == 4242).then(|| "node.exe".to_string())
		));
	}

	#[test]
	fn daemon_process_not_found_for_dead_or_reused_pid() {
		let no_cmdlines = std::iter::empty::<&[OsString]>;
		assert!(!daemon_process_among(no_cmdlines(), &[4242], |_| None));
		assert!(!daemon_process_among(no_cmdlines(), &[4242], |_| Some(
			"cmd.exe".to_string()
		)));
	}

	#[test]
	fn daemon_process_not_found_without_cmdline_or_pid_file() {
		let tamanu = names(&["node", r"C:\Tamanu\packages\central-server\app\index.js"]);
		assert!(!daemon_process_among([tamanu.as_slice()], &[], |_| Some(
			"node.exe".to_string()
		)));
	}

	#[test]
	fn node_process_names() {
		for name in ["node", "node.exe", "NODE.EXE"] {
			assert!(is_node_process_name(name), "{name}");
		}
		for name in ["nodejs-helper.exe", "cmd.exe", "postgres.exe"] {
			assert!(!is_node_process_name(name), "{name}");
		}
	}

	#[test]
	fn read_dump_parses_minimal_entry() {
		let tmp = tempdir().unwrap();
		write_dump(
			tmp.path(),
			r#"[{"name":"tamanu-api","pm_id":0},{"name":"tamanu-tasks","pm_id":1}]"#,
		);
		let entries = read_dump(tmp.path()).unwrap();
		assert_eq!(entries.len(), 2);
		assert_eq!(entries[0].name, "tamanu-api");
		assert_eq!(entries[0].pm_id, Some(0));
		assert_eq!(entries[1].name, "tamanu-tasks");
		assert_eq!(entries[1].pm_id, Some(1));
	}

	#[test]
	fn read_dump_tolerates_extra_fields() {
		let tmp = tempdir().unwrap();
		write_dump(
			tmp.path(),
			r#"[{"name":"x","pm_id":0,"script":"/opt/x.js","pm2_env":{"status":"online"}}]"#,
		);
		let entries = read_dump(tmp.path()).unwrap();
		assert_eq!(entries.len(), 1);
	}

	#[test]
	fn read_dump_missing_file_errors() {
		let tmp = tempdir().unwrap();
		let err = read_dump(tmp.path()).unwrap_err();
		assert!(err.contains("dump.pm2"), "got: {err}");
	}

	#[test]
	fn read_pid_file_with_id() {
		let tmp = tempdir().unwrap();
		write_pid(tmp.path(), "tamanu-api", Some(2), 4242);
		assert_eq!(read_pid_file(tmp.path(), "tamanu-api", Some(2)), Some(4242));
	}

	#[test]
	fn read_pid_file_without_id_tries_zero() {
		let tmp = tempdir().unwrap();
		write_pid(tmp.path(), "tamanu-tasks", Some(0), 1234);
		assert_eq!(read_pid_file(tmp.path(), "tamanu-tasks", None), Some(1234));
	}

	#[test]
	fn read_pid_file_missing_returns_none() {
		let tmp = tempdir().unwrap();
		assert_eq!(read_pid_file(tmp.path(), "nope", Some(0)), None);
	}

	#[test]
	fn list_via_dump_marks_running_when_pid_alive() {
		// Our own pid is necessarily alive; use it as the "running" candidate.
		let our_pid = std::process::id();
		let tmp = tempdir().unwrap();
		write_dump(tmp.path(), r#"[{"name":"tamanu-api","pm_id":0}]"#);
		write_pid(tmp.path(), "tamanu-api", Some(0), our_pid);

		let procs = list_via_dump_at(tmp.path()).unwrap();
		assert_eq!(procs.len(), 1);
		assert_eq!(procs[0].name, "tamanu-api");
		assert!(procs[0].running, "process should be reported running");
	}

	#[test]
	fn list_via_dump_marks_not_running_for_dead_pid() {
		let tmp = tempdir().unwrap();
		write_dump(tmp.path(), r#"[{"name":"tamanu-api","pm_id":0}]"#);
		// `u32::MAX` is well beyond any real pid on Linux or Windows. Pid 0
		// is taken on Windows (System Idle Process), so we can't use that.
		write_pid(tmp.path(), "tamanu-api", Some(0), u32::MAX);

		let procs = list_via_dump_at(tmp.path()).unwrap();
		assert_eq!(procs.len(), 1);
		assert!(!procs[0].running);
	}

	#[test]
	fn list_via_dump_handles_missing_pid_file() {
		let tmp = tempdir().unwrap();
		write_dump(tmp.path(), r#"[{"name":"orphan","pm_id":3}]"#);
		// no pid file written
		let procs = list_via_dump_at(tmp.path()).unwrap();
		assert_eq!(procs.len(), 1);
		assert!(!procs[0].running);
	}

	fn cli_must_not_run() -> Result<Vec<PmProc>, String> {
		panic!("the pm2 CLI launches a daemon when none is running, so it must not be invoked");
	}

	fn cli_listing(names: &[&str]) -> Result<Vec<PmProc>, String> {
		Ok(names
			.iter()
			.map(|name| PmProc {
				name: name.to_string(),
				pm_id: Some(0),
				running: true,
				pid: Some(1),
			})
			.collect())
	}

	#[test]
	fn list_without_daemon_never_invokes_the_cli() {
		// A live pid file would otherwise read as running: with no daemon it
		// must not, since nothing can be supervising it.
		let tmp = tempdir().unwrap();
		write_dump(
			tmp.path(),
			r#"[{"name":"tamanu-api","pm_id":0},{"name":"tamanu-tasks","pm_id":1}]"#,
		);
		write_pid(tmp.path(), "tamanu-api", Some(0), std::process::id());
		let homes = vec![tmp.path().to_path_buf()];

		let (procs, source) =
			list_with(false, cli_must_not_run, || list_via_dump_in(&homes)).unwrap();

		assert_eq!(source, Source::NoDaemon);
		let names: Vec<&str> = procs.iter().map(|p| p.name.as_str()).collect();
		assert_eq!(names, ["tamanu-api", "tamanu-tasks"]);
		assert!(
			procs.iter().all(|p| !p.running && p.pid.is_none()),
			"{procs:?}"
		);
	}

	#[test]
	fn list_without_daemon_or_dump_is_an_empty_listing() {
		let tmp = tempdir().unwrap();
		let homes = vec![tmp.path().to_path_buf()];

		let (procs, source) =
			list_with(false, cli_must_not_run, || list_via_dump_in(&homes)).unwrap();

		assert_eq!(source, Source::NoDaemon);
		assert!(procs.is_empty());
	}

	#[test]
	fn list_with_daemon_uses_the_cli() {
		let (procs, source) = list_with(
			true,
			|| cli_listing(&["tamanu-api"]),
			|| panic!("the dump is only a fallback for an unreachable CLI"),
		)
		.unwrap();

		assert_eq!(source, Source::Cli);
		assert_eq!(procs.len(), 1);
		assert!(procs[0].running);
	}

	#[test]
	fn list_with_daemon_falls_back_to_the_dump_when_the_cli_fails() {
		let tmp = tempdir().unwrap();
		write_dump(tmp.path(), r#"[{"name":"tamanu-api","pm_id":0}]"#);
		write_pid(tmp.path(), "tamanu-api", Some(0), std::process::id());
		let homes = vec![tmp.path().to_path_buf()];

		let (procs, source) = list_with(
			true,
			|| Err("pm2 not found".to_string()),
			|| list_via_dump_in(&homes),
		)
		.unwrap();

		assert_eq!(source, Source::Dump);
		assert!(
			procs[0].running,
			"the dump fallback keeps pid-file liveness"
		);
	}

	#[test]
	fn invocation_falls_back_to_bare_pm2_when_undiscovered() {
		// No running daemon, no launcher, no override: invocation() must still
		// yield a runnable program with no prefix args.
		if daemon_derived_invocation().is_none() && find_command().is_none() {
			assert_eq!(invocation(), (PathBuf::from("pm2"), Vec::new()));
		}
	}

	#[test]
	fn pm2_home_candidates_includes_c_pm2() {
		let candidates = pm2_home_candidates();
		assert!(
			candidates.iter().any(|c| c == Path::new(r"C:\pm2")),
			"candidates were {candidates:?}"
		);
	}

	#[test]
	fn collect_log_sources_picks_up_pm2_env_paths() {
		let entries: Vec<DumpEntry> = serde_json::from_str(
			r#"[
				{"name":"tamanu-api","pm_id":1,"pm2_env":{
					"pm_out_log_path":"c:/pm2/logs/tamanu-api-out-1.log",
					"pm_err_log_path":"c:/pm2/logs/tamanu-api-error-1.log"
				}},
				{"name":"tamanu-api","pm_id":3,"pm2_env":{
					"pm_out_log_path":"c:/pm2/logs/tamanu-api-out-3.log",
					"pm_err_log_path":"c:/pm2/logs/tamanu-api-error-3.log"
				}},
				{"name":"tamanu-tasks","pm_id":2,"pm2_env":{
					"pm_out_log_path":"c:/pm2/logs/tamanu-tasks-out-2.log",
					"pm_err_log_path":"c:/pm2/logs/tamanu-tasks-error-2.log"
				}}
			]"#,
		)
		.unwrap();

		let sources = collect_log_sources(&entries, &["tamanu-api"]);
		// 2 instances × (out + err)
		assert_eq!(sources.len(), 4);
		let names_and_ids: Vec<(&str, Option<i64>, LogStream)> = sources
			.iter()
			.map(|s| (s.name.as_str(), s.pm_id, s.stream))
			.collect();
		assert!(names_and_ids.contains(&("tamanu-api", Some(1), LogStream::Out)));
		assert!(names_and_ids.contains(&("tamanu-api", Some(1), LogStream::Err)));
		assert!(names_and_ids.contains(&("tamanu-api", Some(3), LogStream::Out)));
		assert!(names_and_ids.contains(&("tamanu-api", Some(3), LogStream::Err)));
	}

	#[test]
	fn collect_log_sources_accepts_top_level_paths() {
		let entries: Vec<DumpEntry> = serde_json::from_str(
			r#"[
				{"name":"tamanu-tasks","pm_id":2,
				 "pm_out_log_path":"/x/out.log",
				 "pm_err_log_path":"/x/err.log"}
			]"#,
		)
		.unwrap();
		let sources = collect_log_sources(&entries, &["tamanu-tasks"]);
		assert_eq!(sources.len(), 2);
		assert_eq!(sources[0].path, PathBuf::from("/x/out.log"));
		assert_eq!(sources[1].path, PathBuf::from("/x/err.log"));
	}

	#[test]
	fn collect_log_sources_filters_by_name() {
		let entries: Vec<DumpEntry> = serde_json::from_str(
			r#"[
				{"name":"tamanu-api","pm_id":1,"pm2_env":{"pm_out_log_path":"/api.log"}},
				{"name":"tamanu-tasks","pm_id":2,"pm2_env":{"pm_out_log_path":"/tasks.log"}}
			]"#,
		)
		.unwrap();
		let sources = collect_log_sources(&entries, &["tamanu-tasks"]);
		assert_eq!(sources.len(), 1);
		assert_eq!(sources[0].name, "tamanu-tasks");
	}
}
