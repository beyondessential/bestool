use std::{error::Error as StdError, time::Duration};

use annotate_snippets::normalize_untrusted_str;
use mobc::{Connection, Pool};
use snafu::{ResultExt as _, Snafu};
use tokio_postgres::config::SslMode;
use tracing::debug;

pub use manager::{Error as PgError, PgConnectionManager};
pub use peer::PeerTarget;

mod manager;
mod peer;
mod tls;
mod url;

#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("parsing connection string"))]
	ParseUrl { source: tokio_postgres::Error },
	#[snafu(display(
		"TLS/SSL connection failed. Try using --ssl disable, \
		or use a connection URL with sslmode=disable: \
		postgresql://user@host/db?sslmode=disable"
	))]
	TlsConnect {
		#[snafu(source(from(Error, Box::new)))]
		source: Box<Error>,
	},
	#[snafu(display("reading the password"))]
	ReadPassword { source: std::io::Error },
	#[snafu(display("the server refused the connection (E{code} at {routine} in {file}:{line})"))]
	ServerRefused {
		code: String,
		routine: String,
		file: String,
		line: u32,
		source: Box<PgError>,
	},
	#[snafu(display("connecting to the database"))]
	Connect { source: PgError },
	#[snafu(display("getting a connection from the pool"))]
	GetConnection { source: mobc::Error<PgError> },
	#[snafu(display("checking connection"))]
	CheckConnection { source: tokio_postgres::Error },
}

fn chain(error: &Error) -> impl Iterator<Item = &(dyn StdError + 'static)> {
	std::iter::successors(Some(error as &(dyn StdError + 'static)), |&err| {
		err.source()
	})
}

/// Check if an error is a TLS/SSL error
fn is_tls_error(error: &Error) -> bool {
	if chain(error).any(|err| err.downcast_ref::<rustls::Error>().is_some()) {
		return true;
	}

	let message = bes_errors::one_line(error).to_string();
	message.contains("tls:")
		|| message.contains("rustls")
		|| message.contains("certificate")
		|| message.contains("TLS handshake")
		|| message.contains("invalid configuration")
}

/// Check if an error is an authentication error
fn is_auth_error(error: &Error) -> bool {
	if let Some(db_error) = chain(error)
		.filter_map(|err| err.downcast_ref::<tokio_postgres::Error>())
		.find_map(tokio_postgres::Error::as_db_error)
	{
		// PostgreSQL error codes for authentication failures:
		// 28000 - invalid_authorization_specification
		// 28P01 - invalid_password
		let code = db_error.code().code();
		return code == "28000" || code == "28P01";
	}

	// Check for other connection errors that might indicate auth issues
	let message = bes_errors::one_line(error).to_string();
	message.contains("password authentication failed")
		|| message.contains("no password supplied")
		|| message.contains("authentication failed")
}

pub type PgConnection = Connection<manager::PgConnectionManager>;

#[derive(Debug, Clone)]
pub struct PgPool {
	pub manager: manager::PgConnectionManager,
	pub inner: Pool<manager::PgConnectionManager>,
}

impl PgPool {
	/// Returns a single connection by either opening a new connection
	/// or returning an existing connection from the connection pool. Conn will
	/// block until either a connection is returned or timeout.
	pub async fn get(&self) -> Result<PgConnection, mobc::Error<PgError>> {
		self.inner.get().await
	}

	/// Retrieves a connection from the pool, waiting for at most `timeout`
	///
	/// The given timeout will be used instead of the configured connection
	/// timeout.
	pub async fn get_timeout(
		&self,
		duration: Duration,
	) -> Result<PgConnection, mobc::Error<PgError>> {
		self.inner.get_timeout(duration).await
	}
}

/// Create a connection pool from a connection URL
///
/// Supports Unix socket connections via:
/// - Query parameter: `postgresql:///dbname?host=/var/run/postgresql`
/// - Percent-encoded host: `postgresql://%2Fvar%2Frun%2Fpostgresql/dbname`
/// - Empty host (auto-detects Unix socket or falls back to localhost): `postgresql:///dbname`
///
/// Unix socket connections automatically disable SSL/TLS.
///
/// # Password Prompting
///
/// If the connection fails with an authentication error and no password was provided
/// in the connection URL, the function will prompt the user to enter a password
/// interactively. The password will be read securely without echoing to the terminal.
pub async fn create_pool(url: &str, application_name: &str) -> Result<PgPool, Error> {
	create_pool_sized(url, application_name, PoolSize::default(), Prompt::Allowed).await
}

/// How a pool is sized and how long it waits.
///
/// The default suits a caller that runs a query at a time and has a person
/// watching. A caller that fans out sets these deliberately: `max_open` is a
/// budget against the server's own connection limit rather than a slot per
/// concurrent caller, `max_idle` keeps the resting footprint proportional to
/// what the work actually leaves behind, and the two timeouts separate waiting
/// for a free connection from waiting for one to open — a busy server and an
/// unreachable one deserve very different patience.
#[derive(Clone, Copy, Debug)]
pub struct PoolSize {
	pub max_open: u64,
	pub max_idle: u64,
	/// How long an idle connection is kept before being closed. `None` keeps
	/// idle connections until `max_lifetime`; a caller that works in bursts
	/// sets this long enough to span the gap between them and no longer, so
	/// connections survive burst to burst without being held indefinitely.
	pub max_idle_lifetime: Option<Duration>,
	/// How long to wait for a free connection before giving up. `None` waits as
	/// long as it takes, so a caller with more work than slots queues rather
	/// than being told the database is unavailable when it is merely busy.
	///
	/// This covers opening a connection as well as waiting for one, so a caller
	/// that wants to distinguish the two sets `connect_timeout` too.
	pub get_timeout: Option<Duration>,
	/// How long to wait for a connection to open. `None` leaves it to the
	/// operating system, which can mean minutes of SYN retries when a host
	/// drops packets rather than refusing.
	///
	/// A caller that is generous about queueing still wants this short: an
	/// unreachable database should be reported quickly, not waited out.
	pub connect_timeout: Option<Duration>,
}

impl Default for PoolSize {
	fn default() -> Self {
		// mobc's own defaults.
		Self {
			max_open: 10,
			max_idle: 10,
			max_idle_lifetime: None,
			get_timeout: Some(Duration::from_secs(30)),
			connect_timeout: None,
		}
	}
}

/// Whether a missing password may be asked for on the terminal.
///
/// Prompting suits a command a person is watching. A daemon has nobody to ask:
/// under systemd there is no controlling terminal so the prompt errors, but run
/// from a shell it blocks on stdin indefinitely — so an unattended caller asks
/// for [`Prompt::Never`] and gets an error it can report instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt {
	Allowed,
	Never,
}

