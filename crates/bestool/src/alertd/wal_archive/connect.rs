//! Reaching each cluster the daemon prepares.

// spec: WARC

use std::{collections::HashMap, path::PathBuf};

use bestool_alertd::ClusterConnection;
use bestool_postgres::pool::{PeerTarget, PgPool, Prompt, create_peer_pool, create_pool_sized};

use super::{cluster::Cluster, conf::Settings};

/// The directory Debian's postgres puts its sockets in.
#[cfg(unix)]
const DEFAULT_SOCKET_DIR: &str = "/var/run/postgresql";

/// How the daemon reaches a cluster: through the definition's connection URL
/// when it sets one, and otherwise, on Linux, as the postgres user over the
/// cluster's socket. On Windows there is no other way in.
pub fn connection(cluster: &Cluster, port: u16, files: &Settings) -> Option<ClusterConnection> {
	if let Some(url) = &cluster.config.connection_url {
		return Some(ClusterConnection::Url(url.clone()));
	}
	peer(cluster, port, files).map(ClusterConnection::Peer)
}

#[cfg(unix)]
fn peer(cluster: &Cluster, port: u16, files: &Settings) -> Option<PeerTarget> {
	let socket_dir = cluster
		.config
		.socket
		.clone()
		.or_else(|| {
			files
				.value("unix_socket_directories")?
				.split(',')
				.map(str::trim)
				.find(|dir| dir.starts_with('/'))
				.map(PathBuf::from)
		})
		.unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET_DIR));
	Some(PeerTarget {
		user: "postgres".into(),
		socket_dir,
		port,
	})
}

#[cfg(not(unix))]
fn peer(_cluster: &Cluster, _port: u16, _files: &Settings) -> Option<PeerTarget> {
	None
}

/// The pools over each cluster's connection, kept between reconciles so a
/// cluster's connections are reused rather than made afresh each time.
#[derive(Default)]
pub struct Pools {
	held: HashMap<PathBuf, (String, PgPool)>,
}

impl Pools {
	/// A pool over `connection` for the cluster whose data directory is `key`,
	/// or `None` while the cluster can't be reached.
	pub async fn pool(&mut self, key: &PathBuf, connection: &ClusterConnection) -> Option<PgPool> {
		let fingerprint = fingerprint(connection);
		if let Some((held, pool)) = self.held.get(key)
			&& *held == fingerprint
		{
			return Some(pool.clone());
		}
		self.held.remove(key);

		let size = bestool_alertd::checks::POOL_SIZE;
		let built = match connection {
			ClusterConnection::Url(url) => {
				create_pool_sized(url, "bestool-alertd", size, Prompt::Never).await
			}
			ClusterConnection::Peer(peer) => {
				// A socket that isn't there is a cluster that isn't running, which is
				// not worth a thread to find out.
				if !peer.socket_path().exists() {
					return None;
				}
				create_peer_pool(peer.clone(), "bestool-alertd", size).await
			}
		};
		match built {
			Ok(pool) => {
				self.held.insert(key.clone(), (fingerprint, pool.clone()));
				Some(pool)
			}
			Err(err) => {
				tracing::debug!(
					data_dir = %key.display(),
					"could not connect to the cluster: {}",
					bes_errors::one_line(&err)
				);
				None
			}
		}
	}

	/// Drop the pools of every cluster but those in `keep`.
	pub fn retain(&mut self, keep: &[PathBuf]) {
		self.held.retain(|key, _| keep.contains(key));
	}
}

fn fingerprint(connection: &ClusterConnection) -> String {
	match connection {
		ClusterConnection::Url(url) => format!("url:{url}"),
		ClusterConnection::Peer(peer) => format!(
			"peer:{}:{}:{}",
			peer.user,
			peer.socket_dir.display(),
			peer.port
		),
	}
}

#[cfg(all(test, unix))]
mod tests {
	use super::*;
	use crate::{
		actions::canopy::backup::{method::PostgresqlConfig, postgresql::resolve::ResolvedCluster},
		alertd::wal_archive::conf,
	};

	fn cluster(url: Option<&str>, socket: Option<&str>) -> Cluster {
		Cluster {
			types: vec!["pg".into()],
			config: PostgresqlConfig {
				cluster: "main".into(),
				data_dir: None,
				version: None,
				connection_url: url.map(str::to_owned),
				port: None,
				socket: socket.map(PathBuf::from),
				strategy: None,
				staging_dir: None,
				service_name: None,
				archive_timeout: None,
			},
			resolved: ResolvedCluster {
				data_dir: "/d".into(),
				version: "16".into(),
				cluster: "main".into(),
			},
			data_dir: "/d".into(),
		}
	}

	#[test]
	fn a_definitions_url_is_used_when_it_has_one() {
		let connected = connection(
			&cluster(Some("postgresql://u@h/db"), None),
			5432,
			&Settings::default(),
		);
		assert!(
			matches!(connected, Some(ClusterConnection::Url(url)) if url == "postgresql://u@h/db")
		);
	}

	#[test]
	fn otherwise_postgres_is_reached_as_its_own_user_over_the_socket() {
		let Some(ClusterConnection::Peer(peer)) =
			connection(&cluster(None, None), 5433, &Settings::default())
		else {
			panic!("expected a peer connection");
		};
		assert_eq!(peer.user, "postgres");
		assert_eq!(peer.port, 5433);
		assert_eq!(peer.socket_dir, PathBuf::from("/var/run/postgresql"));

		let Some(ClusterConnection::Peer(peer)) =
			connection(&cluster(None, Some("/run/pg")), 5433, &Settings::default())
		else {
			panic!("expected a peer connection");
		};
		assert_eq!(peer.socket_dir, PathBuf::from("/run/pg"));
	}

	#[test]
	fn the_clusters_own_socket_directory_is_used_when_the_definition_names_none() {
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(
			dir.path().join("postgresql.conf"),
			"unix_socket_directories = '/run/custom, /tmp'\n",
		)
		.unwrap();
		let settings = conf::read(
			&dir.path().join("postgresql.conf"),
			&dir.path().join("postgresql.auto.conf"),
		);
		let Some(ClusterConnection::Peer(peer)) = connection(&cluster(None, None), 5432, &settings)
		else {
			panic!("expected a peer connection");
		};
		assert_eq!(peer.socket_dir, PathBuf::from("/run/custom"));
	}
}
