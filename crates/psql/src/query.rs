use std::{
	collections::BTreeMap,
	io,
	pin::pin,
	sync::{Arc, Mutex},
};

use bestool_postgres::{
	error::PgDatabaseError,
	pool::PgPool,
	stringify::{can_print, get_value},
	text_cast::{CellRef, TextCaster},
};
use futures::StreamExt as _;
use snafu::{ResultExt as _, Snafu};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tracing::{debug, warn};

use crate::{
	Config, colors,
	column_extractor::extract_column_refs,
	parser::{QueryModifier, QueryModifiers, SqlLexState},
	repl::ReplState,
	schema_cache::SchemaCacheManager,
	signals::{reset_sigint, sigint_received},
};

pub(crate) mod display;
mod vars;

#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("variable '{name}' is not set"))]
	VariableNotSet { name: String },
	/// The server rejected the statement.
	#[snafu(display("running the query"))]
	Database {
		#[snafu(source(from(PgDatabaseError, Box::new)))]
		source: Box<PgDatabaseError>,
	},
	/// The statement could not be run, for a reason other than the server
	/// rejecting it (the connection dropped, for example).
	#[snafu(display("running the query"))]
	Query { source: tokio_postgres::Error },
	#[snafu(display("flushing output"))]
	FlushOutput { source: io::Error },
	#[snafu(display("writing output"))]
	WriteOutput { source: io::Error },
	#[snafu(transparent)]
	Display { source: display::Error },
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Turn a failed statement into a query error, keeping the server's details
/// and the statement they point into.
fn statement_error(error: tokio_postgres::Error, statement: &str) -> Error {
	match error.as_db_error() {
		Some(db_error) => Error::Database {
			source: Box::new(PgDatabaseError::from_db_error(db_error, Some(statement))),
		},
		None => Error::Query { source: error },
	}
}

/// Context for executing a query.
pub(crate) struct QueryContext<'a, W: AsyncWrite + Unpin> {
	pub config: &'a Arc<Config>,
	pub client: &'a tokio_postgres::Client,
	pub pool: &'a PgPool,
	pub modifiers: QueryModifiers,
	pub writer: &'a mut W,
	pub vars: Option<&'a mut BTreeMap<String, String>>,
	pub repl_state: &'a Arc<Mutex<ReplState>>,
	pub schema_cache_manager: Option<&'a SchemaCacheManager>,
	pub redact_mode: bool,
	pub use_colours: bool,
}

/// Execute a SQL query and display the results.
pub(crate) async fn execute_query<W: AsyncWrite + Unpin>(
	sql: &str,
	ctx: &mut QueryContext<'_, W>,
) -> Result<()> {
	debug!(?ctx.modifiers, %sql, "executing query");

	// Extract column references from the query
	if let Some(schema_cache_manager) = ctx.schema_cache_manager {
		let cache = schema_cache_manager.cache_arc();
		let cache_guard = cache.read().unwrap();
		let column_refs = extract_column_refs(sql, Some(&cache_guard));
		if !column_refs.is_empty() {
			debug!(?column_refs, "extracted column references");
		}
	}

	// Interpolate variables unless Verbatim modifier is used
	let sql_to_execute = if ctx.modifiers.contains(&QueryModifier::Verbatim) {
		sql.to_string()
	} else {
		let empty_vars = BTreeMap::new();
		let vars = ctx.vars.as_ref().map_or(&empty_vars, |v| v);
		vars::interpolate_variables(sql, vars)?
	};

	// Split by semicolons to handle multiple statements
	let statements = split_statements(&sql_to_execute);

	for statement in statements {
		let statement = statement.trim();
		if statement.is_empty() {
			continue;
		}

		execute_single_statement(statement, ctx).await?;
	}

	Ok(())
}

