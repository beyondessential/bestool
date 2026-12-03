//! FHIR integration / worker consistency.
//!
//! Tamanu's FHIR support has two independent toggles: `fhir.enabled` serves the
//! FHIR routes, and `fhir.worker.enabled` runs the worker that materialises
//! resources and consumes the job queue. Both are settings, with the
//! `integrations.fhir` config keys read until a setting is recorded.
//!
//! With the routes enabled but the worker off, jobs are queued with nothing to
//! consume them and the queue grows unbounded — a real fault, so we fail. The
//! inverse (worker on, routes off) is the reporting-only deployment, which
//! materialises resources without serving them, and passes.

use std::collections::BTreeMap;

use serde_json::Value;

use super::TamanuCx;
use crate::check::Check;

const NAME: &str = "fhir_config";

const ENABLED_KEY: &str = "fhir.enabled";
const WORKER_ENABLED_KEY: &str = "fhir.worker.enabled";

const SETTINGS_SQL: &str = "\
	SELECT key, value FROM settings \
	WHERE key = ANY($1) AND deleted_at IS NULL";

pub async fn run(ctx: TamanuCx) -> Check {
	let Some(config) = ctx.installed_config() else {
		return Check::skip(
			NAME,
			"no Tamanu config on this host",
			"the FHIR toggles fall back to the install's config, and this application is known only through its database",
		);
	};
	let settings = stored_toggles(&ctx).await;
	evaluate(
		resolve(&settings, ENABLED_KEY, config.fhir_enabled()),
		resolve(&settings, WORKER_ENABLED_KEY, config.fhir_worker_enabled()),
	)
}

fn resolve(settings: &BTreeMap<String, bool>, key: &str, configured: bool) -> bool {
	settings.get(key).copied().unwrap_or(configured)
}

/// The toggles recorded as settings. Empty when they can't be read, which
/// leaves the config values standing.
async fn stored_toggles(ctx: &TamanuCx) -> BTreeMap<String, bool> {
	let Some(client) = ctx.db().await else {
		return BTreeMap::new();
	};
	let keys = vec![ENABLED_KEY, WORKER_ENABLED_KEY];
	let Ok(rows) = client.query(SETTINGS_SQL, &[&keys]).await else {
		return BTreeMap::new();
	};
	rows.iter()
		.filter_map(|row| {
			Some((
				row.try_get::<_, String>("key").ok()?,
				row.try_get::<_, Value>("value").ok()?.as_bool()?,
			))
		})
		.collect()
}

fn evaluate(fhir_enabled: bool, worker_enabled: bool) -> Check {
	let check = match (fhir_enabled, worker_enabled) {
		(true, false) => Check::fail(
			NAME,
			"FHIR enabled but its worker is off",
			"fhir.enabled is true while fhir.worker.enabled is false: materialisation jobs are queued with no worker to consume them, so the queue grows unbounded",
		),
		(false, true) => Check::pass(NAME, "FHIR worker on with the routes off"),
		(true, true) => Check::pass(NAME, "FHIR and its worker both enabled"),
		(false, false) => Check::pass(NAME, "FHIR and its worker both disabled"),
	};
	check
		.with_detail("fhir_enabled", fhir_enabled)
		.with_detail("worker_enabled", worker_enabled)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::check::CheckStatus;

	#[test]
	fn fhir_on_worker_off_fails() {
		assert!(matches!(evaluate(true, false).status, CheckStatus::Fail(_)));
	}

	#[test]
	fn fhir_off_worker_on_passes() {
		assert!(matches!(evaluate(false, true).status, CheckStatus::Pass));
	}

	#[test]
	fn both_on_passes() {
		assert!(matches!(evaluate(true, true).status, CheckStatus::Pass));
	}

	#[test]
	fn both_off_passes() {
		assert!(matches!(evaluate(false, false).status, CheckStatus::Pass));
	}

	#[test]
	fn recorded_setting_wins_over_config() {
		let settings = BTreeMap::from([(WORKER_ENABLED_KEY.to_string(), false)]);
		assert!(!resolve(&settings, WORKER_ENABLED_KEY, true));
		assert!(resolve(&settings, ENABLED_KEY, true));
	}
}
