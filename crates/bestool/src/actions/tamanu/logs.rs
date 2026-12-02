use std::{
	fmt::Write as _,
	fs::File,
	io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
	path::{Path, PathBuf},
	process::{Command, Stdio},
	sync::mpsc::{Sender, channel},
	thread,
	time::Duration,
};

use bes_errors::{AppError, Result, one_line};
use clap::Parser;
use jiff::Timestamp;
use owo_colors::OwoColorize;
use regex::Regex;
use serde_json::{Value, json};
use snafu::{OptionExt as _, ResultExt as _, whatever};
use tracing::debug;

use bestool_tamanu::{
	ApiServerKind,
	config::load_config,
	pm2::{self, LogSource},
	seedling,
	server_info::query_patient_portal_enabled,
	services::{self, Expectation, ExpectedState, Instances, Supervisor},
};

use crate::actions::{
	Context,
	tamanu::{TamanuArgs, find_tamanu, lifecycle, on_seedling},
};

/// The literal pseudo-service name that triggers caddy log tailing
/// alongside whatever tamanu services are matched.
const CADDY: &str = "caddy";

/// The app postgres runs as on a Seedling host, where it is a peer of the
/// Tamanu app rather than one of its resources.
const POSTGRES_APP: &str = "postgres";

/// Label for postgres-sourced file lines, matching its directory and unit naming
/// rather than the `postgres` pseudo-service spelling.
const POSTGRES_LABEL: &str = "postgresql";

/// Linux: caddy's access log files. Its unit creates this directory on every
/// start, so its existence says nothing about whether anything writes there.
const CADDY_LOG_DIR: &str = "/var/log/caddy";

/// Linux: postgres's log files, written alongside its journal entries.
const POSTGRES_LOG_DIR: &str = "/var/log/postgresql";

/// True when `name` is one of the recognised postgres aliases. The postgres
/// pseudo-service accepts a small set of common spellings so operators don't
/// have to remember an exact form.
fn is_postgres_alias(name: &str) -> bool {
	matches!(
		name.to_ascii_lowercase().as_str(),
		"postgres" | "postgresql" | "postgre" | "pg" | "psql" | "pgsql"
	)
}

/// Per-source line formatter used by `tail_one`. Takes the raw line and the
/// caller's "use colours" setting, returns the (possibly transformed) line.
type LineFormatter = fn(&str, bool) -> String;

fn plain_line(line: &str, _use_colours: bool) -> String {
	line.to_string()
}

#[derive(Clone)]
struct TailSource {
	prefix: String,
	path: PathBuf,
	formatter: LineFormatter,
}

/// Tail logs for tamanu services and (optionally) the caddy and postgres
/// pseudo-services.
///
/// Each NAME is matched as a substring against the expected-Up service
/// list, so `tamanu logs api` picks up `tamanu-{central,facility}-api@*`
/// on systemd and `tamanu-api` on pm2. Multiple names combine: `tamanu
/// logs api fhir` tails both. With no names at all, every expected-Up
/// tamanu service is tailed alongside caddy.
///
/// The literal name `caddy` is recognised as a pseudo-service that tails
/// caddy. Its output is split in two, so on Linux both halves are read
/// and interleaved: access entries from the `.log` files under
/// `/var/log/caddy`, and its runtime events (reloads, certificate
/// renewals, upstream failures) from `journalctl -u caddy.service`. A
/// host whose caddy logs access entries to its standard output has them
/// in the journal instead, and has no files to read. On Windows they come
/// from the `.log` files under `C:\Caddy\logs` (or `C:\Caddy`).
///
/// Caddy emits JSON-per-line logs; bestool detects these and applies
/// opportunistic syntax highlighting per line. It also rewrites their
/// `ts` field, which caddy stamps as a bare count of seconds since the
/// Unix epoch, into an RFC 3339 timestamp in UTC.
///
/// `postgres` is likewise a recognised pseudo-service, fuzzily matched
/// so any of `postgres`, `postgresql`, `postgre`, `pg`, `psql` or
/// `pgsql` triggers it. On Linux this tails BOTH the journald units
/// matching `postgresql*` AND the files under `/var/log/postgresql/*.log`;
/// on Windows it tails the `.log` files from the Postgres data directory.
#[derive(Debug, Clone, Parser)]
#[clap(verbatim_doc_comment)]
pub struct LogsArgs {
	/// Service names. Each is matched as a substring against the
	/// expected service list. `caddy` and `postgres` are recognised
	/// pseudo-services. With no names, tails everything (every
	/// expected-Up tamanu service plus caddy).
	pub names: Vec<String>,

	/// Number of trailing lines to print before tailing.
	#[arg(short = 'n', long = "lines", default_value = "10")]
	pub lines: usize,

	/// Follow: keep printing new lines as they arrive. Equivalent to `tail -f`.
	#[arg(short = 'f', long = "follow")]
	pub follow: bool,

	/// Only print lines matching this regex. On Linux this is passed to
	/// `journalctl -g`; on Windows it's applied client-side after reading
	/// from the log files.
	#[arg(short = 'g', long = "grep", value_name = "REGEX")]
	pub grep: Option<Regex>,

	/// Invert the grep match — print lines that do NOT match. Only has an
	/// effect when combined with `--grep`. Mirrors `grep -v`.
	///
	/// `journalctl` has no native inverse-match, so on Linux the filter is
	/// applied client-side when `-v` is in use; without `-v` the regex is
	/// still pushed down into `journalctl -g` for the kernel-side speedup.
	#[arg(short = 'v', long = "invert-match")]
	pub invert: bool,
}

/// Result of partitioning the NAMES argument into tamanu service patterns
/// and the pseudo-service flags.
struct Selection {
	tamanu_names: Vec<String>,
	include_caddy: bool,
	include_postgres: bool,
	/// Set when the user passed no NAMES at all. Tails every expected-Up
	/// tamanu service. Distinct from `tamanu_names.is_empty()`, which is also
	/// true when the user passed only a pseudo-service such as `caddy` or
	/// `postgres` — in that case we must NOT auto-include every tamanu service.
	all_tamanu: bool,
}

fn select(names: &[String]) -> Selection {
	if names.is_empty() {
		return Selection {
			tamanu_names: Vec::new(),
			include_caddy: true,
			include_postgres: false,
			all_tamanu: true,
		};
	}
	let mut tamanu_names = Vec::new();
	let mut include_caddy = false;
	let mut include_postgres = false;
	for n in names {
		if n == CADDY {
			include_caddy = true;
		} else if is_postgres_alias(n) {
			include_postgres = true;
		} else {
			tamanu_names.push(n.clone());
		}
	}
	Selection {
		tamanu_names,
		include_caddy,
		include_postgres,
		all_tamanu: false,
	}
}

