use std::{borrow::Cow, error::Error as StdError, fmt, ops::Range};

use annotate_snippets::{
	AnnotationKind, Group, Level, Renderer, Snippet, normalize_untrusted_str, renderer::DecorStyle,
};
use tokio_postgres::error::{DbError, Error, ErrorPosition};

use crate::pool::PgError;

/// A PostgreSQL database error, with the query it came from when known.
///
/// `Display` renders the server's fields and, when the query and the error position are known, a
/// snippet of the query with the position marked. It uses no terminal styling; see
/// [`PgDatabaseError::styled`] for an interactive terminal.
#[derive(Clone, Debug)]
pub struct PgDatabaseError {
	message: String,
	hint: Option<String>,
	query: Option<QueryPosition>,
	severity: String,
	code: String,
	detail: Option<String>,
	where_clause: Option<String>,
	schema: Option<String>,
	table: Option<String>,
	column: Option<String>,
	datatype: Option<String>,
	constraint: Option<String>,
	file: Option<String>,
	line: Option<u32>,
	routine: Option<String>,
}

#[derive(Clone, Debug)]
struct QueryPosition {
	query: String,
	/// Byte offset of the character the error points at, or the query's length when it points
	/// past the end.
	offset: usize,
}

impl QueryPosition {
	/// From the server's 1-based character position.
	fn new(query: &str, position: u32) -> Self {
		let index = usize::try_from(position)
			.unwrap_or(usize::MAX)
			.saturating_sub(1);
		let offset = query
			.char_indices()
			.nth(index)
			.map_or(query.len(), |(offset, _)| offset);
		Self {
			query: query.to_owned(),
			offset,
		}
	}

	/// The character at the offset, or an empty span at a line end so the caret stays on its line.
	fn span(&self) -> Range<usize> {
		let len = self.query[self.offset..]
			.chars()
			.next()
			.filter(|c| !matches!(c, '\n' | '\r'))
			.map_or(0, char::len_utf8);
		self.offset..self.offset + len
	}
}

impl PgDatabaseError {
	/// Create a PgDatabaseError from a tokio-postgres DbError
	pub fn from_db_error(db_error: &DbError, query: Option<&str>) -> Self {
		let query = match (query, db_error.position()) {
			(Some(query), Some(ErrorPosition::Original(position))) => {
				Some(QueryPosition::new(query, *position))
			}
			_ => None,
		};

		Self {
			message: db_error.message().to_string(),
			hint: db_error.hint().map(|s| s.to_string()),
			query,
			severity: db_error
				.parsed_severity()
				.map(|s| format!("{:?}", s))
				.unwrap_or_else(|| db_error.severity().to_string()),
			code: db_error.code().code().to_string(),
			detail: db_error.detail().map(|s| s.to_string()),
			where_clause: db_error.where_().map(|s| s.to_string()),
			schema: db_error.schema().map(|s| s.to_string()),
			table: db_error.table().map(|s| s.to_string()),
			column: db_error.column().map(|s| s.to_string()),
			datatype: db_error.datatype().map(|s| s.to_string()),
			constraint: db_error.constraint().map(|s| s.to_string()),
			file: db_error.file().map(|s| s.to_string()),
			line: db_error.line(),
			routine: db_error.routine().map(|s| s.to_string()),
		}
	}

	/// Renders the error with ANSI styling, for an interactive terminal.
	pub fn styled(&self) -> StyledPgDatabaseError<'_> {
		StyledPgDatabaseError(self)
	}

	fn render(&self, f: &mut fmt::Formatter<'_>, renderer: &Renderer) -> fmt::Result {
		// The renderer normalises the title and the snippet it lays out, but not a level's name,
		// and the severity falls back to the server's own text when it does not parse.
		let severity = normalize_untrusted_str(&self.severity);
		let mut group = Group::with_title(
			Level::ERROR
				.with_name(severity.as_str())
				.primary_title(self.message.as_str()),
		);
		if let Some(query) = &self.query {
			group = group.element(
				Snippet::source(query.query.as_str()).annotation(
					AnnotationKind::Primary
						.span(query.span())
						.label("error here"),
				),
			);
		}
		// The renderer normalises the title and the snippet it lays out, but not a help message.
		if let Some(hint) = self.hint.as_deref().map(normalize_untrusted_str) {
			group = group.element(Level::HELP.message(hint));
		}
		f.write_str(renderer.render(&[group]).trim_end())?;

		// The lines below are written past the renderer, which normalises only what it lays out
		// itself, so they are normalised here. They are all the server's own text, and a server
		// echoes identifiers from the query back in them, so without this a hostile server (or a
		// snippet carrying an identifier someone else chose) could drive an operator's terminal
		// with escape sequences.
		write!(f, "\n  Code: {}", normalize_untrusted_str(&self.code))?;
		let fields = [
			("Detail", &self.detail),
			("Where", &self.where_clause),
			("Schema", &self.schema),
			("Table", &self.table),
			("Column", &self.column),
			("Datatype", &self.datatype),
			("Constraint", &self.constraint),
		];
		for (name, value) in fields {
			if let Some(value) = value {
				write!(f, "\n  {name}: {}", normalize_untrusted_str(value))?;
			}
		}
		if let Some(file) = &self.file {
			write!(f, "\n  Source: {}", normalize_untrusted_str(file))?;
			if let Some(line) = self.line {
				write!(f, ":{}", line)?;
			}
			if let Some(routine) = &self.routine {
				write!(f, " in {}", normalize_untrusted_str(routine))?;
			}
		}

		Ok(())
	}
}

