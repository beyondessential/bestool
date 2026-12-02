//! Load average against the processor count.
//!
//! spec: CHK-HST

use sysinfo::{CpuRefreshKind, RefreshKind, System};

use crate::Stat;
use crate::check::{Check, CheckStatus};

const NAME: &str = "load";

/// Multiplier on the logical core count above which the 5-minute load average
/// is treated as a hard failure.
const FAIL_PER_CORE: f64 = 4.0;
/// Multiplier on the logical core count above which the 5-minute load average
/// is treated as a warning.
const WARN_PER_CORE: f64 = 1.5;

/// The load averages and the logical core count they are relative to.
#[derive(Debug, Clone, Copy)]
pub struct Reading {
	pub one: f64,
	pub five: f64,
	pub fifteen: f64,
	pub cores: usize,
}

pub fn run() -> Check {
	match gather() {
		Ok(reading) => grade(reading),
		Err(outcome) => outcome,
	}
}

pub fn gather() -> Result<Reading, Check> {
	if cfg!(target_os = "windows") {
		return Err(Check::skip(
			NAME,
			"not available on Windows",
			"sysinfo does not report load average on Windows",
		));
	}

	let sys =
		System::new_with_specifics(RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing()));
	let cores = sys.cpus().len();
	if cores == 0 {
		return Err(Check::broken(
			NAME,
			"processor count unreadable",
			"the operating system reported no processors",
		));
	}
	let [one, five, fifteen] = averages()?;
	Ok(Reading {
		one,
		five,
		fifteen,
		cores,
	})
}

/// Read from `/proc/loadavg` on Linux, where sysinfo would give zeros for a file
/// it could not read, indistinguishable from an idle machine.
#[cfg(target_os = "linux")]
fn averages() -> Result<[f64; 3], Check> {
	let text = std::fs::read_to_string("/proc/loadavg").map_err(|err| {
		Check::broken(
			NAME,
			"load average unreadable",
			format!("could not read /proc/loadavg: {err}"),
		)
	})?;
	parse_loadavg(&text).ok_or_else(|| {
		Check::broken(
			NAME,
			"load average unparseable",
			format!("/proc/loadavg did not start with three averages: {text:?}"),
		)
	})
}

#[cfg(not(target_os = "linux"))]
fn averages() -> Result<[f64; 3], Check> {
	let load = System::load_average();
	Ok([load.one, load.five, load.fifteen])
}

#[cfg(any(target_os = "linux", test))]
fn parse_loadavg(text: &str) -> Option<[f64; 3]> {
	let mut fields = text.split_whitespace().map(|f| f.parse::<f64>().ok());
	Some([fields.next()??, fields.next()??, fields.next()??])
}

pub fn grade(load: Reading) -> Check {
	let cores = load.cores;
	let summary = format!(
		"load average: {:.2}, {:.2}, {:.2} ({cores} cores)",
		load.one, load.five, load.fifteen
	);

	let check = match tier(load.five, cores) {
		CheckStatus::Fail(_) => Check::fail(
			NAME,
			summary,
			format!(
				"5-min load {:.2} over {:.1}x cores ({cores})",
				load.five, FAIL_PER_CORE
			),
		),
		CheckStatus::Warning(_) => Check::warning(
			NAME,
			summary,
			format!(
				"5-min load {:.2} over {:.1}x cores ({cores})",
				load.five, WARN_PER_CORE
			),
		),
		_ => Check::pass(NAME, summary),
	};

	check
		.with_detail("one_min", load.one)
		.with_detail("five_min", load.five)
		.with_detail("fifteen_min", load.fifteen)
		.with_detail("cores", cores)
		.with_stat(
			Stat::gauge("one_min", load.one)
				.group("averages")
				.help("1-minute load average"),
		)
		.with_stat(
			Stat::gauge("five_min", load.five)
				.group("averages")
				.help("5-minute load average"),
		)
		.with_stat(
			Stat::gauge("fifteen_min", load.fifteen)
				.group("averages")
				.help("15-minute load average"),
		)
		.with_stat(Stat::gauge("cores", cores as f64).help("Logical CPU cores"))
}

/// Tier the 5-minute load average against the logical core count.
fn tier(five: f64, cores: usize) -> CheckStatus {
	let cores = cores as f64;
	if five > FAIL_PER_CORE * cores {
		CheckStatus::Fail(String::new())
	} else if five > WARN_PER_CORE * cores {
		CheckStatus::Warning(String::new())
	} else {
		CheckStatus::Pass
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn tier_boundaries() {
		assert!(matches!(tier(5.9, 4), CheckStatus::Pass));
		assert!(matches!(tier(6.1, 4), CheckStatus::Warning(_)));
		assert!(matches!(tier(15.9, 4), CheckStatus::Warning(_)));
		assert!(matches!(tier(16.1, 4), CheckStatus::Fail(_)));
	}

	#[test]
	fn parses_loadavg() {
		assert_eq!(
			parse_loadavg("0.52 0.58 0.59 1/389 12345\n"),
			Some([0.52, 0.58, 0.59])
		);
		assert_eq!(parse_loadavg(""), None);
		assert_eq!(parse_loadavg("0.52 x 0.59"), None);
	}

	#[test]
	fn tier_single_core() {
		assert!(matches!(tier(1.4, 1), CheckStatus::Pass));
		assert!(matches!(tier(1.6, 1), CheckStatus::Warning(_)));
		assert!(matches!(tier(4.1, 1), CheckStatus::Fail(_)));
	}
}
