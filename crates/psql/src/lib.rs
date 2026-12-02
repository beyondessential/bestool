// #[doc(hidden)] items must not be used! Only pub for testing purposes.

#[doc(hidden)]
pub mod audit;
mod colors;
pub mod column_extractor;
mod completer;
mod config;
mod input;
mod ots;
mod parser;
mod query;
#[doc(hidden)]
pub mod repl;
#[doc(hidden)]
pub mod result_store;
mod schema_cache;
mod signals;
#[doc(hidden)]
pub mod snippets;
mod table;
mod theme;

use std::sync::Arc;

use snafu::ResultExt as _;

#[cfg(feature = "cli")]
pub use audit::cli::{AuditArgs, AuditCommand, ExportArgs, run_audit_cli};
pub use audit::{ExportOptions, QueryOptions, export_audit_entries, tools::Error as AuditError};
pub use bestool_postgres::pool::{Error as PoolError, PgPool};
pub use config::{Config, SnippetLookupProvider};
pub use signals::{Error as SignalError, register_sigint_handler};
pub use theme::Theme;

/// Create a connection pool with application_name set to "bestool-psql"
pub async fn create_pool(url: &str) -> Result<PgPool, PoolError> {
	bestool_postgres::pool::create_pool(url, "bestool-psql").await
}

pub fn default_audit_dir() -> String {
	audit::default_path_for_help()
}

pub async fn run(pool: PgPool, mut config: Config) -> bes_errors::Result<()> {
	if config.audit_path.is_none() {
		config.audit_path =
			Some(audit::default_path().whatever_context("finding the audit directory")?);
	}

	repl::run(pool, Arc::new(config)).await
}
