//! The settings alertd gives a cluster to archive with, and applying them.

// spec: WARC

use std::{path::Path, time::Duration};

use super::cluster::{Observed, Source};
use crate::actions::canopy::backup::method::DEFAULT_ARCHIVE_TIMEOUT;

/// The shell command that succeeds without doing anything.
#[cfg(unix)]
pub const NO_OP_COMMAND: &str = "true";
#[cfg(not(unix))]
pub const NO_OP_COMMAND: &str = "exit /b 0";

/// What the archiving settings should be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Desired {
	/// `archive_command`.
	pub command: String,
	/// `archive_timeout` in seconds, or `None` for postgres's default.
	pub timeout: Option<u64>,
}

/// The settings for a cluster that is not named: nothing is archived, and
/// postgres switches segments only when it has to.
pub fn disabled() -> Desired {
	Desired {
		command: NO_OP_COMMAND.to_owned(),
		timeout: None,
	}
}

/// The settings for a named cluster: each segment goes to the daemon, and a
/// quiet server switches segments every `timeout`, or every five minutes where
/// the definition sets none.
pub fn enabled(executable: &Path, timeout: Option<Duration>) -> Desired {
	Desired {
		command: handoff_command(executable),
		timeout: Some(timeout.unwrap_or(DEFAULT_ARCHIVE_TIMEOUT).as_secs()),
	}
}

/// The `archive_command` that hands a segment to the daemon.
///
/// Postgres runs it through `/bin/sh` or `cmd.exe`, so the binary's path is
/// quoted for that shell and a path with spaces, such as one under `Program
/// Files`, reaches bestool whole. `%p` is the segment's path, and a literal `%`
/// in the binary's path is doubled so postgres leaves it alone.
pub fn handoff_command(executable: &Path) -> String {
	let executable = executable.to_string_lossy().replace('%', "%%");
	#[cfg(unix)]
	{
		format!("{} alertd wal-archive '%p'", sh_quote(&executable))
	}
	#[cfg(not(unix))]
	{
		// cmd.exe drops the first and last quote of a command that starts with
		// one and holds more, so the whole command is wrapped in another pair.
		format!("\"{} alertd wal-archive \"%p\"\"", cmd_quote(&executable))
	}
}

/// Quote for `/bin/sh`: single quotes, with any in the text closed, escaped and
/// reopened.
#[cfg_attr(
	not(unix),
	expect(dead_code, reason = "only the Unix command is shell-quoted")
)]
fn sh_quote(text: &str) -> String {
	format!("'{}'", text.replace('\'', r"'\''"))
}

/// Quote for `cmd.exe`: double quotes. A path can't hold one on Windows.
#[cfg_attr(
	unix,
	expect(dead_code, reason = "only the Windows command is cmd-quoted")
)]
fn cmd_quote(text: &str) -> String {
	format!("\"{}\"", text.replace('"', ""))
}

/// A string as a postgres escape string literal, whatever
/// `standard_conforming_strings` says.
fn literal(text: &str) -> String {
	format!("E'{}'", text.replace('\\', r"\\").replace('\'', "''"))
}

/// The statements that bring a cluster's settings to `desired`.
///
/// `archive_mode` is turned on once and never off, as it takes a restart to
/// change either way. Only what differs is written, so a cluster already as
/// desired is touched by nothing, and a reload is asked for only after a change.
pub fn statements(observed: &Observed, desired: &Desired) -> Vec<String> {
	let mut statements = Vec::new();
	let ours = |source: &Source| *source == Source::AutoConf;

	let mode = &observed.archive_mode;
	if mode.value != "always" && (mode.value != "on" || !ours(&mode.source)) {
		statements.push("ALTER SYSTEM SET archive_mode = 'on'".to_owned());
	}
	if observed.archive_command.value != desired.command || !ours(&observed.archive_command.source)
	{
		statements.push(format!(
			"ALTER SYSTEM SET archive_command = {}",
			literal(&desired.command)
		));
	}
	match desired.timeout {
		Some(secs) => {
			if observed.archive_timeout.value != format!("{secs}")
				|| !ours(&observed.archive_timeout.source)
			{
				statements.push(format!("ALTER SYSTEM SET archive_timeout = {secs}"));
			}
		}
		None => {
			if ours(&observed.archive_timeout.source) {
				statements.push("ALTER SYSTEM RESET archive_timeout".to_owned());
			}
		}
	}
	statements
}

/// Apply [`statements`] over `client`, then reload the cluster's
/// configuration. Returns whether anything was changed.
///
/// An error is what postgres said in refusing, such as to a role without the
/// right to `ALTER SYSTEM`, in its own words.
pub async fn apply(
	client: &tokio_postgres::Client,
	observed: &Observed,
	desired: &Desired,
) -> Result<bool, String> {
	let statements = statements(observed, desired);
	if statements.is_empty() {
		return Ok(false);
	}
	for statement in &statements {
		client
			.batch_execute(statement)
			.await
			.map_err(|err| say(&err))?;
	}
	client
		.query_one("SELECT pg_reload_conf()", &[])
		.await
		.map_err(|err| say(&err))?;
	Ok(true)
}

