//! PostgreSQL tuning sanity check.
//!
//! Flags a postgres instance that was never tuned (still on the compiled-in
//! defaults) or whose tuning has drifted from what the host's RAM warrants —
//! the shape a server takes after a RAM upgrade that was never followed by a
//! re-tune. The expected values mirror how ops tunes postgres: reserve memory
//! for co-hosted workloads, then size the big memory GUCs as fractions of
//! what's left. We don't reproduce every formula — only the high-signal,
//! hardware-derived ones plus the SSD/WAL planner settings that ship wrong by
//! default.
//!
//! Runs on Linux and Windows alike. The expected values come from the shared
//! tuning definition, which budgets Windows hosts to a smaller memory ceiling
//! (Windows postgres degrades with a large shared_buffers), so the same drift
//! checks apply on both platforms without a per-GUC carve-out; only the
//! Linux-specific effective_io_concurrency is skipped on Windows.
//!
//! The denominator is the memory the server may actually use: the ceiling
//! declared for the service running it wherever one exists, and only otherwise
//! the memory of the machine hosting it — the reading that is right for a
//! machine running one unconfined server and wrong for everything else. With
//! neither, there is nothing to tune against and the check skips.
//!
//! spec: SUB#postgres-tuning

use bestool_postgres::pgtune::{self, Budget, HostResources, Platform};
use sysinfo::{MemoryRefreshKind, RefreshKind, System};

use super::{PgCx, query_error_check};
use crate::Stat;
use crate::check::Check;

const GB: i64 = 1024 * 1024 * 1024;

/// random_page_cost at or above this still looks like the spinning-disk
/// default (4.0); ops sets 1.1 for SSDs.
const WARN_RANDOM_PAGE_COST: f64 = 2.0;

/// max_wal_size at or below this is the stock 1GB default; ops sets 8GB.
const WARN_MAX_WAL_SIZE: i64 = GB;

/// The resource budget for a host, shared with the tuning command so that a
/// tuned host passes this check. `cpus` is irrelevant to the memory GUCs this
/// check assesses, so a placeholder is fine.
fn budget_for(platform: Platform, total_ram: i64) -> Budget {
	pgtune::budget(
		platform,
		HostResources {
			total_ram_kib: (total_ram / 1024).max(0) as u64,
			cpus: 1,
		},
	)
}

