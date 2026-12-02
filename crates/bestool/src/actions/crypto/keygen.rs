pub use algae_cli::cli::keygen::{self, KeygenArgs};
use bes_errors::Result;

use crate::actions::Context;

pub async fn run(args: KeygenArgs, _ctx: Context) -> Result<()> {
	keygen::run(args).await
}
