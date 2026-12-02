//! Whether the clock is synchronised to an upstream time source.
//!
//! spec: CHK-HST#clock-synchronisation

use tokio::process::Command;

use super::CommandError;
use crate::check::Check;

const NAME: &str = "time_sync";

/// What the machine's time service reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
	/// The service asked: `timedatectl` or `w32tm`.
	pub service: &'static str,
	pub synchronized: bool,
	/// The upstream source, where the service names one.
	pub source: Option<String>,
}

pub async fn run() -> Check {
	match gather().await {
		Ok(reading) => grade(reading),
		Err(outcome) => outcome,
	}
}

pub async fn gather() -> Result<Reading, Check> {
	if cfg!(target_os = "linux") {
		return gather_linux().await;
	}
	if cfg!(target_os = "windows") {
		return gather_windows().await;
	}
	Err(Check::skip(
		NAME,
		"not supported on this platform",
		"no time-sync probe available outside Linux and Windows",
	))
}

pub fn grade(reading: Reading) -> Check {
	let check = if reading.synchronized {
		Check::pass(
			NAME,
			format!(
				"NTP synchronised{}",
				reading
					.source
					.as_deref()
					.map(|s| format!(" via {s}"))
					.unwrap_or_default()
			),
		)
	} else {
		Check::warning(
			NAME,
			"NTP not synchronised",
			reading
				.source
				.as_deref()
				.map(|s| format!("source is {s}"))
				.unwrap_or_else(|| format!("{} reports unsynchronised", reading.service)),
		)
	};
	let check = check
		.with_detail("synchronized", reading.synchronized)
		.with_detail("service", reading.service);
	match reading.source {
		Some(source) => check.with_detail("source", source),
		None => check,
	}
}

async fn gather_linux() -> Result<Reading, Check> {
	let mut cmd = Command::new("timedatectl");
	cmd.args(["show", "-p", "NTPSynchronized", "--value"]);
	let output = match super::output(cmd).await {
		Ok(o) if o.status.success() => o,
		Ok(o) => {
			return Err(Check::broken(
				NAME,
				"timedatectl failed",
				format!(
					"`timedatectl show` exited {}: {}",
					o.status,
					String::from_utf8_lossy(&o.stderr).trim()
				),
			));
		}
		Err(e @ CommandError::TimedOut(_)) => {
			return Err(Check::broken(
				NAME,
				"timedatectl did not answer",
				format!("`timedatectl show` {e}"),
			));
		}
		Err(e @ CommandError::Io(_)) => {
			return Err(Check::broken(
				NAME,
				"timedatectl unavailable",
				format!("could not run timedatectl: {e}"),
			));
		}
	};
	let synchronized =
		parse_timedatectl(&String::from_utf8_lossy(&output.stdout)).ok_or_else(|| {
			Check::broken(
				NAME,
				"timedatectl output unparseable",
				"NTPSynchronized was neither yes nor no",
			)
		})?;
	Ok(Reading {
		service: "timedatectl",
		synchronized,
		source: None,
	})
}

fn parse_timedatectl(stdout: &str) -> Option<bool> {
	match stdout.trim() {
		"yes" => Some(true),
		"no" => Some(false),
		_ => None,
	}
}

