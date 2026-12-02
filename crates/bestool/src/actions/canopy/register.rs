use std::path::PathBuf;

use algae_cli::passphrases::PassphraseArgs;
use bes_errors::Result;
use bestool_canopy::{enrolment, registration};
use clap::Parser;
use snafu::ResultExt as _;
use tracing::debug;

use crate::actions::Context;

/// Enrol this machine as a Canopy server.
///
/// An operator first creates the server record in Canopy, which hands back an
/// encrypted enrollment ticket plus a separate passphrase (shared out of band).
/// This command decrypts the ticket, then claims the pre-created server over
/// mTLS by proving the machine holds the private key behind the certificate it
/// presents. On success the device key, server id, device id, and api url are
/// stored in the machine-bound encrypted registration.
#[derive(Debug, Clone, Parser)]
pub struct RegisterArgs {
	/// Encrypted enrollment ticket from Canopy.
	///
	/// Copy-paste the whole `bestool canopy register <ticket>` line Canopy
	/// shows you. The ticket is encrypted, so it's safe to pass on the command
	/// line. If omitted, the ticket is read from stdin.
	pub ticket: Option<String>,

	/// Directory holding the encrypted canopy registration.
	///
	/// Defaults to the platform's machine-global config directory
	/// (`/etc/bestool`, or `%ProgramData%\bestool` on Windows).
	#[arg(long, value_name = "DIR")]
	pub config: Option<PathBuf>,

	#[command(flatten)]
	#[allow(missing_docs, reason = "don't interfere with clap")]
	pub passphrase: PassphraseArgs,
}

pub async fn run(args: RegisterArgs, _ctx: Context) -> Result<()> {
	let RegisterArgs {
		ticket,
		config,
		passphrase,
	} = args;

	let dir = config.clone().unwrap_or_else(registration::default_dir);
	// Elevate now if we can't write the registration — before prompting for a
	// passphrase, and before the enrollment token is consumed over the network.
	super::ensure_writable_or_reexec(&dir)?;

	let ticket = match ticket {
		Some(t) => t,
		None => super::read_stdin("ticket")?,
	};

	// Fail fast on an obviously-invalid ticket before prompting for a passphrase,
	// so the operator isn't asked for a secret that can't decrypt anything.
	enrolment::check_ticket(&ticket).whatever_context("checking the enrolment ticket")?;
	let pass = passphrase
		.require()
		.await
		.whatever_context("reading the registration passphrase")?;

	// A prior registration is fine to enrol over: enrolment always mints a fresh
	// identity, and the old one is only replaced once the new enrolment has
	// succeeded, so a bad ticket never strands a working registration. Stash it to
	// log the transition (canopy has no remote deregister endpoint, so the old
	// device id can only be cleaned up locally).
	let previous = super::load_registration(config.as_deref())
		.await
		.whatever_context("reading existing canopy registration")?;
	if let Some(prev) = &previous {
		debug!(
			previous_server_id = ?prev.server_id,
			previous_device_id = ?prev.device_id,
			"a registration already exists; it will be replaced once the new one succeeds"
		);
	}

	let registration = enrolment::enrol(&ticket, pass, crate::http::client_builder)
		.await
		.whatever_context("enrolling with canopy")?;
	registration::store_in(&dir, &registration)
		.await
		.whatever_context("storing canopy registration")?;

	// The new registration is stored and confirmed, so it's safe to tear down the
	// old enrolment's leftovers. Only local cleanup exists — canopy has no remote
	// deregister — and the encrypted registration just written is the source of
	// truth, so this only clears the legacy identity stores that would otherwise
	// let the daemon re-seed the old key.
	if previous.is_some() {
		for item in super::clear_legacy_identity(&dir.join("tags.json")).await {
			debug!("cleared prior identity: {item}");
		}
	}

	println!("Enrolled with Canopy.");
	if let Some(server_id) = &registration.server_id {
		println!("  server id: {server_id}");
	}
	if let Some(device_id) = &registration.device_id {
		println!("  device id: {device_id}");
	}

	// Pick up the new identity in the running daemon without waiting for the
	// next manual restart.
	super::restart_daemon_for_registration_change().await;
	Ok(())
}
