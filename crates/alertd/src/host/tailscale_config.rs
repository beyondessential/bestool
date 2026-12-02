//! Tailscale boot / startup configuration healthcheck.
//!
//! Tailscale is the remote-access path to these hosts, so it has to come back
//! on its own after a reboot. This check verifies that:
//!   * Linux: `tailscaled.service` is enabled persistently. A unit enabled only
//!     at runtime lives under /run and is gone after a reboot.
//!   * Windows: the Tailscale service is set to start automatically, is set to
//!     "Automatic (Delayed Start)", and Tailscale is configured to run
//!     unattended (the `ForceDaemon` preference, surfaced as "Run unattended"
//!     in the GUI) so the tunnel stays up with no user logged in.
//!
//! When Tailscale isn't installed the check skips. A configuration that would
//! leave the host unreachable over tailscale after a reboot — not starting at
//! boot, or (Windows) not running unattended so the tunnel waits for a login —
//! fails, because a reboot would strand the box. The Windows delayed-start
//! preference is a warning instead: a non-delayed automatic service still comes
//! up at boot, so it doesn't cost us access. When whether it runs unattended
//! cannot be read and nothing else is wrong, the check is broken.
//!
//! spec: CHK-HST#tailscale-boot-configuration

use serde_json::Value;
#[cfg(target_os = "windows")]
use tokio::process::Command;

use crate::check::Check;

const CHECK_NAME: &str = "tailscale_config";

const UNIT: &str = "tailscaled.service";

/// How Tailscale is set up to start.
#[derive(Debug, Clone)]
pub enum Reading {
	/// The unit file state of the Tailscale daemon's systemd unit.
	Systemd { unit_file_state: String },
	/// The Tailscale Windows service's start configuration, and whether
	/// Tailscale runs unattended, `None` when that could not be read.
	Windows {
		start: StartConfig,
		force_daemon: Option<bool>,
	},
}

pub async fn run() -> Check {
	match gather().await {
		Ok(reading) => grade(&reading),
		Err(outcome) => outcome,
	}
}

#[cfg(target_os = "linux")]
pub async fn gather() -> Result<Reading, Check> {
	match bestool_systemd::unit_file_state(UNIT).await {
		Ok(Some(unit_file_state)) => Ok(Reading::Systemd { unit_file_state }),
		Ok(None) => Err(Check::skip(
			CHECK_NAME,
			"tailscale not installed",
			format!("no {UNIT} unit on this host"),
		)),
		Err(err) => Err(Check::broken(
			CHECK_NAME,
			"could not query systemd",
			format!("is-enabled {UNIT}: {err}"),
		)),
	}
}

