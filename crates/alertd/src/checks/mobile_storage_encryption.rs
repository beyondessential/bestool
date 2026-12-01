//! Mobile devices whose storage is not encrypted.
//!
//! A device reports Android's storage encryption status when it starts a sync,
//! and central keeps it in the session's debug info. The check reads each
//! device's latest report in the last week and warns where its storage is not
//! encrypted, telling a device that cannot encrypt apart from one that could but
//! does not. Only `ACTIVE` and `ACTIVE_PER_USER` count as encrypted, the rule the
//! app itself applies: `ACTIVE_DEFAULT_KEY` is encrypted with a key anyone holds.
//!
//! A device is one instance keyed by its device id. A device that has not
//! reported a status in the window, such as one on an app too old to send it, is
//! not reported.
//!
//! spec: CHK-MSE

use super::{TamanuCx, query_error_check, row_error_check};
use crate::Stat;
use crate::check::{Check, Instance};
use node_semver::Version;

const NAME: &str = "mobile_storage_encryption";

const WINDOW_DAYS: i64 = 7;

// The first release whose central records the status. The query filters on
// `sync_sessions.start_time`, which has no index before 2.61, and there it reads
// the whole table on every sweep for rows that cannot exist.
const FIRST_REPORTING_MINOR: u64 = 71;

fn records_status(version: &Version) -> bool {
	version.major > 2 || (version.major == 2 && version.minor >= FIRST_REPORTING_MINOR)
}

// A device's facilities are those of the session that carried its latest report,
// and a facility with no record is named by its id.
const SQL: &str = "WITH latest AS ( \
		SELECT DISTINCT ON (parameters->>'deviceId') \
			parameters->>'deviceId' AS device_id, \
			debug_info->>'storageEncryption' AS encryption, \
			CASE WHEN jsonb_typeof(parameters->'facilityIds') = 'array' \
				THEN parameters->'facilityIds' ELSE '[]'::jsonb END AS facility_ids \
		FROM sync_sessions \
		WHERE parameters->>'isMobile' = 'true' \
			AND parameters->>'deviceId' IS NOT NULL \
			AND debug_info->>'storageEncryption' IS NOT NULL \
			AND start_time > now() - ($1::float8 * interval '1 day') \
		ORDER BY parameters->>'deviceId', start_time DESC \
	) \
	SELECT l.device_id, l.encryption, \
		ARRAY(SELECT COALESCE(f.name, i.id) \
			FROM jsonb_array_elements_text(l.facility_ids) AS i(id) \
			LEFT JOIN facilities f ON f.id::text = i.id \
			ORDER BY 1)::text[] AS facility_names \
	FROM latest l ORDER BY l.device_id";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encryption {
	Encrypted,
	Unsupported,
	NotEncrypted,
}

impl Encryption {
	fn of(status: &str) -> Self {
		match status {
			"ACTIVE" | "ACTIVE_PER_USER" => Self::Encrypted,
			"UNSUPPORTED" => Self::Unsupported,
			_ => Self::NotEncrypted,
		}
	}
}

struct Device {
	id: String,
	status: String,
	facility_names: Vec<String>,
}

impl Device {
	fn from_row(row: &tokio_postgres::Row) -> Result<Self, tokio_postgres::Error> {
		Ok(Self {
			id: row.try_get("device_id")?,
			status: row.try_get("encryption")?,
			facility_names: row.try_get("facility_names")?,
		})
	}

	fn encryption(&self) -> Encryption {
		Encryption::of(&self.status)
	}

	fn instance(&self) -> Instance {
		let instance = match self.encryption() {
			Encryption::Encrypted => Instance::pass(&self.id),
			Encryption::Unsupported => {
				Instance::warning(&self.id, "storage cannot be encrypted on this device")
			}
			Encryption::NotEncrypted => Instance::warning(
				&self.id,
				format!("storage is not encrypted ({})", self.status),
			),
		}
		.with_detail("status", self.status.clone());

		if self.facility_names.is_empty() {
			instance
		} else {
			instance.with_label(self.facility_names.join(", "))
		}
	}
}