/// Whether `actual` is more than a factor of two away from `expected` in either
/// direction. Two-times is deliberately generous: it tolerates rounding and
/// version-to-version differences in the tuning maths, and only fires on the
/// gross mismatches — never tuned, or tuned for a machine half or twice this
/// one's size.
fn off_by_over_2x(actual: i64, expected: i64) -> bool {
	expected > 0 && (actual > 2 * expected || actual * 2 < expected)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Severity {
	Warn,
	Fail,
}

#[derive(Debug, Clone)]
struct Finding {
	severity: Severity,
	message: String,
}

/// The live settings we assess, all normalised to bytes (or their native
/// numeric unit for the cost/concurrency GUCs).
#[derive(Debug, Clone, Copy)]
struct Settings {
	shared_buffers: i64,
	effective_cache_size: i64,
	maintenance_work_mem: i64,
	work_mem: i64,
	max_connections: i64,
	random_page_cost: f64,
	effective_io_concurrency: i64,
	max_wal_size: i64,
	server_version_num: i64,
}

fn human_bytes(n: i64) -> String {
	let f = n as f64;
	if f >= GB as f64 {
		format!("{:.1}GB", f / GB as f64)
	} else if f >= (1024 * 1024) as f64 {
		format!("{:.0}MB", f / (1024.0 * 1024.0))
	} else if f >= 1024.0 {
		format!("{:.0}kB", f / 1024.0)
	} else {
		format!("{n}B")
	}
}

/// Compare the live settings against what the host's RAM warrants and return
/// every issue found, most-severe-first. Pure so it can be tested without a
/// database.
fn assess(s: &Settings, total_ram: i64, platform: Platform, pg_major: u32) -> Vec<Finding> {
	let mut fails = Vec::new();
	let mut warns = Vec::new();
	let is_windows = platform == Platform::Windows;

	let budget_res = budget_for(platform, total_ram);
	let budget = (budget_res.ram_kib * 1024) as i64;
	let expected_shared_buffers =
		(pgtune::expected_shared_buffers_kib(&budget_res, platform, pg_major) * 1024) as i64;
	let expected_effective_cache =
		(pgtune::expected_effective_cache_kib(&budget_res) * 1024) as i64;
	let expected_maintenance =
		(pgtune::expected_maintenance_kib(&budget_res, platform, pg_major) * 1024) as i64;

	// shared_buffers — the single most important GUC, and the clearest tell of
	// an untuned instance. Over-allocation risks starving the OS cache and the
	// co-hosted workloads (OOM); gross under-allocation means it was never
	// tuned for this box. Either way it's a fail. The expected value already
	// accounts for the smaller budget Windows tunes to, so no platform carve-out
	// is needed here.
	if s.shared_buffers > total_ram / 2 {
		fails.push(Finding {
			severity: Severity::Fail,
			message: format!(
				"shared_buffers {} exceeds half of RAM ({}) — over-allocated",
				human_bytes(s.shared_buffers),
				human_bytes(total_ram),
			),
		});
	} else if off_by_over_2x(s.shared_buffers, expected_shared_buffers) {
		let how = if s.shared_buffers < expected_shared_buffers {
			"below"
		} else {
			"above"
		};
		fails.push(Finding {
			severity: Severity::Fail,
			message: format!(
				"shared_buffers {} far {how} expected ~{} for {} RAM — postgres looks untuned",
				human_bytes(s.shared_buffers),
				human_bytes(expected_shared_buffers),
				human_bytes(total_ram),
			),
		});
	}

	// work_mem is per-sort-node, so a busy server can hold many multiples of it
	// at once. Bounded crudely by max_connections, the worst case must not be
	// able to exhaust the memory budget.
	let worst_work_mem = s.work_mem.saturating_mul(s.max_connections);
	if worst_work_mem > budget {
		fails.push(Finding {
			severity: Severity::Fail,
			message: format!(
				"work_mem {} × max_connections {} = {} exceeds the {} memory budget — OOM risk",
				human_bytes(s.work_mem),
				s.max_connections,
				human_bytes(worst_work_mem),
				human_bytes(budget),
			),
		});
	} else if worst_work_mem > budget / 2 {
		warns.push(Finding {
			severity: Severity::Warn,
			message: format!(
				"work_mem {} × max_connections {} = {} is over half the {} memory budget",
				human_bytes(s.work_mem),
				s.max_connections,
				human_bytes(worst_work_mem),
				human_bytes(budget),
			),
		});
	}

	if off_by_over_2x(s.effective_cache_size, expected_effective_cache) {
		warns.push(Finding {
			severity: Severity::Warn,
			message: format!(
				"effective_cache_size {} far from expected ~{} for {} RAM",
				human_bytes(s.effective_cache_size),
				human_bytes(expected_effective_cache),
				human_bytes(total_ram),
			),
		});
	}

	if off_by_over_2x(s.maintenance_work_mem, expected_maintenance) {
		warns.push(Finding {
			severity: Severity::Warn,
			message: format!(
				"maintenance_work_mem {} far from expected ~{}",
				human_bytes(s.maintenance_work_mem),
				human_bytes(expected_maintenance),
			),
		});
	}

	if s.random_page_cost >= WARN_RANDOM_PAGE_COST {
		warns.push(Finding {
			severity: Severity::Warn,
			message: format!(
				"random_page_cost {} still near the spinning-disk default (SSD wants ~1.1)",
				s.random_page_cost,
			),
		});
	}

	// effective_io_concurrency is forced to 0 and unsettable on Windows (no
	// posix_fadvise), so it's only a tuning signal on Unix.
	if !is_windows && s.effective_io_concurrency <= 1 {
		warns.push(Finding {
			severity: Severity::Warn,
			message: format!(
				"effective_io_concurrency {} left at the default (SSD wants ~200)",
				s.effective_io_concurrency,
			),
		});
	}

	if s.max_wal_size <= WARN_MAX_WAL_SIZE {
		warns.push(Finding {
			severity: Severity::Warn,
			message: format!(
				"max_wal_size {} at the stock default — expect frequent checkpoints",
				human_bytes(s.max_wal_size),
			),
		});
	}

	fails.extend(warns);
	fails
}

const SETTINGS_QUERY: &str = "
	SELECT
		pg_size_bytes(current_setting('shared_buffers'))       AS shared_buffers,
		pg_size_bytes(current_setting('effective_cache_size')) AS effective_cache_size,
		pg_size_bytes(current_setting('maintenance_work_mem')) AS maintenance_work_mem,
		pg_size_bytes(current_setting('work_mem'))             AS work_mem,
		current_setting('max_connections')::bigint             AS max_connections,
		current_setting('random_page_cost')::float8            AS random_page_cost,
		current_setting('effective_io_concurrency')::bigint    AS effective_io_concurrency,
		pg_size_bytes(current_setting('max_wal_size'))         AS max_wal_size,
		current_setting('server_version_num')::bigint          AS server_version_num
";

/// On Windows, warn when bottom-up ASLR is still enabled for the PostgreSQL
/// executables — the missing "could not reattach to shared memory" mitigation
/// that `bestool tamanu pg-tune` applies. Warn-only, and silent when the state
/// can't be read, so a health sweep never alarms on a guess. A no-op elsewhere.
#[cfg(windows)]
async fn bottom_up_aslr_findings() -> Vec<Finding> {
	let exes = ["postgres.exe", "pg_ctl.exe"];
	let script = exes
		.iter()
		.map(|exe| format!("(Get-ProcessMitigation -Name '{exe}').Aslr.BottomUp"))
		.collect::<Vec<_>>()
		.join("; ");

	let output = match tokio::process::Command::new("powershell")
		.args(["-NoProfile", "-NonInteractive", "-Command", &script])
		.output()
		.await
	{
		Ok(output) if output.status.success() => output,
		_ => return Vec::new(),
	};

	let stdout = String::from_utf8_lossy(&output.stdout);
	stdout
		.lines()
		.map(str::trim)
		.filter(|line| !line.is_empty())
		.zip(exes)
		.filter(|&(line, _)| parse_bottom_up(line) == Some(false))
		.map(|(_, exe)| Finding {
			severity: Severity::Warn,
			message: format!(
				"bottom-up ASLR is still enabled for {exe} — risks the \"could not reattach to shared memory\" crash on start; disable it (bestool tamanu pg-tune does)"
			),
		})
		.collect()
}

#[cfg(not(windows))]
async fn bottom_up_aslr_findings() -> Vec<Finding> {
	Vec::new()
}

/// Map the `Aslr.BottomUp` value Get-ProcessMitigation prints (`ON`/`OFF`/
/// `NOTSET`) to whether the mitigation is disabled (`OFF`). `None` for anything
/// unexpected, so the caller stays quiet rather than warning on a guess.
#[cfg(windows)]
fn parse_bottom_up(value: &str) -> Option<bool> {
	match value.trim().to_ascii_uppercase().as_str() {
		"OFF" => Some(true),
		"ON" | "NOTSET" => Some(false),
		_ => None,
	}
}

/// Where the memory this server may use was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Denominator {
	/// The ceiling declared for the service running the cluster. Right wherever
	/// one exists, because it bounds this server specifically.
	DeclaredCeiling,
	/// The hosting machine's total. Right for a machine running one unconfined
	/// server, and wrong for everything else, so only taken where the service
	/// declares no ceiling of its own.
	HostingMachine,
}