#[cfg(target_os = "windows")]
pub async fn gather() -> Result<Reading, Check> {
	// The Tailscale installer registers its daemon under this service name.
	const SERVICE: &str = "Tailscale";

	let start = match query_service_start(SERVICE).await {
		ServiceStartQuery::NotInstalled => {
			return Err(Check::skip(
				CHECK_NAME,
				"tailscale not installed",
				format!("no {SERVICE} service registered"),
			));
		}
		ServiceStartQuery::Error(err) => {
			return Err(Check::broken(
				CHECK_NAME,
				"could not query tailscale service",
				err,
			));
		}
		ServiceStartQuery::Config(cfg) => cfg,
	};
	Ok(Reading::Windows {
		start,
		force_daemon: query_force_daemon().await,
	})
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub async fn gather() -> Result<Reading, Check> {
	Err(Check::skip(
		CHECK_NAME,
		"tailscale config check skipped on this platform",
		"boot-configuration checks only apply to Linux and Windows",
	))
}

pub fn grade(reading: &Reading) -> Check {
	match reading {
		Reading::Systemd { unit_file_state } => grade_systemd(unit_file_state),
		Reading::Windows {
			start,
			force_daemon,
		} => grade_windows(start, *force_daemon),
	}
}

/// Only a persistent enablement survives a reboot: `enabled-runtime` lives
/// under /run.
fn grade_systemd(unit_file_state: &str) -> Check {
	let enabled = unit_file_state == "enabled";
	let check = if enabled {
		Check::pass(CHECK_NAME, format!("{UNIT} enabled at boot"))
	} else {
		Check::fail(
			CHECK_NAME,
			format!("{UNIT} not enabled at boot"),
			format!(
				"{UNIT} is {unit_file_state}, so it will not start after a reboot, leaving this host unreachable over tailscale; run `systemctl enable {UNIT}`"
			),
		)
	};
	check
		.with_detail("enabled", enabled)
		.with_detail("unitFileState", unit_file_state)
}

fn grade_windows(start: &StartConfig, force_daemon: Option<bool>) -> Check {
	// Fatal: the host would be unreachable over tailscale after a reboot.
	let mut fatal: Vec<String> = Vec::new();
	// Soft: worth flagging, but doesn't cost us access on reboot.
	let mut soft: Vec<String> = Vec::new();

	if !start.is_auto_start() {
		fatal.push(format!(
			"service is not set to start at boot (START_TYPE={}); a reboot leaves this host unreachable over tailscale",
			start.code
		));
	} else if !start.delayed {
		soft.push("service is not set to Automatic (Delayed Start)".into());
	}
	if force_daemon == Some(false) {
		fatal.push(
			"not configured to run unattended (ForceDaemon is off); after a reboot the tunnel stays down until a user logs in"
				.into(),
		);
	}
	let unknown = force_daemon
		.is_none()
		.then(|| "could not determine whether it runs unattended".to_string());

	let check = if !fatal.is_empty() {
		let reason = fatal
			.iter()
			.chain(soft.iter())
			.chain(unknown.iter())
			.cloned()
			.collect::<Vec<_>>()
			.join("; ");
		Check::fail(
			CHECK_NAME,
			format!("{} blocking issue(s)", fatal.len()),
			reason,
		)
	} else if !soft.is_empty() {
		let reason = soft
			.iter()
			.chain(unknown.iter())
			.cloned()
			.collect::<Vec<_>>()
			.join("; ");
		Check::warning(CHECK_NAME, format!("{} issue(s)", soft.len()), reason)
	} else if let Some(unknown) = unknown {
		Check::broken(CHECK_NAME, "unattended setting unreadable", unknown)
	} else {
		Check::pass(
			CHECK_NAME,
			"tailscale starts at boot (delayed) and runs unattended",
		)
	};

	check
		.with_detail("startType", start.code)
		.with_detail("autoStart", start.is_auto_start())
		.with_detail("delayed", start.delayed)
		.with_detail(
			"unattended",
			force_daemon.map(Value::Bool).unwrap_or(Value::Null),
		)
}

#[cfg(target_os = "windows")]
async fn query_service_start(service: &str) -> ServiceStartQuery {
	let mut cmd = Command::new("sc");
	cmd.arg("qc").arg(service);
	let output = match super::output(cmd).await {
		Ok(o) => o,
		Err(err @ super::CommandError::TimedOut(_)) => {
			return ServiceStartQuery::Error(format!("`sc qc {service}` {err}"));
		}
		Err(err @ super::CommandError::Io(_)) => {
			return ServiceStartQuery::Error(format!("could not run `sc qc {service}`: {err}"));
		}
	};

	let stdout = String::from_utf8_lossy(&output.stdout);
	if !output.status.success() {
		// 1060 = ERROR_SERVICE_DOES_NOT_EXIST.
		let stderr = String::from_utf8_lossy(&output.stderr);
		if stdout.contains("1060") || stderr.contains("1060") {
			return ServiceStartQuery::NotInstalled;
		}
		return ServiceStartQuery::Error(format!(
			"`sc qc {service}` exited {}: {}",
			output.status,
			stdout.trim()
		));
	}

	match parse_sc_start_type(&stdout) {
		Some(cfg) => ServiceStartQuery::Config(cfg),
		None => ServiceStartQuery::Error(format!(
			"could not parse START_TYPE from `sc qc {service}` output"
		)),
	}
}

#[cfg(target_os = "windows")]
async fn query_force_daemon() -> Option<bool> {
	let mut cmd = Command::new("tailscale");
	cmd.arg("debug").arg("prefs");
	let output = super::output(cmd).await.ok()?;
	if !output.status.success() {
		return None;
	}
	parse_force_daemon(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(target_os = "windows")]
enum ServiceStartQuery {
	Config(StartConfig),
	NotInstalled,
	Error(String),
}

/// A Windows service's start configuration.
#[derive(Debug, Clone, Copy)]
pub struct StartConfig {
	/// Numeric `START_TYPE` code from `sc qc`: 2 = automatic, 3 = manual (on
	/// demand), 4 = disabled. The code is locale-independent, unlike the
	/// mnemonic that follows it.
	pub code: u32,
	/// Whether the service is configured as Automatic (Delayed Start).
	pub delayed: bool,
}

impl StartConfig {
	pub fn is_auto_start(&self) -> bool {
		self.code == 2
	}
}

/// Parse the `START_TYPE` line of `sc qc <service>` output.
///
/// The line looks like `START_TYPE : 2   AUTO_START  (DELAYED)`. The numeric
/// code is read for the start type (locale-independent), and the `(DELAYED)`
/// marker denotes Automatic (Delayed Start).
#[cfg(any(target_os = "windows", test))]
fn parse_sc_start_type(output: &str) -> Option<StartConfig> {
	let line = output
		.lines()
		.find(|l| l.trim_start().starts_with("START_TYPE"))?;
	let after = line.split(':').nth(1)?;
	let code: u32 = after.split_whitespace().next()?.parse().ok()?;
	let delayed = after.to_ascii_uppercase().contains("DELAYED");
	Some(StartConfig { code, delayed })
}

/// Extract the `ForceDaemon` preference (the "Run unattended" setting) from
/// `tailscale debug prefs` JSON output.
#[cfg(any(target_os = "windows", test))]
fn parse_force_daemon(json: &str) -> Option<bool> {
	let value: Value = serde_json::from_str(json).ok()?;
	value.get("ForceDaemon")?.as_bool()
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::check::CheckStatus;

	#[test]
	fn parse_start_type_auto_delayed() {
		let out = "\
[SC] QueryServiceConfig SUCCESS

SERVICE_NAME: Tailscale
        TYPE               : 10  WIN32_OWN_PROCESS
        START_TYPE         : 2   AUTO_START  (DELAYED)
        ERROR_CONTROL      : 1   NORMAL
";
		let cfg = parse_sc_start_type(out).expect("should parse");
		assert_eq!(cfg.code, 2);
		assert!(cfg.is_auto_start());
		assert!(cfg.delayed);
	}

	#[test]
	fn parse_start_type_auto_not_delayed() {
		let out = "        START_TYPE         : 2   AUTO_START";
		let cfg = parse_sc_start_type(out).expect("should parse");
		assert!(cfg.is_auto_start());
		assert!(!cfg.delayed);
	}

	#[test]
	fn parse_start_type_manual_and_disabled() {
		let manual = parse_sc_start_type("        START_TYPE         : 3   DEMAND_START")
			.expect("should parse");
		assert_eq!(manual.code, 3);
		assert!(!manual.is_auto_start());

		let disabled =
			parse_sc_start_type("        START_TYPE         : 4   DISABLED").expect("should parse");
		assert_eq!(disabled.code, 4);
		assert!(!disabled.is_auto_start());
	}

	#[test]
	fn parse_start_type_missing_or_garbage() {
		assert!(parse_sc_start_type("").is_none());
		assert!(parse_sc_start_type("SERVICE_NAME: Tailscale\n").is_none());
		assert!(parse_sc_start_type("        START_TYPE         : xx").is_none());
	}

	#[test]
	fn parse_force_daemon_reads_bool() {
		assert_eq!(
			parse_force_daemon(r#"{"ForceDaemon": true, "WantRunning": true}"#),
			Some(true)
		);
		assert_eq!(parse_force_daemon(r#"{"ForceDaemon": false}"#), Some(false));
	}

	#[test]
	fn only_a_persistent_enablement_passes() {
		assert!(matches!(grade_systemd("enabled").status, CheckStatus::Pass));
		for state in ["enabled-runtime", "disabled", "masked", "static"] {
			let check = grade_systemd(state);
			assert!(check.status.is_fatal(), "{state}");
			assert_eq!(check.details["unitFileState"], state);
		}
	}

	const AUTO_DELAYED: StartConfig = StartConfig {
		code: 2,
		delayed: true,
	};

	#[test]
	fn an_unreadable_unattended_setting_is_broken_when_nothing_else_is_wrong() {
		let check = grade_windows(&AUTO_DELAYED, None);
		assert!(matches!(check.status, CheckStatus::Broken(_)));
		assert_eq!(check.details["unattended"], Value::Null);
	}

	#[test]
	fn a_finding_wins_over_an_unreadable_unattended_setting() {
		let not_delayed = StartConfig {
			code: 2,
			delayed: false,
		};
		assert!(matches!(
			grade_windows(&not_delayed, None).status,
			CheckStatus::Warning(_)
		));

		let disabled = StartConfig {
			code: 4,
			delayed: false,
		};
		assert!(grade_windows(&disabled, None).status.is_fatal());
	}

	#[test]
	fn windows_grades_by_its_settings() {
		assert!(matches!(
			grade_windows(&AUTO_DELAYED, Some(true)).status,
			CheckStatus::Pass
		));
		assert!(grade_windows(&AUTO_DELAYED, Some(false)).status.is_fatal());
	}

	#[test]
	fn parse_force_daemon_missing_or_invalid() {
		assert_eq!(parse_force_daemon(r#"{"WantRunning": true}"#), None);
		assert_eq!(parse_force_daemon("not json"), None);
		assert_eq!(parse_force_daemon(r#"{"ForceDaemon": "yes"}"#), None);
	}
}