/// spec: LOG
pub async fn run(args: LogsArgs, ctx: Context) -> Result<()> {
	let tamanu = ctx.require::<TamanuArgs>();
	let selection = select(&args.names);

	// On a Seedling host the logs come from the daemon, not the journal or
	// pm2, so this resolves before any of the install discovery, config load,
	// or privilege elevation below: none of those apply, and elevating would
	// swap the operator's CLI identity for root's.
	match seedling::reach().await {
		seedling::Reach::Seedling(oi) => {
			let grep = args.grep.map(|re| GrepFilter {
				regex: re,
				invert: args.invert,
			});
			return run_seedling_logs(&oi, &selection, args.lines, args.follow, grep).await;
		}
		seedling::Reach::Unreachable(why) => {
			return Err(why).whatever_context("connecting to the Seedling daemon");
		}
		seedling::Reach::Host => {}
	}

	let (_, root) = find_tamanu(tamanu).await?;
	let config = load_config(&root, None).whatever_context("loading the Tamanu config")?;
	let kind = if config.is_facility() {
		ApiServerKind::Facility
	} else {
		ApiServerKind::Central
	};

	let supervisor = if cfg!(target_os = "linux") {
		Supervisor::Systemd
	} else if cfg!(target_os = "windows") {
		Supervisor::Pm2
	} else {
		whatever!("tamanu logs is only supported on Linux (systemd) and Windows (pm2)");
	};

	// On systemd, reading a unit's journal (`journalctl -u …`) needs root or
	// membership in `adm`/`systemd-journal`; without it journalctl returns no
	// entries and exits 0, so the tail comes back empty with no error. Elevate
	// the same way the other tamanu subcommands do so the journal is readable.
	lifecycle::ensure_root_or_reexec(supervisor)?;

	// Read `features.patientPortal` from the DB so that `bestool tamanu logs
	// tamanu-patientportal` actually matches when the flag is on; without
	// this lookup the portal expectation is `Down` and gets filtered out by
	// the `state == Up` predicate below.
	let patient_portal_enabled =
		if matches!(supervisor, Supervisor::Systemd) && matches!(kind, ApiServerKind::Central) {
			match bestool_postgres::pool::connect_one(&config.database_url(), "bestool-tamanu-logs")
				.await
			{
				Ok(client) => query_patient_portal_enabled(&client).await,
				Err(err) => {
					tracing::warn!(
						err = %one_line(&err),
						"could not query features.patientPortal; portal logs may be missing from output"
					);
					None
				}
			}
		} else {
			Some(false)
		};

	let patient_portal_instanced = matches!(supervisor, Supervisor::Systemd)
		&& matches!(kind, ApiServerKind::Central)
		&& services::systemd_patient_portal_instanced().await;
	let all_expectations = services::expected(
		supervisor,
		kind,
		Some(&config),
		patient_portal_enabled,
		patient_portal_instanced,
	);
	let up_expectations: Vec<&Expectation> = all_expectations
		.iter()
		.filter(|e| e.state == ExpectedState::Up)
		.collect();

	// We use the same matcher as the lifecycle commands but only consider
	// expected-Up services as candidates for the NAMES filter. When the user
	// passed no NAMES we tail every up service; when they passed only `caddy`
	// we tail no tamanu services at all (just caddy below).
	let matches: Vec<&Expectation> = if selection.all_tamanu {
		up_expectations.clone()
	} else if selection.tamanu_names.is_empty() {
		Vec::new()
	} else {
		let tamanu_name_refs: Vec<&str> =
			selection.tamanu_names.iter().map(String::as_str).collect();
		let up_owned: Vec<Expectation> = up_expectations.iter().map(|e| (*e).clone()).collect();
		let m = services::match_names(&up_owned, &tamanu_name_refs, false)
			.whatever_context("matching service names")?;
		m.iter()
			.map(|e| {
				up_expectations
					.iter()
					.copied()
					.find(|x| x.name == e.name)
					.expect("match came from up_expectations")
			})
			.collect()
	};

	debug!(
		matched = ?matches.iter().map(|m| m.name).collect::<Vec<_>>(),
		caddy = selection.include_caddy,
		postgres = selection.include_postgres,
		"logs selection"
	);

	let grep = args.grep.map(|re| GrepFilter {
		regex: re,
		invert: args.invert,
	});

	match supervisor {
		Supervisor::Systemd => run_journalctl(
			&matches,
			selection.include_caddy,
			selection.include_postgres,
			args.lines,
			args.follow,
			grep,
			tamanu.use_colours,
		),
		Supervisor::Pm2 => run_pm2_logs(
			&matches,
			selection.include_caddy,
			selection.include_postgres,
			args.lines,
			args.follow,
			grep,
			tamanu.use_colours,
		),
	}
}

/// Tail through the Seedling daemon: the Tamanu app (or its named resources),
/// the daemon's proxy for `caddy`, and the postgres app for `postgres`, each as
/// its own subscription interleaved on stdout.
///
/// The daemon sends structured entries and matches no pattern of its own, so
/// each entry is rendered here and `--grep` applied per line.
///
/// spec: SHC#logs
async fn run_seedling_logs(
	oi: &seedling::Oi,
	selection: &Selection,
	lines: usize,
	follow: bool,
	grep: Option<GrepFilter>,
) -> Result<()> {
	let mut subscriptions: Vec<Value> = Vec::new();

	if selection.all_tamanu || !selection.tamanu_names.is_empty() {
		let apps = oi
			.apps()
			.await
			.whatever_context("listing the Seedling apps")?;
		let app = seedling::target(&apps, None)
			.whatever_context("choosing the Seedling app")?
			.name
			.clone();
		if selection.all_tamanu {
			subscriptions.push(json!({ "app": app }));
		} else {
			let resources = oi
				.show(&app)
				.await
				.with_whatever_context(|_| format!("reading the state of the {app} app"))?
				.resources;
			let matched = on_seedling::match_resources(
				resources.iter().collect(),
				&selection.tamanu_names,
				false,
			)?;
			for resource in matched {
				subscriptions.push(json!({ "app": app, "resource": resource.name }));
			}
		}
	}
	if selection.include_caddy {
		// The proxy on a Seedling host is the daemon's own, not a host caddy.
		subscriptions.push(json!({ "infra": "proxy" }));
	}
	if selection.include_postgres {
		// Postgres is its own app, a peer of the Tamanu one.
		subscriptions.push(json!({ "app": POSTGRES_APP }));
	}

	if subscriptions.is_empty() {
		whatever!("nothing to tail: no matched resources, caddy, or postgres included");
	}

	let mut set = tokio::task::JoinSet::new();
	for mut params in subscriptions {
		params["tail"] = json!(lines);
		params["follow"] = json!(follow);
		let stream = oi
			.log_stream(params.clone())
			.await
			.whatever_context("subscribing to a log stream")?;
		let grep = grep.clone();
		debug!(%params, "subscribed to a log stream");
		set.spawn(async move {
			let mut stream = stream;
			while let Some(entry) = stream
				.next()
				.await
				.whatever_context("reading the log stream")?
			{
				let line = format!("{} {} {}", entry.timestamp, entry.source(), entry.message);
				if grep.as_ref().is_some_and(|g| !g.matches(&line)) {
					continue;
				}
				println!("{line}");
			}
			Ok::<(), AppError>(())
		});
	}

	let mut failures = Vec::new();
	while let Some(joined) = set.join_next().await {
		match joined {
			Ok(Ok(())) => {}
			Ok(Err(err)) => failures.push(one_line(&err).to_string()),
			Err(join_err) => failures.push(join_err.to_string()),
		}
	}
	if !failures.is_empty() {
		whatever!("log stream failed: {}", failures.join("; "));
	}
	Ok(())
}