impl Denominator {
	fn as_str(self) -> &'static str {
		match self {
			Self::DeclaredCeiling => "declared_ceiling",
			Self::HostingMachine => "hosting_machine",
		}
	}
}

/// The ceiling declared for the service running this cluster, where the
/// substrate can read one.
async fn declared_ceiling(ctx: &PgCx) -> Option<i64> {
	let services = ctx.runtime.services().await.ok()?;
	for service in services {
		let Ok(facts) = ctx.runtime.service_facts(&service.id).await else {
			continue;
		};
		if let Some(ceiling) = facts.memory_ceiling_bytes {
			return i64::try_from(ceiling).ok().filter(|bytes| *bytes > 0);
		}
	}
	None
}

/// The memory this server may actually use, and where that figure came from.
async fn memory_budget(ctx: &PgCx) -> Option<(i64, Denominator)> {
	if let Some(ceiling) = declared_ceiling(ctx).await {
		return Some((ceiling, Denominator::DeclaredCeiling));
	}

	// No ceiling, so fall back to the machine — but only for a server on it. A
	// remote one is hosted by a machine we cannot read, and this machine's RAM
	// says nothing about it.
	if !crate::sweep::database_is_local(&ctx.database_url) {
		return None;
	}
	let sys = System::new_with_specifics(
		RefreshKind::nothing().with_memory(MemoryRefreshKind::everything()),
	);
	let total = sys.total_memory() as i64;
	(total > 0).then_some((total, Denominator::HostingMachine))
}