impl fmt::Display for PgDatabaseError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		self.render(f, &Renderer::plain())
	}
}

impl StdError for PgDatabaseError {}

/// A [`PgDatabaseError`] rendered with ANSI styling; see [`PgDatabaseError::styled`].
#[derive(Clone, Copy, Debug)]
pub struct StyledPgDatabaseError<'a>(&'a PgDatabaseError);

impl fmt::Display for StyledPgDatabaseError<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		self.0
			.render(f, &Renderer::styled().decor_style(DecorStyle::Unicode))
	}
}

/// Whether [`format_error_chain`] styles its output for a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rendering {
	Plain,
	Styled,
}

/// Finds the database error in an error's chain of causes.
///
/// Returns the first [`PgDatabaseError`] in the chain, or builds one from the first
/// `tokio_postgres` database error, with `query` as the query it came from.
pub fn find_database_error<'a>(
	error: &'a (dyn StdError + 'static),
	query: Option<&str>,
) -> Option<Cow<'a, PgDatabaseError>> {
	std::iter::successors(Some(error), |&err| err.source()).find_map(|err| {
		if let Some(pg_error) = err.downcast_ref::<PgDatabaseError>() {
			return Some(Cow::Borrowed(pg_error));
		}
		let db_error = err
			.downcast_ref::<Error>()
			.and_then(Error::as_db_error)
			.or_else(|| err.downcast_ref::<DbError>())?;
		Some(Cow::Owned(PgDatabaseError::from_db_error(db_error, query)))
	})
}