/// A compiled regex paired with an inversion flag, so the rest of the code
/// has one place to ask "does this line pass the filter?".
#[derive(Clone)]
struct GrepFilter {
	regex: Regex,
	invert: bool,
}

impl GrepFilter {
	fn matches(&self, line: &str) -> bool {
		self.regex.is_match(line) ^ self.invert
	}
}

/// Windows: caddy runs out of `C:\Caddy`, with log files typically in
/// `C:\Caddy\logs\*.log`. We probe that directory first, then the install
/// root, and tail every `.log` we find.
fn caddy_tail_sources_windows() -> Result<Vec<TailSource>> {
	let files = caddy_log_files_windows()?;
	debug!(count = files.len(), "found caddy log files");
	Ok(files
		.into_iter()
		.map(|path| TailSource {
			prefix: dir_prefix(&path, CADDY),
			path,
			formatter: format_log_line,
		})
		.collect())
}

fn caddy_log_files_windows() -> Result<Vec<PathBuf>> {
	const ROOTS: &[&str] = &[r"C:\Caddy\logs", r"C:\Caddy"];
	for root in ROOTS {
		let entries = match std::fs::read_dir(root) {
			Ok(e) => e,
			Err(_) => continue,
		};
		let mut files: Vec<PathBuf> = entries
			.filter_map(|e| e.ok())
			.map(|e| e.path())
			.filter(|p| p.is_file())
			.filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("log")))
			.collect();
		if !files.is_empty() {
			files.sort();
			return Ok(files);
		}
	}
	whatever!(
		"no caddy log files found under {} or {}",
		ROOTS[0],
		ROOTS[1]
	)
}

/// Label a tailed file by its source and file name, so interleaved lines from
/// several files stay attributable.
fn dir_prefix(path: &Path, label: &str) -> String {
	let name = path.file_name().and_then(|s| s.to_str()).unwrap_or(label);
	format!("[{label}/{name}]")
}

/// Every `*.log` directly under `dir`, sorted, or an empty vec if the directory
/// is absent or unreadable.
///
/// Only the live files are returned. Rotated ones are excluded by the extension
/// filter: caddy gzips its rolled files to `<name>-<timestamp>.log.gz`, and
/// logrotate's postgres files land as `.log.1` or `.log.gz`.
///
/// Nothing here assumes a particular file name. Caddy's log file is whatever the
/// Caddyfile points it at — `access.log` on Linux, `caddy.log` and `server.log`
/// on Windows — so every `.log` in the directory is taken.
///
/// An empty result is the signal that a location holds no logs, which is not the
/// same as the directory being absent — caddy's unit creates `/var/log/caddy` on
/// every start whether or not anything is configured to write there.
fn log_files_in(dir: &Path) -> Vec<PathBuf> {
	let Ok(entries) = std::fs::read_dir(dir) else {
		return Vec::new();
	};
	let mut files: Vec<PathBuf> = entries
		.filter_map(|e| e.ok())
		.map(|e| e.path())
		.filter(|p| p.is_file())
		.filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("log")))
		.collect();
	files.sort();
	files
}

/// Windows: Postgres installs under `C:\Program Files\PostgreSQL\<ver>`, with
/// logs in the data directory (`data\log` or `data\pg_log`). We enumerate the
/// version subdirectories and probe both conventional log locations,
/// returning every `.log` found. Returns an empty vec if nothing is present —
/// the overall "nothing to tail" check handles the wholly-empty case.
fn postgres_tail_sources_windows() -> Result<Vec<TailSource>> {
	let files = postgres_log_files_windows();
	debug!(count = files.len(), "found postgres log files");
	Ok(files
		.into_iter()
		.map(|path| TailSource {
			prefix: dir_prefix(&path, POSTGRES_LABEL),
			path,
			formatter: format_log_line,
		})
		.collect())
}

fn postgres_log_files_windows() -> Vec<PathBuf> {
	const ROOT: &str = r"C:\Program Files\PostgreSQL";
	const LOG_SUBDIRS: &[&str] = &["log", "pg_log"];
	let Ok(versions) = std::fs::read_dir(ROOT) else {
		return Vec::new();
	};
	let mut files: Vec<PathBuf> = Vec::new();
	for version in versions.filter_map(|e| e.ok()).map(|e| e.path()) {
		if !version.is_dir() {
			continue;
		}
		for sub in LOG_SUBDIRS {
			let dir = version.join("data").join(sub);
			let Ok(entries) = std::fs::read_dir(&dir) else {
				continue;
			};
			files.extend(
				entries
					.filter_map(|e| e.ok())
					.map(|e| e.path())
					.filter(|p| p.is_file())
					.filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("log"))),
			);
		}
	}
	files.sort();
	files
}

/// Linux: the on-disk log files to tail alongside the journal, for whichever
/// pseudo-services were selected.
///
/// Empty when the selected services write nothing to disk, which is both the
/// pre-file-logging fleet vintage and any host whose proxy still logs to its
/// standard output — those keep the plain single-journal path.
/// spec: LOG#log-sources
fn linux_file_sources(include_caddy: bool, include_postgres: bool) -> Vec<TailSource> {
	let mut sources = Vec::new();
	let mut extend = |dir: &str, label: &str| {
		sources.extend(
			log_files_in(Path::new(dir))
				.into_iter()
				.map(|path| TailSource {
					prefix: dir_prefix(&path, label),
					path,
					formatter: format_log_line,
				}),
		);
	};
	if include_caddy {
		extend(CADDY_LOG_DIR, CADDY);
	}
	if include_postgres {
		extend(POSTGRES_LOG_DIR, POSTGRES_LABEL);
	}
	debug!(count = sources.len(), "found log files to tail");
	sources
}

/// Render one log line: rewrite an epoch `ts` into something readable, then
/// optionally colour the JSON.
///
/// A line that isn't a JSON object passes through untouched, as does a JSON
/// object needing neither treatment — in that case the original bytes are
/// returned rather than a re-serialisation of them.
fn format_log_line(line: &str, color: bool) -> String {
	let trimmed = line.trim_start();
	if !trimmed.starts_with('{') {
		return line.to_string();
	}
	let Ok(mut value) = serde_json::from_str::<Value>(trimmed) else {
		return line.to_string();
	};

	let rewritten = humanise_ts(&mut value);

	if color {
		let mut out = String::new();
		write_colored_json(&value, &mut out);
		out
	} else if rewritten {
		value.to_string()
	} else {
		line.to_string()
	}
}

/// Bounds on a `ts` we'll treat as seconds since the Unix epoch: 2001 through
/// 2286. A number outside them is something other than a timestamp — a counter
/// or an id on some other service's line — and is left alone.
const TS_EPOCH_MIN: f64 = 1_000_000_000.0;
const TS_EPOCH_MAX: f64 = 10_000_000_000.0;