fn report(devices: &[Device]) -> Check {
	let count = |kind: Encryption| devices.iter().filter(|t| t.encryption() == kind).count();
	let unsupported = count(Encryption::Unsupported);
	let not_encrypted = count(Encryption::NotEncrypted);

	let summary = if devices.is_empty() {
		format!("no device reported its storage encryption in {WINDOW_DAYS}d")
	} else if unsupported + not_encrypted == 0 {
		format!("all {} device(s) encrypted", devices.len())
	} else {
		format!(
			"{unsupported} device(s) cannot encrypt, {not_encrypted} not encrypted, of {}",
			devices.len()
		)
	};

	Check::instanced(
		NAME,
		summary,
		devices.iter().map(Device::instance).collect(),
	)
	.with_detail("window_days", WINDOW_DAYS)
	.with_detail("unsupported", unsupported)
	.with_detail("not_encrypted", not_encrypted)
	.with_stat(
		Stat::gauge("unsupported", unsupported as f64)
			.help("Devices whose storage cannot be encrypted"),
	)
	.with_stat(
		Stat::gauge("not_encrypted", not_encrypted as f64)
			.help("Devices whose storage is not encrypted, other than those that cannot encrypt"),
	)
}

pub async fn run(ctx: TamanuCx) -> Check {
	if !records_status(&ctx.version) {
		return Check::skip(
			NAME,
			format!("Tamanu {} does not record storage encryption", ctx.version),
			"version predates it",
		);
	}

	let Some(client) = ctx.db().await else {
		return Check::skip(NAME, "no DB connection", "db unavailable");
	};

	let window_days = WINDOW_DAYS as f64;
	let rows = match client.query(SQL, &[&window_days]).await {
		Ok(rows) => rows,
		Err(err) => {
			if let Some(db) = err.as_db_error()
				&& db.code() == &tokio_postgres::error::SqlState::UNDEFINED_TABLE
			{
				return Check::skip(NAME, "sync_sessions table not present", "table absent");
			}
			return query_error_check(NAME, &err);
		}
	};

	let devices = match rows
		.iter()
		.map(Device::from_row)
		.collect::<Result<Vec<_>, _>>()
	{
		Ok(devices) => devices,
		Err(err) => return row_error_check(NAME, &err),
	};

	report(&devices)
}

#[cfg(test)]
mod tests {
	use super::{Device, records_status, report};
	use crate::check::CheckStatus;
	use crate::checks::test_support::{central_ctx, facility_ctx};

	fn device(id: &str, status: &str) -> Device {
		Device {
			id: id.into(),
			status: status.into(),
			facility_names: vec!["Apia".into()],
		}
	}

	#[test]
	fn encrypted_devices_pass_and_the_rest_warn() {
		let check = report(&[
			device("a", "ACTIVE"),
			device("b", "ACTIVE_PER_USER"),
			device("c", "UNSUPPORTED"),
			device("d", "INACTIVE"),
			device("e", "ACTIVE_DEFAULT_KEY"),
			device("f", "UNKNOWN"),
		]);
		let instances = check.instances.as_ref().expect("instanced");
		let status = |key: &str| &instances.iter().find(|i| i.key == key).unwrap().status;

		assert!(matches!(status("a"), CheckStatus::Pass));
		assert!(matches!(status("b"), CheckStatus::Pass));
		assert!(
			matches!(status("c"), CheckStatus::Warning(r) if r.contains("cannot be encrypted"))
		);
		assert!(matches!(status("d"), CheckStatus::Warning(r) if r.contains("INACTIVE")));
		assert!(matches!(status("e"), CheckStatus::Warning(_)));
		assert!(matches!(status("f"), CheckStatus::Warning(_)));
		assert!(matches!(check.status, CheckStatus::Warning(_)));
	}

	#[test]
	fn counts_devices_that_cannot_encrypt_apart_from_those_that_do_not() {
		let check = report(&[
			device("a", "ACTIVE"),
			device("b", "UNSUPPORTED"),
			device("c", "INACTIVE"),
			device("d", "INACTIVE"),
		]);
		assert_eq!(
			check.summary,
			"1 device(s) cannot encrypt, 2 not encrypted, of 4"
		);
		assert_eq!(check.details["unsupported"], 1);
		assert_eq!(check.details["not_encrypted"], 2);
	}

	#[test]
	fn runs_only_on_versions_that_record_the_status() {
		let v = |s: &str| node_semver::Version::parse(s).unwrap();
		assert!(!records_status(&v("0.0.0")));
		assert!(!records_status(&v("2.54.16")));
		assert!(!records_status(&v("2.70.9")));
		assert!(records_status(&v("2.71.0")));
		assert!(records_status(&v("3.0.0")));
	}