pub async fn run(ctx: PgCx) -> Check {
	let Some((total_ram, denominator)) = memory_budget(&ctx).await else {
		return Check::skip(
			"tuning",
			"no memory to tune against",
			"the service running this cluster declares no memory ceiling, and there is no hosting machine to read instead",
		);
	};

	let Some(client) = ctx.db().await else {
		return Check::skip(
			"tuning",
			"no DB connection",
			"can't read postgres settings; postgres:connect reports the outage",
		);
	};

	let row = match client.query_one(SETTINGS_QUERY, &[]).await {
		Ok(row) => row,
		Err(err) => return query_error_check("tuning", &err),
	};

	// The only query this check makes. Give the connection back before the
	// grading below — which refreshes memory info and probes the kernel — so it
	// isn't occupying one of the sweep's few slots while doing no DB work.
	drop(client);

	let settings = Settings {
		shared_buffers: row.try_get("shared_buffers").unwrap_or(0),
		effective_cache_size: row.try_get("effective_cache_size").unwrap_or(0),
		maintenance_work_mem: row.try_get("maintenance_work_mem").unwrap_or(0),
		work_mem: row.try_get("work_mem").unwrap_or(0),
		max_connections: row.try_get("max_connections").unwrap_or(0),
		random_page_cost: row.try_get("random_page_cost").unwrap_or(0.0),
		effective_io_concurrency: row.try_get("effective_io_concurrency").unwrap_or(0),
		max_wal_size: row.try_get("max_wal_size").unwrap_or(0),
		server_version_num: row.try_get("server_version_num").unwrap_or(0),
	};

	let pg_major = (settings.server_version_num / 10000).max(0) as u32;
	let mut findings = assess(&settings, total_ram, Platform::current(), pg_major);
	findings.extend(bottom_up_aslr_findings().await);

	let summary = match findings.len() {
		0 => "appears tuned".to_string(),
		1 => findings[0].message.clone(),
		n => format!("{n} tuning issues"),
	};
	let reason = findings
		.iter()
		.map(|f| f.message.as_str())
		.collect::<Vec<_>>()
		.join("; ");

	let check = if findings.iter().any(|f| f.severity == Severity::Fail) {
		Check::fail("tuning", summary, reason)
	} else if !findings.is_empty() {
		Check::warning("tuning", summary, reason)
	} else {
		Check::pass("tuning", summary)
	};

	let budget_res = budget_for(Platform::current(), total_ram);
	let budget = (budget_res.ram_kib * 1024) as i64;
	let expected_shared =
		(pgtune::expected_shared_buffers_kib(&budget_res, Platform::current(), pg_major) * 1024)
			as i64;
	check
		.with_detail("total_ram_bytes", total_ram)
		.with_detail("memory_budget_source", denominator.as_str())
		.with_detail("pg_ram_budget_bytes", budget)
		.with_detail("shared_buffers_bytes", settings.shared_buffers)
		.with_detail("shared_buffers_expected_bytes", expected_shared)
		.with_detail("effective_cache_size_bytes", settings.effective_cache_size)
		.with_detail("maintenance_work_mem_bytes", settings.maintenance_work_mem)
		.with_detail("work_mem_bytes", settings.work_mem)
		.with_detail("max_connections", settings.max_connections)
		.with_detail("random_page_cost", settings.random_page_cost)
		.with_detail(
			"effective_io_concurrency",
			settings.effective_io_concurrency,
		)
		.with_detail("max_wal_size_bytes", settings.max_wal_size)
		.with_stat(
			Stat::gauge("total_ram_bytes", total_ram as f64)
				.group("bytes")
				.help("Host RAM"),
		)
		.with_stat(
			Stat::gauge("pg_ram_budget_bytes", budget as f64)
				.group("bytes")
				.help("RAM budget for postgres"),
		)
		.with_stat(
			Stat::gauge("shared_buffers_bytes", settings.shared_buffers as f64)
				.group("bytes")
				.help("shared_buffers"),
		)
		.with_stat(
			Stat::gauge("shared_buffers_expected_bytes", expected_shared as f64)
				.group("bytes")
				.help("Expected shared_buffers for this host"),
		)
		.with_stat(
			Stat::gauge(
				"effective_cache_size_bytes",
				settings.effective_cache_size as f64,
			)
			.group("bytes")
			.help("effective_cache_size"),
		)
		.with_stat(
			Stat::gauge(
				"maintenance_work_mem_bytes",
				settings.maintenance_work_mem as f64,
			)
			.group("bytes")
			.help("maintenance_work_mem"),
		)
		.with_stat(
			Stat::gauge("work_mem_bytes", settings.work_mem as f64)
				.group("bytes")
				.help("work_mem"),
		)
		.with_stat(
			Stat::gauge("max_connections", settings.max_connections as f64).help("max_connections"),
		)
		.with_stat(
			Stat::gauge("max_wal_size_bytes", settings.max_wal_size as f64)
				.group("bytes")
				.help("max_wal_size"),
		)
}

