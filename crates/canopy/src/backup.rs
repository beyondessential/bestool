//! Backup-specific types that aren't part of canopy's wire contract.
//!
//! The request and response bodies for the backup endpoints are generated from
//! canopy's OpenAPI document — see the [`schema`](crate::schema) module. This
//! module holds the two shapes that don't map onto a schema type: the container
//! credentials kopia's minio-go provider polls for, and the local result of a
//! [`GET /backup-target`](crate::CanopyClient::backup_target) that folds the
//! dormant device state into an enum.

use http::StatusCode;
use jiff::Timestamp;
use serde::Serialize;

use crate::{
	Redacted,
	schema::{BackupTarget, CredentialProcessOutput},
};

/// Creds in the ECS container-credentials shape kopia's minio-go provider polls
/// for: note **`Token`** (not `SessionToken`), and `Expiration` as RFC3339 `Z`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ContainerCreds {
	pub access_key_id: String,
	pub secret_access_key: Redacted<String>,
	pub token: Redacted<String>,
	pub expiration: Timestamp,
}

impl From<&CredentialProcessOutput> for ContainerCreds {
	fn from(c: &CredentialProcessOutput) -> Self {
		Self {
			access_key_id: c.access_key_id.clone(),
			secret_access_key: c.secret_access_key.clone(),
			token: c.session_token.clone(),
			expiration: c.expiration,
		}
	}
}

/// Result of [`GET /backup-target`](crate::CanopyClient::backup_target): a live
/// target, or the benign dormant state (the device is not yet authorised for
/// backups — `412`/`409`).
#[derive(Debug, Clone)]
pub enum TargetOutcome {
	Ready(BackupTarget),
	Dormant,
}

impl TargetOutcome {
	/// Interpret a [`backup_target`](crate::CanopyClient::backup_target) result:
	/// a `412`/`409` (the device isn't yet authorised for backups) becomes
	/// [`Dormant`](Self::Dormant), a target becomes [`Ready`](Self::Ready), and
	/// any other error propagates.
	pub fn from_result(
		result: bes_canopy_api::Result<BackupTarget>,
	) -> bes_canopy_api::Result<Self> {
		match result {
			Ok(target) => Ok(Self::Ready(target)),
			Err(err)
				if matches!(
					err.status(),
					Some(StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT)
				) =>
			{
				Ok(Self::Dormant)
			}
			Err(err) => Err(err),
		}
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	#[test]
	fn container_creds_translate_session_token_to_token() {
		let creds: CredentialProcessOutput = serde_json::from_value(json!({
			"Version": 1,
			"AccessKeyId": "AKIA",
			"SecretAccessKey": "secret",
			"SessionToken": "session-token",
			"Expiration": "2026-05-21T13:00:00Z",
		}))
		.unwrap();
		let container = ContainerCreds::from(&creds);
		let out = serde_json::to_value(&container).unwrap();
		assert_eq!(
			out,
			json!({
				"AccessKeyId": "AKIA",
				"SecretAccessKey": "secret",
				"Token": "session-token",
				"Expiration": "2026-05-21T13:00:00Z",
			})
		);
		// No SessionToken key leaks through.
		assert!(out.get("SessionToken").is_none());
	}

	fn http_error(status: StatusCode) -> bes_canopy_api::Error {
		bes_canopy_api::Error::Http(crate::CanopyHttpError {
			status,
			path: "/backup-target".into(),
			body: Default::default(),
		})
	}

	#[test]
	fn an_unauthorised_device_is_dormant_and_other_errors_propagate() {
		for status in [StatusCode::PRECONDITION_FAILED, StatusCode::CONFLICT] {
			let outcome = TargetOutcome::from_result(Err(http_error(status))).unwrap();
			assert!(matches!(outcome, TargetOutcome::Dormant), "{status}");
		}

		let err = TargetOutcome::from_result(Err(http_error(StatusCode::INTERNAL_SERVER_ERROR)))
			.unwrap_err();
		assert_eq!(err.status(), Some(StatusCode::INTERNAL_SERVER_ERROR));
	}

	#[test]
	fn redacted_debug_does_not_leak() {
		let creds = ContainerCreds {
			access_key_id: "AKIA".to_owned(),
			secret_access_key: Redacted("aws-sk-value-123".to_owned()),
			token: Redacted("aws-token-value-456".to_owned()),
			expiration: "2026-05-21T13:00:00Z".parse().unwrap(),
		};
		let debug = format!("{creds:?}");
		assert!(!debug.contains("aws-sk-value-123"));
		assert!(!debug.contains("aws-token-value-456"));
		assert!(debug.contains("<redacted>"));
	}
}
