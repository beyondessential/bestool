//! Memory in use.
//!
//! spec: CHK-HST

use sysinfo::{MemoryRefreshKind, RefreshKind, System};

use crate::Stat;
use crate::check::Check;

const NAME: &str = "memory";

const WARN_PCT_USED: f64 = 90.0;
const FAIL_PCT_USED: f64 = 98.0;

/// The machine's memory, in bytes.
#[derive(Debug, Clone, Copy)]
pub struct Reading {
	pub total: u64,
	pub used: u64,
}

pub fn run() -> Check {
	match gather() {
		Ok(reading) => grade(reading),
		Err(outcome) => outcome,
	}
}

/// The machine's memory. sysinfo reports no total when it cannot read it, which
/// is undetermined rather than a machine with no memory.
pub fn gather() -> Result<Reading, Check> {
	let sys = System::new_with_specifics(
		RefreshKind::nothing().with_memory(MemoryRefreshKind::everything()),
	);
	let total = sys.total_memory();
	if total == 0 {
		return Err(Check::broken(
			NAME,
			"memory unreadable",
			"the operating system reported no total memory",
		));
	}
	Ok(Reading {
		total,
		used: sys.used_memory(),
	})
}

pub fn grade(Reading { total, used }: Reading) -> Check {
	let pct = if total > 0 {
		(used as f64 / total as f64) * 100.0
	} else {
		0.0
	};
	let reported = pct.round();

	let summary = format!("{reported:.0}% used");
	let check = if pct >= FAIL_PCT_USED {
		Check::fail(NAME, summary.clone(), format!("≥{FAIL_PCT_USED}% used"))
	} else if pct >= WARN_PCT_USED {
		Check::warning(NAME, summary.clone(), format!("≥{WARN_PCT_USED}% used"))
	} else {
		Check::pass(NAME, summary)
	};

	check
		.with_detail("used_bytes", used)
		.with_detail("total_bytes", total)
		.with_detail("percent_used", reported)
		.with_stat(
			Stat::gauge("used_bytes", used as f64)
				.group("bytes")
				.help("Memory in use"),
		)
		.with_stat(
			Stat::gauge("total_bytes", total as f64)
				.group("bytes")
				.help("Total memory"),
		)
		.with_stat(Stat::gauge("percent_used", reported).help("Memory used, percent"))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::check::CheckStatus;

	#[test]
	fn emits_memory_stats() {
		let check = grade(Reading {
			total: 100,
			used: 50,
		});
		let names: Vec<&str> = check.stats.iter().map(|s| s.name).collect();
		assert!(names.contains(&"used_bytes"));
		assert!(names.contains(&"total_bytes"));
		assert!(names.contains(&"percent_used"));
	}

	#[test]
	fn grades_against_the_thresholds() {
		let at = |used| grade(Reading { total: 100, used }).status;
		assert!(matches!(at(89), CheckStatus::Pass));
		assert!(matches!(at(90), CheckStatus::Warning(_)));
		assert!(matches!(at(98), CheckStatus::Fail(_)));
	}

	#[test]
	fn grades_on_the_unrounded_percentage() {
		let at = |used| grade(Reading { total: 1000, used }).status;
		assert!(matches!(at(895), CheckStatus::Pass));
		assert!(matches!(at(975), CheckStatus::Warning(_)));
	}
}