/// [`create_pool`] with an explicit size.
pub async fn create_pool_sized(
	url: &str,
	application_name: &str,
	size: PoolSize,
	prompt: Prompt,
) -> Result<PgPool, Error> {
	let mut config = url::parse_connection_url(url)?;

	config.application_name(application_name);
	if let Some(timeout) = size.connect_timeout {
		config.connect_timeout(timeout);
	}

	let mut tried_ssl_fallback = false;

	// Try to connect, and if it fails with auth error, prompt for password
	let pool = loop {
		debug!("Creating manager");
		let tls = config.get_ssl_mode() != SslMode::Disable;
		let manager = crate::pool::PgConnectionManager::new(config.clone(), tls);

		debug!("Creating pool");
		let pool = Pool::builder()
			.max_lifetime(Some(Duration::from_secs(3600)))
			.max_open(size.max_open)
			.max_idle(size.max_idle)
			.max_idle_lifetime(size.max_idle_lifetime)
			.get_timeout(size.get_timeout)
			.build(manager.clone());

		let pool = PgPool {
			manager,
			inner: pool,
		};

		debug!("Checking pool");
		match check_pool(&pool).await {
			Ok(_) => {
				if tried_ssl_fallback {
					tracing::info!("Connected successfully with SSL disabled after TLS error");
				}
				break pool;
			}
			Err(e) => {
				debug!("Connection error: {}", bes_errors::one_line(&e));
				debug!(
					"is_tls_error: {}, is_auth_error: {}",
					is_tls_error(&e),
					is_auth_error(&e)
				);

				if is_tls_error(&e) {
					// If SSL mode is prefer and we haven't tried fallback yet, retry with SSL disabled
					if config.get_ssl_mode() == SslMode::Prefer && !tried_ssl_fallback {
						debug!("TLS failed with prefer mode, retrying with SSL disabled");
						config.ssl_mode(SslMode::Disable);
						tried_ssl_fallback = true;
						continue;
					}

					// TLS error - suggest disabling SSL
					return Err(e).context(TlsConnectSnafu);
				} else if is_auth_error(&e)
					&& config.get_password().is_none()
					&& prompt == Prompt::Allowed
				{
					let password =
						rpassword::prompt_password("Password: ").context(ReadPasswordSnafu)?;
					config.password(password);
					// Loop will retry with the new password
				} else {
					// Not an auth error or we already have a password, re-throw
					return Err(e);
				}
			}
		}
	};

	Ok(pool)
}

