//! The barman clients that write each named cluster's archive.

// spec: WARC

use std::{collections::HashMap, sync::Arc};

use bestool_canopy::{
	CanopyClient,
	schema::{WalArchiveTarget, WalArchiveTargetRequest},
};
use bestool_kopia::{
	barman::{Client, Destination, Recipients, ServerName},
	canopy::{CanopyCredentialProvider, upstream_host_for},
};
use tokio::sync::Mutex;

/// A client for one cluster's archive, and what it was built for.
struct Held {
	backup_type: String,
	target: WalArchiveTarget,
	provider: Arc<CanopyCredentialProvider>,
	/// The provider's refresh count when the target was last confirmed.
	refreshes_seen: u64,
	client: Arc<Client>,
}

/// The clients for each cluster's archive, kept in memory only: the destination
/// and its credentials come from Canopy and are never written to disk.
#[derive(Default)]
pub struct Archivers {
	held: Mutex<HashMap<String, Held>>,
	/// The recipients each cluster's WAL is encrypted to. They are public, and
	/// a cluster without any has its WAL dropped rather than uploaded in the
	/// clear.
	recipients: Mutex<HashMap<String, Recipients>>,
}

/// What it takes to write one cluster's archive.
pub struct Archive {
	pub client: Arc<Client>,
	pub server: ServerName,
	/// Who the cluster's segments are encrypted to, if anyone yet.
	pub recipients: Option<Recipients>,
}

impl Archivers {
	/// Set the recipients the cluster's WAL is encrypted to.
	pub async fn set_recipients(&self, system_identifier: &str, recipients: Recipients) {
		self.recipients
			.lock()
			.await
			.insert(system_identifier.to_owned(), recipients);
	}

	/// The client for the archive of `system_identifier`, whose base backups are
	/// of `backup_type`.
	///
	/// The destination is fetched again whenever the credentials have been
	/// refreshed since it last was, and the client is rebuilt when it has
	/// changed, so a change Canopy makes to it reaches the device within one
	/// credential lifetime.
	pub async fn archive(
		&self,
		canopy: &Arc<CanopyClient>,
		system_identifier: &str,
		backup_type: &str,
	) -> Result<Archive, String> {
		let server = ServerName::new(system_identifier).map_err(|err| err.to_string())?;
		let recipients = self.recipients.lock().await.get(system_identifier).cloned();
		let mut held = self.held.lock().await;

		if let Some(current) = held.get(system_identifier)
			&& current.backup_type == backup_type
			&& current.provider.refreshes() == current.refreshes_seen
		{
			return Ok(Archive {
				client: current.client.clone(),
				server,
				recipients,
			});
		}

		let target = canopy
			.wal_archive_target(WalArchiveTargetRequest::builder().build())
			.await
			.map_err(|err| bes_errors::one_line(&err).to_string())?;

		if let Some(current) = held.get_mut(system_identifier)
			&& current.backup_type == backup_type
			&& same_destination(&current.target, &target)
		{
			current.refreshes_seen = current.provider.refreshes();
			return Ok(Archive {
				client: current.client.clone(),
				server,
				recipients,
			});
		}

		let provider = Arc::new(CanopyCredentialProvider::for_wal_archive(
			canopy.clone(),
			backup_type.to_owned(),
		));
		let host = upstream_host_for(&target.region).await;
		let client = Arc::new(
			Client::new(
				Destination {
					bucket: target.bucket.clone(),
					prefix: target.prefix.clone(),
					region: target.region.clone(),
					endpoint: format!("https://{host}"),
					host,
				},
				provider.clone(),
			)
			.map_err(|err| bes_errors::one_line(&err).to_string())?,
		);
		held.insert(
			system_identifier.to_owned(),
			Held {
				backup_type: backup_type.to_owned(),
				target,
				refreshes_seen: provider.refreshes(),
				provider,
				client: client.clone(),
			},
		);
		Ok(Archive {
			client,
			server,
			recipients,
		})
	}

	/// Forget every client but the named clusters', dropping credentials held
	/// for a cluster that is no longer archived.
	pub async fn retain(&self, system_identifiers: &[String]) {
		self.held
			.lock()
			.await
			.retain(|id, _| system_identifiers.contains(id));
		self.recipients
			.lock()
			.await
			.retain(|id, _| system_identifiers.contains(id));
	}
}

fn same_destination(a: &WalArchiveTarget, b: &WalArchiveTarget) -> bool {
	a.bucket == b.bucket && a.prefix == b.prefix && a.region == b.region
}

#[cfg(test)]
mod tests {
	use super::*;

	fn target(bucket: &str, prefix: &str, region: &str) -> WalArchiveTarget {
		WalArchiveTarget::builder()
			.bucket(bucket.to_owned())
			.prefix(prefix.to_owned())
			.region(region.to_owned())
			.storage("s3".to_owned())
			.build()
	}

	#[test]
	fn a_destination_is_the_same_while_its_bucket_prefix_and_region_are() {
		let base = target("b", "m1/", "ap-southeast-2");
		assert!(same_destination(
			&base,
			&target("b", "m1/", "ap-southeast-2")
		));
		assert!(!same_destination(
			&base,
			&target("c", "m1/", "ap-southeast-2")
		));
		assert!(!same_destination(
			&base,
			&target("b", "m2/", "ap-southeast-2")
		));
		assert!(!same_destination(&base, &target("b", "m1/", "us-east-1")));
	}
}