fn say(err: &tokio_postgres::Error) -> String {
	match err.as_db_error() {
		Some(db) => db.message().to_owned(),
		None => err.to_string(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::alertd::wal_archive::cluster::Setting;

	fn setting(value: &str, source: Source) -> Setting {
		Setting {
			value: value.into(),
			source,
			pending_restart: false,
		}
	}

	fn observed() -> Observed {
		Observed {
			system_identifier: 1,
			major_version: 16,
			segment_size: 16 << 20,
			port: 5432,
			timeline: 1,
			position: None,
			wal_level: "replica".into(),
			standby: false,
			archive_mode: setting("off", Source::Default),
			archive_command: setting("", Source::Default),
			archive_library: setting("", Source::Default),
			archive_timeout: setting("0", Source::Default),
			running: true,
		}
	}

	#[cfg(unix)]
	#[test]
	fn the_handoff_command_quotes_the_binary_for_sh() {
		assert_eq!(
			handoff_command(Path::new("/usr/bin/bestool")),
			"'/usr/bin/bestool' alertd wal-archive '%p'"
		);
		assert_eq!(
			handoff_command(Path::new("/opt/my tools/it's 100%/bestool")),
			r"'/opt/my tools/it'\''s 100%%/bestool' alertd wal-archive '%p'"
		);
	}

	#[test]
	fn sh_quoting_survives_a_round_trip_through_sh() {
		for text in [
			"plain",
			"with space",
			"it's",
			"a'b'c",
			"$HOME `x` \"q\" \\ ;&|",
		] {
			let output = std::process::Command::new("/bin/sh")
				.args(["-c", &format!("printf %s {}", sh_quote(text))])
				.output()
				.unwrap();
			assert_eq!(String::from_utf8(output.stdout).unwrap(), text);
		}
	}

	#[test]
	fn cmd_quoting_wraps_in_double_quotes() {
		assert_eq!(
			cmd_quote(r"C:\Program Files\bestool\bestool.exe"),
			r#""C:\Program Files\bestool\bestool.exe""#
		);
		assert_eq!(cmd_quote(r#"a"b"#), r#""ab""#);
	}

	#[test]
	fn literals_escape_quotes_and_backslashes() {
		assert_eq!(literal("it's"), "E'it''s'");
		assert_eq!(literal(r"C:\x"), r"E'C:\\x'");
		assert_eq!(literal("%p"), "E'%p'");
	}

	#[test]
	fn the_disabled_settings_do_nothing_and_use_postgress_timeout() {
		let desired = disabled();
		assert_eq!(desired.command, NO_OP_COMMAND);
		assert_eq!(desired.timeout, None);
	}

	#[test]
	fn the_timeout_comes_from_the_definition_or_five_minutes() {
		let exe = Path::new("/usr/bin/bestool");
		assert_eq!(enabled(exe, None).timeout, Some(300));
		assert_eq!(
			enabled(exe, Some(Duration::from_secs(60))).timeout,
			Some(60)
		);
	}

	#[test]
	fn a_fresh_cluster_gets_all_three_settings() {
		let statements = statements(&observed(), &disabled());
		assert_eq!(
			statements,
			vec![
				"ALTER SYSTEM SET archive_mode = 'on'".to_owned(),
				format!("ALTER SYSTEM SET archive_command = E'{NO_OP_COMMAND}'"),
			]
		);
	}

	#[test]
	fn a_cluster_already_as_desired_gets_nothing() {
		let mut o = observed();
		o.archive_mode = setting("on", Source::AutoConf);
		o.archive_command = setting(NO_OP_COMMAND, Source::AutoConf);
		assert!(statements(&o, &disabled()).is_empty());
	}

	#[test]
	fn enabling_changes_only_the_command_and_the_timeout() {
		let mut o = observed();
		o.archive_mode = setting("on", Source::AutoConf);
		o.archive_command = setting(NO_OP_COMMAND, Source::AutoConf);
		let desired = enabled(Path::new("/usr/bin/bestool"), None);
		let statements = statements(&o, &desired);
		assert_eq!(statements.len(), 2);
		assert!(statements[0].starts_with("ALTER SYSTEM SET archive_command = E'"));
		assert_eq!(statements[1], "ALTER SYSTEM SET archive_timeout = 300");
	}

	#[test]
	fn disabling_resets_the_timeout_and_leaves_archive_mode_on() {
		let mut o = observed();
		o.archive_mode = setting("on", Source::AutoConf);
		o.archive_command = setting(
			"'/usr/bin/bestool' alertd wal-archive '%p'",
			Source::AutoConf,
		);
		o.archive_timeout = setting("300", Source::AutoConf);
		let statements = statements(&o, &disabled());
		assert_eq!(
			statements,
			vec![
				format!("ALTER SYSTEM SET archive_command = E'{NO_OP_COMMAND}'"),
				"ALTER SYSTEM RESET archive_timeout".to_owned(),
			]
		);
	}

	#[test]
	fn a_changed_definition_timeout_is_applied() {
		let mut o = observed();
		o.archive_mode = setting("on", Source::AutoConf);
		let desired = enabled(Path::new("/usr/bin/bestool"), Some(Duration::from_secs(60)));
		o.archive_command = setting(&desired.command, Source::AutoConf);
		o.archive_timeout = setting("300", Source::AutoConf);
		assert_eq!(
			statements(&o, &desired),
			vec!["ALTER SYSTEM SET archive_timeout = 60".to_owned()]
		);
	}

	#[test]
	fn an_archive_mode_of_always_is_left_alone() {
		let mut o = observed();
		o.archive_mode = setting("always", Source::AutoConf);
		o.archive_command = setting(NO_OP_COMMAND, Source::AutoConf);
		assert!(statements(&o, &disabled()).is_empty());
	}
}
