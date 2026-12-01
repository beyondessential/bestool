//! Mobile devices whose storage is not encrypted.
//!
//! A device reports Android's storage encryption status when it signs in, and
//! central keeps the latest against the device. The check reads the devices
//! seen in the last week and warns where its storage is not encrypted, telling a
//! device that cannot encrypt apart from one that could but does not. Only
//! `ACTIVE` and `ACTIVE_PER_USER` count as encrypted, the rule the app itself
//! applies: `ACTIVE_DEFAULT_KEY` is encrypted with a key anyone holds.
//!
//! A device is one instance keyed by its device id. A device that has never
//! reported a status, such as one on an app too old to send it, is not reported.
//!
//! spec: CHK-MSE

use super::{TamanuCx, query_error_check, row_error_check};
use crate::Stat;
use crate::check::{Check, Instance};

const NAME: &str = "mobile_storage_encryption";

const WINDOW_DAYS: i64 = 7;

const SQL: &str = "SELECT id, storage_encryption, name FROM devices \
	WHERE storage_encryption IS NOT NULL AND deleted_at IS NULL \
		AND last_seen_at > now() - ($1::float8 * interval '1 day') \
	ORDER BY id";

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
	name: Option<String>,
}

impl Device {
	fn from_row(row: &tokio_postgres::Row) -> Result<Self, tokio_postgres::Error> {
		Ok(Self {
			id: row.try_get("id")?,
			status: row.try_get("storage_encryption")?,
			name: row.try_get("name")?,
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

		match &self.name {
			Some(name) => instance.with_label(name.clone()),
			None => instance,
		}
	}
}

fn report(devices: &[Device]) -> Check {
	let count = |kind: Encryption| devices.iter().filter(|t| t.encryption() == kind).count();
	let unsupported = count(Encryption::Unsupported);
	let not_encrypted = count(Encryption::NotEncrypted);

	let summary = if devices.is_empty() {
		format!("no device seen in {WINDOW_DAYS}d reported its storage encryption")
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
	let Some(client) = ctx.db().await else {
		return Check::skip(NAME, "no DB connection", "db unavailable");
	};

	let window_days = WINDOW_DAYS as f64;
	let rows = match client.query(SQL, &[&window_days]).await {
		Ok(rows) => rows,
		Err(err) => {
			if let Some(db) = err.as_db_error()
				&& (db.code() == &tokio_postgres::error::SqlState::UNDEFINED_TABLE
					|| db.code() == &tokio_postgres::error::SqlState::UNDEFINED_COLUMN)
			{
				return Check::skip(
					NAME,
					"this Tamanu version does not record storage encryption",
					"column absent",
				);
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
	use super::{Device, report};
	use crate::check::CheckStatus;
	use crate::checks::test_support::{central_ctx, facility_ctx};

	fn device(id: &str, status: &str) -> Device {
		Device {
			id: id.into(),
			status: status.into(),
			name: Some("Ward tablet".into()),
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
		assert_eq!(a.label.as_deref(), Some("Ward tablet"));
		assert_eq!(a.detail["status"], "INACTIVE");
	}

	/// Whether the local central is on a Tamanu version that has the column.
	async fn records_status(client: &tokio_postgres::Client) -> bool {
		client
			.query_opt(
				"SELECT 1 FROM information_schema.columns \
				WHERE table_name = 'devices' AND column_name = 'storage_encryption'",
				&[],
			)
			.await
			.expect("information_schema")
			.is_some()
	}

	#[tokio::test]
	async fn the_query_prepares_against_the_schema() {
		let Some(ctx) = central_ctx().await else {
			return;
		};
		let client = ctx.db().await.expect("central connection");
		if !records_status(&client).await {
			return;
		}
		client.prepare(super::SQL).await.expect("prepare");
	}

	// A temp table shadows the real one for this connection only.
	#[tokio::test]
	async fn reads_devices_seen_inside_the_window_that_reported() {
		let Some(ctx) = central_ctx().await else {
			return;
		};
		let client = ctx.db().await.expect("central connection");
		client
			.batch_execute(
				"CREATE TEMP TABLE devices (id text, storage_encryption text, name text, \
					last_seen_at timestamptz, deleted_at timestamptz); \
				INSERT INTO devices VALUES \
				('A', 'ACTIVE', 'Ward tablet', now() - '1 day'::interval, NULL), \
				('B', 'UNSUPPORTED', NULL, now() - '10 days'::interval, NULL), \
				('C', 'INACTIVE', NULL, now() - '3 hours'::interval, NULL), \
				('D', 'INACTIVE', NULL, now() - '3 hours'::interval, now()), \
				('E', NULL, NULL, now() - '3 hours'::interval, NULL)",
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
			devices.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
			["A", "C"],
			"B was last seen outside the window, D is deleted, E never reported"
		);
		assert_eq!(devices[0].status, "ACTIVE");
		assert_eq!(devices[0].name.as_deref(), Some("Ward tablet"));
		assert_eq!(devices[1].name, None);
	}

	#[tokio::test]
	async fn runs_against_central() {
		let Some(ctx) = central_ctx().await else {
			return;
		};
		if !records_status(&ctx.db().await.expect("central connection")).await {
			return;
		}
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
