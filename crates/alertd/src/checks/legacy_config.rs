//! Config file values a Tamanu server still relies on, ahead of Tamanu reading
//! no config file at all.
//!
//! A value with only an environment variable home warns once the server reads
//! that variable, unless the env file already sets it. A value an upgrade moves into the database, or one that
//! belongs in a setting set by hand, warns once the server has run its release
//! and the database still lacks it. Values the server cannot act on yet, because
//! the deploy templates still write them, and values no release reads, pass
//! with a note, so Canopy still shows who sets them.
//!
//! Only the deployment's own config files are graded, never the defaults Tamanu
//! ships, and a server with none passes.
//!
//! spec: CHK-LCF

use std::collections::BTreeSet;

use semver::Version;
use serde_json::Value;
use tracing::warn;

use bestool_postgres::pool::PgConnection;
use bestool_tamanu::config::LoadError;

use super::{TamanuCx, is_unknown_version, query_error_check};
use crate::check::{Check, CheckStatus, Instance};
use crate::subject::ApplicationKind;

const NAME: &str = "legacy_config";

/// A config value with an environment variable home.
struct EnvOnly {
	path: &'static str,
	env: &'static str,
	/// The first release that reads the environment variable.
	since: (u64, u64),
}

const fn env_only(path: &'static str, env: &'static str, since: (u64, u64)) -> EnvOnly {
	EnvOnly { path, env, since }
}

const ENV_ONLY: &[EnvOnly] = &[
	env_only("proxy.trusted", "PROXY_TRUSTED", (2, 62)),
	env_only("disk.diskPath", "DISK_PATH", (2, 62)),
	env_only("auth.saltRounds", "SALT_ROUNDS", (2, 62)),
	env_only("db.migrateOnStartup", "MIGRATE_ON_STARTUP", (2, 62)),
	env_only(
		"db.skipVersionCompatibilityCheck",
		"DB_SKIP_VERSION_COMPATIBILITY_CHECK",
		(2, 62),
	),
	env_only("log.consoleLevel", "LOG_CONSOLE_LEVEL", (2, 62)),
	env_only("log.timeless", "LOG_TIMELESS", (2, 62)),
	env_only("log.path", "LOG_PATH", (2, 62)),
	env_only("auth.secret", "AUTH_SECRET", (2, 62)),
	env_only(
		"auth.refreshToken.secret",
		"AUTH_REFRESH_TOKEN_SECRET",
		(2, 62),
	),
	env_only("canonicalHostName", "CANONICAL_HOST_NAME", (2, 62)),
	env_only("primaryTimeZone", "TZ", (2, 62)),
	env_only("countryTimeZone", "TZ", (2, 62)),
	env_only("s3.accessKeyId", "AWS_ACCESS_KEY_ID", (2, 62)),
	env_only("s3.secretAccessKey", "AWS_SECRET_ACCESS_KEY", (2, 62)),
	env_only(
		"sync.persistedCacheBatchSize",
		"SYNC_PERSISTED_CACHE_BATCH_SIZE",
		(2, 70),
	),
	env_only(
		"sync.pauseBetweenPersistedCacheBatchesInMilliseconds",
		"SYNC_PAUSE_BETWEEN_PERSISTED_CACHE_BATCHES_MS",
		(2, 70),
	),
	env_only(
		"sync.pauseBetweenCacheBatchInMilliseconds",
		"SYNC_PAUSE_BETWEEN_CACHE_BATCHES_MS",
		(2, 70),
	),
	env_only(
		"sync.persistUpdateWorkerPoolSize",
		"SYNC_PERSIST_UPDATE_WORKER_POOL_SIZE",
		(2, 70),
	),
	env_only(
		"sync.adjustDataBatchSize",
		"SYNC_ADJUST_DATA_BATCH_SIZE",
		(2, 70),
	),
	env_only(
		"sync.incomingSyncHookBatchSize",
		"SYNC_INCOMING_SYNC_HOOK_BATCH_SIZE",
		(2, 70),
	),
];

/// Config values with an environment variable home that the deploy templates
/// still write into config, so a server cannot act on them yet.
const ENV_TEMPLATED: &[EnvOnly] = &[
	env_only("db.name", "DATABASE_URL", (2, 60)),
	env_only("db.username", "DATABASE_URL", (2, 60)),
	env_only("db.password", "DATABASE_URL", (2, 60)),
	env_only("db.host", "DATABASE_URL", (2, 60)),
	env_only("db.port", "DATABASE_URL", (2, 60)),
	env_only("db.pool", "DATABASE_URL", (2, 60)),
	env_only("crypto.keyFile", "CRYPTO_KEY_FILE", (2, 60)),
	env_only("port", "PORT", (2, 61)),
	env_only("serverFacilityId", "TAMANU_FACILITY_IDS", (2, 65)),
	env_only("serverFacilityIds", "TAMANU_FACILITY_IDS", (2, 65)),
	env_only("sync.enabled", "SYNC_ENABLED", (2, 70)),
	env_only("sync.syncApiConnection.host", "SYNC_API_HOST", (2, 70)),
	env_only("sync.syncApiConnection.port", "SYNC_API_PORT", (2, 70)),
];

