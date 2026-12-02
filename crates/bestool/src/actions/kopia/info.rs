use std::process::Stdio;

use bes_errors::Result;
use clap::Parser;
use snafu::ResultExt as _;

use super::{KopiaArgs, common::kopia_binary};
use crate::actions::Context;

/// Show kopia repository connection status.
///
/// Wraps `kopia repository status`. Useful as a quick check that the
/// configured repository is reachable and we're connected.
#[derive(Debug, Clone, Parser)]
pub struct InfoArgs {}

pub async fn run(_args: InfoArgs, ctx: Context) -> Result<()> {
	let kopia = ctx.require::<KopiaArgs>();
	let bin = kopia_binary(kopia)?;

	let status = std::process::Command::new(&bin)
		.args(["repository", "status"])
		.env("KOPIA_CHECK_FOR_UPDATES", "false")
		.stdin(Stdio::inherit())
		.stdout(Stdio::inherit())
		.stderr(Stdio::inherit())
		.status()
		.with_whatever_context(|_| format!("invoking {}", bin.display()))?;

	if !status.success() {
		std::process::exit(status.code().unwrap_or(1));
	}

	Ok(())
}