/// Rewrite a log object's `ts` from epoch seconds to RFC 3339 in UTC, reporting
/// whether it changed anything.
///
/// Caddy stamps entries with a float count of seconds since the epoch, which is
/// unreadable at a glance. Only a *numeric* `ts` is rewritten, so a deployment
/// configured to emit formatted timestamps directly is left alone and this
/// retires itself without a version check.
///
/// The float carries roughly microsecond resolution at present-day magnitudes (a
/// double's ~16 significant digits against a 10-digit seconds part), so the
/// result stops at microseconds rather than padding out precision the source
/// never had.
/// spec: LOG#timestamps
fn humanise_ts(value: &mut Value) -> bool {
	let Some(obj) = value.as_object_mut() else {
		return false;
	};
	let Some(ts) = obj.get("ts").and_then(Value::as_f64) else {
		return false;
	};
	if !(TS_EPOCH_MIN..TS_EPOCH_MAX).contains(&ts) {
		return false;
	}
	let Some(formatted) = epoch_seconds_to_rfc3339(ts) else {
		return false;
	};
	obj.insert("ts".into(), Value::String(formatted));
	true
}

fn epoch_seconds_to_rfc3339(ts: f64) -> Option<String> {
	// Round to whole microseconds before converting, so a value a hair under a
	// microsecond boundary doesn't truncate downwards.
	let micros = (ts * 1_000_000.0).round();
	Timestamp::from_microsecond(micros as i64)
		.ok()
		.map(|stamp| format!("{stamp:.6}"))
}

fn write_colored_json(v: &Value, out: &mut String) {
	match v {
		Value::Null => {
			let _ = write!(out, "{}", "null".dimmed());
		}
		Value::Bool(b) => {
			let _ = write!(out, "{}", b.bright_magenta());
		}
		Value::Number(n) => {
			let _ = write!(out, "{}", n.to_string().yellow());
		}
		Value::String(s) => {
			let quoted = serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""));
			let _ = write!(out, "{}", quoted.green());
		}
		Value::Array(a) => {
			let _ = write!(out, "{}", "[".dimmed());
			for (i, x) in a.iter().enumerate() {
				if i > 0 {
					let _ = write!(out, "{}", ",".dimmed());
				}
				write_colored_json(x, out);
			}
			let _ = write!(out, "{}", "]".dimmed());
		}
		Value::Object(o) => {
			let _ = write!(out, "{}", "{".dimmed());
			for (i, (k, vv)) in o.iter().enumerate() {
				if i > 0 {
					let _ = write!(out, "{}", ",".dimmed());
				}
				let key = format!("\"{k}\"");
				let _ = write!(out, "{}", key.cyan());
				let _ = write!(out, "{}", ":".dimmed());
				write_colored_json(vv, out);
			}
			let _ = write!(out, "{}", "}".dimmed());
		}
	}
}

/// Single journalctl call covering every matched tamanu unit plus,
/// optionally, caddy and/or postgres. Caddy emits JSON-per-line logs; on
/// systemd we run with `--output=cat` so journalctl's own prefix doesn't
/// double up with caddy's timestamps, and pipe stdout through the JSON
/// highlighter (which is opportunistic — non-JSON lines pass through
/// unchanged).
///
/// Caddy and postgres each split their output between the journal and files on
/// disk, so both are read from both places. Caddy's access entries go to
/// `/var/log/caddy` while its runtime events (reloads, certificate renewals,
/// upstream failures) stay in its journal unit; postgres writes to
/// `/var/log/postgresql` as well as journald. When such files exist we tail them
/// concurrently with the journalctl stream, interleaving both into the shared
/// `tail_one` channel so the combined output stays in order of arrival. With no
/// files present this behaves exactly as a plain journalctl call.
fn run_journalctl(
	matches: &[&Expectation],
	include_caddy: bool,
	include_postgres: bool,
	lines: usize,
	follow: bool,
	grep: Option<GrepFilter>,
	use_colours: bool,
) -> Result<()> {
	let file_sources = linux_file_sources(include_caddy, include_postgres);

	if matches.is_empty() && !include_caddy && !include_postgres {
		whatever!("nothing to tail: no matched services, caddy, or postgres included");
	}

	let mut cmd = Command::new("journalctl");
	for m in matches {
		cmd.arg("-u").arg(journalctl_pattern(m));
	}
	if include_caddy {
		cmd.arg("-u").arg("caddy.service");
	}
	if include_postgres {
		cmd.arg("-u").arg("postgresql*");
	}
	cmd.arg("-n").arg(lines.to_string());
	if follow {
		cmd.arg("-f");
	}
	// journalctl has no inverse-match flag, so when `-v` is in play we have to
	// pull the unfiltered stream and apply the inverted regex client-side.
	// Without `-v` we still let journalctl do the work (kernel-side scan).
	if let Some(g) = &grep
		&& !g.invert
	{
		cmd.arg("-g").arg(g.regex.as_str());
	}
	cmd.arg("--output=cat");
	cmd.stdout(Stdio::piped());

	let mut child = cmd.spawn().whatever_context("running journalctl")?;
	let stdout = child.stdout.take().whatever_context("no stdout pipe")?;

	// No files to interleave: keep the single-stream path, writing directly to
	// stdout without the channel machinery.
	if file_sources.is_empty() {
		let reader = BufReader::new(stdout);
		let out_handle = std::io::stdout();
		let mut out = out_handle.lock();
		for line in reader.lines() {
			let Ok(line) = line else { break };
			if !journalctl_line_passes(&line, grep.as_ref()) {
				continue;
			}
			let formatted = format_log_line(&line, use_colours);
			if writeln!(out, "{formatted}").is_err() {
				break;
			}
		}
		let status = child.wait().whatever_context("waiting for journalctl")?;
		if !status.success() {
			whatever!("journalctl exited with {status}");
		}
		return Ok(());
	}

	// Files present: fan the journalctl stream and each file tail into a shared
	// channel so their lines interleave on stdout.
	let (tx, rx) = channel::<String>();

	let journal_grep = grep.clone();
	let journal_tx = tx.clone();
	let journal_handle = thread::spawn(move || {
		let reader = BufReader::new(stdout);
		for line in reader.lines() {
			let Ok(line) = line else { break };
			if !journalctl_line_passes(&line, journal_grep.as_ref()) {
				continue;
			}
			let formatted = format_log_line(&line, use_colours);
			if journal_tx.send(format!("{formatted}\n")).is_err() {
				break;
			}
		}
	});

	for source in file_sources {
		let tx = tx.clone();
		let grep = grep.clone();
		thread::spawn(move || tail_one(source, lines, follow, grep.as_ref(), use_colours, tx));
	}
	drop(tx);

	let stdout_handle = std::io::stdout();
	let mut out = stdout_handle.lock();
	while let Ok(msg) = rx.recv() {
		if out.write_all(msg.as_bytes()).is_err() {
			break;
		}
	}

	let _ = journal_handle.join();
	let status = child.wait().whatever_context("waiting for journalctl")?;
	if !status.success() {
		whatever!("journalctl exited with {status}");
	}
	Ok(())
}