#[cfg(test)]
mod tests {
	use super::*;

	const MB: i64 = 1024 * 1024;

	/// A 32GB box tuned the way ops tunes it: budget = 28GB, shared_buffers =
	/// 7GB, effective_cache_size = 21GB, etc.
	fn tuned_32gb() -> (Settings, i64) {
		let total = 32 * GB;
		let budget = (budget_for(Platform::Linux, total).ram_kib * 1024) as i64;
		(
			Settings {
				shared_buffers: budget / 4,
				effective_cache_size: (budget / 4) * 3,
				maintenance_work_mem: (budget / 16).min(8 * GB),
				work_mem: 16 * MB,
				max_connections: 100,
				random_page_cost: 1.1,
				effective_io_concurrency: 200,
				max_wal_size: 8 * GB,
				server_version_num: 160000,
			},
			total,
		)
	}

	#[test]
	fn tuned_instance_has_no_findings() {
		let (s, total) = tuned_32gb();
		assert!(assess(&s, total, Platform::Linux, 16).is_empty());
	}

	#[test]
	fn stock_defaults_on_a_real_box_fail_as_untuned() {
		// A 32GB server still on the compiled-in defaults: shared_buffers 128MB
		// (expected ~7GB), planner GUCs unset.
		let total = 32 * GB;
		let s = Settings {
			shared_buffers: 128 * MB,
			effective_cache_size: 4 * GB,
			maintenance_work_mem: 64 * MB,
			work_mem: 4 * MB,
			max_connections: 100,
			random_page_cost: 4.0,
			effective_io_concurrency: 1,
			max_wal_size: GB,
			server_version_num: 160000,
		};
		let findings = assess(&s, total, Platform::Linux, 16);
		assert!(findings.iter().any(|f| f.severity == Severity::Fail));
		assert!(
			findings[0].message.contains("shared_buffers"),
			"shared_buffers fail should sort first: {findings:?}"
		);
	}

