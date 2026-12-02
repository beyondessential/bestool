use std::{path::Path, sync::Arc};

use bestool_postgres::{stringify::get_value, text_cast::CellRef};
use snafu::{ResultExt as _, ensure};
use turso_core::{CheckpointMode, PlatformIO};

use super::{CheckpointSqliteSnafu, FileExistsSnafu, RemoveWalSnafu, Result, WriteSqliteSnafu};
use crate::colors::REDACTED_VALUE;

pub async fn display(
	ctx: &mut super::DisplayContext<'_, impl tokio::io::AsyncWrite + Unpin>,
	file_path: &str,
) -> Result<()> {
	// Determine which columns to display
	let column_indices: Vec<usize> = if let Some(indices) = ctx.column_indices {
		indices.to_vec()
	} else {
		(0..ctx.columns.len()).collect()
	};

	ensure!(
		!Path::new(file_path).exists(),
		FileExistsSnafu { path: file_path }
	);

	// Create SQLite database the normal way
	{
		let db = turso::Builder::new_local(file_path)
			.build()
			.await
			.context(WriteSqliteSnafu { path: file_path })?;
		let mut conn = db.connect().context(WriteSqliteSnafu { path: file_path })?;

		// Build CREATE TABLE statement
		let mut create_sql = String::from("CREATE TABLE IF NOT EXISTS results (");
		for (idx, &i) in column_indices.iter().enumerate() {
			if idx > 0 {
				create_sql.push_str(", ");
			}
			let column_name = ctx.columns[i].name();
			// SQLite will store any type in TEXT columns
			create_sql.push_str(&format!("\"{}\" TEXT", column_name));
		}
		create_sql.push(')');

		conn.execute(&create_sql, ())
			.await
			.context(WriteSqliteSnafu { path: file_path })?;

		// Build INSERT statement
		let mut insert_sql = String::from("INSERT INTO results (");
		for (idx, &i) in column_indices.iter().enumerate() {
			if idx > 0 {
				insert_sql.push_str(", ");
			}
			insert_sql.push_str(&format!("\"{}\"", ctx.columns[i].name()));
		}
		insert_sql.push_str(") VALUES (");
		for idx in 0..column_indices.len() {
			if idx > 0 {
				insert_sql.push_str(", ");
			}
			insert_sql.push('?');
		}
		insert_sql.push(')');

		// Collect all unprintable cells first (excluding redacted ones)
		let mut unprintable_cells = Vec::new();
		for (row_idx, _row) in ctx.rows.iter().enumerate() {
			for &col_idx in &column_indices {
				if ctx.unprintable_columns.contains(&col_idx) && !ctx.should_redact(col_idx) {
					unprintable_cells.push(CellRef { row_idx, col_idx });
				}
			}
		}

		// Batch cast all unprintable cells if we have a text caster
		let cast_results = if !unprintable_cells.is_empty() {
			if let Some(text_caster) = &ctx.text_caster {
				Some(text_caster.cast_batch(ctx.rows, &unprintable_cells).await)
			} else {
				None
			}
		} else {
			None
		};

		// Build index for looking up cast results
		let mut cast_map = std::collections::HashMap::new();
		if let Some(results) = cast_results {
			for (cell, result) in unprintable_cells.iter().zip(results) {
				cast_map.insert(*cell, result);
			}
		}

		// Insert data rows
		let tx = conn
			.transaction()
			.await
			.context(WriteSqliteSnafu { path: file_path })?;
		{
			for (row_idx, row) in ctx.rows.iter().enumerate() {
				let mut values = Vec::new();
				for &col_idx in column_indices.iter() {
					let value_str = if ctx.should_redact(col_idx) {
						REDACTED_VALUE.to_string()
					} else if ctx.unprintable_columns.contains(&col_idx) {
						let cell_ref = CellRef { row_idx, col_idx };
						if let Some(result) = cast_map.get(&cell_ref) {
							match result {
								Ok(text) => text.clone(),
								Err(_) => "(error)".to_string(),
							}
						} else {
							"(error)".to_string()
						}
					} else {
						get_value(row, col_idx, ctx.unprintable_columns)
					};

					if value_str == "NULL" {
						values.push(turso::Value::Null);
					} else {
						values.push(turso::Value::Text(value_str));
					}
				}

				tx.execute(&insert_sql, turso::params_from_iter(values))
					.await
					.context(WriteSqliteSnafu { path: file_path })?;
			}
		}
		tx.commit()
			.await
			.context(WriteSqliteSnafu { path: file_path })?;
	}

	// Forcefully checkpoint the database
	// This has to use the core API because this is not exposed through the public API
	// See also <https://github.com/tursodatabase/turso/issues/1906>
	{
		let io = Arc::new(PlatformIO::new().context(CheckpointSqliteSnafu { path: file_path })?);
		let db = turso_core::Database::open_file(io, file_path)
			.context(CheckpointSqliteSnafu { path: file_path })?;
		let conn = db
			.connect()
			.context(CheckpointSqliteSnafu { path: file_path })?;
		conn.checkpoint(CheckpointMode::Truncate {
			upper_bound_inclusive: None,
		})
		.context(CheckpointSqliteSnafu { path: file_path })?;
		conn.close()
			.context(CheckpointSqliteSnafu { path: file_path })?;
	}

	// Remove the WAL file, which is now empty since we just checkpointed
	std::fs::remove_file(format!("{file_path}-wal")).context(RemoveWalSnafu { path: file_path })?;

	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn test_sqlite_display() {
		let connection_string =
			std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for this test");

		let pool = crate::create_pool(&connection_string)
			.await
			.expect("Failed to create pool");

		let client = pool.get().await.expect("Failed to get connection");

		let rows = client
			.query(
				"SELECT 1 as id, 'Alice' as name, 25 as age, NULL as notes UNION ALL SELECT 2, 'Bob', 30, 'test note'",
				&[],
			)
			.await
			.expect("Query failed");

		let columns = rows[0].columns();
		let mut buffer = Vec::new();

		let temp_file = tempfile::NamedTempFile::new().unwrap();
		let file_path = temp_file.path().to_string_lossy().to_string();
		drop(temp_file); // Delete the temp file so the path doesn't exist

		let mut ctx = crate::query::display::DisplayContext {
			config: &Default::default(),
			columns,
			rows: &rows,
			unprintable_columns: &[],
			text_caster: None,
			writer: &mut buffer,
			use_colours: false,
			column_indices: None,
			redact_mode: false,
			column_refs: &[],
		};

		display(&mut ctx, &file_path).await.expect("Display failed");

		// Verify the SQLite database was created and has the correct data
		let verify_db = turso::Builder::new_local(&file_path).build().await.unwrap();
		let verify_conn = verify_db.connect().unwrap();
		let mut result_rows = verify_conn
			.query("SELECT id, name, age, notes FROM results ORDER BY id", ())
			.await
			.unwrap();

		let row1 = result_rows.next().await.unwrap().unwrap();
		assert_eq!(row1.get_value(0).unwrap().as_text().unwrap(), "1");
		assert_eq!(row1.get_value(1).unwrap().as_text().unwrap(), "Alice");
		assert_eq!(row1.get_value(2).unwrap().as_text().unwrap(), "25");
		assert!(matches!(row1.get_value(3).unwrap(), turso::Value::Null));

		let row2 = result_rows.next().await.unwrap().unwrap();
		assert_eq!(row2.get_value(0).unwrap().as_text().unwrap(), "2");
		assert_eq!(row2.get_value(1).unwrap().as_text().unwrap(), "Bob");
		assert_eq!(row2.get_value(2).unwrap().as_text().unwrap(), "30");
		assert_eq!(row2.get_value(3).unwrap().as_text().unwrap(), "test note");

		assert!(result_rows.next().await.unwrap().is_none());
	}
}