/// Whether a journalctl `--output=cat` line should be printed, given the grep
/// filter. In `-v` (invert) mode journalctl gets no `-g`, so the inverted
/// match is applied here; non-inverted matches were already filtered by
/// journalctl. Blank lines are always dropped: the raw MESSAGE field is empty
/// for some records (e.g. heartbeats) and journald separators can slip through
/// as blanks — either way they're noise.
fn journalctl_line_passes(line: &str, grep: Option<&GrepFilter>) -> bool {
	if line.trim().is_empty() {
		return false;
	}
	if let Some(g) = grep
		&& g.invert
		&& !g.matches(line)
	{
		return false;
	}
	true
}

fn journalctl_pattern(expectation: &Expectation) -> String {
	match expectation.instances {
		Instances::Single => format!("{}.service", expectation.name),
		Instances::NumericAtLeast(_) | Instances::Named(_) => {
			format!("{}@*.service", expectation.name)
		}
	}
}

fn run_pm2_logs(
	matches: &[&Expectation],
	include_caddy: bool,
	include_postgres: bool,
	lines: usize,
	follow: bool,
	grep: Option<GrepFilter>,
	use_colours: bool,
) -> Result<()> {
	let mut tail_sources: Vec<TailSource> = Vec::new();

	if !matches.is_empty() {
		let names: Vec<&str> = matches.iter().map(|m| m.name).collect();
		let sources =
			pm2::log_sources(&names).whatever_context("could not locate pm2 log files")?;
		if sources.is_empty() {
			whatever!(
				"no pm2 log files found for {}; was the deployment saved with `pm2 save`?",
				names.join(", ")
			);
		}
		tail_sources.extend(sources.into_iter().map(pm2_log_to_tail));
	}

	if include_caddy {
		tail_sources.extend(caddy_tail_sources_windows()?);
	}

	if include_postgres {
		tail_sources.extend(postgres_tail_sources_windows()?);
	}

	if tail_sources.is_empty() {
		whatever!("nothing to tail: no matched services, caddy, or postgres included");
	}

	tail_files(tail_sources, lines, follow, grep, use_colours)
}

fn pm2_log_to_tail(source: LogSource) -> TailSource {
	let prefix = format!(
		"[{}#{} {}]",
		source.name,
		source
			.pm_id
			.map(|id| id.to_string())
			.unwrap_or_else(|| "?".into()),
		source.stream.as_str()
	);
	TailSource {
		prefix,
		path: source.path,
		formatter: plain_line,
	}
}

fn tail_files(
	sources: Vec<TailSource>,
	lines: usize,
	follow: bool,
	grep: Option<GrepFilter>,
	use_colours: bool,
) -> Result<()> {
	let (tx, rx) = channel::<String>();
	for source in sources {
		let tx = tx.clone();
		let grep = grep.clone();
		thread::spawn(move || tail_one(source, lines, follow, grep.as_ref(), use_colours, tx));
	}
	drop(tx);

	let stdout = std::io::stdout();
	let mut stdout = stdout.lock();
	while let Ok(msg) = rx.recv() {
		if stdout.write_all(msg.as_bytes()).is_err() {
			break;
		}
	}
	Ok(())
}

fn tail_one(
	source: TailSource,
	lines: usize,
	follow: bool,
	grep: Option<&GrepFilter>,
	use_colours: bool,
	tx: Sender<String>,
) {
	let TailSource {
		prefix,
		path,
		formatter,
	} = source;

	if let Ok(initial) = read_last_n_lines(&path, lines) {
		for line in initial {
			if grep.is_some_and(|g| !g.matches(&line)) {
				continue;
			}
			let formatted = formatter(&line, use_colours);
			if tx.send(format!("{prefix} {formatted}\n")).is_err() {
				return;
			}
		}
	}

	if !follow {
		return;
	}

	follow_file(&path, &prefix, grep, formatter, use_colours, &tx);
}

/// Read the last `n` lines of `path` without loading the whole file.
///
/// pm2 log files on Windows can grow to many gigabytes (Tamanu services log
/// heavily and rotation is operator-managed). The previous implementation
/// `std::fs::read_to_string`-d the entire file before slicing the tail,
/// which lets a multi-GB log file pin all of bestool's memory and freeze the
/// host — exactly the pathological state operators were hitting.
///
/// This version seeks to the end and reads backward in fixed-size chunks
/// until it's accumulated more than `n` newlines (or hit the start of the
/// file). The kept buffer is therefore bounded by roughly `n × avg-line-len +
/// CHUNK`, independent of total file size.
fn read_last_n_lines(path: &Path, n: usize) -> std::io::Result<Vec<String>> {
	if n == 0 {
		return Ok(Vec::new());
	}

	let mut file = File::open(path)?;
	let mut pos = file.seek(SeekFrom::End(0))?;
	if pos == 0 {
		return Ok(Vec::new());
	}

	const CHUNK: u64 = 8 * 1024;
	let mut buf: Vec<u8> = Vec::new();

	while pos > 0 {
		let to_read = CHUNK.min(pos);
		pos -= to_read;
		file.seek(SeekFrom::Start(pos))?;
		let mut chunk = vec![0u8; to_read as usize];
		file.read_exact(&mut chunk)?;
		chunk.extend_from_slice(&buf);
		buf = chunk;
		// Stop once we've crossed the n-th line boundary from the end. We need
		// *more than* `n` newlines so the first kept line is bounded on the
		// left by a real newline (rather than possibly being mid-line).
		if buf.iter().filter(|&&b| b == b'\n').count() > n {
			break;
		}
	}

	// `from_utf8_lossy` keeps us safe if a backward chunk boundary split a
	// multi-byte UTF-8 codepoint — corrupted byte sequences become `U+FFFD`
	// rather than panicking. Log files we tail are normally ASCII anyway.
	let text = String::from_utf8_lossy(&buf);
	let lines: Vec<&str> = text.lines().collect();
	let start = lines.len().saturating_sub(n);
	Ok(lines[start..].iter().map(|s| s.to_string()).collect())
}

/// Everything a follow needs to render and emit a line, apart from the file
/// being read and how far into it we've got.
struct Follower<'a> {
	prefix: &'a str,
	grep: Option<&'a GrepFilter>,
	formatter: LineFormatter,
	use_colours: bool,
	tx: &'a Sender<String>,
}

impl Follower<'_> {
	/// Read whatever `file` holds beyond `pos`, emit the complete lines found,
	/// and advance `pos`. Returns false once the receiver has hung up.
	fn pump(&self, file: &mut File, pos: &mut u64, leftover: &mut String) -> bool {
		let end = match file.metadata() {
			Ok(m) => m.len(),
			Err(_) => return true,
		};
		if end <= *pos {
			return true;
		}
		// Cap how much we pull in one pass: consuming a whole freshly-rotated
		// file in a single read would otherwise allocate hundreds of MB at once,
		// the same class of OOM as `read_last_n_lines` used to hit.
		const MAX_PER_PASS: u64 = 4 * 1024 * 1024;
		let to_read = (end - *pos).min(MAX_PER_PASS) as usize;
		let mut buf = vec![0u8; to_read];
		if file.seek(SeekFrom::Start(*pos)).is_err() || file.read_exact(&mut buf).is_err() {
			return true;
		}
		*pos += to_read as u64;
		leftover.push_str(&String::from_utf8_lossy(&buf));

		while let Some(idx) = leftover.find('\n') {
			let line: String = leftover.drain(..=idx).collect();
			let line = line.trim_end_matches('\n').trim_end_matches('\r');
			if self.grep.is_some_and(|g| !g.matches(line)) {
				continue;
			}
			let formatted = (self.formatter)(line, self.use_colours);
			if self
				.tx
				.send(format!("{} {formatted}\n", self.prefix))
				.is_err()
			{
				return false;
			}
		}
		true
	}
}