	#[test]
	fn over_allocated_shared_buffers_fails() {
		let total = 16 * GB;
		let (mut s, _) = tuned_32gb();
		s.shared_buffers = 10 * GB; // > half of 16GB
		let findings = assess(&s, total, Platform::Linux, 16);
		assert!(
			findings
				.iter()
				.any(|f| f.severity == Severity::Fail && f.message.contains("over-allocated"))
		);
	}

	#[test]
	fn work_mem_blowup_fails() {
		let (mut s, total) = tuned_32gb();
		// 512MB × 100 connections = 50GB, well over the 28GB budget.
		s.work_mem = 512 * MB;
		s.max_connections = 100;
		let findings = assess(&s, total, Platform::Linux, 16);
		assert!(
			findings
				.iter()
				.any(|f| f.severity == Severity::Fail && f.message.contains("work_mem"))
		);
	}

	#[test]
	fn ram_doubled_without_retune_flags_shared_buffers() {
		// Box was tuned for 16GB (shared_buffers 3GB) then RAM doubled to 32GB
		// (expected ~7GB) without a re-tune. 3GB is under 7GB/2, so it trips.
		let total = 32 * GB;
		let mut s = tuned_32gb().0;
		s.shared_buffers = 3 * GB;
		let findings = assess(&s, total, Platform::Linux, 16);
		assert!(
			findings
				.iter()
				.any(|f| f.message.contains("shared_buffers"))
		);
	}

	#[test]
	fn ssd_planner_defaults_only_warn() {
		let (mut s, total) = tuned_32gb();
		s.random_page_cost = 4.0;
		s.effective_io_concurrency = 1;
		let findings = assess(&s, total, Platform::Linux, 16);
		assert!(!findings.is_empty());
		assert!(findings.iter().all(|f| f.severity == Severity::Warn));
		assert!(
			findings
				.iter()
				.any(|f| f.message.contains("random_page_cost"))
		);
		assert!(
			findings
				.iter()
				.any(|f| f.message.contains("effective_io_concurrency"))
		);
	}

	#[test]
	fn low_shared_buffers_not_flagged_on_windows() {
		// A 32GB box where ops capped shared_buffers at 512MB (expected ~7GB) on
		// Windows. That's below expected but clears the floor, so it's fine.
		let total = 32 * GB;
		let mut s = tuned_32gb().0;
		s.shared_buffers = 512 * MB;
		let findings = assess(&s, total, Platform::Windows, 16);
		assert!(
			!findings
				.iter()
				.any(|f| f.message.contains("shared_buffers")),
			"{findings:?}"
		);
	}

	#[test]
	fn low_shared_buffers_still_flagged_on_linux() {
		// The same low value on Linux is still an untuned instance.
		let total = 32 * GB;
		let mut s = tuned_32gb().0;
		s.shared_buffers = 512 * MB;
		let findings = assess(&s, total, Platform::Linux, 16);
		assert!(
			findings
				.iter()
				.any(|f| f.severity == Severity::Fail && f.message.contains("shared_buffers"))
		);
	}

	#[test]
	fn tiny_shared_buffers_flagged_even_on_windows() {
		// Below the 512MB floor, so even Windows flags it as untuned.
		let total = 32 * GB;
		let mut s = tuned_32gb().0;
		s.shared_buffers = 128 * MB;
		let findings = assess(&s, total, Platform::Windows, 16);
		assert!(
			findings
				.iter()
				.any(|f| f.severity == Severity::Fail && f.message.contains("shared_buffers"))
		);
	}

	#[test]
	fn over_allocated_shared_buffers_still_fails_on_windows() {
		// The Windows carve-out only excuses low values; over-allocation still fails.
		let total = 16 * GB;
		let mut s = tuned_32gb().0;
		s.shared_buffers = 10 * GB;
		let findings = assess(&s, total, Platform::Windows, 16);
		assert!(
			findings
				.iter()
				.any(|f| f.severity == Severity::Fail && f.message.contains("over-allocated"))
		);
	}

