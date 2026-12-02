pub use bestool_canopy as canopy;
pub use bestool_canopy::Redacted;

pub mod check;
#[cfg(feature = "daemon")]
pub mod checks;
#[cfg(feature = "daemon")]
pub mod heal;
pub mod host;
#[cfg(feature = "daemon")]
pub mod local_http;
#[cfg(feature = "daemon")]
pub mod mobile_usage;
#[cfg(feature = "daemon")]
pub mod msupply;
#[cfg(feature = "daemon")]
pub mod ownership;
#[cfg(feature = "daemon")]
pub mod progress;
#[cfg(feature = "daemon")]
pub mod runtime;
pub mod server_info;
pub mod stat;
#[cfg(feature = "daemon")]
pub mod store;
#[cfg(feature = "daemon")]
pub mod subject;
#[cfg(feature = "daemon")]
pub mod sweep;
#[cfg(feature = "daemon")]
pub mod sweep_cache;
#[cfg(feature = "daemon")]
pub mod tupaia;

#[cfg(feature = "daemon")]
pub use runtime::{CertificateSource, Compute, Duty, HttpRuntime, ServiceRuntime, TamanuDuty};
pub use stat::{MetricsSnapshot, Stat, StatKind, StatusCounts};
#[cfg(feature = "daemon")]
pub use store::{CheckStore, Lifetime};
#[cfg(feature = "daemon")]
pub use subject::{ApplicationKind, HostedScope, Subject, TamanuScope};
#[cfg(feature = "daemon")]
pub use sweep::{
	ClusterConnection, Error as SweepError, SweepCluster, SweepResult, SweepTamanu, SweepTargets,
	discover_sweep_targets, overall_from_payload, perform_sweep, resolve_sweep_targets,
};

/// The version of the alertd library
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What alertd identifies as on outbound requests.
///
/// Carries this crate's version rather than the calling binary's, so the
/// identity tracks the checks rather than whatever ships them. The daemon
/// builds its clients with it; canopy sets its own User-Agent, so this applies
/// to alertd's other requests.
pub const USER_AGENT: &str = concat!("bestool-alertd/", env!("CARGO_PKG_VERSION"));

#[cfg(test)]
mod tests {
	use super::{USER_AGENT, VERSION};

	/// The daemon builds its HTTP clients from this, and it lives here rather
	/// than in the binary so it carries the checks crate's version. Rebuilding
	/// it from the binary's own `CARGO_PKG_VERSION` would silently change what
	/// alertd identifies as.
	#[test]
	fn user_agent_carries_this_crates_version() {
		assert_eq!(USER_AGENT, format!("bestool-alertd/{VERSION}"));
	}
}
