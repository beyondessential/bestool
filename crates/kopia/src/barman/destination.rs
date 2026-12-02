//! Where an archive lives: the bucket, key prefix and server.

// spec: WAL

use std::{fmt, str::FromStr};

use snafu::{Snafu, ensure};

/// A bucket and key prefix, matching barman-cloud's `s3://<bucket>/<prefix>`,
/// with the address to reach the store at.
///
/// As for [`S3ProxyConfig`](crate::proxy::S3ProxyConfig), the address
/// connected to is separate from the host and region that requests are signed
/// for, so the store can be reached over a private route while signing for
/// its canonical name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
	pub bucket: String,
	/// Key prefix the servers sit beneath; empty puts them at the bucket root.
	pub prefix: String,
	/// AWS region for the credential scope.
	pub region: String,
	/// Base URL connected to, including scheme, e.g.
	/// `https://s3.ap-southeast-2.amazonaws.com`.
	pub endpoint: String,
	/// Host (and port, if any) used in the `Host` header and the signature,
	/// e.g. `s3.ap-southeast-2.amazonaws.com`.
	pub host: String,
}

impl Destination {
	/// The key root of a server's archive in this destination.
	pub fn server_root(&self, server: &ServerName) -> ServerRoot {
		ServerRoot::new(&self.prefix, server)
	}

	/// The key prefix server names sit directly beneath: the prefix with one
	/// trailing `/`, or empty for the bucket root.
	pub fn servers_prefix(&self) -> String {
		prefix_dir(&self.prefix)
	}
}

fn prefix_dir(prefix: &str) -> String {
	let prefix = prefix.strip_suffix('/').unwrap_or(prefix);
	if prefix.is_empty() {
		String::new()
	} else {
		format!("{prefix}/")
	}
}

/// The name of a server within a destination: one non-empty path segment.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ServerName(String);

#[derive(Debug, Clone, PartialEq, Eq, Snafu)]
#[non_exhaustive]
pub enum InvalidServerName {
	#[snafu(display("server name is empty"))]
	Empty,
	#[snafu(display("server name {name:?} contains '/'"))]
	ContainsSlash { name: String },
}

impl ServerName {
	pub fn new(name: impl Into<String>) -> Result<Self, InvalidServerName> {
		let name = name.into();
		ensure!(!name.is_empty(), EmptySnafu);
		ensure!(!name.contains('/'), ContainsSlashSnafu { name });
		Ok(Self(name))
	}

	pub fn as_str(&self) -> &str {
		&self.0
	}
}

impl FromStr for ServerName {
	type Err = InvalidServerName;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		Self::new(s)
	}
}

impl AsRef<str> for ServerName {
	fn as_ref(&self) -> &str {
		&self.0
	}
}

impl fmt::Display for ServerName {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0)
	}
}

/// The key root everything in a server's archive sits under: `<prefix>/<server>/`,
/// or `<server>/` for an empty prefix. Always ends in `/`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServerRoot(String);

impl ServerRoot {
	/// Join a prefix to a server name with a single `/`, ignoring a trailing
	/// `/` on the prefix.
	pub fn new(prefix: &str, server: &ServerName) -> Self {
		Self(format!("{}{server}/", prefix_dir(prefix)))
	}

	pub fn as_str(&self) -> &str {
		&self.0
	}
}

impl fmt::Display for ServerRoot {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn server(name: &str) -> ServerName {
		ServerName::new(name).unwrap()
	}

	#[test]
	fn server_root_joins_prefix() {
		let pg = server("pg-main");
		assert_eq!(
			ServerRoot::new("backups/wal", &pg).as_str(),
			"backups/wal/pg-main/"
		);
		assert_eq!(
			ServerRoot::new("backups/wal/", &pg).as_str(),
			"backups/wal/pg-main/"
		);
		assert_eq!(ServerRoot::new("", &pg).as_str(), "pg-main/");
		assert_eq!(ServerRoot::new("/", &pg).as_str(), "pg-main/");
	}

	#[test]
	fn destination_server_root() {
		let dest = Destination {
			bucket: "bucket".into(),
			prefix: "wal/".into(),
			region: "ap-southeast-2".into(),
			endpoint: "https://s3.ap-southeast-2.amazonaws.com".into(),
			host: "s3.ap-southeast-2.amazonaws.com".into(),
		};
		assert_eq!(dest.server_root(&server("db")).as_str(), "wal/db/");
		assert_eq!(dest.servers_prefix(), "wal/");
		for prefix in ["", "/"] {
			let dest = Destination {
				prefix: prefix.into(),
				..dest.clone()
			};
			assert_eq!(dest.servers_prefix(), "");
		}
	}

	#[test]
	fn server_name_validation() {
		assert_eq!(ServerName::new(""), Err(InvalidServerName::Empty));
		assert_eq!(
			ServerName::new("a/b"),
			Err(InvalidServerName::ContainsSlash { name: "a/b".into() })
		);
		assert_eq!(
			"db/".parse::<ServerName>(),
			Err(InvalidServerName::ContainsSlash { name: "db/".into() })
		);
		assert_eq!(server("pg.main-1").as_str(), "pg.main-1");
	}
}