/// Format any error for display, rendering a database error in its chain in full.
///
/// When the chain holds a database error (see [`find_database_error`]), that error is rendered
/// with its query snippet. Otherwise the chain is rendered on one line.
pub fn format_error_chain(
	error: &(dyn StdError + 'static),
	query: Option<&str>,
	rendering: Rendering,
) -> String {
	match (find_database_error(error, query), rendering) {
		(Some(pg_error), Rendering::Plain) => pg_error.to_string(),
		(Some(pg_error), Rendering::Styled) => pg_error.styled().to_string(),
		(None, _) => bes_errors::one_line(error).to_string(),
	}
}

/// Format a `mobc::Error<PgError>` Error for display
pub fn format_mobc_error(error: &mobc::Error<PgError>, query: Option<&str>) -> String {
	match error {
		mobc::Error::Inner(error) => format_error_chain(error, query, Rendering::Plain),
		error => error.to_string(),
	}
}

/// Format a tokio-postgres Error for display
pub fn format_db_error(error: &Error, query: Option<&str>) -> String {
	format_error_chain(error, query, Rendering::Plain)
}

/// Format any error for display
pub fn format_error(error: &dyn std::fmt::Debug) -> String {
	format!("{:?}", error)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn test_format_db_error_with_real_error() {
		// This test requires DATABASE_URL to be set
		let database_url = std::env::var("DATABASE_URL")
			.unwrap_or_else(|_| "postgresql://localhost/postgres".to_string());

		let (client, connection) = tokio_postgres::connect(&database_url, tokio_postgres::NoTls)
			.await
			.expect("Failed to connect to database");

		tokio::spawn(async move {
			if let Err(e) = connection.await {
				eprintln!("Connection error: {}", e);
			}
		});

		// Execute a query that will definitely fail with a syntax error
		let result = client.query("SELECT 1+;", &[]).await;

		assert!(result.is_err(), "Query should have failed");

		let error = result.unwrap_err();
		let formatted = format_db_error(&error, Some("SELECT 1+;"));

		// Check that the formatted error contains expected information
		assert!(formatted.contains("ERROR") || formatted.contains("syntax error"));
		assert!(formatted.contains("Code:"));

		println!("Formatted error:\n{}", formatted);
	}

	#[test]
	fn test_pg_database_error_display() {
		let error = PgDatabaseError {
			message: "syntax error at end of input".to_string(),
			hint: Some("Check your SQL syntax".to_string()),
			query: None,
			severity: "ERROR".to_string(),
			code: "42601".to_string(),
			detail: Some("The query ended unexpectedly".to_string()),
			where_clause: None,
			schema: None,
			table: Some("users".to_string()),
			column: None,
			datatype: None,
			constraint: None,
			file: Some("parser.c".to_string()),
			line: Some(123),
			routine: Some("parse_query".to_string()),
		};

		let output = format!("{}", error);
		assert!(output.contains("ERROR: syntax error at end of input"));
		assert!(output.contains("Code: 42601"));
		assert!(output.contains("Detail: The query ended unexpectedly"));
		assert!(output.contains("Table: users"));
		assert!(output.contains("= help: Check your SQL syntax"));
		assert!(output.contains("Source: parser.c:123 in parse_query"));
	}

	#[test]
	fn test_pg_database_error_minimal() {
		let error = PgDatabaseError {
			message: "column does not exist".to_string(),
			hint: None,
			query: None,
			severity: "ERROR".to_string(),
			code: "42703".to_string(),
			detail: None,
			where_clause: None,
			schema: None,
			table: None,
			column: None,
			datatype: None,
			constraint: None,
			file: None,
			line: None,
			routine: None,
		};

		let output = format!("{}", error);
		assert!(output.contains("ERROR: column does not exist"));
		assert!(output.contains("Code: 42703"));
		// Should not contain optional fields
		assert!(!output.contains("Detail:"));
		assert!(!output.contains("help:"));
		assert!(!output.contains("Source:"));
	}

	#[tokio::test]
	async fn test_complete_error_output() {
		// This test demonstrates the complete error output with all fields
		let database_url = std::env::var("DATABASE_URL")
			.unwrap_or_else(|_| "postgresql://localhost/postgres".to_string());

		let (client, connection) = tokio_postgres::connect(&database_url, tokio_postgres::NoTls)
			.await
			.expect("Failed to connect to database");

		tokio::spawn(async move {
			if let Err(e) = connection.await {
				eprintln!("Connection error: {}", e);
			}
		});

		// Test 1: Syntax error
		let result = client.query("SELECT 1+;", &[]).await;
		if let Err(e) = result
			&& let Some(db_error) = e.as_db_error()
		{
			let pg_error = PgDatabaseError::from_db_error(db_error, Some("SELECT 1+;"));
			let output = format!("{}", pg_error);
			println!("=== Syntax Error Output ===\n{}", output);
			assert!(output.contains("Code:"));
			assert!(output.contains("Position:") || output.contains("Source:"));
		}

		// Test 2: Column does not exist
		let result = client.query("SELECT nonexistent FROM pg_class", &[]).await;
		if let Err(e) = result
			&& let Some(db_error) = e.as_db_error()
		{
			let pg_error =
				PgDatabaseError::from_db_error(db_error, Some("SELECT nonexistent FROM pg_class"));
			let output = format!("{}", pg_error);
			println!("=== Column Error Output ===\n{}", output);
			assert!(output.contains("Code:"));
		}
	}

	fn error_at(query: &str, position: u32) -> PgDatabaseError {
		PgDatabaseError {
			message: "syntax error".to_string(),
			hint: Some("check the query".to_string()),
			query: Some(QueryPosition::new(query, position)),
			severity: "Error".to_string(),
			code: "42601".to_string(),
			detail: None,
			where_clause: None,
			schema: None,
			table: None,
			column: None,
			datatype: None,
			constraint: None,
			file: None,
			line: None,
			routine: None,
		}
	}

	fn rendered(lines: &[&str]) -> String {
		lines.join("\n")
	}

	/// A server echoes identifiers from the query back in its message and fields, so an operator
	/// printing an error must not have their terminal driven by whoever chose those identifiers.
	#[test]
	fn control_characters_from_the_server_are_neutralised() {
		let mut error = error_at("SELECT \u{1b}[2Jx;", 8);
		error.message = "column \u{1b}[2J does not exist".to_string();
		error.hint = Some("try \u{1b}]0;pwned\u{7}".to_string());
		error.code = "42\u{1b}03".to_string();
		error.detail = Some("detail \u{1b}[31m".to_string());
		error.constraint = Some("c\u{1b}[7m".to_string());
		error.file = Some("parse\u{1b}.c".to_string());
		error.routine = Some("r\u{1b}x".to_string());
		error.severity = "Err\u{1b}[2Kor".to_string();

		let plain = error.to_string();
		assert!(
			!plain.contains('\u{1b}') && !plain.contains('\u{7}'),
			"escapes survived the plain rendering: {plain:?}"
		);

		// The styled rendering emits its own ANSI, so only the server's sequences are checked.
		let styled = error.styled().to_string();
		for escape in ["\u{1b}[2J", "\u{1b}]0;", "\u{1b}[31m", "\u{1b}[7m", "\u{7}"] {
			assert!(
				!styled.contains(escape),
				"{escape:?} survived the styled rendering: {styled:?}"
			);
		}
	}

	#[test]
	fn snippet_single_line() {
		assert_eq!(
			error_at("SELECT 1+;", 10).to_string(),
			rendered(&[
				"Error: syntax error",
				"  |",
				"1 | SELECT 1+;",
				"  |          ^ error here",
				"  |",
				"  = help: check the query",
				"  Code: 42601",
			])
		);
	}

	#[test]
	fn snippet_multi_line() {
		assert_eq!(
			error_at("SELECT\n  1,\n  frm pg_class;", 15).to_string(),
			rendered(&[
				"Error: syntax error",
				"  |",
				"3 |   frm pg_class;",
				"  |   ^ error here",
				"  |",
				"  = help: check the query",
				"  Code: 42601",
			])
		);
	}

	#[test]
	fn snippet_at_a_line_end() {
		assert_eq!(
			error_at("SELECT\n  1,\n  frm pg_class;", 7).to_string(),
			rendered(&[
				"Error: syntax error",
				"  |",
				"1 | SELECT",
				"  |       ^ error here",
				"  |",
				"  = help: check the query",
				"  Code: 42601",
			])
		);
	}

	#[test]
	fn snippet_past_the_end() {
		assert_eq!(
			error_at("SELECT 1+", 100).to_string(),
			rendered(&[
				"Error: syntax error",
				"  |",
				"1 | SELECT 1+",
				"  |          ^ error here",
				"  |",
				"  = help: check the query",
				"  Code: 42601",
			])
		);
	}

	#[test]
	fn snippet_non_ascii() {
		assert_eq!(
			error_at("SELECT 'ā日本' + é;", 16).to_string(),
			rendered(&[
				"Error: syntax error",
				"  |",
				"1 | SELECT 'ā日本' + é;",
				"  |                  ^ error here",
				"  |",
				"  = help: check the query",
				"  Code: 42601",
			])
		);
	}

	#[test]
	fn snippet_empty_query() {
		assert_eq!(
			error_at("", 1).to_string(),
			rendered(&[
				"Error: syntax error",
				"  |",
				"1 |",
				"  | ^ error here",
				"  |",
				"  = help: check the query",
				"  Code: 42601",
			])
		);
	}

	#[test]
	fn styled_rendering_uses_ansi() {
		let error = error_at("SELECT 1+;", 10);
		let styled = error.styled().to_string();
		assert!(styled.contains('\u{1b}'));
		assert!(styled.contains("error here"));
		assert!(!error.to_string().contains('\u{1b}'));
	}

	#[test]
	fn finds_a_database_error_in_the_chain() {
		#[derive(Debug, snafu::Snafu)]
		#[snafu(display("running the query"))]
		struct RunQuery {
			source: PgDatabaseError,
		}

		let error = RunQuery {
			source: error_at("SELECT 1+;", 10),
		};
		let found = find_database_error(&error, None).expect("database error in chain");
		assert_eq!(found.code, "42601");
		assert_eq!(
			format_error_chain(&error, None, Rendering::Plain),
			error_at("SELECT 1+;", 10).to_string()
		);
	}

	#[test]
	fn formats_other_errors_on_one_line() {
		let error = crate::pool::Error::Connect {
			source: PgError::Tls {
				source: rustls::Error::General("no roots".into()),
			},
		};
		assert_eq!(
			format_error_chain(&error, None, Rendering::Plain),
			"connecting to the database: tls: unexpected error: no roots"
		);
	}
}