/// Create a connection pool to a local cluster, reached over its Unix socket as
/// the OS user `target` names, with the cluster's role and database those of
/// that user's own.
///
/// Fails at once on a platform without peer authentication.
pub async fn create_peer_pool(
	target: PeerTarget,
	application_name: &str,
	size: PoolSize,
) -> Result<PgPool, Error> {
	let mut config = tokio_postgres::Config::new();
	config
		.user(&target.user)
		.dbname("postgres")
		.application_name(application_name);
	if let Some(timeout) = size.connect_timeout {
		config.connect_timeout(timeout);
	}

	let manager = PgConnectionManager::peer(config, target);
	let pool = PgPool {
		inner: Pool::builder()
			.max_lifetime(Some(Duration::from_secs(3600)))
			.max_open(size.max_open)
			.max_idle(size.max_idle)
			.max_idle_lifetime(size.max_idle_lifetime)
			.get_timeout(size.get_timeout)
			.build(manager.clone()),
		manager,
	};
	check_pool(&pool).await?;
	Ok(pool)
}

/// Open a single connection using the same SSL fallback, auth retry, and
/// application-name path as [`create_pool`].
///
/// For one-shot commands that open exactly one connection and exit (doctor
/// sweeps, the patient-portal flag lookup in lifecycle subcommands, etc.).
/// Internally builds a pool, takes one client out, then drops the pool. The
/// returned client owns its connection driver task — it remains usable after
/// the pool is gone.
pub async fn connect_one(
	url: &str,
	application_name: &str,
) -> Result<tokio_postgres::Client, Error> {
	connect_one_with(url, application_name, Prompt::Allowed).await
}

/// [`connect_one`] for a caller that says whether a password may be asked for.
pub async fn connect_one_with(
	url: &str,
	application_name: &str,
	prompt: Prompt,
) -> Result<tokio_postgres::Client, Error> {
	use mobc::Manager as _;

	let pool = create_pool_sized(url, application_name, PoolSize::default(), prompt).await?;
	pool.manager.connect().await.context(ConnectSnafu)
}

