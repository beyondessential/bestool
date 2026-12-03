//! Continuous WAL archiving for the clusters the `postgresql` backup
//! definitions name: preparing each cluster, handing its segments to the
//! archive Canopy names, and reporting where each stands.

// spec: WARC

mod archiver;
mod cluster;
mod conf;
mod connect;
mod handoff;
mod manager;
mod report;
mod settings;

pub use handoff::WalArchiveTask;
pub use manager::WalArchiver;
