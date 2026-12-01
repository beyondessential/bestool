//! Reports whether munin-node is present on the host, as a top-level status
//! fact for canopy (`munin: bool`).
//!
//! Not a health signal, so a pass whichever way it reads, carried in
//! `payload_extras` like the timezone, so the fleet can see which hosts can be
//! harvested by munin (which scrapes alertd's `/metrics` in munin format).
//! When presence cannot be told the check is broken and the fact is left out,
//! rather than reported as absent.
//!
//! spec: CHK-HST#undetermined-results

use crate::check::Check;

const NAME: &str = "munin";
#[cfg(target_os = "linux")]
const UNIT: &str = "munin-node.service";

pub async fn run() -> Check {
	grade(gather().await)
}

/// Whether munin-node is installed, or why that could not be told.
pub async fn gather() -> Result<bool, String> {
	detect().await
}

/// Report the fact. Split from [`run`] so tests exercise it without opening the
/// shared systemd D-Bus connection, which is cached process-wide and hangs when
/// reused across per-test tokio runtimes.
pub fn grade(detected: Result<bool, String>) -> Check {
	let detected = match detected {
		Ok(detected) => detected,
		Err(err) => {
			return Check::broken(
				NAME,
				"munin-node presence unknown",
				format!("could not tell whether munin-node is installed: {err}"),
			);
		}
	};
	let summary = if detected {
		"munin-node present"
	} else {
		"munin-node not installed"
	};
	Check::pass(NAME, summary).with_payload_extra("munin", detected)
}

/// True when munin-node's systemd unit is installed, or its binary is on `PATH`.
/// Systemd failing to answer is undetermined unless the binary settles it.
#[cfg(target_os = "linux")]
async fn detect() -> Result<bool, String> {
	match bestool_systemd::unit_file_exists(UNIT).await {
		Ok(true) => Ok(true),
		Ok(false) => Ok(binary_on_path("munin-node")),
		Err(_) if binary_on_path("munin-node") => Ok(true),
		Err(err) => Err(format!("systemd did not answer: {err}")),
	}
}

/// munin is a Linux monitoring stack; treat other platforms as never having it.
#[cfg(not(target_os = "linux"))]
async fn detect() -> Result<bool, String> {
	Ok(false)
}

#[cfg(target_os = "linux")]
fn binary_on_path(name: &str) -> bool {
	let Some(path) = std::env::var_os("PATH") else {
		return false;
	};
	std::env::split_paths(&path).any(|dir| dir.join(name).is_file())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reports_the_munin_bool_fact() {
		for detected in [true, false] {
			let check = grade(Ok(detected));
			assert_eq!(check.name, "munin");
			assert_eq!(
				check.payload_extras.get("munin").and_then(|v| v.as_bool()),
				Some(detected)
			);
		}
	}

	#[test]
	fn undetermined_presence_is_broken_and_leaves_the_fact_out() {
		let check = grade(Err("no bus".into()));
		assert!(matches!(check.status, crate::check::CheckStatus::Broken(_)));
		assert!(!check.payload_extras.contains_key("munin"));
	}
}
