//! A systemd unit's file state, as `systemctl is-enabled` reports it.
//!
//! The host checks read it through `systemctl` like their other readings, so
//! they carry no D-Bus client of their own.

#[cfg(target_os = "linux")]
use std::{process::Stdio, time::Duration};

#[cfg(target_os = "linux")]
use tokio::process::Command;

/// How long `systemctl` may take to answer. A manager that never answers must
/// not hold up the rest of the sweep; a healthy one answers in milliseconds.
#[cfg(target_os = "linux")]
const TIMEOUT: Duration = Duration::from_secs(5);

/// The unit file state of `unit` (`enabled`, `enabled-runtime`, `disabled`,
/// `static`, `masked`, …), `None` when systemd has no unit file for it, or why
/// the state could not be told.
#[cfg(target_os = "linux")]
pub(crate) async fn state(unit: &str) -> Result<Option<String>, String> {
	let child = Command::new("systemctl")
		.arg("is-enabled")
		.arg("--")
		.arg(unit)
		.stdin(Stdio::null())
		.kill_on_drop(true)
		.output();
	match tokio::time::timeout(TIMEOUT, child).await {
		Err(_) => Err(format!(
			"systemctl is-enabled {unit} did not answer within {TIMEOUT:?}"
		)),
		Ok(Err(err)) => Err(format!("could not run systemctl: {err}")),
		Ok(Ok(output)) => parse(
			&String::from_utf8_lossy(&output.stdout),
			&String::from_utf8_lossy(&output.stderr),
		),
	}
}

/// Read `systemctl is-enabled`'s output. The state is printed whatever the
/// exit status: disabled, masked and missing units exit non-zero but still name
/// their state. Output with no state (an older systemd reporting a missing
/// unit only on stderr, or a manager that is not running) cannot be read.
#[cfg(any(target_os = "linux", test))]
fn parse(stdout: &str, stderr: &str) -> Result<Option<String>, String> {
	match stdout.lines().next().map(str::trim) {
		Some("not-found") => Ok(None),
		Some(state) if !state.is_empty() => Ok(Some(state.to_owned())),
		_ => match stderr.trim() {
			"" => Err("systemctl is-enabled printed no state".into()),
			err => Err(err.to_owned()),
		},
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_the_state_line() {
		assert_eq!(parse("enabled\n", ""), Ok(Some("enabled".into())));
		assert_eq!(
			parse("enabled-runtime\n", ""),
			Ok(Some("enabled-runtime".into()))
		);
	}

	#[test]
	fn reads_a_state_printed_with_a_failing_exit() {
		assert_eq!(parse("disabled\n", ""), Ok(Some("disabled".into())));
		assert_eq!(parse("masked\n", ""), Ok(Some("masked".into())));
	}

	#[test]
	fn not_found_has_no_unit_file() {
		assert_eq!(parse("not-found\n", ""), Ok(None));
	}

	#[test]
	fn no_state_cannot_be_read_and_says_why() {
		assert_eq!(
			parse(
				"",
				"Failed to get unit file state for x.service: No such file or directory\n"
			),
			Err("Failed to get unit file state for x.service: No such file or directory".into())
		);
		assert_eq!(
			parse("\n", ""),
			Err("systemctl is-enabled printed no state".into())
		);
	}
}
