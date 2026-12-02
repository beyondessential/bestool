use mobc::{Manager, async_trait};
use snafu::Snafu;
use tokio_postgres::{CancelToken, Client, Config, NoTls, error::DbError};

use super::peer::PeerTarget;

#[derive(Debug, Clone)]
pub struct PgConnectionManager {
	config: Config,
	tls: bool,
	peer: Option<PeerTarget>,
}

impl PgConnectionManager {
	pub fn new(config: Config, tls: bool) -> Self {
		Self {
			config,
			tls,
			peer: None,
		}
	}

	/// A manager whose connections are made over a local cluster's Unix socket
	/// as the OS user `peer` names, for a cluster that authenticates that user
	/// by peer. `config` carries the role, database and application name.
	pub fn peer(config: Config, peer: PeerTarget) -> Self {
		Self {
			config,
			tls: false,
			peer: Some(peer),
		}
	}

	/// Open one connection, outside any pool.
	pub async fn connect_once(&self) -> Result<Client, Error> {
		self.connect().await
	}

	pub async fn cancel(&self, token: &CancelToken) -> Result<(), Error> {
		if self.tls {
			let tls_connector = super::tls::make_tls_connector()?;
			token.cancel_query(tls_connector).await?;
		} else {
			token.cancel_query(NoTls).await?;
		}

		Ok(())
	}
}

#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(context(false), display("tls"))]
	Tls { source: rustls::Error },
	#[snafu(context(false), display("postgres"))]
	Pg { source: tokio_postgres::Error },
	#[snafu(context(false), display("connecting to the cluster's socket"))]
	Peer { source: std::io::Error },
}

impl Error {
	pub fn as_db_error(&self) -> Option<&DbError> {
		match self {
			Error::Pg { source } => source.as_db_error(),
			_ => None,
		}
	}
}

#[async_trait]
impl Manager for PgConnectionManager {
	type Connection = Client;
	type Error = Error;

	async fn connect(&self) -> Result<Self::Connection, Self::Error> {
		if let Some(peer) = &self.peer {
			let stream = super::peer::connect_socket(peer).await?;
			let (client, conn) = self.config.connect_raw(stream, NoTls).await?;
			mobc::spawn(conn);
			Ok(client)
		} else if self.tls {
			let tls_connector = super::tls::make_tls_connector()?;
			let (client, conn) = self.config.connect(tls_connector).await?;
			mobc::spawn(conn);
			Ok(client)
		} else {
			let (client, conn) = self.config.connect(NoTls).await?;
			mobc::spawn(conn);
			Ok(client)
		}
	}

	async fn check(&self, conn: Self::Connection) -> Result<Self::Connection, Self::Error> {
		conn.simple_query("").await?;
		Ok(conn)
	}
}