/// Config values current Tamanu releases no longer read at all.
const UNREAD: &[&str] = &[
	"deviceId",
	"db.verbose",
	"db.reportSchemas",
	"db.reportNoUserError",
	"integrations.omniLab",
	"patientPortal.portalUrl",
	"sync.awaitPreparation",
];

/// Where an upgrade step puts a config value.
#[derive(Clone, Copy)]
enum Home {
	Fact(&'static str),
	Secret(&'static str),
	Setting(&'static str),
	/// A setting no upgrade step writes: it is only ever set in the admin panel.
	Admin(&'static str),
}

/// A config value whose home is in the database: moved there by an upgrade
/// step, or for [`Home::Admin`], set by hand.
struct Migrated {
	path: &'static str,
	home: Home,
	/// The first release carrying the step.
	since: (u64, u64),
	role: Role,
	/// The value only arrives with a sync completed after this migration fact
	/// was set.
	arrives_after: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
	Central,
	Facility,
}

const MIGRATED: &[Migrated] = &[
	Migrated {
		path: "sync.host",
		home: Home::Fact("syncHost"),
		since: (2, 61),
		role: Role::Facility,
		arrives_after: None,
	},
	Migrated {
		path: "sync.email",
		home: Home::Fact("syncEmail"),
		since: (2, 61),
		role: Role::Facility,
		arrives_after: None,
	},
	Migrated {
		path: "sync.password",
		home: Home::Secret("syncPassword"),
		since: (2, 61),
		role: Role::Facility,
		arrives_after: None,
	},
	Migrated {
		path: "crypto.settingsPsk",
		home: Home::Secret("settingsPsk"),
		since: (2, 62),
		role: Role::Central,
		arrives_after: None,
	},
	Migrated {
		path: "crypto.settingsPsk",
		home: Home::Secret("settingsPsk"),
		since: (2, 62),
		role: Role::Facility,
		arrives_after: Some("facilityConfigMigratedToSettings"),
	},
	Migrated {
		path: "integrations.dhis2.password",
		home: Home::Setting("integrations.dhis2.password"),
		since: (2, 62),
		role: Role::Central,
		arrives_after: None,
	},
	Migrated {
		path: "telegramBot.apiToken",
		home: Home::Setting("integrations.telegram.apiToken"),
		since: (2, 62),
		role: Role::Central,
		arrives_after: None,
	},
	Migrated {
		path: "telegramBot.webhook.secret",
		home: Home::Setting("integrations.telegram.webhook.secret"),
		since: (2, 62),
		role: Role::Central,
		arrives_after: None,
	},
	Migrated {
		path: "mailgun.apiKey",
		home: Home::Setting("mail.mailgun.apiKey"),
		since: (2, 62),
		role: Role::Central,
		arrives_after: None,
	},
	Migrated {
		path: "mail.transport.auth.pass",
		home: Home::Setting("mail.transportPassword"),
		since: (2, 62),
		role: Role::Central,
		arrives_after: None,
	},
	Migrated {
		path: "sync.numberConcurrentPullSnapshots",
		home: Home::Setting("sync.numberConcurrentPullSnapshots"),
		since: (2, 70),
		role: Role::Central,
		arrives_after: None,
	},
	Migrated {
		path: "integrations.mSupplyMed.password",
		home: Home::Admin("integrations.mSupplyMed.password"),
		since: (2, 62),
		role: Role::Facility,
		arrives_after: None,
	},
	Migrated {
		path: "patientMerge.updateDependentRecordsForResyncEnabled",
		home: Home::Admin("patientMerge.updateDependentRecordsForResyncEnabled"),
		since: (2, 62),
		role: Role::Central,
		arrives_after: None,
	},
	late_facility_sync("sync.schedule"),
	late_facility_sync("sync.jitterTime"),
	late_facility_sync("sync.timeout"),
	late_facility_sync("sync.backoff"),
	late_facility_sync("sync.dynamicLimiter"),
	late_facility_sync("sync.assertIfPulledRecordsUpdatedAfterPushSnapshot"),
	central_setting("sync.maxConcurrentSessions"),
	central_setting("sync.maxRecordsPerSnapshotChunk"),
	central_setting("sync.syncSessionTimeoutMs"),
	central_setting("sync.snapshotTransactionTimeoutMs"),
	central_setting("sync.lookupTable.enabled"),
	central_setting("sync.lookupTable.avoidRepull"),
	central_setting("sync.lookupTable.perModelUpdateTimeoutMs"),
	central_setting("integrations.fijiVrs.host"),
	central_setting("integrations.fijiVrs.username"),
	central_setting("integrations.fijiVrs.password"),
];

const fn central_setting(path: &'static str) -> Migrated {
	Migrated {
		path,
		home: Home::Setting(path),
		since: (2, 71),
		role: Role::Central,
		arrives_after: None,
	}
}

/// Facility sync timing reaches the facility's settings by way of central, so
/// only after a sync has carried it there and back.
const fn late_facility_sync(path: &'static str) -> Migrated {
	Migrated {
		path,
		home: Home::Setting(path),
		since: (2, 70),
		role: Role::Facility,
		arrives_after: Some("facilityLateConfigMigratedToSettings"),
	}
}

/// A fact an upgrade step sets once it has moved the config values into
/// settings, for the server role it runs on.
struct SettingsMigration {
	fact: &'static str,
	since: (u64, u64),
	role: Role,
}

const SETTINGS_MIGRATIONS: &[SettingsMigration] = &[
	SettingsMigration {
		fact: "centralConfigMigratedToSettings",
		since: (2, 62),
		role: Role::Central,
	},
	SettingsMigration {
		fact: "facilityConfigMigratedToSettings",
		since: (2, 62),
		role: Role::Facility,
	},
	SettingsMigration {
		fact: "centralLateConfigMigratedToSettings",
		since: (2, 70),
		role: Role::Central,
	},
	SettingsMigration {
		fact: "facilityLateConfigMigratedToSettings",
		since: (2, 70),
		role: Role::Facility,
	},
	SettingsMigration {
		fact: "centralSyncConfigMigratedToSettings",
		since: (2, 71),
		role: Role::Central,
	},
	SettingsMigration {
		fact: "fijiVrsConfigMigratedToSettings",
		since: (2, 71),
		role: Role::Central,
	},
	SettingsMigration {
		fact: "centralConfigSecretsRetriedToSettings",
		since: (2, 71),
		role: Role::Central,
	},
];

const LAST_SYNC_FACT: &str = "lastSuccessfulSyncPull";

/// What the database holds, as far as this check asks.
#[derive(Debug, Default)]
struct Recorded {
	facts: BTreeSet<String>,
	secrets: BTreeSet<String>,
	settings: BTreeSet<String>,
	/// Migration facts set before the last successful sync.
	synced_since: BTreeSet<String>,
}

impl Recorded {
	fn has(&self, home: Home) -> bool {
		match home {
			Home::Fact(key) => self.facts.contains(key),
			Home::Secret(key) => self.secrets.contains(key),
			Home::Setting(key) | Home::Admin(key) => self.settings.contains(key),
		}
	}
}

fn lookup<'a>(config: &'a Value, path: &str) -> Option<&'a Value> {
	path.split('.')
		.try_fold(config, |node, segment| node.get(segment))
		.filter(|value| !value.is_null())
}

/// Whether every leaf of `value` equals the default at the same place.
fn covered_by(value: &Value, default: &Value) -> bool {
	match (value, default) {
		(Value::Object(value), Value::Object(default)) => value
			.iter()
			.all(|(key, leaf)| default.get(key).is_some_and(|d| covered_by(leaf, d))),
		_ => value == default,
	}
}

fn applies(role: Role, kind: ApplicationKind) -> bool {
	match role {
		Role::Central => kind == ApplicationKind::TamanuCentral,
		Role::Facility => kind == ApplicationKind::TamanuFacility,
	}
}

fn reached(version: &Version, (major, minor): (u64, u64)) -> bool {
	(version.major, version.minor) >= (major, minor)
}

#[cfg(test)]
fn evaluate(
	config: &Value,
	defaults: &Value,
	kind: ApplicationKind,
	version: Option<&Version>,
	recorded: Option<&Recorded>,
) -> Check {
	evaluate_with_env(config, defaults, kind, version, recorded, &BTreeSet::new())
}

/// `env` names the variables the deployment's env file sets, never their values.
fn evaluate_with_env(
	config: &Value,
	defaults: &Value,
	kind: ApplicationKind,
	version: Option<&Version>,
	recorded: Option<&Recorded>,
	env: &BTreeSet<String>,
) -> Check {
	let mut instances = Vec::new();

	for key in ENV_ONLY {
		if lookup(config, key.path).is_none() {
			continue;
		}
		if version.is_some_and(|version| !reached(version, key.since)) {
			instances.push(Instance::pass(key.path).with_detail(
				"note",
				format!(
					"this version reads only config: set {} when upgrading to {}.{}",
					key.env, key.since.0, key.since.1
				),
			));
		} else if env.contains(key.env) {
			instances.push(
				Instance::pass(key.path)
					.with_detail(
						"note",
						format!(
							"{} is set, so Tamanu ignores this config value: remove it when convenient",
							key.env
						),
					)
					.with_detail("env", key.env),
			);
		} else {
			instances.push(
				Instance::warning(
					key.path,
					format!(
						"set by config, which Tamanu stops reading: set the {} environment variable and remove it from config",
						key.env
					),
				)
				.with_detail("env", key.env),
			);
		}
	}

	for key in ENV_TEMPLATED {
		if lookup(config, key.path).is_none() {
			continue;
		}
		let note = if version.is_some_and(|version| !reached(version, key.since)) {
			format!(
				"this version reads only config: {} replaces it from {}.{}",
				key.env, key.since.0, key.since.1
			)
		} else {
			format!(
				"{} replaces it: nothing to do yet while the deploy templates still write config values like it",
				key.env
			)
		};
		instances.push(
			Instance::pass(key.path)
				.with_detail("note", note)
				.with_detail("env", key.env),
		);
	}

	for &path in UNREAD {
		if lookup(config, path).is_none() {
			continue;
		}
		instances.push(Instance::pass(path).with_detail(
			"note",
			"current Tamanu releases don't read it: remove it from config once the server runs one",
		));
	}

	let synced = recorded.is_some_and(|recorded| recorded.facts.contains(LAST_SYNC_FACT));
	for key in MIGRATED.iter().filter(|key| applies(key.role, kind)) {
		if lookup(config, key.path).is_none() {
			continue;
		}
		let Some(recorded) = recorded else {
			instances.push(Instance::skip(key.path, "no DB connection"));
			continue;
		};
		let instance = match version {
			None => Instance::skip(key.path, "server version unknown"),
			Some(version) if !reached(version, key.since) => Instance::pass(key.path).with_detail(
				"note",
				match key.home {
					Home::Admin(setting) => format!(
						"this version reads config: set the {setting} setting in the admin panel when upgrading to {}.{}",
						key.since.0, key.since.1
					),
					_ => format!(
						"moved into the database on upgrade to {}.{}",
						key.since.0, key.since.1
					),
				},
			),
			Some(_) if recorded.has(key.home) => Instance::pass(key.path).with_detail(
				"note",
				"already in the database; the config value is unused",
			),
			Some(_)
				if key
					.arrives_after
					.is_some_and(|fact| !recorded.synced_since.contains(fact)) =>
			{
				Instance::pass(key.path).with_detail(
					"note",
					"arrives from central with the first sync after the upgrade",
				)
			}
			Some(_)
				if matches!(key.home, Home::Setting(_) | Home::Admin(_))
					&& lookup(defaults, key.path).is_some_and(|default| {
						covered_by(lookup(config, key.path).unwrap(), default)
					}) =>
			{
				Instance::pass(key.path).with_detail(
					"note",
					match key.home {
						Home::Admin(_) => "equal to Tamanu's default, so there is nothing to set",
						_ => "equal to Tamanu's default, so there is nothing to move",
					},
				)
			}
			Some(_) => match key.home {
				Home::Admin(setting) => Instance::warning(
					key.path,
					format!(
						"no upgrade moves it into the database: set the {setting} setting in the admin panel, then remove it from config"
					),
				),
				_ => Instance::warning(
					key.path,
					"still read from config: its upgrade migration left the database without it",
				),
			},
		};
		instances.push(instance);
	}

	let has_config = config.as_object().is_some_and(|object| !object.is_empty());
	for step in SETTINGS_MIGRATIONS
		.iter()
		.filter(|step| has_config && applies(step.role, kind))
	{
		let Some(recorded) = recorded else {
			instances.push(Instance::skip(step.fact, "no DB connection"));
			continue;
		};
		let instance = match version {
			None => Instance::skip(step.fact, "server version unknown"),
			Some(version) if !reached(version, step.since) => Instance::pass(step.fact)
				.with_detail(
					"note",
					format!("runs on upgrade to {}.{}", step.since.0, step.since.1),
				),
			Some(_) if recorded.facts.contains(step.fact) => Instance::pass(step.fact),
			Some(_) if step.role == Role::Facility && !synced => Instance::pass(step.fact)
				.with_detail("note", "runs once the facility has synced its records down"),
			Some(_) => Instance::warning(
				step.fact,
				"config values not yet moved into settings: the upgrade step retries on the next upgrade",
			),
		};
		instances.push(instance);
	}

	let relying = instances
		.iter()
		.filter(|instance| matches!(instance.status, CheckStatus::Warning(_)))
		.count();
	let summary = if instances.is_empty() {
		"no legacy config values".to_string()
	} else if relying == 0 {
		format!("{} legacy config value(s), none relied on", instances.len())
	} else {
		format!("{relying} config value(s) still relied on")
	};

	Check::instanced(NAME, summary, instances)
}

/// The deployment's own config and the defaults Tamanu ships beside it, or
/// `None` where it is known only through its database and there are no files to
/// read. The defaults are only ever compared against, never graded.
fn deployment_config(ctx: &TamanuCx) -> Option<Result<(Value, Value), LoadError>> {
	let root = ctx.install_root.as_deref()?;
	let package = ctx.server_kind().package_name();
	let read = |file| bestool_tamanu::config::package_config_on_disk(root, Some(package), file);
	let mut config = Value::Object(Default::default());
	let env_file = bestool_tamanu::config::env_config_file();
	for file in [env_file.as_str(), "local.json5"] {
		match read(file) {
			Some(Ok(layer)) => config = bestool_tamanu::config::merge_json(config, layer),
			Some(Err(err)) => return Some(Err(err)),
			None => {}
		}
	}
	let defaults = match read("default.json5") {
		Some(Ok(defaults)) => defaults,
		_ => Value::Null,
	};
	Some(Ok((config, defaults)))
}

/// The file a config read failed on, without the failure's cause: a parse error
/// quotes the offending line, which can hold a credential.
fn unreadable_file(err: &LoadError) -> String {
	match err {
		LoadError::Open { path, .. }
		| LoadError::Read { path, .. }
		| LoadError::Parse { path, .. } => path.display().to_string(),
		other => other.to_string(),
	}
}

/// The variables the Linux env file sets to a non-empty value.
fn env_file_names() -> BTreeSet<String> {
	if !cfg!(target_os = "linux") {
		return BTreeSet::new();
	}
	match std::fs::read_to_string(bestool_tamanu::ENV_FILE) {
		Ok(content) => bestool_tamanu::versions::env_file_names(&content),
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
		Err(err) => {
			warn!(%err, "legacy_config: could not read the env file");
			BTreeSet::new()
		}
	}
}

const FACTS_SQL: &str = "SELECT key FROM local_system_facts WHERE key = ANY($1)";
const SYNCED_SINCE_SQL: &str = "SELECT f.key FROM local_system_facts f \
	JOIN local_system_facts s ON s.key = $2 \
	WHERE f.key = ANY($1) AND s.updated_at > f.updated_at";
const SECRETS_SQL: &str = "SELECT key FROM local_system_secrets WHERE key = ANY($1)";
const SECRETS_TABLE_SQL: &str = "SELECT to_regclass('local_system_secrets') IS NOT NULL";
// An object setting is stored as one row per leaf, so a path counts as set
// when any row sits at or under it.
const SETTINGS_SQL: &str = "SELECT path FROM unnest($1::text[]) AS path WHERE EXISTS ( \
		SELECT 1 FROM settings s WHERE s.deleted_at IS NULL \
			AND (s.key = path OR s.key LIKE path || '.%'))";

pub async fn run(ctx: TamanuCx) -> Check {
	let (config, defaults) = match deployment_config(&ctx) {
		None => {
			return Check::skip(
				NAME,
				"no install files",
				"this deployment is known only through its database, so there is no config to read",
			);
		}
		Some(Ok(pair)) => pair,
		Some(Err(err)) => {
			let file = unreadable_file(&err);
			warn!(%file, "legacy_config: could not read the config files");
			return Check::broken(
				NAME,
				"could not read the config files",
				format!("could not read {file}: check it exists, is readable and parses as JSON5"),
			);
		}
	};

	let version = (!is_unknown_version(&ctx.version)).then_some(&ctx.version);
	let env = env_file_names();
	let has_config = config.as_object().is_some_and(|object| !object.is_empty());
	if !has_config {
		return evaluate_with_env(&config, &defaults, ctx.app.kind, version, None, &env);
	}

	let Some(client) = ctx.db().await else {
		return evaluate_with_env(&config, &defaults, ctx.app.kind, version, None, &env);
	};
	match read_recorded(&client).await {
		Ok(recorded) => evaluate_with_env(
			&config,
			&defaults,
			ctx.app.kind,
			version,
			Some(&recorded),
			&env,
		),
		Err(err) if err.code().is_some_and(|code| code.code().starts_with("42")) => {
			query_error_check(NAME, &err)
		}
		Err(err) => {
			warn!(?err, "legacy_config: could not read the database");
			evaluate_with_env(&config, &defaults, ctx.app.kind, version, None, &env)
		}
	}
}

fn wanted(pick: fn(Home) -> Option<&'static str>) -> Vec<String> {
	MIGRATED
		.iter()
		.filter_map(|key| pick(key.home))
		.map(str::to_string)
		.collect()
}

async fn read_recorded(client: &PgConnection) -> Result<Recorded, tokio_postgres::Error> {
	let mut recorded = Recorded::default();

	let mut facts = wanted(|home| match home {
		Home::Fact(key) => Some(key),
		_ => None,
	});
	facts.push(LAST_SYNC_FACT.to_string());
	facts.extend(SETTINGS_MIGRATIONS.iter().map(|step| step.fact.to_string()));
	recorded.facts = client
		.query(FACTS_SQL, &[&facts])
		.await?
		.iter()
		.map(|row| row.get(0))
		.collect();

	let migration_facts: Vec<String> = SETTINGS_MIGRATIONS
		.iter()
		.map(|step| step.fact.to_string())
		.collect();
	recorded.synced_since = client
		.query(SYNCED_SINCE_SQL, &[&migration_facts, &LAST_SYNC_FACT])
		.await?
		.iter()
		.map(|row| row.get(0))
		.collect();

	let has_secrets_table: bool = client.query_one(SECRETS_TABLE_SQL, &[]).await?.get(0);
	if has_secrets_table {
		let secrets = wanted(|home| match home {
			Home::Secret(key) => Some(key),
			_ => None,
		});
		recorded.secrets = client
			.query(SECRETS_SQL, &[&secrets])
			.await?
			.iter()
			.map(|row| row.get(0))
			.collect();
	}

	let settings = wanted(|home| match home {
		Home::Setting(key) | Home::Admin(key) => Some(key),
		_ => None,
	});
	recorded.settings = client
		.query(SETTINGS_SQL, &[&settings])
		.await?
		.iter()
		.map(|row| row.get(0))
		.collect();

	Ok(recorded)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn warns(status: &CheckStatus) -> bool {
		matches!(status, CheckStatus::Warning(_))
	}

	fn v(s: &str) -> Version {
		Version::parse(s).unwrap()
	}

	fn status_of<'a>(check: &'a Check, key: &str) -> &'a CheckStatus {
		&check
			.instances
			.as_ref()
			.unwrap()
			.iter()
			.find(|instance| instance.key == key)
			.unwrap_or_else(|| panic!("no instance {key}"))
			.status
	}

