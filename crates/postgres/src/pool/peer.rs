//! Connecting to a local cluster as an OS user, over its Unix socket.
//!
//! A cluster that authenticates by peer takes the connecting process's user as
//! the role. Linux records the user of a Unix socket's peer from the thread
//! that connects it, and records it per thread, so a thread can connect as
//! another user while the rest of the process keeps its own. That is what this
//! does, on a thread of its own that ends once it has connected, so no pooled
//! worker ever carries another user's identity.

use std::path::PathBuf;

#[cfg(target_os = "linux")]
use std::{io, os::unix::net::UnixStream as StdUnixStream, thread};

#[cfg(target_os = "linux")]
use tokio::net::UnixStream;

/// A local cluster to reach as an OS user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerTarget {
	/// The OS user to connect as, by name or numeric id.
	pub user: String,
	/// The directory holding the cluster's socket.
	pub socket_dir: PathBuf,
	/// The port the cluster answers on, which names its socket.
	pub port: u16,
}

impl PeerTarget {
	/// The path of the cluster's socket.
	pub fn socket_path(&self) -> PathBuf {
		self.socket_dir.join(format!(".s.PGSQL.{}", self.port))
	}
}

/// Connect to the cluster's socket as the target's user.
#[cfg(target_os = "linux")]
pub(super) async fn connect_socket(target: &PeerTarget) -> io::Result<UnixStream> {
	let (tx, rx) = tokio::sync::oneshot::channel();
	let target = target.clone();
	thread::Builder::new()
		.name("pg-peer-connect".into())
		.spawn(move || {
			let _ = tx.send(connect_as(&target));
		})?;
	let stream = rx
		.await
		.map_err(|_| io::Error::other("the connecting thread ended without a result"))??;
	stream.set_nonblocking(true)?;
	UnixStream::from_std(stream)
}

/// On the calling thread alone, become the target's user, then connect.
#[cfg(target_os = "linux")]
fn connect_as(target: &PeerTarget) -> io::Result<StdUnixStream> {
	let uid = resolve_uid(&target.user)?;
	if rustix::process::geteuid() != uid {
		rustix::thread::set_thread_res_uid(None, Some(uid), None)?;
	}
	StdUnixStream::connect(target.socket_path())
}

#[cfg(not(target_os = "linux"))]
pub(super) async fn connect_socket(_target: &PeerTarget) -> std::io::Result<tokio::net::TcpStream> {
	Err(std::io::Error::new(
		std::io::ErrorKind::Unsupported,
		"peer authentication is only available on Linux",
	))
}

/// A user's numeric id, from the id itself or from `/etc/passwd`.
#[cfg(target_os = "linux")]
fn resolve_uid(user: &str) -> io::Result<rustix::process::Uid> {
	let user = user.trim();
	let raw = match user.parse::<u32>() {
		Ok(uid) => uid,
		Err(_) => std::fs::read_to_string("/etc/passwd")?
			.lines()
			.find_map(|line| {
				let mut fields = line.split(':');
				let name = fields.next()?;
				let uid = fields.nth(1)?.parse::<u32>().ok()?;
				(name == user).then_some(uid)
			})
			.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no user {user:?}")))?,
	};
	Ok(rustix::process::Uid::from_raw(raw))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
	use tokio::net::UnixListener;

	use super::*;

	#[tokio::test]
	async fn connecting_as_the_current_user_keeps_the_process_identity() {
		let dir = tempfile::tempdir().unwrap();
		let target = PeerTarget {
			user: rustix::process::geteuid().as_raw().to_string(),
			socket_dir: dir.path().to_owned(),
			port: 5432,
		};
		let listener = UnixListener::bind(target.socket_path()).unwrap();

		let before = rustix::process::geteuid();
		let connecting = tokio::spawn({
			let target = target.clone();
			async move { connect_socket(&target).await }
		});
		let (accepted, _) = listener.accept().await.unwrap();
		let stream = connecting.await.unwrap().unwrap();

		assert_eq!(accepted.peer_cred().unwrap().uid(), before.as_raw());
		assert_eq!(stream.peer_cred().unwrap().uid(), before.as_raw());
		assert_eq!(rustix::process::geteuid(), before);
	}

	#[tokio::test]
	async fn an_unknown_user_is_not_found() {
		let target = PeerTarget {
			user: "no-such-user-here".into(),
			socket_dir: "/nonexistent".into(),
			port: 5432,
		};
		let err = connect_socket(&target).await.unwrap_err();
		assert_eq!(err.kind(), io::ErrorKind::NotFound);
	}

	#[test]
	fn the_socket_is_named_for_the_port() {
		let target = PeerTarget {
			user: "postgres".into(),
			socket_dir: "/var/run/postgresql".into(),
			port: 5433,
		};
		assert_eq!(
			target.socket_path(),
			PathBuf::from("/var/run/postgresql/.s.PGSQL.5433")
		);
	}

	/// Needs root and a local cluster that authenticates `postgres` by peer.
	#[tokio::test]
	#[ignore = "needs root and a local postgres cluster"]
	async fn root_connects_as_postgres() {
		let target = PeerTarget {
			user: "postgres".into(),
			socket_dir: "/var/run/postgresql".into(),
			port: 5432,
		};
		let stream = connect_socket(&target).await.unwrap();
		let mut config = tokio_postgres::Config::new();
		config.user("postgres").dbname("postgres");
		let (client, conn) = config
			.connect_raw(stream, tokio_postgres::NoTls)
			.await
			.unwrap();
		tokio::spawn(conn);
		let row = client.query_one("SELECT current_user", &[]).await.unwrap();
		assert_eq!(row.get::<_, String>(0), "postgres");
		assert_eq!(rustix::process::geteuid().as_raw(), 0);
	}
}