/// spec: LOG#options
fn follow_file(
	path: &Path,
	prefix: &str,
	grep: Option<&GrepFilter>,
	formatter: LineFormatter,
	use_colours: bool,
	tx: &Sender<String>,
) {
	let follower = Follower {
		prefix,
		grep,
		formatter,
		use_colours,
		tx,
	};

	let mut file = match File::open(path) {
		Ok(f) => f,
		Err(_) => return,
	};
	let mut pos = file.seek(SeekFrom::End(0)).unwrap_or(0);
	let mut leftover = String::new();

	loop {
		thread::sleep(Duration::from_millis(500));

		// Stat the path, not the handle we hold. Rotation renames the live file
		// away and creates a fresh one in its place, so the handle would go on
		// naming a file that never grows again — a follow watching it would fall
		// permanently silent with no error, and could never see the size *drop*
		// that signals a replacement. The path always names the live file.
		let live_size = match std::fs::metadata(path) {
			Ok(m) => m.len(),
			Err(_) => continue,
		};

		if live_size < pos {
			// Replaced or emptied. Finish reading the handle we still hold so
			// entries written just before the rotation aren't lost, then follow
			// the replacement from its start. A trailing partial line belongs to
			// the old file and would corrupt the new file's first line, so the
			// carry-over buffer is dropped with it.
			if !follower.pump(&mut file, &mut pos, &mut leftover) {
				return;
			}
			file = match File::open(path) {
				Ok(f) => f,
				Err(_) => continue,
			};
			pos = 0;
			leftover.clear();
			continue;
		}
		if live_size == pos {
			continue;
		}
		if !follower.pump(&mut file, &mut pos, &mut leftover) {
			return;
		}
	}
}

#[cfg(test)]
mod tests {
	use bestool_tamanu::config::TamanuConfig;

	use super::*;

	fn cfg(facility: bool, fhir_worker: bool) -> TamanuConfig {
		let mut json = serde_json::json!({
			"db": { "name": "x", "username": "u", "password": "p" },
			"integrations": { "fhir": { "worker": { "enabled": fhir_worker } } },
		});
		if facility {
			json["serverFacilityIds"] = serde_json::json!(["facility-x"]);
		}
		serde_json::from_value(json).unwrap()
	}

	#[test]
	fn select_empty_includes_caddy_and_all_tamanu() {
		let s = select(&[]);
		assert!(s.include_caddy);
		assert!(!s.include_postgres);
		assert!(s.all_tamanu);
		assert!(s.tamanu_names.is_empty());
	}

	#[test]
	fn select_caddy_alone_does_not_imply_all_tamanu() {
		// Regression: `bestool tamanu logs caddy` used to tail every service
		// because empty `tamanu_names` was conflated with "no filter at all".
		let s = select(&["caddy".to_string()]);
		assert!(s.include_caddy);
		assert!(!s.include_postgres);
		assert!(!s.all_tamanu);
		assert!(s.tamanu_names.is_empty());
	}

	#[test]
	fn select_caddy_with_others() {
		let s = select(&["caddy".to_string(), "api".to_string()]);
		assert!(s.include_caddy);
		assert!(!s.include_postgres);
		assert!(!s.all_tamanu);
		assert_eq!(s.tamanu_names, vec!["api".to_string()]);
	}

	#[test]
	fn select_without_caddy_excludes_it() {
		let s = select(&["api".to_string(), "tasks".to_string()]);
		assert!(!s.include_caddy);
		assert!(!s.include_postgres);
		assert!(!s.all_tamanu);
		assert_eq!(s.tamanu_names, vec!["api".to_string(), "tasks".to_string()]);
	}

	#[test]
	fn select_postgres_alone_does_not_imply_all_tamanu() {
		let s = select(&["postgres".to_string()]);
		assert!(s.include_postgres);
		assert!(!s.include_caddy);
		assert!(!s.all_tamanu);
		assert!(s.tamanu_names.is_empty());
	}

	#[test]
	fn select_postgres_alias_pg() {
		let s = select(&["pg".to_string()]);
		assert!(s.include_postgres);
		assert!(s.tamanu_names.is_empty());
	}

	#[test]
	fn select_postgres_with_caddy_and_others() {
		let s = select(&["psql".to_string(), "caddy".to_string(), "api".to_string()]);
		assert!(s.include_postgres);
		assert!(s.include_caddy);
		assert!(!s.all_tamanu);
		assert_eq!(s.tamanu_names, vec!["api".to_string()]);
	}

	#[test]
	fn is_postgres_alias_accepts_known_spellings() {
		for name in [
			"postgres",
			"postgresql",
			"postgre",
			"pg",
			"psql",
			"pgsql",
			"Postgres",
			"POSTGRESQL",
			"PG",
		] {
			assert!(is_postgres_alias(name), "expected {name} to match");
		}
	}

	#[test]
	fn is_postgres_alias_rejects_others() {
		for name in ["api", "caddy", "postgresqlx", "p", "pgbouncer", ""] {
			assert!(!is_postgres_alias(name), "expected {name} not to match");
		}
	}

	#[test]
	fn dir_prefix_labels_with_source_and_filename() {
		let mut p = PathBuf::from(POSTGRES_LOG_DIR);
		p.push("postgresql-16-main.log");
		assert_eq!(
			dir_prefix(&p, POSTGRES_LABEL),
			"[postgresql/postgresql-16-main.log]"
		);

		let mut c = PathBuf::from(CADDY_LOG_DIR);
		c.push("access.log");
		assert_eq!(dir_prefix(&c, CADDY), "[caddy/access.log]");
	}

	#[test]
	fn log_files_in_returns_sorted_live_logs_only() {
		let tmp = tempfile::tempdir().unwrap();
		for name in [
			"access.log",
			"other.log",
			// caddy gzips its rolled files, logrotate leaves numbered ones
			"access-2026-08-04T09-34-07.660-size.log.gz",
			"postgresql-16-main.log.1",
			"notes.txt",
		] {
			std::fs::write(tmp.path().join(name), "x\n").unwrap();
		}
		std::fs::create_dir(tmp.path().join("subdir.log")).unwrap();

		let found: Vec<String> = log_files_in(tmp.path())
			.iter()
			.map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
			.collect();
		assert_eq!(found, vec!["access.log", "other.log"]);
	}

	#[test]
	fn log_files_in_absent_dir_is_empty() {
		let tmp = tempfile::tempdir().unwrap();
		assert!(log_files_in(&tmp.path().join("nope")).is_empty());
	}

	#[test]
	fn log_files_in_present_but_empty_dir_is_empty() {
		// caddy's unit creates /var/log/caddy on every start, so an empty
		// directory must not be mistaken for "access entries live here".
		let tmp = tempfile::tempdir().unwrap();
		assert!(log_files_in(tmp.path()).is_empty());
	}