	#[test]
	fn windows_effective_cache_sized_from_whole_box() {
		// A 16GB Windows box: shared_buffers is capped at the 4GB memory budget
		// (1GB) but effective_cache_size is sized from the 12GB cache budget (9GB).
		// The whole-box value passes; the old 4GB-ceiling value (3GB) is flagged
		// as too low.
		let total = 16 * GB;
		let mut s = tuned_32gb().0;
		s.shared_buffers = GB;
		s.effective_cache_size = 9 * GB;
		let findings = assess(&s, total, Platform::Windows, 16);
		assert!(
			!findings
				.iter()
				.any(|f| f.message.contains("effective_cache_size")),
			"{findings:?}"
		);

		s.effective_cache_size = 3 * GB;
		let findings = assess(&s, total, Platform::Windows, 16);
		assert!(
			findings
				.iter()
				.any(|f| f.message.contains("effective_cache_size"))
		);
	}

	#[test]
	fn effective_io_concurrency_not_flagged_on_windows() {
		let (mut s, total) = tuned_32gb();
		s.effective_io_concurrency = 0;
		let findings = assess(&s, total, Platform::Windows, 16);
		assert!(
			!findings
				.iter()
				.any(|f| f.message.contains("effective_io_concurrency"))
		);
	}

	#[test]
	fn default_wal_size_warns() {
		let (mut s, total) = tuned_32gb();
		s.max_wal_size = GB;
		let findings = assess(&s, total, Platform::Linux, 16);
		assert!(
			findings
				.iter()
				.any(|f| f.severity == Severity::Warn && f.message.contains("max_wal_size"))
		);
	}

	#[test]
	fn small_box_at_defaults_is_not_flagged() {
		// On a 1GB box the budget is 512MB, so expected shared_buffers is 128MB
		// — exactly the stock default. A small untuned box shouldn't alarm.
		let total = GB;
		let s = Settings {
			shared_buffers: 128 * MB,
			effective_cache_size: 384 * MB,
			maintenance_work_mem: 32 * MB,
			work_mem: 4 * MB,
			max_connections: 100,
			random_page_cost: 1.1,
			effective_io_concurrency: 200,
			max_wal_size: 8 * GB,
			server_version_num: 160000,
		};
		let findings = assess(&s, total, Platform::Linux, 16);
		assert!(
			!findings
				.iter()
				.any(|f| f.message.contains("shared_buffers")),
			"{findings:?}"
		);
	}

	/// Exercises the live `SETTINGS_QUERY` against a real postgres so a typo or
	/// a removed GUC surfaces as a test failure rather than a BROKEN check in
	/// production. Skips when the test database is unreachable.
	#[tokio::test]
	async fn settings_query_runs_against_real_postgres() {
		use crate::check::CheckStatus;
		use crate::checks::test_support::cluster_ctx;

		let Some(ctx) = cluster_ctx().await else {
			return;
		};
		let check = run(ctx).await;
		assert!(
			!matches!(check.status, CheckStatus::Broken(_) | CheckStatus::Skip(_)),
			"query should run cleanly against local postgres, got {:?}: {}",
			check.status.wire_result(),
			check.status.reason().unwrap_or_default(),
		);
	}

	#[cfg(windows)]
	#[test]
	fn parses_bottom_up_aslr_state() {
		assert_eq!(parse_bottom_up("OFF"), Some(true));
		assert_eq!(parse_bottom_up("off\r\n"), Some(true));
		assert_eq!(parse_bottom_up("ON"), Some(false));
		assert_eq!(parse_bottom_up("NOTSET"), Some(false));
		assert_eq!(parse_bottom_up("wat"), None);
	}

	#[test]
	fn the_machine_fallback_only_applies_to_a_cluster_on_this_machine() {
		// Where no ceiling is declared the denominator falls back to this
		// machine's memory, so taking it for a cluster elsewhere would be wrong
		// rather than merely imprecise. Locality comes from the same helper that
		// keys the subject, so the two cannot disagree about whether a cluster
		// is local.
		use crate::sweep::database_is_local;
		assert!(database_is_local("postgresql:///db"));
		assert!(database_is_local("postgresql://u@localhost/db"));
		// A socket host is only a socket where sockets exist; elsewhere the parser
		// reads the path as an ordinary TCP name.
		#[cfg(unix)]
		assert!(database_is_local(
			"postgresql:///db?host=/var/run/postgresql"
		));
		assert!(!database_is_local("postgresql://u@db.internal.example/db"));
		assert!(!database_is_local("postgresql://u@10.0.0.5/db"));
	}

