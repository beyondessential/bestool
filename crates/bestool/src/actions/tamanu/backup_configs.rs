use std::{
	fs::{File, create_dir_all},
	io::{self, copy},
	path::{Path, PathBuf},
};

use algae_cli::keys::KeyArgs;
use bes_errors::Result;
use clap::Parser;
use snafu::ResultExt as _;
use tracing::{debug, error, warn};
use walkdir::WalkDir;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use bestool_tamanu::config::{TamanuConfig, find_config_dir, load_config};

use crate::{
	actions::{
		Context,
		tamanu::{
			TamanuArgs,
			backup::{Then, process_backup},
			find_tamanu,
		},
	},
	now_time,
};

/// Packages that may carry config under `root/packages/<name>/config/`.
/// Both are tried so the backup picks up whichever is actually installed
/// without needing to commit to a "this is a central / facility" detection.
const TAMANU_PACKAGES: &[&str] = &["central-server", "facility-server"];

/// Backup local Tamanu-related config files to a zip archive.
///
/// The output will be written to a file "{current_datetime}-{host_name}.config.zip".
///
/// If `--key` or `--key-file` is provided, the backup file will be encrypted. Note that this is
/// done by first writing the plaintext backup file to disk, then encrypting, and finally deleting
/// the original. That effectively requires double the available disk space, and the plaintext file
/// is briefly available on disk. This limitation may be lifted in the future.
#[derive(Debug, Clone, Parser)]
pub struct BackupConfigsArgs {
	/// The destination directory the output will be written to.
	#[cfg_attr(windows, arg(long, default_value = r"C:\Backup\Config"))]
	#[cfg_attr(not(windows), arg(long, default_value = "/opt/tamanu-backup/config"))]
	pub write_to: PathBuf,

	/// The file path to copy the written backup.
	///
	/// The backup will stay as is in "write_to".
	#[arg(long)]
	pub then_copy_to: Option<PathBuf>,

	/// Delete backups and copies that are older than N days.
	///
	/// Only files with the `.config.zip` or the `.config.zip.age` extensions
	/// are deleted. Subfolders are not recursed into.
	///
	/// If this option is not provided, a single backup is taken and no
	/// deletions are executed.
	///
	/// Backup deletion always occurs after the backup is taken, so that if the
	/// process fails for some reason, existing (presumed valid) backups remain.
	///
	/// If `--then-copy-to` is provided, also deletes backup files there.
	#[arg(long)]
	pub keep_days: Option<u16>,

	#[arg(long, hide = true)]
	pub test_skip_caddy: bool,

	#[command(flatten)]
	pub key: KeyArgs,
}

fn zip_options() -> SimpleFileOptions {
	SimpleFileOptions::default()
		.unix_permissions(0o644)
		.compression_method(CompressionMethod::Stored)
}

fn add_file_impl(zip: &mut ZipWriter<&mut File>, path: &Path, name: &Path) -> Result<()> {
	debug!("trying to store file {path:?} at {name:?}");
	let mut file = File::open(path)
		.inspect_err(|err| {
			if err.kind() == io::ErrorKind::NotFound {
				debug!("skipping {path:?} because it doesn't exist");
			} else {
				warn!("skipping {path:?} because {err}");
			}
		})
		.with_whatever_context(|_| format!("opening {path:?}"))?;

	zip.start_file_from_path(name, zip_options())
		.with_whatever_context(|_| format!("starting {name:?} in the archive"))?;

	let bytes = copy(&mut file, zip).with_whatever_context(|_| format!("zipping {path:?}"))?;
	debug!(?bytes, "zipped file {path:?} at {name:?}");

	Ok(())
}

fn add_file(
	zip: &mut ZipWriter<&mut File>,
	path: impl AsRef<Path>,
	name: impl AsRef<Path>,
) -> bool {
	let path = path.as_ref();
	let name = name.as_ref();
	add_file_impl(zip, path, name).is_ok_and(|_| true)
}