/// Probe Windows time service via `w32tm /query /status`.
///
/// We look for two signals:
///   * a `Source:` line that *isn't* "Local CMOS Clock" / "Free-running System
///     Clock" — anything else (an NTP peer, domain controller, etc.) means the
///     machine is genuinely getting time from somewhere upstream;
///   * a `Leap Indicator:` line that contains "no warning" — the standard
///     "all good" sentinel.
///
/// If neither line is present (older Windows builds, locked-down configs), the
/// state cannot be told and the check is broken rather than guessing.
async fn gather_windows() -> Result<Reading, Check> {
	let mut cmd = Command::new("w32tm");
	cmd.args(["/query", "/status"]);
	let output = match super::output(cmd).await {
		Ok(o) if o.status.success() => o,
		Ok(o) => {
			return Err(Check::broken(
				NAME,
				"w32tm failed",
				format!(
					"`w32tm /query /status` exited {}: {}",
					o.status,
					String::from_utf8_lossy(&o.stderr).trim()
				),
			));
		}
		Err(e @ CommandError::TimedOut(_)) => {
			return Err(Check::broken(
				NAME,
				"w32tm did not answer",
				format!("`w32tm /query /status` {e}"),
			));
		}
		Err(e @ CommandError::Io(_)) => {
			return Err(Check::broken(
				NAME,
				"w32tm unavailable",
				format!("could not run w32tm: {e}"),
			));
		}
	};
	let parsed = parse_w32tm_status(&String::from_utf8_lossy(&output.stdout));
	let synchronized = parsed.synchronized.ok_or_else(|| {
		Check::broken(
			NAME,
			"w32tm output unparseable",
			"could not determine synchronisation state from w32tm output",
		)
	})?;
	Ok(Reading {
		service: "w32tm",
		synchronized,
		source: parsed.source,
	})
}

#[derive(Debug, Default, PartialEq, Eq)]
struct W32TmStatus {
	source: Option<String>,
	synchronized: Option<bool>,
}

fn parse_w32tm_status(text: &str) -> W32TmStatus {
	let mut out = W32TmStatus::default();
	for line in text.lines() {
		let line = line.trim();
		if let Some(rest) = line.strip_prefix("Source:") {
			let s = rest.trim().to_string();
			if !s.is_empty() {
				out.source = Some(s);
			}
		} else if let Some(rest) = line.strip_prefix("Leap Indicator:") {
			// Sample: "Leap Indicator: 0(no warning)". "no warning" is the
			// good signal; anything else (or absent) means not synced.
			out.synchronized = Some(rest.to_lowercase().contains("no warning"));
		}
	}
	// If we never saw the Leap Indicator line but the source is the local
	// clock, treat that as "not synced from upstream".
	if out.synchronized.is_none()
		&& let Some(src) = out.source.as_deref()
		&& (src.eq_ignore_ascii_case("Local CMOS Clock")
			|| src.eq_ignore_ascii_case("Free-running System Clock"))
	{
		out.synchronized = Some(false);
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_w32tm_synchronised_with_peer() {
		let text = "Leap Indicator: 0(no warning)\n\
		            Stratum: 3 (secondary reference)\n\
		            Source: time.windows.com,0x1\n";
		assert_eq!(
			parse_w32tm_status(text),
			W32TmStatus {
				source: Some("time.windows.com,0x1".into()),
				synchronized: Some(true),
			}
		);
	}

	#[test]
	fn parses_w32tm_unsynchronised_local_clock() {
		let text = "Stratum: 0\nSource: Local CMOS Clock\n";
		assert_eq!(
			parse_w32tm_status(text),
			W32TmStatus {
				source: Some("Local CMOS Clock".into()),
				synchronized: Some(false),
			}
		);
	}

	#[test]
	fn parses_w32tm_leap_other_than_no_warning_is_unsync() {
		let text = "Leap Indicator: 3(not synchronised)\nSource: foo\n";
		assert_eq!(
			parse_w32tm_status(text).synchronized,
			Some(false),
			"any leap indicator that isn't \"no warning\" means out of sync"
		);
	}

	#[test]
	fn timedatectl_answers_yes_or_no() {
		assert_eq!(parse_timedatectl("yes\n"), Some(true));
		assert_eq!(parse_timedatectl("no\n"), Some(false));
		assert_eq!(parse_timedatectl(""), None);
	}

	#[test]
	fn an_unsynchronised_clock_warns() {
		let check = grade(Reading {
			service: "timedatectl",
			synchronized: false,
			source: None,
		});
		assert!(matches!(
			check.status,
			crate::check::CheckStatus::Warning(_)
		));
		assert_eq!(check.details["synchronized"], false);
	}

	#[test]
	fn parses_w32tm_unparseable_yields_none() {
		assert_eq!(parse_w32tm_status("garbage\n\n").synchronized, None);
	}
}