	/// A server bounded by its service's own ceiling is tuned against that,
	/// wherever the server runs and whatever else shares the machine with it.
	///
	/// spec: SUB#postgres-tuning
	#[tokio::test]
	async fn a_declared_ceiling_beats_the_machine_s_memory() {
		use std::sync::Arc;

		use bestool_tamanu::config::Database;

		use crate::runtime::{
			Duty, PostgresDuty, Service, ServiceFacts, ServiceId, fake::FakeRuntime,
		};
		use crate::store::MemoryStore;
		use crate::subject::ApplicationRef;

		const CEILING: u64 = 4 * 1024 * 1024 * 1024;

		let url = "postgresql://u@10.0.0.5/db";
		let ctx = PgCx {
			app: ApplicationRef::remote_postgres("10.0.0.5", 5432),
			database: Database::from_url(url).unwrap(),
			database_url: url.into(),
			peer: None,
			pool: None,
			runtime: Arc::new(FakeRuntime::empty().with(
				Service {
					id: ServiceId::new("postgresql@17-main.service"),
					duty: Duty::Postgres(PostgresDuty::Primary),
					slot: None,
					scheduled: true,
				},
				ServiceFacts {
					up: true,
					memory_ceiling_bytes: Some(CEILING),
					..Default::default()
				},
			)),
			store: Arc::new(MemoryStore::new()),
		};

		let (budget, source) = memory_budget(&ctx)
			.await
			.expect("a declared ceiling is a denominator wherever the server is");
		assert_eq!(budget, CEILING as i64);
		assert_eq!(source, Denominator::DeclaredCeiling);
	}

	/// A server the machine hosts and that declares no ceiling of its own is
	/// tuned against the machine — right for a machine running one unconfined
	/// server, and the only case the fallback is for.
	///
	/// spec: SUB#postgres-tuning
	#[tokio::test]
	async fn no_ceiling_on_this_machine_falls_back_to_its_memory() {
		use std::sync::Arc;

		use bestool_tamanu::config::Database;

		use crate::runtime::fake::FakeRuntime;
		use crate::store::MemoryStore;
		use crate::subject::ApplicationRef;

		let url = "postgresql://localhost/db";
		let ctx = PgCx {
			app: ApplicationRef::local_postgres(5432),
			database: Database::from_url(url).unwrap(),
			database_url: url.into(),
			peer: None,
			pool: None,
			runtime: Arc::new(FakeRuntime::empty()),
			store: Arc::new(MemoryStore::new()),
		};

		let (budget, source) = memory_budget(&ctx)
			.await
			.expect("this machine has memory to read");
		assert_eq!(source, Denominator::HostingMachine);
		assert!(budget > 0);
	}

	/// With no ceiling and no machine to fall back to there is nothing to tune
	/// against, so the check skips rather than inventing a denominator.
	///
	/// spec: SUB#postgres-tuning
	#[tokio::test]
	async fn no_ceiling_and_no_hosting_machine_is_nothing_to_tune_against() {
		use std::sync::Arc;

		use bestool_tamanu::config::Database;

		use crate::runtime::fake::FakeRuntime;
		use crate::store::MemoryStore;
		use crate::subject::ApplicationRef;

		let url = "postgresql://u@10.0.0.5/db";
		let ctx = PgCx {
			app: ApplicationRef::remote_postgres("10.0.0.5", 5432),
			database: Database::from_url(url).unwrap(),
			database_url: url.into(),
			peer: None,
			pool: None,
			runtime: Arc::new(FakeRuntime::empty()),
			store: Arc::new(MemoryStore::new()),
		};

		assert!(memory_budget(&ctx).await.is_none());
	}
}
