use std::{io::SeekFrom, path::Path};

use bes_errors::Result;
use clap::{Parser, Subcommand};
use fs4::tokio::AsyncFileExt;
use snafu::{OptionExt as _, ResultExt as _};
use ssh_key::{PublicKey, authorized_keys::AuthorizedKeys};
use tokio::{
	fs::{File, OpenOptions, create_dir_all, try_exists},
	io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
};
use tracing::{debug, info, warn};

use super::Context;

/// SSH helpers.
#[derive(Debug, Clone, Parser)]
pub struct SshArgs {
	/// SSH subcommand
	#[command(subcommand)]
	pub action: SshAction,
}

#[derive(Debug, Clone, Subcommand)]
pub enum SshAction {
	AddKey(AddKeyArgs),
}

pub async fn run(args: SshArgs, mut ctx: Context) -> Result<()> {
	let action = args.action.clone();
	ctx.provide(args);
	match action {
		SshAction::AddKey(subargs) => add_key(subargs, ctx).await,
	}
}

/// Add a public key to the current user's authorized_keys file.
///
/// On Unix, this is equivalent to `echo 'public key' >> ~/.ssh/authorized_keys`, except that this
/// command will check public keys are well-formed and will never accidentally overwrite the file.
///
/// On Windows, this behaves differently whether the current user is a regular user or an
/// administrator, as the file that needs to be written is different. Additionally, it will ensure
/// that file ACLs are correct when used for administrators.
///
/// This tool will obtain an exclusive lock on the file to prevent concurrent modification, which
/// could result in a loss of data. It will also check the validity of the file before writing it.
#[derive(Debug, Clone, Parser)]
pub struct AddKeyArgs {
	/// SSH public key to add.
	///
	/// Multiple keys may be provided, which will behave the same as calling this command
	/// multiple times with each different key.
	///
	/// Keys that already exist are automatically excluded so they're not written twice.
	#[arg(required = true)]
	pub keys: Vec<String>,
}

pub async fn add_key(args: AddKeyArgs, _ctx: Context) -> Result<()> {
	let AddKeyArgs { keys } = args;

	info!("checking public keys are well-formed");
	let mut valid_keys = keys
		.iter()
		.map(|key| {
			PublicKey::from_openssh(key)
				.with_whatever_context(|_| format!("parsing public key: {key}"))
		})
		.collect::<Result<Vec<PublicKey>>>()?;

	let filepath = match (is_root(), cfg!(windows)) {
		(true, true) => Path::new(r"C:\ProgramData\ssh\administrators_authorized_keys").into(),
		(true, false) => Path::new("/root/.ssh/authorized_keys").into(),
		(false, _) => dirs::home_dir()
			.whatever_context("can't find home directory")?
			.join(".ssh")
			.join("authorized_keys"),
	};
	info!(?filepath, "determined location of authorized_keys file");

	if !try_exists(&filepath)
		.await
		.with_whatever_context(|_| format!("checking for {}", filepath.display()))?
	{
		if let Some(dir) = filepath.parent() {
			create_dir_all(dir)
				.await
				.with_whatever_context(|_| format!("creating {}", dir.display()))?;
		}
		File::create(&filepath)
			.await
			.with_whatever_context(|_| format!("creating {}", filepath.display()))?;
		info!(?filepath, "created empty authorized_keys file");
	}

	#[cfg(windows)]
	if is_root() {
		duct::cmd!(
			"icacls.exe",
			&filepath,
			"/inheritance:r",
			"/grant",
			"Administrators:F",
			"/grant",
			"SYSTEM:F"
		)
		.run()
		.whatever_context("setting permissions on the authorized_keys file")?;
		info!("set proper permissions on file");
	}

	debug!("open and lock file");
	let mut file = OpenOptions::new()
		.read(true)
		.write(true)
		.open(&filepath)
		.await
		.with_whatever_context(|_| format!("opening {}", filepath.display()))?;
	file.lock()
		.whatever_context("failed to obtain exclusive lock")?;

	let mut data = String::new();
	let bytes = file
		.read_to_string(&mut data)
		.await
		.whatever_context("reading the authorized_keys file")?;
	debug!(bytes, "read file");

	let parser = AuthorizedKeys::new(&data);
	for entry in parser {
		let entry = entry.whatever_context("authorized_keys file is invalid")?;
		debug!("excluding already-present keys from input");
		valid_keys.retain(|key| key != entry.public_key());
	}

	if valid_keys.is_empty() {
		warn!("all input keys are already in authorized_keys");
		return Ok(());
	}

	if !data.ends_with('\n') && !data.is_empty() {
		data.push('\n');
	}

	for key in valid_keys {
		data.push_str(&key.to_openssh().whatever_context("encoding public key")?);
		data.push('\n');
	}

	let parser = AuthorizedKeys::new(&data);
	for entry in parser {
		entry.whatever_context(
			"something went really wrong: new authorized_keys file is invalid, not writing it",
		)?;
	}

	file.seek(SeekFrom::Start(0))
		.await
		.whatever_context("rewinding the authorized_keys file")?;
	file.set_len(0)
		.await
		.whatever_context("truncating the authorized_keys file")?;
	file.write_all(data.as_bytes())
		.await
		.whatever_context("writing the authorized_keys file")?;
	info!(bytes = data.len(), "wrote new file");

	debug!("unlock file");
	file.unlock()
		.whatever_context("unlocking the authorized_keys file")?;

	Ok(())
}

#[must_use]
fn is_root() -> bool {
	privilege::user::privileged()
}
