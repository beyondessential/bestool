//! `bestool canopy kopia`: run an arbitrary kopia command against the
//! canopy-managed repository.
//!
//! Fetches short-lived credentials for a backup type and purpose, connects
//! kopia to the repository through the loopback proxy, and execs the kopia
//! arguments that follow `--` with the operator's own stdio. Useful for
//! inspection and maintenance (`snapshot list`, `content stats`, `maintenance
//! run`, …) without hand-wiring credentials.

use std::path::PathBuf;

use bes_errors::Result;
use bestool_canopy::{TargetOutcome, schema::BackupPurpose};
use bestool_kopia::{
	CacheProfile, RunAs, S3KopiaEnv, build_kopia_command_with_s3,
	canopy::{RotationRetry, connect_repo, spawn_proxy, transient_config_dir},
	find_kopia_binary,
};
use clap::{Parser, ValueEnum};
use snafu::{OptionExt as _, ResultExt as _, whatever};

use super::backup::{base_url_of, build_client, load_registration};
use crate::actions::Context;

/// Run a kopia command against Canopy's repository.
///
/// Everything after `--` is passed to kopia verbatim; its output and exit
/// status are the kopia command's own.
#[derive(Debug, Clone, Parser)]
pub struct KopiaArgs {
	/// The backup type whose credentials to use.
	#[arg(long = "type", value_name = "TYPE")]
	pub backup_type: String,

	/// Credential scope: read-only `restore`, or write-without-delete `backup`.
	#[arg(long, value_enum, default_value_t = Purpose::Restore)]
	pub purpose: Purpose,

	/// Override the registration directory.
	#[arg(long, value_name = "DIR")]
	pub config: Option<PathBuf>,

	/// The kopia arguments to run (everything after `--`).
	#[arg(
		trailing_var_arg = true,
		allow_hyphen_values = true,
		value_name = "KOPIA_ARGS"
	)]
	pub args: Vec<String>,
}

/// Which credential scope to request from Canopy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Purpose {
	/// Read-only credentials.
	Restore,
	/// Write-without-delete credentials.
	Backup,
}

impl From<Purpose> for BackupPurpose {
	fn from(purpose: Purpose) -> Self {
		match purpose {
			Purpose::Restore => BackupPurpose::Restore,
			Purpose::Backup => BackupPurpose::Backup,
		}
	}
}

pub async fn run(args: KopiaArgs, _ctx: Context) -> Result<()> {
	if args.args.is_empty() {
		whatever!("no kopia command given; pass the kopia arguments after `--`");
	}

	let reg = load_registration(args.config.as_deref())
		.await?
		.whatever_context("not registered with canopy; run `bestool canopy register` first")?;
	let server_id = reg
		.server_id
		.clone()
		.whatever_context("registration has no server id")?;
	let client = build_client(base_url_of(&reg)?, reg.device_key.as_deref()).await?;

	let target = match TargetOutcome::from_result(
		RotationRetry::default()
			.run("backup target", || client.backup_target())
			.await,
	)
		.whatever_context("fetching the backup target")?
	{
		TargetOutcome::Ready(target) => target,
		TargetOutcome::Dormant => {
			whatever!("device is not authorised for this backup repository")
		}
	};

	// The proxy serves for the whole command; held in scope to the end. A fresh
	// run id per invocation lets canopy correlate this session's credential issues.
	let proxy = spawn_proxy(
		client.clone(),
		args.backup_type.clone(),
		args.purpose.into(),
		&target.region,
		uuid::Uuid::new_v4(),
		RotationRetry::default(),
	)
	.await?;
	let config_dir = transient_config_dir()?;
	let config_path = config_dir.path().join("repository.config");
	let s3env = S3KopiaEnv {
		password: &target.repo_password.0,
		config_path: &config_path,
	};
	let kopia = find_kopia_binary(None).whatever_context("could not find the kopia binary")?;
	connect_repo(
		&kopia,
		&s3env,
		&target,
		&proxy.endpoint(),
		&server_id,
		RunAs::CurrentUser,
		CacheProfile::Restore,
	)
	.await?;

	let mut cmd = build_kopia_command_with_s3(&kopia, &s3env, RunAs::CurrentUser)
		.whatever_context("building the kopia command")?;
	cmd.args(&args.args);
	let status = tokio::process::Command::from(cmd)
		.status()
		.await
		.whatever_context("running kopia")?;
	if !status.success() {
		whatever!("kopia exited with {status}");
	}
	Ok(())
}