	#[test]
	fn no_config_passes_with_no_instances() {
		let check = evaluate(
			&json!({}),
			&Value::Null,
			ApplicationKind::TamanuFacility,
			Some(&v("2.69.0")),
			Some(&Recorded::default()),
		);
		assert!(matches!(check.status, CheckStatus::Pass));
		assert!(check.instances.unwrap().is_empty());
	}

	#[test]
	fn env_only_keys_pass_before_the_env_vars_exist() {
		let config = json!({ "proxy": { "trusted": "loopback" } });
		let check = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuCentral,
			Some(&v("2.61.9")),
			Some(&Recorded::default()),
		);
		assert!(matches!(
			status_of(&check, "proxy.trusted"),
			CheckStatus::Pass
		));
	}

	#[test]
	fn env_only_keys_warn_once_the_env_vars_exist() {
		let config = json!({ "proxy": { "trusted": "loopback" }, "disk": { "diskPath": "/var" } });
		for version in ["2.62.0", "2.70.0"] {
			let check = evaluate(
				&config,
				&Value::Null,
				ApplicationKind::TamanuCentral,
				Some(&v(version)),
				Some(&Recorded::default()),
			);
			assert!(warns(status_of(&check, "proxy.trusted")));
			assert!(warns(status_of(&check, "disk.diskPath")));
		}
	}

	#[test]
	fn secrets_host_time_zone_and_s3_keys_warn_once_the_env_vars_exist() {
		let config = json!({
			"auth": { "secret": "a", "refreshToken": { "secret": "b" } },
			"canonicalHostName": "https://central.kamaka.example",
			"primaryTimeZone": "Pacific/Auckland",
			"countryTimeZone": "Pacific/Auckland",
			"s3": { "accessKeyId": "c", "secretAccessKey": "d" },
		});
		let check = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuCentral,
			Some(&v("2.62.0")),
			Some(&Recorded::default()),
		);
		for path in [
			"auth.secret",
			"auth.refreshToken.secret",
			"canonicalHostName",
			"primaryTimeZone",
			"countryTimeZone",
			"s3.accessKeyId",
			"s3.secretAccessKey",
		] {
			assert!(warns(status_of(&check, path)), "{path}");
		}
	}

	#[test]
	fn env_only_keys_set_by_the_env_file_pass_with_a_note() {
		let config = json!({ "auth": { "secret": "a" }, "proxy": { "trusted": "loopback" } });
		let env = bestool_tamanu::versions::env_file_names(
			"# comment\nAUTH_SECRET=x\nPROXY_TRUSTED=\nDISK_PATH=\"\"\nTZ=Pacific/Auckland\n",
		);
		let check = evaluate_with_env(
			&config,
			&Value::Null,
			ApplicationKind::TamanuCentral,
			Some(&v("2.66.0")),
			Some(&Recorded::default()),
			&env,
		);
		assert!(matches!(
			status_of(&check, "auth.secret"),
			CheckStatus::Pass
		));
		assert!(warns(status_of(&check, "proxy.trusted")));
		assert_eq!(
			env,
			BTreeSet::from(["AUTH_SECRET".to_string(), "TZ".to_string()])
		);
	}

	#[test]
	fn migrated_key_passes_before_its_release() {
		let config = json!({ "sync": { "password": "pw" } });
		let check = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuFacility,
			Some(&v("2.60.3")),
			Some(&Recorded::default()),
		);
		assert!(matches!(
			status_of(&check, "sync.password"),
			CheckStatus::Pass
		));
	}

	#[test]
	fn migrated_key_warns_when_left_behind() {
		let config = json!({ "sync": { "password": "pw", "email": "f@x" } });
		let recorded = Recorded {
			facts: ["syncEmail".to_string()].into(),
			..Default::default()
		};
		let check = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuFacility,
			Some(&v("2.63.0")),
			Some(&recorded),
		);
		assert!(warns(status_of(&check, "sync.password")));
		assert!(matches!(status_of(&check, "sync.email"), CheckStatus::Pass));
	}

	#[test]
	fn facility_psk_waits_for_the_first_sync() {
		let config = json!({ "crypto": { "settingsPsk": "abc" } });
		let unsynced = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuFacility,
			Some(&v("2.65.0")),
			Some(&Recorded {
				facts: [LAST_SYNC_FACT.to_string()].into(),
				..Default::default()
			}),
		);
		assert!(matches!(
			status_of(&unsynced, "crypto.settingsPsk"),
			CheckStatus::Pass
		));

		let synced = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuFacility,
			Some(&v("2.65.0")),
			Some(&Recorded {
				facts: [LAST_SYNC_FACT.to_string()].into(),
				synced_since: ["facilityConfigMigratedToSettings".to_string()].into(),
				..Default::default()
			}),
		);
		assert!(warns(status_of(&synced, "crypto.settingsPsk")));
	}

	#[test]
	fn role_scoped_keys_ignore_the_other_role() {
		let config = json!({ "sync": { "host": "https://central" }, "mailgun": { "apiKey": "k" } });
		let check = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuCentral,
			Some(&v("2.65.0")),
			Some(&Recorded::default()),
		);
		let keys: Vec<_> = check
			.instances
			.unwrap()
			.iter()
			.map(|instance| instance.key.clone())
			.collect();
		assert!(keys.contains(&"mailgun.apiKey".to_string()));
		assert!(!keys.contains(&"sync.host".to_string()));
		assert!(!keys.contains(&"facilityConfigMigratedToSettings".to_string()));
	}

	#[test]
	fn unknown_version_skips_migrated_keys() {
		let config = json!({ "mailgun": { "apiKey": "k" } });
		let check = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuCentral,
			None,
			Some(&Recorded::default()),
		);
		assert!(status_of(&check, "mailgun.apiKey").is_skip());
	}

	#[test]
	fn null_config_value_counts_as_unset() {
		let config = json!({ "proxy": { "trusted": null } });
		let check = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuCentral,
			Some(&v("2.70.0")),
			Some(&Recorded::default()),
		);
		assert!(
			!check
				.instances
				.unwrap()
				.iter()
				.any(|instance| instance.key == "proxy.trusted")
		);
	}

	#[test]
	fn settings_migration_warns_once_due_and_unfinished() {
		let config = json!({ "db": { "name": "app" } });
		let due = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuFacility,
			Some(&v("2.70.1")),
			Some(&Recorded {
				facts: [
					"facilityConfigMigratedToSettings".to_string(),
					LAST_SYNC_FACT.to_string(),
				]
				.into(),
				..Default::default()
			}),
		);
		assert!(matches!(
			status_of(&due, "facilityConfigMigratedToSettings"),
			CheckStatus::Pass
		));
		assert!(warns(status_of(
			&due,
			"facilityLateConfigMigratedToSettings"
		)));

		let older = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuFacility,
			Some(&v("2.66.0")),
			Some(&Recorded {
				facts: [LAST_SYNC_FACT.to_string()].into(),
				..Default::default()
			}),
		);
		assert!(warns(status_of(&older, "facilityConfigMigratedToSettings")));
		assert!(matches!(
			status_of(&older, "facilityLateConfigMigratedToSettings"),
			CheckStatus::Pass
		));
	}

	#[test]
	fn late_facility_sync_key_counts_leaf_rows_and_waits_for_sync() {
		let config = json!({ "sync": { "backoff": { "maxAttempts": 20 } } });
		let unsynced = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuFacility,
			Some(&v("2.70.0")),
			Some(&Recorded {
				facts: [LAST_SYNC_FACT.to_string()].into(),
				..Default::default()
			}),
		);
		assert!(matches!(
			status_of(&unsynced, "sync.backoff"),
			CheckStatus::Pass
		));

		let left_behind = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuFacility,
			Some(&v("2.70.0")),
			Some(&Recorded {
				facts: [LAST_SYNC_FACT.to_string()].into(),
				synced_since: ["facilityLateConfigMigratedToSettings".to_string()].into(),
				..Default::default()
			}),
		);
		assert!(warns(status_of(&left_behind, "sync.backoff")));
	}

	#[test]
	fn parse_error_names_the_file_without_its_contents() {
		let root = tempfile::tempdir().unwrap();
		std::fs::write(
			root.path().join("local.json5"),
			"{ db: { password: \"hunter2\" ",
		)
		.unwrap();
		let err = bestool_tamanu::config::package_config_on_disk(
			root.path(),
			Some("central-server"),
			"local.json5",
		)
		.unwrap()
		.unwrap_err();
		let reported = unreadable_file(&err);
		assert_eq!(
			reported,
			root.path().join("local.json5").display().to_string()
		);
		assert!(!reported.contains("hunter2"));
	}

	#[test]
	fn facility_settings_migration_waits_for_the_first_sync() {
		let check = evaluate(
			&json!({ "db": { "name": "app" } }),
			&Value::Null,
			ApplicationKind::TamanuFacility,
			Some(&v("2.70.1")),
			Some(&Recorded::default()),
		);
		assert!(matches!(
			status_of(&check, "facilityConfigMigratedToSettings"),
			CheckStatus::Pass
		));
		assert!(matches!(
			status_of(&check, "facilityLateConfigMigratedToSettings"),
			CheckStatus::Pass
		));
	}

	#[test]
	fn central_sync_tuning_moves_into_settings_on_2_71() {
		let defaults = json!({ "sync": { "lookupTable": { "enabled": true } } });
		let config = json!({
			"sync": { "maxConcurrentSessions": 8, "lookupTable": { "enabled": true } },
			"integrations": { "fijiVrs": { "host": "https://vrs.test" } },
		});
		let grade_as = |kind, version| {
			evaluate(
				&config,
				&defaults,
				kind,
				Some(&v(version)),
				Some(&Recorded::default()),
			)
		};
		let grade = |version| grade_as(ApplicationKind::TamanuCentral, version);
		assert!(matches!(
			status_of(&grade("2.70.0"), "sync.maxConcurrentSessions"),
			CheckStatus::Pass
		));
		let current = grade("2.71.0");
		assert!(warns(status_of(&current, "sync.maxConcurrentSessions")));
		assert!(matches!(
			status_of(&current, "sync.lookupTable.enabled"),
			CheckStatus::Pass
		));
		assert!(warns(status_of(
			&current,
			"centralSyncConfigMigratedToSettings"
		)));
		assert!(warns(status_of(&current, "integrations.fijiVrs.host")));
		assert!(warns(status_of(
			&current,
			"fijiVrsConfigMigratedToSettings"
		)));

		let facility = grade_as(ApplicationKind::TamanuFacility, "2.71.0");
		assert!(!facility.instances.unwrap().iter().any(|instance| {
			instance.key == "sync.maxConcurrentSessions"
				|| instance.key == "integrations.fijiVrs.host"
		}));
	}

	#[test]
	fn sync_tuning_keys_warn_from_2_70() {
		let config = json!({ "sync": { "persistedCacheBatchSize": 5000 } });
		let grade = |version| {
			evaluate(
				&config,
				&Value::Null,
				ApplicationKind::TamanuFacility,
				Some(&v(version)),
				Some(&Recorded::default()),
			)
		};
		assert!(matches!(
			status_of(&grade("2.69.3"), "sync.persistedCacheBatchSize"),
			CheckStatus::Pass
		));
		assert!(warns(status_of(
			&grade("2.70.0"),
			"sync.persistedCacheBatchSize"
		)));
	}

	#[test]
	fn templated_and_unread_keys_pass() {
		let config = json!({
			"db": { "name": "tamanu", "verbose": false },
			"serverFacilityIds": ["facility-a"],
			"deviceId": "device-a",
			"sync": { "awaitPreparation": true },
		});
		let check = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuFacility,
			Some(&v("2.70.0")),
			Some(&Recorded::default()),
		);
		for path in [
			"db.name",
			"serverFacilityIds",
			"db.verbose",
			"deviceId",
			"sync.awaitPreparation",
		] {
			assert!(
				matches!(status_of(&check, path), CheckStatus::Pass),
				"{path}"
			);
		}
		assert!(matches!(check.status, CheckStatus::Pass));
	}

	#[test]
	fn admin_only_setting_warns_until_set() {
		let config = json!({ "integrations": { "mSupplyMed": { "password": "pw" } } });
		let grade = |recorded: &Recorded| {
			evaluate(
				&config,
				&Value::Null,
				ApplicationKind::TamanuFacility,
				Some(&v("2.66.0")),
				Some(recorded),
			)
		};
		let path = "integrations.mSupplyMed.password";
		assert!(warns(status_of(&grade(&Recorded::default()), path)));
		let recorded = Recorded {
			settings: [path.to_string()].into(),
			..Recorded::default()
		};
		assert!(matches!(
			status_of(&grade(&recorded), path),
			CheckStatus::Pass
		));
	}

	#[test]
	fn admin_only_setting_equal_to_the_default_passes() {
		let defaults =
			json!({ "patientMerge": { "updateDependentRecordsForResyncEnabled": true } });
		let path = "patientMerge.updateDependentRecordsForResyncEnabled";
		let grade = |value: bool| {
			evaluate(
				&json!({ "patientMerge": { "updateDependentRecordsForResyncEnabled": value } }),
				&defaults,
				ApplicationKind::TamanuCentral,
				Some(&v("2.66.0")),
				Some(&Recorded::default()),
			)
		};
		assert!(matches!(status_of(&grade(true), path), CheckStatus::Pass));
		assert!(warns(status_of(&grade(false), path)));
	}

	#[test]
	fn value_equal_to_the_default_passes() {
		let defaults = json!({ "sync": {
			"numberConcurrentPullSnapshots": 4,
			"backoff": { "maxAttempts": 15, "multiplierMs": 300 },
		} });
		let central = evaluate(
			&json!({ "sync": { "numberConcurrentPullSnapshots": 4 } }),
			&defaults,
			ApplicationKind::TamanuCentral,
			Some(&v("2.70.0")),
			Some(&Recorded::default()),
		);
		assert!(matches!(
			status_of(&central, "sync.numberConcurrentPullSnapshots"),
			CheckStatus::Pass
		));

		let synced = Recorded {
			synced_since: ["facilityLateConfigMigratedToSettings".to_string()].into(),
			..Default::default()
		};
		let partial_default = evaluate(
			&json!({ "sync": { "backoff": { "maxAttempts": 15 } } }),
			&defaults,
			ApplicationKind::TamanuFacility,
			Some(&v("2.70.0")),
			Some(&synced),
		);
		assert!(matches!(
			status_of(&partial_default, "sync.backoff"),
			CheckStatus::Pass
		));

		let changed = evaluate(
			&json!({ "sync": { "backoff": { "maxAttempts": 20 } } }),
			&defaults,
			ApplicationKind::TamanuFacility,
			Some(&v("2.70.0")),
			Some(&synced),
		);
		assert!(warns(status_of(&changed, "sync.backoff")));
	}

	#[test]
	fn embedded_smtp_password_is_graded() {
		let config = json!({ "mail": { "transport": { "auth": { "pass": "pw" } } } });
		let left = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuCentral,
			Some(&v("2.66.0")),
			Some(&Recorded::default()),
		);
		assert!(warns(status_of(&left, "mail.transport.auth.pass")));

		let moved = evaluate(
			&config,
			&Value::Null,
			ApplicationKind::TamanuCentral,
			Some(&v("2.66.0")),
			Some(&Recorded {
				settings: ["mail.transportPassword".to_string()].into(),
				..Default::default()
			}),
		);
		assert!(matches!(
			status_of(&moved, "mail.transport.auth.pass"),
			CheckStatus::Pass
		));
	}
}