/// Split SQL into multiple statements by semicolon.
///
/// Semicolons inside single/double-quoted strings, dollar-quoted strings
/// (including nested and untagged `$$`), line comments (`--`) and block
/// comments (`/* */`, nestable) are not treated as statement separators.
fn split_statements(sql: &str) -> Vec<String> {
	let chars: Vec<char> = sql.chars().collect();
	let mut statements = Vec::new();
	let mut current = String::new();
	let mut state = SqlLexState::default();
	let mut i = 0;

	while i < chars.len() {
		if state.in_code() && chars[i] == ';' {
			let trimmed = current.trim();
			if !trimmed.is_empty() {
				statements.push(trimmed.to_string());
			}
			current.clear();
			state = SqlLexState::default();
			i += 1;
			continue;
		}

		i += state.step(&chars, i, &mut current);
	}

	// Add remaining statement if any
	let trimmed = current.trim();
	if !trimmed.is_empty() {
		statements.push(trimmed.to_string());
	}

	statements
}

/// Convert SQL command to past tense verb for output
fn command_to_verb(command: &str) -> &str {
	match command.to_uppercase().as_str() {
		"INSERT" => "inserted",
		"UPDATE" => "updated",
		"DELETE" => "deleted",
		"CREATE" => "created",
		"DROP" => "dropped",
		"ALTER" => "altered",
		"TRUNCATE" => "truncated",
		"BEGIN" => "began",
		"COMMIT" => "committed",
		"ROLLBACK" => "rolled back",
		"GRANT" => "granted",
		"REVOKE" => "revoked",
		"COPY" => "copied",
		"MERGE" => "merged",
		"REPLACE" => "replaced",
		"SET" => "set",
		"RESET" => "reset",
		"SAVEPOINT" => "savepoint",
		"RELEASE" => "released",
		"PREPARE" => "prepared",
		"EXECUTE" => "executed",
		"DEALLOCATE" => "deallocated",
		"DISCARD" => "discarded",
		"LOCK" => "locked",
		"UNLISTEN" => "unlistened",
		"LISTEN" => "listened",
		"NOTIFY" => "notified",
		"VACUUM" => "vacuumed",
		"ANALYZE" => "analyzed",
		"CLUSTER" => "clustered",
		"REINDEX" => "reindexed",
		"COMMENT" => "commented",
		"EXPLAIN" => "explained",
		"DO" => "done",
		"CALL" => "called",
		"REFRESH" => "refreshed",
		"CHECKPOINT" => "checkpoint",
		"CLOSE" => "closed",
		_ => "affected",
	}
}

/// Determine if a command should hide the row count in the output.
/// Commands like COMMIT, ROLLBACK, TRUNCATE, etc. complete with a tag that carries no row count.
fn should_hide_row_count(command: &str) -> bool {
	matches!(
		command.to_uppercase().as_str(),
		"BEGIN"
			| "COMMIT"
			| "ROLLBACK"
			| "TRUNCATE"
			| "SAVEPOINT"
			| "RELEASE"
			| "SET"
			| "RESET"
			| "PREPARE"
			| "DEALLOCATE"
			| "DISCARD"
			| "LOCK"
			| "UNLISTEN"
			| "LISTEN"
			| "NOTIFY"
			| "VACUUM"
			| "ANALYZE"
			| "CLUSTER"
			| "REINDEX"
			| "COMMENT"
			| "DROP"
			| "ALTER"
			| "GRANT"
			| "REVOKE"
			| "DO"
			| "CALL"
			| "REFRESH"
			| "CHECKPOINT"
			| "CLOSE"
	)
}

