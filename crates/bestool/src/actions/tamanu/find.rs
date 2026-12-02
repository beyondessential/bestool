use bes_errors::Result;
use bestool_tamanu::roots;
use clap::Parser;
use snafu::{ResultExt as _, whatever};

use crate::actions::Context;

use super::TamanuArgs;

/// Find Tamanu installations.
#[derive(Debug, Clone, Parser)]
pub struct FindArgs {
	/// Return this many entries
	#[arg(long, short = 'n')]
	pub count: Option<usize>,

	/// Sort ascending.
	#[arg(long)]
	pub asc: bool,

	/// With version.
	///
	/// Print parsed version information for each root.
	#[arg(long)]
	pub with_version: bool,
}

pub async fn run(args: FindArgs, ctx: Context) -> Result<()> {
	let tamanu = ctx.require::<TamanuArgs>();
	let mut versions = if let Some(root) = tamanu.root.as_ref() {
		if let Some(version) = roots::version_of_root(root)
			.whatever_context("reading the version of the explicit root")?
		{
			vec![(
				version,
				root.canonicalize()
					.whatever_context("resolving the explicit root")?,
			)]
		} else {
			whatever!("no version found in explicit root {root:?}");
		}
	} else {
		roots::find_versions().whatever_context("finding Tamanu installs")?
	};

	if args.asc {
		versions.reverse();
	}

	if let Some(count) = args.count {
		versions.truncate(count);
	}

	for (version, root) in versions {
		if args.with_version {
			println!("[{version}] {}", root.display());
		} else {
			println!("{}", root.display());
		}
	}

	Ok(())
}
