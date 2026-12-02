use std::time::Instant;

use bestool_postgres::pool::PeerTarget;

use super::{PgCx, fmt_db_error};
use crate::Stat;
use crate::check::Check;

/// Connect latency above which the DB is treated as degraded.
const WARN_LATENCY_MS: u64 = 1000;

pub async fn run(ctx: PgCx) -> Check {
	if let Some(peer) = &ctx.peer {
		return run_peer(peer).await;
	}
	if ctx.database_url.is_empty() {
		return Check::broken(
			"connect",
			"no connection configured",
			"nothing is configured to connect to this cluster by",
		);
	}

	let host = ctx
		.database
		.host
		.clone()
		.unwrap_or_else(|| "localhost".into());
	let name = ctx.database.name.clone();

	let start = Instant::now();
	let connect_result = tokio_postgres::connect(&ctx.database_url, tokio_postgres::NoTls).await;
	let latency_ms = start.elapsed().as_millis() as u64;

	let check = match connect_result {
		Ok((_, conn)) => {
			tokio::spawn(async move {
				let _ = conn.await;
			});
			let summary = format!("postgres at {host}/{name} ({latency_ms}ms)");
			if latency_ms > WARN_LATENCY_MS {
				Check::warning(
					"connect",
					summary,
					format!("connect latency {latency_ms}ms over {WARN_LATENCY_MS}ms"),
				)
			} else {
				Check::pass("connect", summary)
			}
		}
		Err(err) => Check::fail(
			"connect",
			format!("failed to connect to {host}/{name}"),
			fmt_db_error(&err),
		),
	};

	check
		.with_detail("db_host", host)
		.with_detail("db_name", name)
		.with_detail("latency_ms", latency_ms)
		.with_stat(Stat::gauge("latency_ms", latency_ms as f64).help("Postgres connect latency"))
}

/// Connect to a local cluster as the OS user it authenticates by peer.
async fn run_peer(peer: &PeerTarget) -> Check {
	use bestool_postgres::pool::PgConnectionManager;

	let mut config = tokio_postgres::Config::new();
	config.user(&peer.user).dbname("postgres");
	let manager = PgConnectionManager::peer(config, peer.clone());

	let host = peer.socket_dir.display().to_string();
	let name = "postgres".to_owned();
	let start = Instant::now();
	let connected = manager.connect_once().await;
	let latency_ms = start.elapsed().as_millis() as u64;

	let check = match connected {
		Ok(_) => {
			let summary = format!("postgres at {host}/{name} ({latency_ms}ms)");
			if latency_ms > WARN_LATENCY_MS {
				Check::warning(
					"connect",
					summary,
					format!("connect latency {latency_ms}ms over {WARN_LATENCY_MS}ms"),
				)
			} else {
				Check::pass("connect", summary)
			}
		}
		Err(err) => Check::fail(
			"connect",
			format!("failed to connect to {host}/{name}"),
			bes_errors::one_line(&err).to_string(),
		),
	};

	check
		.with_detail("db_host", host)
		.with_detail("db_name", name)
		.with_detail("latency_ms", latency_ms)
		.with_stat(Stat::gauge("latency_ms", latency_ms as f64).help("Postgres connect latency"))
}

#[cfg(test)]
mod tests {
	use bestool_tamanu::config::Database;

	use std::sync::Arc;

	use super::*;
	use crate::{
		check::CheckStatus, runtime::fake::FakeRuntime, store::MemoryStore, subject::ApplicationRef,
	};

	/// An unreachable postgres must surface as a FAIL (an alert), never a crash
	/// or hang — this is what lets the daemon flag a down database. Port 1 has
	/// nothing listening, so the connection is refused immediately.
	#[tokio::test]
	async fn unreachable_postgres_alerts() {
		let url = "postgresql://127.0.0.1:1/tamanu-central";
		let ctx = PgCx {
			app: ApplicationRef::local_postgres(1),
			database: Database::from_url(url).unwrap(),
			database_url: url.into(),
			peer: None,
			pool: None,
			runtime: Arc::new(FakeRuntime::empty()),
			store: Arc::new(MemoryStore::new()),
		};
		let check = run(ctx).await;
		assert!(
			matches!(check.status, CheckStatus::Fail(_)),
			"expected FAIL on unreachable postgres, got {:?}",
			check.status
		);
	}

	/// A cluster with nothing to connect by is reported broken, not failed: the
	/// check cannot say whether the database is up.
	#[tokio::test]
	async fn a_cluster_with_no_connection_is_broken() {
		let ctx = PgCx {
			app: ApplicationRef::local_postgres(5433),
			database: Database::from_url("postgresql://localhost/postgres").unwrap(),
			database_url: String::new(),
			peer: None,
			pool: None,
			runtime: Arc::new(FakeRuntime::empty()),
			store: Arc::new(MemoryStore::new()),
		};
		let check = run(ctx).await;
		assert!(
			matches!(&check.status, CheckStatus::Broken(_)),
			"{:?}",
			check.status
		);
	}

	/// A cluster whose socket is absent is down, whoever asks.
	#[tokio::test]
	async fn an_absent_socket_fails_a_peer_connection() {
		let ctx = PgCx {
			app: ApplicationRef::local_postgres(5433),
			database: Database::from_url("postgresql://localhost/postgres").unwrap(),
			database_url: String::new(),
			peer: Some(PeerTarget {
				user: "0".into(),
				socket_dir: "/nonexistent".into(),
				port: 5433,
			}),
			pool: None,
			runtime: Arc::new(FakeRuntime::empty()),
			store: Arc::new(MemoryStore::new()),
		};
		let check = run(ctx).await;
		assert!(
			matches!(check.status, CheckStatus::Fail(_)),
			"{:?}",
			check.status
		);
	}

	/// A reachable postgres that actively rejects the connection (here, a
	/// nonexistent database name) produces a real `DbError`, not an IO
	/// failure. The reported reason must be that error's actual message, not
	/// `tokio_postgres::Error`'s generic top-level Display for `Kind::Db`
	/// ("db error") — which is what `fmt_db_error` exists to avoid. Skips if
	/// there's no local test postgres, mirroring the other DB-backed tests in
	/// this crate.
	#[tokio::test]
	async fn rejected_connection_surfaces_real_reason() {
		if crate::checks::test_support::central_ctx().await.is_none() {
			return;
		}

		let url = "postgresql://localhost/bestool-test-nonexistent-db";
		let ctx = PgCx {
			app: ApplicationRef::local_postgres(5432),
			database: Database::from_url(url).unwrap(),
			database_url: url.into(),
			peer: None,
			pool: None,
			runtime: Arc::new(FakeRuntime::empty()),
			store: Arc::new(MemoryStore::new()),
		};
		let check = run(ctx).await;
		match check.status {
			// Postgres rejects the startup packet with SQLSTATE 3D000
			// (invalid_catalog_name), FATAL severity, and a message naming the
			// missing database — e.g. `FATAL: database "..." does not exist`.
			CheckStatus::Fail(reason) => {
				assert!(
					reason.contains("does not exist"),
					"expected postgres's real 'database does not exist' rejection, got {reason:?}"
				);
				assert!(
					reason.contains("bestool-test-nonexistent-db"),
					"expected the message to name the missing database, got {reason:?}"
				);
			}
			other => panic!("expected FAIL on a rejected connection, got {other:?}"),
		}
	}
}