	#[test]
	fn read_last_n_lines_returns_trailing_lines() {
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("log.txt");
		std::fs::write(&path, "a\nb\nc\nd\ne\n").unwrap();
		let last = read_last_n_lines(&path, 3).unwrap();
		assert_eq!(last, vec!["c", "d", "e"]);
	}

	#[test]
	fn read_last_n_lines_handles_n_greater_than_file() {
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("log.txt");
		std::fs::write(&path, "only\n").unwrap();
		let last = read_last_n_lines(&path, 10).unwrap();
		assert_eq!(last, vec!["only"]);
	}

	#[test]
	fn grep_filter_inverts_when_invert_set() {
		let g = GrepFilter {
			regex: Regex::new(r"error").unwrap(),
			invert: true,
		};
		assert!(!g.matches("an error happened"));
		assert!(g.matches("an info line"));
	}

	#[test]
	fn grep_filter_matches_normally_when_not_inverted() {
		let g = GrepFilter {
			regex: Regex::new(r"error").unwrap(),
			invert: false,
		};
		assert!(g.matches("an error happened"));
		assert!(!g.matches("an info line"));
	}

	#[test]
	fn pm2_tail_invert_grep_emits_non_matches() {
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("invert.log");
		std::fs::write(
			&path,
			"alpha info: ok\nbeta error: boom\ngamma info: ok\ndelta error: kaboom\n",
		)
		.unwrap();
		let source = pm2_log_to_tail(LogSource {
			name: "tamanu-api".into(),
			pm_id: Some(1),
			stream: pm2::LogStream::Out,
			path,
		});
		let g = GrepFilter {
			regex: Regex::new(r"error").unwrap(),
			invert: true,
		};
		let (tx, rx) = std::sync::mpsc::channel::<String>();
		std::thread::spawn(move || tail_one(source, 10, false, Some(&g), false, tx));
		let mut received = Vec::new();
		while let Ok(msg) = rx.recv() {
			received.push(msg.trim_end_matches('\n').to_string());
		}
		assert_eq!(received.len(), 2);
		assert!(received[0].contains("alpha info"));
		assert!(received[1].contains("gamma info"));
	}

	#[test]
	fn read_last_n_lines_empty_file() {
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("log.txt");
		std::fs::write(&path, "").unwrap();
		let last = read_last_n_lines(&path, 10).unwrap();
		assert!(last.is_empty());
	}

	#[test]
	fn read_last_n_lines_zero_returns_empty_without_reading() {
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("log.txt");
		std::fs::write(&path, "a\nb\nc\n").unwrap();
		assert!(read_last_n_lines(&path, 0).unwrap().is_empty());
	}

	#[test]
	fn read_last_n_lines_no_trailing_newline() {
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("log.txt");
		std::fs::write(&path, "a\nb\nc").unwrap();
		assert_eq!(read_last_n_lines(&path, 2).unwrap(), vec!["b", "c"]);
	}

	#[test]
	fn read_last_n_lines_handles_file_much_larger_than_request() {
		// The whole point of the rewrite: we must not load the entire file
		// to return the trailing handful of lines. Build a file that's well
		// over the backward-read chunk size (8 KiB) and check we still get a
		// tight, correct tail.
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("big.log");
		let mut contents = String::with_capacity(64 * 1024);
		for i in 0..4096 {
			contents.push_str(&format!("line-{i}\n"));
		}
		std::fs::write(&path, &contents).unwrap();
		let last = read_last_n_lines(&path, 5).unwrap();
		assert_eq!(
			last,
			vec![
				"line-4091",
				"line-4092",
				"line-4093",
				"line-4094",
				"line-4095"
			]
		);
	}

	#[test]
	fn read_last_n_lines_handles_n_spanning_multiple_backward_chunks() {
		// Force the backward-read loop to iterate more than once.
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("big.log");
		// Each line is 50 bytes; 1000 lines = ~50 KiB, asking for 800 lines
		// requires reading back more than one 8 KiB chunk.
		let mut contents = String::new();
		for i in 0..1000 {
			contents.push_str(&format!("{:>48}\n", i));
		}
		std::fs::write(&path, &contents).unwrap();
		let last = read_last_n_lines(&path, 800).unwrap();
		assert_eq!(last.len(), 800);
		assert_eq!(last.first().unwrap().trim(), "200");
		assert_eq!(last.last().unwrap().trim(), "999");
	}

	#[test]
	fn pm2_tail_initial_filters_with_grep() {
		// Drive `tail_one` over a fake log file, with grep set, and confirm
		// only matching lines are sent through the channel.
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("tamanu-api-out-1.log");
		std::fs::write(
			&path,
			"alpha\nbeta error: boom\ngamma\ndelta error: kaboom\n",
		)
		.unwrap();
		let source = pm2_log_to_tail(LogSource {
			name: "tamanu-api".into(),
			pm_id: Some(1),
			stream: pm2::LogStream::Out,
			path,
		});
		let g = GrepFilter {
			regex: Regex::new(r"error").unwrap(),
			invert: false,
		};
		let (tx, rx) = std::sync::mpsc::channel::<String>();
		std::thread::spawn(move || tail_one(source, 10, false, Some(&g), false, tx));
		let mut received = Vec::new();
		while let Ok(msg) = rx.recv() {
			received.push(msg.trim_end_matches('\n').to_string());
		}
		assert_eq!(received.len(), 2);
		assert!(received[0].contains("beta error: boom"));
		assert!(received[1].contains("delta error: kaboom"));
	}

	#[test]
	fn pm2_tail_initial_no_grep_emits_all() {
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("x.log");
		std::fs::write(&path, "a\nb\nc\n").unwrap();
		let source = pm2_log_to_tail(LogSource {
			name: "x".into(),
			pm_id: Some(0),
			stream: pm2::LogStream::Out,
			path,
		});
		let (tx, rx) = std::sync::mpsc::channel::<String>();
		std::thread::spawn(move || tail_one(source, 10, false, None, false, tx));
		let mut received = Vec::new();
		while let Ok(msg) = rx.recv() {
			received.push(msg);
		}
		assert_eq!(received.len(), 3);
	}

	#[test]
	fn format_log_line_passes_non_json_through() {
		assert_eq!(format_log_line("plain text line", true), "plain text line");
	}

	#[test]
	fn format_log_line_no_color_passes_json_through() {
		let line = r#"{"level":"info","msg":"hello"}"#;
		assert_eq!(format_log_line(line, false), line);
	}

	#[test]
	fn format_log_line_colors_json() {
		// We don't lock in the exact ANSI codes — just check that the colored
		// output contains the expected literal pieces and is decorated with
		// escape codes.
		let line = r#"{"level":"info","msg":"hi","status":200}"#;
		let out = format_log_line(line, true);
		assert!(out.contains("\u{1b}["), "expected ANSI escapes in: {out:?}");
		assert!(out.contains("level"));
		assert!(out.contains("info"));
		assert!(out.contains("200"));
	}

	#[test]
	fn format_log_line_handles_malformed_json() {
		let line = "{not really json";
		assert_eq!(format_log_line(line, true), line);
	}

