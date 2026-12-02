use bes_errors::Result;
use bestool_tamanu::config::load_config_as_object;
use clap::Parser;
use snafu::{ResultExt as _, whatever};

use crate::actions::{
	Context,
	tamanu::{TamanuArgs, find_tamanu},
};

/// Find and print the current Tamanu config.
///
/// Alias: c
#[derive(Debug, Clone, Parser)]
pub struct ConfigArgs {
	/// Package to look at
	///
	/// If not provided, will look first for central then facility package.
	#[arg(short, long)]
	pub package: Option<String>,

	/// Print compact JSON instead of pretty
	#[arg(short, long)]
	pub compact: bool,

	/// Print null if key not found
	#[arg(short = 'n', long)]
	pub or_null: bool,

	/// Path to a subkey
	#[arg(short, long)]
	pub key: Option<String>,

	/// If the value is a string, print it directly (without quotes)
	#[arg(short, long)]
	pub raw: bool,
}

pub async fn run(args: ConfigArgs, ctx: Context) -> Result<()> {
	let (_, root) = find_tamanu(ctx.require::<TamanuArgs>()).await?;

	let config = load_config_as_object(&root, args.package.as_deref())
		.whatever_context("loading the Tamanu config")?;

	let value = if let Some(key) = &args.key {
		let mut value = &config;
		for part in key.split('.') {
			value = match value.get(part) {
				Some(value) => value,
				None if args.or_null => &serde_json::Value::Null,
				None => whatever!("key not found: {:?}", key),
			};
		}
		value
	} else {
		&config
	};

	println!(
		"{}",
		match (args, value.as_str()) {
			(ConfigArgs { raw: true, .. }, Some(string)) => {
				string.into()
			}
			(ConfigArgs { compact: true, .. }, _) => {
				serde_json::to_string(&value).whatever_context("serialising the config")?
			}
			_ => serde_json::to_string_pretty(&value).whatever_context("serialising the config")?,
		}
	);

	Ok(())
}