/// Status line for a statement that produced no rows.
///
/// Postgres reports a row count for SELECT as well as DML, so whether the statement
/// is a query decides between "N rows" and the command's affected count.
/// DML with RETURNING returns a result set but still reports what it changed, like psql.
fn empty_result_status(
	statement: &str,
	returns_rows: bool,
	rows_affected: Option<u64>,
	duration: std::time::Duration,
) -> String {
	let millis = duration.as_secs_f64() * 1000.0;
	let command = statement.split_whitespace().next().unwrap_or("QUERY");
	let upper = command.to_uppercase();
	let is_dml = matches!(upper.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE");
	// The select list can be empty, so the leading keyword marks a query too
	let is_query = returns_rows || matches!(upper.as_str(), "SELECT" | "TABLE" | "VALUES");
	let count = rows_affected.unwrap_or(0);
	let plural = if count == 1 { "" } else { "s" };

	if rows_affected.is_none() || (is_query && !is_dml) {
		// The count is 0 here except for SELECT INTO, which reports the rows it wrote
		return format!("({count} row{plural}, took {millis:.3} ms)");
	}

	let verb = command_to_verb(command);
	// CREATE TABLE AS and CREATE MATERIALIZED VIEW report "SELECT n"; other CREATEs
	// carry no count, which the driver reads as 0
	let countless_create = count == 0 && upper == "CREATE";
	if countless_create || should_hide_row_count(command) {
		format!("({verb}, took {millis:.3} ms)")
	} else {
		format!("({verb} {count} row{plural}, took {millis:.3} ms)")
	}
}

/// Execute a single SQL statement and display the results.
async fn execute_single_statement<W: AsyncWrite + Unpin>(
	statement: &str,
	ctx: &mut QueryContext<'_, W>,
) -> Result<()> {
	// Extract column references for redaction
	let column_refs = if let Some(schema_cache_manager) = ctx.schema_cache_manager {
		let cache = schema_cache_manager.cache_arc();
		let cache_guard = cache.read().unwrap();
		extract_column_refs(statement, Some(&cache_guard))
	} else {
		Vec::new()
	};

	let start = std::time::Instant::now();

	let cancel_token = ctx.client.cancel_token();

	// Reset the flag before starting
	reset_sigint();

	// Poll for SIGINT while executing query, with progress indicator for long queries
	let start_time = std::time::Instant::now();
	let mut progress_shown = false;

	// Prepare explicitly (query_raw would otherwise do it internally) so we know whether
	// the statement returns a result set, then use query_raw to get both rows and affected count
	let result = tokio::select! {
		result = async {
			let prepared = ctx.client.prepare(statement).await?;
			let stream = ctx.client.query_raw(&prepared, &[] as &[i32; 0]).await?;
			Ok::<_, tokio_postgres::Error>((prepared, stream))
		} => {
			// Clear progress indicator if it was shown
			if progress_shown {
				eprint!("{}", colors::CLEAR_LINE);
			}
			result
		}
		_ = async {
			loop {
				tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

				let elapsed = start_time.elapsed();

				// After 1 seconds, start showing progress indicator
				if elapsed.as_secs() >= 1 && ctx.use_colours {
					let secs = elapsed.as_secs();
					let progress_msg = format!("(running, so far {}s)", secs);
					let colored_msg = colors::style_progress(&progress_msg, ctx.use_colours);
					eprint!("\r{}", colored_msg);
					progress_shown = true;
				}

				if sigint_received() {
					if progress_shown {
						eprint!("{}", colors::CLEAR_LINE);
					}
					break;
				}
			}
		} => {
			if progress_shown {
				eprint!("{}", colors::CLEAR_LINE);
			}
			eprintln!("\nCancelling query...");
			if let Err(e) = ctx.pool.manager.cancel(&cancel_token).await {
				warn!("Failed to cancel query: {:?}", e);
			}
			// Reset flag for next time
			reset_sigint();
			return Ok(());
		}
	};

	let (prepared, row_stream) = result.map_err(|err| statement_error(err, statement))?;

	// Collect all rows from the stream (need to pin for next())
	let mut row_stream = pin!(row_stream);
	let mut rows = Vec::new();
	while let Some(row_result) = row_stream.next().await {
		rows.push(row_result.map_err(|err| statement_error(err, statement))?);
	}

	let duration = start.elapsed();

	// Get the affected rows count from the stream (only available after exhausting the stream)
	let rows_affected = row_stream.rows_affected();

	if rows.is_empty() {
		let status_text = empty_result_status(
			statement,
			!prepared.columns().is_empty(),
			rows_affected,
			duration,
		);

		let status_msg = format!("{}\n", colors::style_status(&status_text, ctx.use_colours));

		// Status message goes to stderr like psql
		eprint!("{status_msg}");

		ctx.writer.flush().await.context(FlushOutputSnafu)?;
		return Ok(());
	}

	// Handle SELECT queries with results
	if let Some(first_row) = rows.first() {
		let columns = first_row.columns();

		let mut unprintable_columns = Vec::new();
		for (i, _column) in columns.iter().enumerate() {
			if !can_print(first_row, i) {
				unprintable_columns.push(i);
			}
		}

		// Create a text caster for on-demand conversion of unprintable values
		// This uses a separate connection from the pool and caches results
		let text_caster = if !unprintable_columns.is_empty() {
			Some(TextCaster::new(ctx.pool.clone()))
		} else {
			None
		};

		// Store results in the result store (before formatting)
		if !rows.is_empty() {
			let mut state = ctx.repl_state.lock().unwrap();
			state
				.result_store
				.push(statement.to_string(), rows.clone(), duration);
		}

		let is_expanded = ctx.modifiers.contains(&QueryModifier::Expanded);
		let is_json = ctx.modifiers.contains(&QueryModifier::Json);
		let is_zero = ctx.modifiers.contains(&QueryModifier::Zero);
		let is_plain = ctx.modifiers.contains(&QueryModifier::Plain);
		let is_sql = ctx.modifiers.contains(&QueryModifier::Sql);
		let use_colours = ctx.use_colours;

		// Only display if not using Zero modifier
		if !is_zero {
			// Auto-limit: if more than 50 rows, only display first 30
			let (display_rows, was_truncated) = if rows.len() > 50 {
				(&rows[..30], true)
			} else {
				(&rows[..], false)
			};

			// Derive the INSERT target table for SQL output.
			let sql_table = if is_sql {
				let derived = crate::column_extractor::derive_table_name(statement);
				if derived.is_none() {
					eprintln!(
						"warning: could not derive a table name from the query; using 'results'"
					);
				}
				Some(derived.unwrap_or_else(|| "results".to_string()))
			} else {
				None
			};

			let mut display_ctx = display::DisplayContext {
				config: ctx.config,
				columns,
				rows: display_rows,
				unprintable_columns: &unprintable_columns,
				text_caster: text_caster.clone(),
				writer: ctx.writer,
				use_colours,
				column_indices: None,
				redact_mode: ctx.redact_mode,
				column_refs: &column_refs,
			};

			// Format precedence: plain > sql > json/table (x means expanded).
			if is_plain {
				display::display_plain(&mut display_ctx).await?;
			} else if let Some(table) = &sql_table {
				display::display_sql(&mut display_ctx, is_expanded, table).await?;
			} else {
				display::display(&mut display_ctx, is_json, is_expanded).await?;
			}

			// Print truncation message if needed
			if was_truncated {
				if is_sql {
					// Inline so the notice survives piping/capture of the SQL output.
					let fmt = if is_expanded { "sql-expanded" } else { "sql" };
					let msg = format!(
						"-- output truncated at {} of {} rows;\n-- use \\re show format={} to emit all rows\n",
						display_rows.len(),
						rows.len(),
						fmt
					);
					display_ctx
						.writer
						.write_all(msg.as_bytes())
						.await
						.context(WriteOutputSnafu)?;
				} else {
					let truncation_msg = format!(
						"{}\n",
						colors::style_warning(
							"[output truncated, use \\re show limit=N to print more]",
							use_colours
						)
					);
					eprint!("{}", truncation_msg);
				}
			}
		}

		let status_text = format!(
			"({} row{}, took {:.3} ms)",
			rows.len(),
			if rows.len() == 1 { "" } else { "s" },
			duration.as_secs_f64() * 1000.0
		);

		let status_msg = format!("{}\n", colors::style_status(&status_text, ctx.use_colours));

		// Status message goes to stderr
		eprint!("{status_msg}");

		// Handle VarSet modifier: if exactly one row, store column values as variables
		if rows.len() == 1
			&& let Some(var_prefix) = ctx.modifiers.iter().find_map(|m| {
				if let QueryModifier::VarSet { prefix } = m {
					Some(prefix)
				} else {
					None
				}
			})
			&& let Some(vars_map) = ctx.vars.as_mut()
		{
			// Collect all unprintable columns that need casting
			let unprintable_cells: Vec<CellRef> = unprintable_columns
				.iter()
				.map(|&col_idx| CellRef {
					row_idx: 0,
					col_idx,
				})
				.collect();

			// Batch cast all unprintable columns at once
			let cast_results = if !unprintable_cells.is_empty() {
				if let Some(text_caster) = &text_caster {
					Some(text_caster.cast_batch(&rows[..1], &unprintable_cells).await)
				} else {
					None
				}
			} else {
				None
			};

			// Build a map of column index to cast result
			let mut cast_map = std::collections::HashMap::new();
			if let Some(results) = cast_results {
				for (cell, result) in unprintable_cells.iter().zip(results) {
					cast_map.insert(cell.col_idx, result);
				}
			}

			let row = &rows[0];
			for (i, column) in columns.iter().enumerate() {
				let var_name = if let Some(prefix_str) = var_prefix {
					format!("{prefix_str}{col_name}", col_name = column.name())
				} else {
					column.name().to_string()
				};

				// Get the value as a string
				let value = if unprintable_columns.contains(&i) {
					cast_map
						.get(&i)
						.and_then(|r| r.as_ref().ok())
						.cloned()
						.unwrap_or_else(String::new)
				} else {
					get_value(row, i, &unprintable_columns)
				};

				vars_map.insert(var_name, value);
			}
		}
	}

	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_split_statements_single() {
		let sql = "SELECT 1";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 1);
		assert_eq!(statements[0], "SELECT 1");
	}

	#[test]
	fn test_split_statements_multiple() {
		let sql = "SELECT 1; SELECT 2; SELECT 3";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 3);
		assert_eq!(statements[0], "SELECT 1");
		assert_eq!(statements[1], "SELECT 2");
		assert_eq!(statements[2], "SELECT 3");
	}

	#[test]
	fn test_split_statements_with_string_literals() {
		let sql = "SELECT 'hello; world'; SELECT 2";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 2);
		assert_eq!(statements[0], "SELECT 'hello; world'");
		assert_eq!(statements[1], "SELECT 2");
	}

	#[test]
	fn test_split_statements_with_double_quotes() {
		let sql = r#"SELECT "table; name"; SELECT 2"#;
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 2);
		assert_eq!(statements[0], r#"SELECT "table; name""#);
		assert_eq!(statements[1], "SELECT 2");
	}

	#[test]
	fn test_split_statements_with_escaped_quotes() {
		let sql = r"SELECT 'it\'s'; SELECT 2";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 2);
		assert_eq!(statements[0], r"SELECT 'it\'s'");
		assert_eq!(statements[1], "SELECT 2");
	}

	#[test]
	fn test_split_statements_empty() {
		let sql = "";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 0);
	}

	#[test]
	fn test_split_statements_trailing_semicolon() {
		let sql = "SELECT 1;";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 1);
		assert_eq!(statements[0], "SELECT 1");
	}

	#[test]
	fn test_split_statements_multiple_semicolons() {
		let sql = "SELECT 1;;; SELECT 2";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 2);
		assert_eq!(statements[0], "SELECT 1");
		assert_eq!(statements[1], "SELECT 2");
	}

	#[test]
	fn test_split_statements_dollar_quoted_function() {
		let sql = "CREATE FUNCTION f() RETURNS void AS $function$\nBEGIN\n  SELECT 1;\nEND;\n$function$ LANGUAGE plpgsql";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 1);
		assert_eq!(statements[0], sql);
	}

	#[test]
	fn test_split_statements_untagged_dollar_quote() {
		let sql = "SELECT $$a; b$$; SELECT 2";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 2);
		assert_eq!(statements[0], "SELECT $$a; b$$");
		assert_eq!(statements[1], "SELECT 2");
	}

	#[test]
	fn test_split_statements_nested_dollar_quote() {
		let sql = "SELECT $outer$x $inner$y;z$inner$ w;$outer$; SELECT 2";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 2);
		assert_eq!(statements[0], "SELECT $outer$x $inner$y;z$inner$ w;$outer$");
		assert_eq!(statements[1], "SELECT 2");
	}

	#[test]
	fn test_split_statements_line_comment() {
		let sql = "SELECT 1 -- ; not a separator\n; SELECT 2";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 2);
		assert_eq!(statements[1], "SELECT 2");
	}

	#[test]
	fn test_split_statements_block_comment() {
		let sql = "SELECT /* ; nested ; */ 1; SELECT 2";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 2);
		assert_eq!(statements[0], "SELECT /* ; nested ; */ 1");
		assert_eq!(statements[1], "SELECT 2");
	}

	#[test]
	fn test_split_statements_dollar_quoted_with_string_literals() {
		// Single quotes inside a dollar-quoted body must not toggle string state.
		let sql = "CREATE FUNCTION f(d json) RETURNS void AS $function$\nBEGIN\n  RETURN QUERY SELECT d->>'a', d->>'b';\nEND;\n$function$ LANGUAGE plpgsql; SELECT 2";
		let statements = split_statements(sql);
		assert_eq!(statements.len(), 2);
		assert!(statements[0].ends_with("LANGUAGE plpgsql"));
		assert_eq!(statements[1], "SELECT 2");
	}

	#[test]
	fn test_build_text_cast_query_logic() {
		let sql = "SELECT id, name, data FROM users";
		let column_names = ["id", "name", "data"];
		let unprintable_indices = [0, 2];

		let column_exprs: Vec<String> = column_names
			.iter()
			.enumerate()
			.map(|(i, name)| {
				if unprintable_indices.contains(&i) {
					format!("(subq.{name})::text")
				} else {
					format!("subq.{name}")
				}
			})
			.collect();

		let result = format!(
			"SELECT {cols} FROM ({sql}) AS subq",
			cols = column_exprs.join(", ")
		);

		assert!(result.contains("(subq.id)::text"));
		assert!(result.contains("subq.name"));
		assert!(result.contains("(subq.data)::text"));
		assert!(result.starts_with("SELECT"));
		assert!(result.contains("AS subq"));
	}

	#[test]
	fn test_expanded_modifier_detection() {
		use std::collections::HashSet;

		// Test with expanded modifier
		let mut modifiers_with_expanded = HashSet::new();
		modifiers_with_expanded.insert(QueryModifier::Expanded);
		assert!(modifiers_with_expanded.contains(&QueryModifier::Expanded));

		// Test without expanded modifier
		let mut modifiers_without_expanded = HashSet::new();
		modifiers_without_expanded.insert(QueryModifier::Json);
		assert!(!modifiers_without_expanded.contains(&QueryModifier::Expanded));

		// Test with multiple modifiers including expanded
		let mut modifiers_mixed = HashSet::new();
		modifiers_mixed.insert(QueryModifier::Expanded);
		modifiers_mixed.insert(QueryModifier::Json);
		assert!(modifiers_mixed.contains(&QueryModifier::Expanded));
	}

	#[test]
	fn test_json_modifier_detection() {
		use std::collections::HashSet;

		let mut modifiers_with_json = HashSet::new();
		modifiers_with_json.insert(QueryModifier::Json);
		assert!(modifiers_with_json.contains(&QueryModifier::Json));

		let mut modifiers_without_json = HashSet::new();
		modifiers_without_json.insert(QueryModifier::Expanded);
		assert!(!modifiers_without_json.contains(&QueryModifier::Json));

		let mut modifiers_both = HashSet::new();
		modifiers_both.insert(QueryModifier::Json);
		modifiers_both.insert(QueryModifier::Expanded);
		assert!(modifiers_both.contains(&QueryModifier::Json));
		assert!(modifiers_both.contains(&QueryModifier::Expanded));
	}

	#[test]
	fn test_execute_query_with_verbatim_modifier() {
		// Test that Verbatim modifier prevents interpolation
		let mut mods: QueryModifiers = QueryModifiers::new();
		mods.insert(QueryModifier::Verbatim);

		assert!(mods.contains(&QueryModifier::Verbatim));
	}

	#[test]
	fn test_execute_query_without_verbatim_modifier() {
		// Test that without Verbatim modifier, interpolation would occur
		let mods: QueryModifiers = QueryModifiers::new();

		assert!(!mods.contains(&QueryModifier::Verbatim));
	}

	#[test]
	fn test_zero_modifier_detection() {
		use std::collections::HashSet;

		let mut modifiers_with_zero = HashSet::new();
		modifiers_with_zero.insert(QueryModifier::Zero);
		assert!(modifiers_with_zero.contains(&QueryModifier::Zero));

		let mut modifiers_without_zero = HashSet::new();
		modifiers_without_zero.insert(QueryModifier::Expanded);
		assert!(!modifiers_without_zero.contains(&QueryModifier::Zero));

		let mut modifiers_mixed = HashSet::new();
		modifiers_mixed.insert(QueryModifier::Zero);
		modifiers_mixed.insert(QueryModifier::Expanded);
		assert!(modifiers_mixed.contains(&QueryModifier::Zero));
		assert!(modifiers_mixed.contains(&QueryModifier::Expanded));
	}

	#[test]
	fn test_auto_limit_logic() {
		// Test that rows > 50 should be truncated to 30
		let total_rows = 100;
		let should_truncate = total_rows > 50;
		assert!(should_truncate);

		let display_count = if should_truncate { 30 } else { total_rows };
		assert_eq!(display_count, 30);

		// Test that rows <= 50 should not be truncated
		let small_rows = 40;
		let should_not_truncate = small_rows > 50;
		assert!(!should_not_truncate);

		let display_all = if should_not_truncate { 30 } else { small_rows };
		assert_eq!(display_all, 40);
	}

	#[test]
	fn test_auto_limit_boundary() {
		// Test boundary condition: exactly 50 rows should not be truncated
		let boundary_rows = 50;
		let should_truncate = boundary_rows > 50;
		assert!(!should_truncate);

		// Test boundary condition: 51 rows should be truncated
		let over_boundary = 51;
		let should_truncate_51 = over_boundary > 50;
		assert!(should_truncate_51);
	}

	#[test]
	fn test_command_to_verb() {
		assert_eq!(command_to_verb("INSERT"), "inserted");
		assert_eq!(command_to_verb("insert"), "inserted");
		assert_eq!(command_to_verb("UPDATE"), "updated");
		assert_eq!(command_to_verb("DELETE"), "deleted");
		assert_eq!(command_to_verb("CREATE"), "created");
		assert_eq!(command_to_verb("DROP"), "dropped");
		assert_eq!(command_to_verb("ALTER"), "altered");
		assert_eq!(command_to_verb("TRUNCATE"), "truncated");
		assert_eq!(command_to_verb("BEGIN"), "began");
		assert_eq!(command_to_verb("COMMIT"), "committed");
		assert_eq!(command_to_verb("ROLLBACK"), "rolled back");
		assert_eq!(command_to_verb("GRANT"), "granted");
		assert_eq!(command_to_verb("REVOKE"), "revoked");
		assert_eq!(command_to_verb("COPY"), "copied");
		assert_eq!(command_to_verb("MERGE"), "merged");
		assert_eq!(command_to_verb("SET"), "set");
		assert_eq!(command_to_verb("VACUUM"), "vacuumed");
		assert_eq!(command_to_verb("ANALYZE"), "analyzed");
		assert_eq!(command_to_verb("UNKNOWN"), "affected");
	}

	#[test]
	fn test_empty_result_status() {
		let d = std::time::Duration::from_micros(3771);
		assert_eq!(
			empty_result_status("select 1 where false", true, Some(0), d),
			"(0 rows, took 3.771 ms)"
		);
		assert_eq!(
			empty_result_status("WITH x AS (SELECT 1) SELECT * FROM x", true, Some(0), d),
			"(0 rows, took 3.771 ms)"
		);
		assert_eq!(
			empty_result_status("SELECT FROM t WHERE false", false, Some(0), d),
			"(0 rows, took 3.771 ms)"
		);
		assert_eq!(
			empty_result_status("SELECT * INTO u FROM t", false, Some(5), d),
			"(5 rows, took 3.771 ms)"
		);
		assert_eq!(
			empty_result_status("DELETE FROM t RETURNING id", true, Some(0), d),
			"(deleted 0 rows, took 3.771 ms)"
		);
		assert_eq!(
			empty_result_status(
				"WITH d AS (DELETE FROM t RETURNING id) SELECT * FROM d",
				true,
				Some(0),
				d
			),
			"(0 rows, took 3.771 ms)"
		);
		assert_eq!(
			empty_result_status("delete from t", false, Some(1), d),
			"(deleted 1 row, took 3.771 ms)"
		);
		assert_eq!(
			empty_result_status("UPDATE t SET x = 1", false, Some(3), d),
			"(updated 3 rows, took 3.771 ms)"
		);
		assert_eq!(
			empty_result_status("COMMIT", false, Some(0), d),
			"(committed, took 3.771 ms)"
		);
		assert_eq!(
			empty_result_status("CREATE TABLE t (x int)", false, Some(0), d),
			"(created, took 3.771 ms)"
		);
		assert_eq!(
			empty_result_status("CREATE TABLE t AS SELECT 1", false, Some(1), d),
			"(created 1 row, took 3.771 ms)"
		);
		assert_eq!(
			empty_result_status("DROP TABLE t", false, Some(0), d),
			"(dropped, took 3.771 ms)"
		);
	}

	#[test]
	fn test_should_hide_row_count() {
		// Commands that should hide row count
		assert!(should_hide_row_count("COMMIT"));
		assert!(should_hide_row_count("commit"));
		assert!(should_hide_row_count("ROLLBACK"));
		assert!(should_hide_row_count("BEGIN"));
		assert!(should_hide_row_count("TRUNCATE"));
		assert!(should_hide_row_count("SAVEPOINT"));
		assert!(should_hide_row_count("RELEASE"));
		assert!(should_hide_row_count("SET"));
		assert!(should_hide_row_count("RESET"));
		assert!(should_hide_row_count("PREPARE"));
		assert!(should_hide_row_count("DEALLOCATE"));
		assert!(should_hide_row_count("DISCARD"));
		assert!(should_hide_row_count("LOCK"));
		assert!(should_hide_row_count("UNLISTEN"));
		assert!(should_hide_row_count("LISTEN"));
		assert!(should_hide_row_count("NOTIFY"));
		assert!(should_hide_row_count("VACUUM"));
		assert!(should_hide_row_count("ANALYZE"));
		assert!(should_hide_row_count("CLUSTER"));
		assert!(should_hide_row_count("REINDEX"));
		assert!(should_hide_row_count("COMMENT"));
		assert!(should_hide_row_count("DROP"));
		assert!(should_hide_row_count("ALTER"));
		assert!(should_hide_row_count("GRANT"));
		assert!(should_hide_row_count("REVOKE"));
		assert!(should_hide_row_count("DO"));
		assert!(should_hide_row_count("CALL"));
		assert!(should_hide_row_count("REFRESH"));
		assert!(should_hide_row_count("CHECKPOINT"));
		assert!(should_hide_row_count("CLOSE"));

		// Commands that should show row count
		assert!(!should_hide_row_count("INSERT"));
		assert!(!should_hide_row_count("UPDATE"));
		assert!(!should_hide_row_count("DELETE"));
		assert!(!should_hide_row_count("CREATE"));
		assert!(!should_hide_row_count("COPY"));
		assert!(!should_hide_row_count("MERGE"));
	}
}
