use std::{
	fs::File,
	iter,
	path::{Path, PathBuf},
};

use bes_errors::{Result, one_line};
use blake3::Hasher;
use clap::Parser;
use merkle_hash::{Algorithm, MerkleTree, bytes_to_hex};
use snafu::{OptionExt as _, ResultExt as _, whatever};
use tracing::{debug, instrument};

use super::Context;

/// Checksum files and folders.
///
/// This uses the BLAKE3 algorithm and expects digests to be prefixed by `b3:` to be future-proof.
#[derive(Debug, Clone, Parser)]
pub struct HashArgs {
	/// Paths to files and/or folders to compute a checksum for.
	///
	/// One path will generate one checksum.
	#[arg(required = true)]
	pub paths: Vec<PathBuf>,

	/// Digests to check the generated ones against.
	///
	/// Must be provided in the same order as the inputs.
	#[arg(long = "check")]
	pub checks: Vec<String>,

	/// Print just the hashes, not the filenames.
	#[arg(short, long)]
	pub no_filenames: bool,
}

pub async fn run(args: HashArgs, _ctx: Context) -> Result<()> {
	let HashArgs {
		paths,
		checks,
		no_filenames,
	} = args;

	let mut mismatches = 0;

	for (path, check) in paths
		.into_iter()
		.zip(checks.into_iter().map(Some).chain(iter::repeat(None)))
	{
		debug!(?path, ?check, "process a path");

		let is_file = match path.metadata() {
			Ok(metadata) => match metadata.file_type() {
				ft if ft.is_file() => true,
				ft if ft.is_dir() => false,
				_ => {
					eprintln!("{path:?}\tnot a good file to hash");
					continue;
				}
			},
			Err(err) => {
				eprintln!("{path:?}\tcannot open path: {}", one_line(&err));
				continue;
			}
		};

		match if is_file {
			hash_file(&path)
		} else {
			hash_folder(&path)
		} {
			Err(err) => {
				eprintln!("{path:?}\thashing {path:?}: {}", one_line(&err));
				mismatches += 1;
			}
			Ok(hash) => {
				if !no_filenames {
					print!("{}\t", path.display());
				}
				print!("{hash}");

				if let Some(check) = check {
					let check = check.trim();
					if check == hash {
						println!("\tOK");
					} else {
						println!("\tMISMATCH!");
						mismatches += 1;
					}
				} else {
					println!();
				}
			}
		}
	}

	if mismatches > 0 {
		whatever!("one or more mismatches");
	}

	Ok(())
}

#[instrument(level = "debug")]
fn hash_folder(path: &Path) -> Result<String> {
	debug!(?path, "computing checksum for dir");
	let tree = MerkleTree::builder(
		path.to_str()
			.with_whatever_context(|| format!("bad path: {path:?}"))?,
	)
	.algorithm(Algorithm::Blake3)
	.hash_names(true)
	.build()
	.whatever_context("merkletree error")?;
	Ok(format!("b3:{}", bytes_to_hex(tree.root.item.hash)))
}

#[instrument(level = "debug")]
fn hash_file(path: &Path) -> Result<String> {
	let file = File::open(path).whatever_context("opening file")?;
	let mut hasher = Hasher::new();
	hasher.update_reader(file).whatever_context("in blake3")?;
	let hash = hasher.finalize();
	Ok(format!("b3:{}", hash.to_hex()))
}
