//! Listing a server's archive, and the servers in a destination.

// spec: WAL

use super::{
	client::{Client, Error},
	destination::ServerName,
	layout::{ArchivedObject, classify},
};

/// Every object in `server`'s archive, classified, with its size and upload
/// time.
pub async fn list(client: &Client, server: &ServerName) -> Result<Vec<ArchivedObject>, Error> {
	let root = client.destination().server_root(server);
	let listing = client.list(root.as_str(), false).await?;
	Ok(listing
		.objects
		.into_iter()
		.map(|object| ArchivedObject {
			classified: classify(&root, &object.key),
			key: object.key,
			size: object.size,
			uploaded: object.last_modified,
		})
		.collect())
}

/// The names of the servers beneath the client's destination.
pub async fn servers(client: &Client) -> Result<Vec<ServerName>, Error> {
	let prefix = client.destination().servers_prefix();
	let listing = client.list(&prefix, true).await?;
	Ok(server_names(&prefix, listing.common_prefixes))
}

/// Server names from the common prefixes of a delimited listing of `prefix`,
/// skipping any that are not valid names.
fn server_names(prefix: &str, common_prefixes: Vec<String>) -> Vec<ServerName> {
	common_prefixes
		.into_iter()
		.filter_map(|common| {
			let name = common.strip_prefix(prefix)?.strip_suffix('/')?;
			ServerName::new(name).ok()
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn names(prefix: &str, common: &[&str]) -> Vec<String> {
		server_names(prefix, common.iter().map(|c| c.to_string()).collect())
			.into_iter()
			.map(|name| name.as_str().to_string())
			.collect()
	}

	#[test]
	fn names_from_common_prefixes() {
		assert_eq!(
			names("wal/", &["wal/db-a/", "wal/db & b/", "wal//", "other/db/"]),
			vec!["db-a", "db & b"]
		);
		assert_eq!(names("", &["db/", "/"]), vec!["db"]);
	}
}
