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
//!
//! A central before 2.62 reads the toggles from config alone, and installs the
//! triggers that refresh a resource when its upstream changes only with both
//! on, so there the reporting-only deployment warns.

use std::collections::BTreeMap;

use bestool_tamanu::ApiServerKind;
use serde_json::Value;

use super::{
	TamanuCx, fhir_materialisation::is_missing_relation, is_unknown_version, query_error_check,
};
use crate::check::Check;

const NAME: &str = "fhir_config";

const ENABLED_KEY: &str = "fhir.enabled";
const WORKER_ENABLED_KEY: &str = "fhir.worker.enabled";

// A central also holds every facility's rows under the same keys, so only the
// server's own scope is read.
const SETTINGS_SQL: &str = "\
	SELECT key, value FROM settings \
	WHERE key = ANY($1) AND scope = $2 AND deleted_at IS NULL";

pub async fn run(ctx: TamanuCx) -> Check {
	let Some(config) = ctx.installed_config() else {
		return Check::skip(
			NAME,
			"no Tamanu config on this host",
			"a toggle with no recorded setting is read from the install's config, and this application is known only through its database",
		);
	};
	// An unknown version is read as a current one.
	let before_settings =
		!is_unknown_version(&ctx.version) && (ctx.version.major, ctx.version.minor) < (2, 62);
	let settings = if before_settings {
		BTreeMap::new()
	} else {
		match stored_toggles(&ctx).await {
			Ok(settings) => settings,
			Err(err) => return query_error_check(NAME, &err),
		}
	};
	evaluate(
		resolve(&settings, ENABLED_KEY, config.fhir_enabled()),
		resolve(&settings, WORKER_ENABLED_KEY, config.fhir_worker_enabled()),
		before_settings && ctx.server_kind() == ApiServerKind::Central,
	)
}

fn resolve(settings: &BTreeMap<String, bool>, key: &str, configured: bool) -> bool {
	settings.get(key).copied().unwrap_or(configured)
}

/// The toggles recorded as settings. Empty with no database, or one that
/// predates the settings table, which leaves the config values standing.
async fn stored_toggles(ctx: &TamanuCx) -> Result<BTreeMap<String, bool>, tokio_postgres::Error> {
	let Some(client) = ctx.db().await else {
		return Ok(BTreeMap::new());
	};
	let keys = vec![ENABLED_KEY, WORKER_ENABLED_KEY];
	let scope = match ctx.server_kind() {
		ApiServerKind::Central => "central",
		ApiServerKind::Facility => "facility",
	};
	let rows = match client.query(SETTINGS_SQL, &[&keys, &scope]).await {
		Ok(rows) => rows,
		Err(err) if is_missing_relation(&err) => return Ok(BTreeMap::new()),
		Err(err) => return Err(err),
	};
	let mut toggles = BTreeMap::new();
	for row in &rows {
		let (Ok(key), Ok(value)) = (
			row.try_get::<_, String>("key"),
			row.try_get::<_, Value>("value"),
		) else {
			continue;
		};
		if let Some(enabled) = value.as_bool() {
			let entry = toggles.entry(key).or_insert(false);
			*entry = *entry || enabled;
		}
	}
	Ok(toggles)
}

fn evaluate(fhir_enabled: bool, worker_enabled: bool, refresh_needs_routes: bool) -> Check {
	let check = match (fhir_enabled, worker_enabled) {
		(true, false) => Check::fail(
			NAME,
			"FHIR enabled but its worker is off",
			"fhir.enabled is true while fhir.worker.enabled is false: materialisation jobs are queued with no worker to consume them, so the queue grows unbounded",
		),
		(false, true) if refresh_needs_routes => Check::warning(
			NAME,
			"FHIR worker on but FHIR is off",
			"integrations.fhir.worker.enabled is true while integrations.fhir.enabled is false: before Tamanu 2.62 the refresh triggers need both, so resources are materialised but not refreshed when their upstream record changes",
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
		assert!(matches!(
			evaluate(true, false, false).status,
			CheckStatus::Fail(_)
		));
	}

	#[test]
	fn fhir_off_worker_on_passes() {
		assert!(matches!(
			evaluate(false, true, false).status,
			CheckStatus::Pass
		));
	}

	#[test]
	fn both_on_passes() {
		assert!(matches!(
			evaluate(true, true, false).status,
			CheckStatus::Pass
		));
	}

	#[test]
	fn both_off_passes() {
		assert!(matches!(
			evaluate(false, false, false).status,
			CheckStatus::Pass
		));
	}

	#[test]
	fn recorded_setting_wins_over_config() {
		let settings = BTreeMap::from([(WORKER_ENABLED_KEY.to_string(), false)]);
		assert!(!resolve(&settings, WORKER_ENABLED_KEY, true));
		assert!(resolve(&settings, ENABLED_KEY, true));
	}

	#[test]
	fn fhir_off_worker_on_warns_where_refresh_needs_routes() {
		assert!(matches!(
			evaluate(false, true, true).status,
			CheckStatus::Warning(_)
		));
		assert!(matches!(
			evaluate(true, true, true).status,
			CheckStatus::Pass
		));
	}
}