fn add_dir(
	zip: &mut ZipWriter<&mut File>,
	path: impl AsRef<Path>,
	at: impl AsRef<Path>,
) -> Result<bool> {
	let path = path.as_ref();
	let at = at.as_ref();
	debug!("trying to store dir {path:?} at {at:?}");
	if !path.exists() {
		debug!("skipping {path:?} because it doesn't exist");
		return Ok(false);
	}

	let mut success = false;
	for entry in WalkDir::new(path).follow_links(true) {
		let entry = match entry {
			Ok(e) => e,
			Err(err) => {
				warn!("skipping an entry in {path:?} because {err}");
				continue;
			}
		};

		let zip_path = if let Ok(file_path) = entry.path().strip_prefix(path) {
			at.join(file_path)
		} else {
			error!(
				"file at {:?} is not within search, this should be impossible, skipping",
				entry.path()
			);
			continue;
		};

		if entry.file_type().is_dir() {
			debug!("creating {zip_path:?} dir entry");
			zip.add_directory_from_path(zip_path, zip_options())
				.whatever_context("writing directory entry failed, which is fatal")?;
			continue;
		} else if !entry.file_type().is_file() {
			debug!("skipping {zip_path:?} because it's not a file");
			continue;
		}

		success = add_file(zip, entry.path(), &zip_path);
	}

	Ok(success)
}

fn make_backup_filename(config: &TamanuConfig) -> PathBuf {
	let output_date = now_time().strftime("%Y-%m-%d_%H%M");
	let output_name = config
		.canonical_host_name
		.as_ref()
		.and_then(|url| url.host_str())
		.unwrap_or("localhost");

	format!("{output_date}-{output_name}.config.zip").into()
}

pub async fn run(args: BackupConfigsArgs, ctx: Context) -> Result<()> {
	create_dir_all(&args.write_to).whatever_context("creating dest dir")?;

	let (_, root) = find_tamanu(ctx.require::<TamanuArgs>()).await?;
	// Load config without forcing a specific package: load_config tries each
	// package directory in order and picks the first that exists. Combined
	// with the now-broader `is_facility()` detection, this avoids the old
	// `find_package` filesystem walk (which doesn't work for container-based
	// Linux deployments where there's no `packages/` dir at all).
	let config = load_config(&root, None).whatever_context("loading the Tamanu config")?;

	let output = Path::new(&args.write_to).join(make_backup_filename(&config));

	let mut file = std::fs::File::create_new(&output)
		.with_whatever_context(|_| format!("opening file {output:?}"))?;

	let mut zip = ZipWriter::new(&mut file);

	if !args.test_skip_caddy {
		let mut got_caddy = add_dir(&mut zip, "/etc/caddy", "caddy")?;
		if !got_caddy {
			got_caddy = add_file(&mut zip, r"C:\Caddy\Caddyfile", "caddy/Caddyfile");
		}
		if !got_caddy {
			got_caddy = add_file(&mut zip, r"C:\Caddy\Caddyfile.txt", "caddy/Caddyfile");
		}
		if !got_caddy {
			error!("could not find a caddy to backup");
		}
	};

	add_dir(&mut zip, "/etc/tamanu", "etc-tamanu")?;

	add_file(&mut zip, root.join("pm2.config.cjs"), "pm2.config.cjs");
	add_dir(&mut zip, root.join("alerts"), "alerts/version")?;
	add_dir(&mut zip, r"C:\Tamanu\alerts", "alerts/global")?;
	// Back up whichever package config dirs exist on this host. We don't try
	// to commit to "this is a facility / central" here — both could in
	// principle be present on a host that's been re-roled, and there's no
	// cost to archiving both if both directories are populated.
	for package in TAMANU_PACKAGES {
		if let Some(path) = find_config_dir(&root, Some(package), ".") {
			add_dir(&mut zip, path, package)?;
		}
	}

	zip.finish().whatever_context("finalising archive")?;

	file.sync_all().whatever_context("fsyncing zip file")?;

	process_backup(
		output,
		&args.write_to,
		args.then_copy_to.as_deref().map(|path| Then {
			copy_to: path,
			split: None,
		}),
		args.keep_days,
		".config.zip",
		args.key,
	)
	.await?;

	Ok(())
}