	/// A real caddy access entry, verbatim from caddy 2.11.4 with its default
	/// encoder. Note `ts` is the second key, not the first: reserialising must
	/// not reorder it.
	const CADDY_ACCESS: &str = r#"{"level":"info","ts":1785835518.192638,"logger":"http.log.access.log0","msg":"handled request","request":{"remote_ip":"::1","method":"GET","host":"localhost","uri":"/hello"},"duration":0.000054859,"size":2,"status":200}"#;

	#[test]
	fn epoch_ts_becomes_rfc3339_in_utc_with_microseconds() {
		assert_eq!(
			epoch_seconds_to_rfc3339(1785835518.192638).unwrap(),
			"2026-08-04T09:25:18.192638Z"
		);
	}

	#[test]
	fn caddy_access_line_gets_a_readable_ts() {
		let out = format_log_line(CADDY_ACCESS, false);
		assert!(
			out.contains(r#""ts":"2026-08-04T09:25:18.192638Z""#),
			"got: {out}"
		);
		assert!(!out.contains("1785835518"), "epoch left behind in: {out}");
	}

	#[test]
	fn rewriting_ts_preserves_every_other_field_and_their_order() {
		let out = format_log_line(CADDY_ACCESS, false);
		let keys = |s: &str| {
			serde_json::from_str::<Value>(s)
				.unwrap()
				.as_object()
				.unwrap()
				.keys()
				.cloned()
				.collect::<Vec<_>>()
		};
		assert_eq!(keys(CADDY_ACCESS), keys(&out));

		// everything but ts survives untouched
		let before = serde_json::from_str::<Value>(CADDY_ACCESS).unwrap();
		let after = serde_json::from_str::<Value>(&out).unwrap();
		for (key, value) in before.as_object().unwrap() {
			if key == "ts" {
				continue;
			}
			assert_eq!(after.get(key), Some(value), "field {key} changed");
		}
	}

	#[test]
	fn already_formatted_ts_is_left_alone() {
		// What caddy emits under `time_format rfc3339_nano`. The rewrite has to
		// retire itself here without needing to know the deployment's config.
		let line =
			r#"{"level":"info","ts":"2026-08-04T09:25:18.279840514Z","msg":"handled request"}"#;
		assert_eq!(format_log_line(line, false), line);
	}

	#[test]
	fn numeric_ts_outside_epoch_range_is_left_alone() {
		// Some other service's `ts` that isn't a timestamp at all.
		for line in [
			r#"{"ts":42,"msg":"a counter"}"#,
			r#"{"ts":0,"msg":"zero"}"#,
			r#"{"ts":-1785835518.1,"msg":"negative"}"#,
			r#"{"ts":99999999999999.0,"msg":"far future"}"#,
		] {
			assert_eq!(format_log_line(line, false), line, "line: {line}");
		}
	}

	#[test]
	fn line_without_ts_passes_through_byte_identical() {
		let line = r#"{"level":"info","msg":"no timestamp here"}"#;
		assert_eq!(format_log_line(line, false), line);
	}

	#[test]
	fn ts_is_rewritten_under_colour_too() {
		let out = format_log_line(CADDY_ACCESS, true);
		assert!(out.contains("2026-08-04T09:25:18.192638Z"), "got: {out}");
		assert!(out.contains("\u{1b}["), "expected ANSI escapes in: {out}");
	}

	/// Spawn a follow on `path` and hand back the channel it writes to.
	fn spawn_follow(path: &Path) -> std::sync::mpsc::Receiver<String> {
		let (tx, rx) = std::sync::mpsc::channel::<String>();
		let path = path.to_path_buf();
		thread::spawn(move || {
			follow_file(&path, "[caddy/access.log]", None, plain_line, false, &tx)
		});
		rx
	}

	/// `follow_file` ticks every 500ms, so give each expected line several ticks
	/// before calling it lost.
	fn next_line(rx: &std::sync::mpsc::Receiver<String>) -> String {
		rx.recv_timeout(Duration::from_secs(10))
			.expect("expected a line within 10s")
			.trim_end()
			.to_string()
	}

	#[test]
	fn follow_survives_a_file_being_rotated_away() {
		// Caddy's roller renames the live file and creates a fresh one in its
		// place, so a follow holding the old handle would go permanently silent.
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("access.log");
		std::fs::write(&path, "pre-existing content not part of the tail\n").unwrap();

		let rx = spawn_follow(&path);
		// Let the follow open the file and seek to its end.
		thread::sleep(Duration::from_millis(800));

		{
			let mut f = std::fs::OpenOptions::new()
				.append(true)
				.open(&path)
				.unwrap();
			writeln!(f, "before-roll").unwrap();
		}
		assert!(next_line(&rx).ends_with("before-roll"));

		// Roll: rename away, then a fresh file at the same path.
		std::fs::rename(&path, tmp.path().join("access-2026-08-04T09-34-07.log")).unwrap();
		std::fs::write(&path, "after-roll\n").unwrap();

		assert!(next_line(&rx).ends_with("after-roll"));
	}

	#[test]
	fn follow_drains_the_old_file_before_moving_to_its_replacement() {
		// Lines written just before a roll must not be lost to it, whether or
		// not a tick happened to read them first.
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("access.log");
		std::fs::write(&path, "pre-existing content not part of the tail\n").unwrap();

		let rx = spawn_follow(&path);
		thread::sleep(Duration::from_millis(800));

		{
			let mut f = std::fs::OpenOptions::new()
				.append(true)
				.open(&path)
				.unwrap();
			writeln!(f, "last-before-roll").unwrap();
		}
		// Roll immediately, without giving the follow a tick to read that line.
		std::fs::rename(&path, tmp.path().join("access-rolled.log")).unwrap();
		std::fs::write(&path, "first-after-roll\n").unwrap();

		assert!(next_line(&rx).ends_with("last-before-roll"));
		assert!(next_line(&rx).ends_with("first-after-roll"));
	}

	#[test]
	fn follow_survives_a_file_being_emptied_in_place() {
		let tmp = tempfile::tempdir().unwrap();
		let path = tmp.path().join("access.log");
		std::fs::write(&path, "pre-existing content not part of the tail\n").unwrap();

		let rx = spawn_follow(&path);
		thread::sleep(Duration::from_millis(800));

		std::fs::write(&path, "after-truncate\n").unwrap();
		assert!(next_line(&rx).ends_with("after-truncate"));
	}

	#[test]
	fn journalctl_pattern_handles_each_instance_kind() {
		let exps = services::expected(
			Supervisor::Systemd,
			ApiServerKind::Facility,
			Some(&cfg(true, false)),
			Some(false),
			false,
		);
		let tasks = exps
			.iter()
			.find(|e| e.name == "tamanu-facility-tasks")
			.unwrap();
		assert_eq!(journalctl_pattern(tasks), "tamanu-facility-tasks.service");

		let api = exps
			.iter()
			.find(|e| e.name == "tamanu-facility-api")
			.unwrap();
		assert_eq!(journalctl_pattern(api), "tamanu-facility-api@*.service");

		let frontend = exps.iter().find(|e| e.name == "tamanu-frontend").unwrap();
		assert_eq!(journalctl_pattern(frontend), "tamanu-frontend@*.service");
	}
}
