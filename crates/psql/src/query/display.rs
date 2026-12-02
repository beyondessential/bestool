use std::{io, sync::Arc};

use bestool_postgres::text_cast::TextCaster;
use snafu::Snafu;
use tokio::io::AsyncWrite;

use crate::{Config, column_extractor::ColumnRef};

mod csv;
mod excel;
mod expanded;
mod json;
mod normal;
mod plain;
mod sql;
mod sqlite;

#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("writing output"))]
	WriteOutput { source: io::Error },
	#[snafu(display("serialising rows as JSON"))]
	SerialiseJson { source: serde_json::Error },
	#[snafu(display("writing rows as CSV"))]
	WriteCsv { source: ::csv::Error },
	#[snafu(display("{path} already exists"))]
	FileExists { path: String },
	#[snafu(display("writing the Excel workbook"))]
	WriteExcel { source: rust_xlsxwriter::XlsxError },
	#[snafu(display("saving the Excel workbook to {path}"))]
	SaveExcel {
		path: String,
		source: rust_xlsxwriter::XlsxError,
	},
	#[snafu(display("writing rows to the SQLite database {path}"))]
	WriteSqlite { path: String, source: turso::Error },
	#[snafu(display("checkpointing the SQLite database {path}"))]
	CheckpointSqlite {
		path: String,
		#[snafu(source(from(turso_core::LimboError, Box::new)))]
		source: Box<turso_core::LimboError>,
	},
	#[snafu(display("removing the write-ahead log of {path}"))]
	RemoveWal { path: String, source: io::Error },
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Context for displaying query results.
pub struct DisplayContext<'a, W: AsyncWrite + Unpin> {
	pub config: &'a Arc<Config>,
	pub columns: &'a [tokio_postgres::Column],
	pub rows: &'a [tokio_postgres::Row],
	pub unprintable_columns: &'a [usize],
	pub text_caster: Option<TextCaster>,
	pub writer: &'a mut W,
	pub use_colours: bool,
	/// Optional column indices to filter display (None means show all columns)
	pub column_indices: Option<&'a [usize]>,
	/// Whether redaction mode is enabled
	pub redact_mode: bool,
	/// Extracted column references from the query (for redaction matching)
	pub column_refs: &'a [ColumnRef],
}

impl<'a, W: AsyncWrite + Unpin> DisplayContext<'a, W> {
	/// Check if a column at the given index should be redacted.
	pub fn should_redact(&self, col_idx: usize) -> bool {
		if !self.redact_mode {
			return false;
		}

		let column_name = self.columns[col_idx].name();
		self.column_refs.iter().any(|col_ref| {
			col_ref.column == column_name && self.config.redactions.contains(col_ref)
		})
	}
}

pub async fn display<W: AsyncWrite + Unpin>(
	ctx: &mut DisplayContext<'_, W>,
	is_json: bool,
	is_expanded: bool,
) -> Result<()> {
	if is_json {
		json::display(ctx, is_expanded).await
	} else if is_expanded {
		expanded::display(ctx).await
	} else {
		normal::display(ctx).await
	}
}

pub async fn display_csv<W: AsyncWrite + Unpin>(ctx: &mut DisplayContext<'_, W>) -> Result<()> {
	csv::display(ctx).await
}

pub async fn display_plain<W: AsyncWrite + Unpin>(ctx: &mut DisplayContext<'_, W>) -> Result<()> {
	plain::display(ctx).await
}

pub async fn display_sql<W: AsyncWrite + Unpin>(
	ctx: &mut DisplayContext<'_, W>,
	expanded: bool,
	table: &str,
) -> Result<()> {
	sql::display(ctx, expanded, table).await
}

pub async fn display_excel<W: AsyncWrite + Unpin>(
	ctx: &mut DisplayContext<'_, W>,
	file_path: &str,
) -> Result<()> {
	excel::display(ctx, file_path).await
}

pub async fn display_sqlite<W: AsyncWrite + Unpin>(
	ctx: &mut DisplayContext<'_, W>,
	file_path: &str,
) -> Result<()> {
	sqlite::display(ctx, file_path).await
}