/// Check if we can actually establish a connection
async fn check_pool(pool: &PgPool) -> Result<(), Error> {
	let conn = match pool.get().await {
		Ok(conn) => conn,
		Err(mobc::Error::Inner(source)) => {
			return Err(match source.as_db_error() {
				// These three are the server's own text and go straight into this variant's
				// display, which reaches a terminal through psql's connect failure, so they
				// are normalised here as the query error's fields are.
				Some(db_err) => Error::ServerRefused {
					code: normalize_untrusted_str(db_err.code().code()),
					routine: normalize_untrusted_str(db_err.routine().unwrap_or("{unknown}")),
					file: normalize_untrusted_str(db_err.file().unwrap_or("unknown.c")),
					line: db_err.line().unwrap_or(0),
					source: Box::new(source),
				},
				None => Error::Connect { source },
			});
		}
		Err(source) => return Err(Error::GetConnection { source }),
	};
	conn.simple_query("SELECT 1")
		.await
		.context(CheckConnectionSnafu)?;
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn test_create_pool_invalid_connection_string() {
		let result = create_pool("postgresql://localhost:notaport/test", "test").await;
		assert!(matches!(result, Err(Error::ParseUrl { .. })));
	}

	#[test]
	fn test_is_tls_error_finds_rustls_in_chain() {
		let error = Error::Connect {
			source: PgError::Tls {
				source: rustls::Error::General("no roots".into()),
			},
		};
		assert!(is_tls_error(&error));
		assert!(!is_auth_error(&error));
	}

	#[tokio::test]
	async fn test_create_pool_valid_connection_string() {
		let connection_string = "postgresql://localhost/test";
		let result = create_pool(connection_string, "test").await;
		// May fail if database doesn't exist, but should not be a parsing error
		if let Err(e) = result {
			let error_msg = bes_errors::one_line(&e).to_string();
			assert!(
				!error_msg.contains("parsing connection string"),
				"Should not be a parsing error: {}",
				error_msg
			);
		}
	}

	#[tokio::test]
	async fn test_create_pool_with_full_url() {
		let connection_string = "postgresql://user:pass@localhost:5432/testdb";
		let result = create_pool(connection_string, "test").await;
		// May fail if database doesn't exist or auth fails, but should not be a parsing error
		if let Err(e) = result {
			let error_msg = bes_errors::one_line(&e).to_string();
			assert!(
				!error_msg.contains("parsing connection string"),
				"Should not be a parsing error: {}",
				error_msg
			);
		}
	}

	#[tokio::test]
	async fn test_create_pool_with_unix_socket_path() {
		// Test connecting via Unix socket path
		let url = "postgresql:///postgres?host=/var/run/postgresql";
		let result = create_pool(url, "test").await;
		// This may fail if PostgreSQL isn't running or isn't accessible via Unix socket
		// but we can at least verify the parsing works
		match result {
			Ok(_) => {
				// Connection succeeded
			}
			Err(e) => {
				let error_msg = bes_errors::one_line(&e).to_string();
				// Verify it's not a parsing error but a connection error
				assert!(
					!error_msg.contains("parsing connection string"),
					"Should not be a parsing error: {}",
					error_msg
				);
			}
		}
	}

	#[tokio::test]
	async fn test_create_pool_with_encoded_unix_socket() {
		// Test connecting via percent-encoded Unix socket path in host
		let url = "postgresql://%2Fvar%2Frun%2Fpostgresql/postgres";
		let result = create_pool(url, "test").await;
		// This may fail if PostgreSQL isn't running, but parsing should work
		match result {
			Ok(_) => {
				// Connection succeeded
			}
			Err(e) => {
				let error_msg = bes_errors::one_line(&e).to_string();
				// Verify it's not a parsing error
				assert!(
					!error_msg.contains("parsing connection string"),
					"Should not be a parsing error: {}",
					error_msg
				);
			}
		}
	}

	#[tokio::test]
	async fn test_create_pool_with_no_host() {
		// Test connection with no host specified (should try Unix socket or fallback to localhost)
		let url = "postgresql:///postgres";
		let result = create_pool(url, "test").await;
		// This should either succeed or fail with a connection error, not a parsing error
		match result {
			Ok(_) => {
				// Connection succeeded
			}
			Err(e) => {
				let error_msg = bes_errors::one_line(&e).to_string();
				// Verify it's not a parsing error
				assert!(
					!error_msg.contains("parsing connection string"),
					"Should not be a parsing error: {}",
					error_msg
				);
			}
		}
	}

	#[tokio::test]
	async fn test_unix_socket_connection_end_to_end() {
		// Test that we can actually connect and query via Unix socket
		let url = "postgresql:///postgres?host=/var/run/postgresql";
		let result = create_pool(url, "test").await;

		match result {
			Ok(pool) => {
				// If connection succeeded, try a simple query
				let conn = pool.get().await;
				if let Ok(conn) = conn {
					let result = conn.simple_query("SELECT 1 as test").await;
					assert!(result.is_ok(), "Query should succeed");
				}
			}
			Err(e) => {
				let error_msg = bes_errors::one_line(&e).to_string();
				// If it failed, make sure it's not a parsing or TLS error
				assert!(
					!error_msg.contains("parsing connection string"),
					"Should not be a parsing error: {}",
					error_msg
				);
				assert!(
					!error_msg.contains("TLS handshake"),
					"Should not be a TLS error for Unix socket: {}",
					error_msg
				);
			}
		}
	}
}