	#[test]
	fn all_encrypted_passes() {
		let check = report(&[device("a", "ACTIVE")]);
		assert!(matches!(check.status, CheckStatus::Pass));
		assert_eq!(check.summary, "all 1 device(s) encrypted");
	}

	#[test]
	fn no_report_passes_with_no_instances() {
		let check = report(&[]);
		assert!(matches!(check.status, CheckStatus::Pass));
		assert_eq!(check.instances.as_ref().map(Vec::len), Some(0));
	}

	#[test]
	fn an_instance_carries_its_label_and_status() {
		let check = report(&[device("a", "INACTIVE")]);
		let a = &check.instances.as_ref().unwrap()[0];
		assert_eq!(a.label.as_deref(), Some("Apia"));
		assert_eq!(a.detail["status"], "INACTIVE");
	}

	#[tokio::test]
	async fn the_query_prepares_against_the_schema() {
		let Some(ctx) = central_ctx().await else {
			return;
		};
		let client = ctx.db().await.expect("central connection");
		client.prepare(super::SQL).await.expect("prepare");
	}

	// Temp tables shadow the real ones for this connection only.
	#[tokio::test]
	async fn reads_each_devices_latest_report_inside_the_window() {
		let Some(ctx) = central_ctx().await else {
			return;
		};
		let client = ctx.db().await.expect("central connection");
		client
			.batch_execute(
				"CREATE TEMP TABLE facilities (id text, name text); \
				INSERT INTO facilities VALUES ('f1', 'Apia'); \
				CREATE TEMP TABLE sync_sessions (start_time timestamptz, \
					debug_info json, parameters jsonb); \
				INSERT INTO sync_sessions VALUES \
				(now() - '2 days'::interval, '{\"storageEncryption\":\"INACTIVE\"}', \
					'{\"deviceId\":\"A\",\"isMobile\":\"true\",\"facilityIds\":[\"f1\"]}'), \
				(now() - '1 day'::interval, '{\"storageEncryption\":\"ACTIVE\"}', \
					'{\"deviceId\":\"A\",\"isMobile\":\"true\",\"facilityIds\":[\"f1\"]}'), \
				(now() - '1 hour'::interval, '{}', \
					'{\"deviceId\":\"A\",\"isMobile\":\"true\",\"facilityIds\":[\"f1\"]}'), \
				(now() - '10 days'::interval, '{\"storageEncryption\":\"UNSUPPORTED\"}', \
					'{\"deviceId\":\"B\",\"isMobile\":\"true\"}'), \
				(now() - '3 hours'::interval, '{\"storageEncryption\":\"UNSUPPORTED\"}', \
					'{\"deviceId\":\"C\",\"isMobile\":\"true\",\"facilityIds\":[\"gone\"]}'), \
				(now() - '3 hours'::interval, '{\"storageEncryption\":\"INACTIVE\"}', \
					'{\"deviceId\":\"S\",\"facilityIds\":[\"f1\"]}')",
			)
			.await
			.expect("seed");

		let window_days = super::WINDOW_DAYS as f64;
		let rows = client
			.query(super::SQL, &[&window_days])
			.await
			.expect("query");
		let devices: Vec<Device> = rows.iter().map(|r| Device::from_row(r).unwrap()).collect();

		assert_eq!(
			devices.len(),
			2,
			"B reported outside the window, S is not a mobile device"
		);
		assert_eq!(devices[0].id, "A");
		assert_eq!(
			devices[0].status, "ACTIVE",
			"the latest report, skipping one without it"
		);
		assert_eq!(devices[0].facility_names, vec!["Apia"]);
		assert_eq!(devices[1].id, "C");
		assert_eq!(devices[1].facility_names, vec!["gone"]);
	}

	#[tokio::test]
	async fn runs_against_central() {
		let Some(mut ctx) = central_ctx().await else {
			return;
		};
		ctx.version = node_semver::Version::parse("2.71.0").unwrap();
		let check = super::run(ctx).await;
		assert_eq!(check.name, "mobile_storage_encryption");
		assert!(matches!(
			check.status,
			CheckStatus::Pass | CheckStatus::Warning(_)
		));
	}

	#[tokio::test]
	async fn skips_without_a_database() {
		let check = super::run(facility_ctx()).await;
		assert!(check.status.is_skip());
	}
}
