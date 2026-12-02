use rustyline::{
	Config, Editor,
	error::ReadlineError,
	history::{History as HistoryTrait, MemHistory},
};
use snafu::{ResultExt as _, Snafu};

use crate::audit::Audit;

#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("setting up the OTS prompt"))]
	CreatePrompt { source: ReadlineError },
	#[snafu(display("OTS prompt interrupted"))]
	Interrupted,
	#[snafu(display("OTS is required for write mode"))]
	Required,
	#[snafu(display("reading the OTS"))]
	ReadOts { source: ReadlineError },
}

/// Prompt for an over-the-shoulder supervisor, recalling the ones named before.
///
/// The names come from the context records the session already read to build
/// its recall set, so naming a supervisor never waits on the store.
pub fn prompt_for_ots(audit: &Audit) -> Result<String, Error> {
	let ots_history = audit.supervisors();

	let mut rl: Editor<(), MemHistory> = Editor::with_history(
		Config::builder()
			.auto_add_history(false)
			.history_ignore_dups(true)
			.unwrap()
			.build(),
		MemHistory::new(),
	)
	.context(CreatePromptSnafu)?;

	for ots_value in ots_history.iter().rev() {
		let _ = rl.history_mut().add(ots_value);
	}

	loop {
		match rl.readline("OTS? ") {
			Ok(line) => {
				let trimmed = line.trim();
				if trimmed.is_empty() {
					eprintln!("OTS is required for write mode");
					continue;
				}
				return Ok(trimmed.to_string());
			}
			Err(ReadlineError::Interrupted) => return InterruptedSnafu.fail(),
			Err(ReadlineError::Eof) => return RequiredSnafu.fail(),
			Err(err) => return Err(err).context(ReadOtsSnafu),
		}
	}
}
