//! Keeping each cluster's archiving settings, and what is known of it, as they
//! should be.

// spec: WARC

use std::{
	collections::{BTreeMap, BTreeSet, HashMap},
	path::PathBuf,
	sync::Arc,
};

use bestool_alertd::{ClusterConnection, SweepCluster};
use bestool_canopy::{
	schema::{ArchiveState, WalArchiveReport},
	wal_archive::{ClusterRecord, state_dir},
};
use jiff::Timestamp;
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, info, warn};

use super::{
	archiver::Archivers,
	cluster::{self, Cluster, Observed},
	connect::{self, Pools},
	report, settings,
};
use crate::actions::canopy::backup::{
	config::{self, BackupDef},
	method::Method,
	postgresql::{control::ControlData, resolve},
};

/// What the last reconcile found, for the sweep and the status push.
#[derive(Clone, Default)]
pub struct Snapshot {
	/// One entry per cluster a definition names, or `None` where the definitions
	/// couldn't be read, so the push leaves the set as Canopy has it.
	pub reports: Option<Vec<WalArchiveReport>>,
	/// The clusters as Postgres applications of the sweep.
	pub clusters: Vec<SweepCluster>,
}

/// A cluster the daemon will take a segment of.
#[derive(Debug, Clone)]
pub struct Known {
	pub system_identifier: String,
	pub data_dir: PathBuf,
	pub base_backup_type: String,
	pub named: bool,
}

/// A control file read, and when the file last changed.
struct ControlCache {
	modified: std::time::SystemTime,
	control: ControlData,
}

#[derive(Default)]
struct Inner {
	pools: Pools,
	controls: HashMap<PathBuf, ControlCache>,
	/// Why postgres last refused each cluster's settings, by system identifier.
	refused: BTreeMap<String, String>,
}

/// Prepares the clusters the backup definitions name, and turns their archiving
/// on and off as Canopy says.
pub struct WalArchiver {
	/// Where the records of prepared clusters are kept.
	pub(super) dir: PathBuf,
	/// Serialises reconciling, which reads and writes the records and the
	/// clusters' settings.
	reconcile: Mutex<Inner>,
	/// Serialises changes to the records outside of reconciling.
	records: Mutex<()>,
	pub(super) snapshot: RwLock<Snapshot>,
	pub(super) known: RwLock<Vec<Known>>,
	pub(super) archivers: Archivers,
	/// Uploads under way, so a second request for the same file joins the first.
	pub(super) flights: Mutex<HashMap<PathBuf, tokio::sync::broadcast::Sender<serde_json::Value>>>,
}

impl WalArchiver {
	pub fn new() -> Arc<Self> {
		Self::in_dir(state_dir())
	}

	pub(super) fn in_dir(dir: PathBuf) -> Arc<Self> {
		Arc::new(Self {
			dir,
			reconcile: Mutex::new(Inner::default()),
			records: Mutex::new(()),
			snapshot: RwLock::new(Snapshot::default()),
			known: RwLock::new(Vec::new()),
			archivers: Archivers::default(),
			flights: Mutex::new(HashMap::new()),
		})
	}

	/// What the last reconcile found.
	pub async fn snapshot(&self) -> Snapshot {
		self.snapshot.read().await.clone()
	}

	/// Record which clusters Canopy names, as a status response gave them, and
	/// bring each cluster's settings to match.
	///
	/// A cluster the response leaves out is turned off, however it came to be
	/// left out.
	pub async fn apply(&self, named: &[String]) {
		{
			let _records = self.records.lock().await;
			for mut record in ClusterRecord::read_all_in(&self.dir) {
				let now_named = named.contains(&record.system_identifier);
				if record.named != now_named {
					info!(
						system_identifier = %record.system_identifier,
						named = now_named,
						"Canopy changed whether this cluster is archived"
					);
					record.named = now_named;
					if let Err(err) = record.write_in(&self.dir) {
						warn!("could not record the cluster's archiving state: {err}");
					}
				}
			}
		}
		self.archivers.retain(named).await;
		self.reconcile().await;
	}

	/// Read the definitions and bring every cluster they name, and every cluster
	/// whose definition has gone, to the settings it should have.
	pub async fn reconcile(&self) {
		let mut inner = self.reconcile.lock().await;
		let snapshot = match config::load_dir(&config::backups_dir()).await {
			Ok(definitions) => self.reconcile_definitions(&mut inner, &definitions).await,
			Err(err) => {
				warn!(
					"could not read the backup definitions, leaving WAL archiving as it is: {}",
					bes_errors::one_line(&err)
				);
				Snapshot::default()
			}
		};
		*self.snapshot.write().await = snapshot;
	}

	async fn reconcile_definitions(
		&self,
		inner: &mut Inner,
		definitions: &[BackupDef],
	) -> Snapshot {
		let clusters = cluster::clusters(definitions);
		let unresolved = definitions
			.iter()
			.filter(|definition| matches!(definition.method, Method::Postgresql(_)))
			.count()
			> clusters
				.iter()
				.map(|cluster| cluster.types.len())
				.sum::<usize>();

		let records: BTreeMap<String, ClusterRecord> = ClusterRecord::read_all_in(&self.dir)
			.into_iter()
			.map(|record| (record.system_identifier.clone(), record))
			.collect();

		let mut reports = Vec::new();
		let mut sweep_clusters = Vec::new();
		let mut known = Vec::new();
		let mut seen = BTreeSet::new();
		for cluster in &clusters {
			let Some(found) = self.reconcile_cluster(inner, cluster, &records).await else {
				continue;
			};
			seen.insert(found.record.system_identifier.clone());
			known.push(Known {
				system_identifier: found.record.system_identifier.clone(),
				data_dir: cluster.data_dir.clone(),
				base_backup_type: cluster.base_backup_type().to_owned(),
				named: found.record.named,
			});
			sweep_clusters.push(found.sweep);
			reports.push(found.report);
		}

		// A definition that couldn't be resolved might be the one a record is for,
		// so nothing is taken out of archiving on a sweep that couldn't tell.
		if !unresolved {
			for (id, record) in &records {
				if !seen.contains(id) {
					self.release(inner, record).await;
				}
			}
		}

		inner.pools.retain(
			&clusters
				.iter()
				.map(|c| c.data_dir.clone())
				.collect::<Vec<_>>(),
		);
		*self.known.write().await = known;

		Snapshot {
			reports: Some(reports),
			clusters: sweep_clusters,
		}
	}

	/// Bring one cluster to the settings it should have and say where it stands.
	/// `None` where the cluster can't be read at all, which contributes nothing.
	async fn reconcile_cluster(
		&self,
		inner: &mut Inner,
		cluster: &Cluster,
		records: &BTreeMap<String, ClusterRecord>,
	) -> Option<Found> {
		let control = control_of(inner, cluster).await?;
		let id = control.system_identifier.to_string();
		let files = cluster.file_settings();
		let port = cluster::port(cluster, &files);
		let connection = connect::connection(cluster, port, &files);
		let pool = match &connection {
			Some(connection) => inner.pools.pool(&cluster.data_dir, connection).await,
			None => None,
		};

		let mut record = records.get(&id).cloned().unwrap_or_else(|| ClusterRecord {
			system_identifier: id.clone(),
			data_dir: cluster.data_dir.clone(),
			port,
			prepared: false,
			named: false,
			state: None,
			last_archived: None,
		});
		record.data_dir = cluster.data_dir.clone();
		record.port = port;

		let mut observed = observe(cluster, &control, &files, port, pool.as_ref()).await;
		let mut reason = cluster::not_ready_reason(
			cluster,
			&observed,
			inner.refused.get(&id).map(String::as_str),
		);

		if reason.is_none()
			&& observed.running
			&& let Some(pool) = &pool
			&& let Ok(client) = pool.get().await
		{
			let desired = if record.named {
				settings::enabled(&executable(), cluster.config.archive_timeout)
			} else {
				settings::disabled()
			};
			match settings::apply(&client, &observed, &desired).await {
				Ok(changed) => {
					inner.refused.remove(&id);
					record.prepared = true;
					if changed {
						info!(%id, named = record.named, "set the cluster's archiving settings");
						observed = observe(cluster, &control, &files, port, Some(pool)).await;
					}
				}
				Err(refusal) => {
					warn!(%id, "postgres refused the archiving settings: {refusal}");
					inner.refused.insert(id.clone(), refusal);
					reason = cluster::not_ready_reason(
						cluster,
						&observed,
						inner.refused.get(&id).map(String::as_str),
					);
				}
			}
		}

		let state = cluster::state(reason.as_deref(), record.named, &observed);
		record.state = Some(state_name(state).to_owned());
		if records.get(&id) != Some(&record) {
			let _records = self.records.lock().await;
			if let Err(err) = record.write_in(&self.dir) {
				warn!("could not record the cluster's archiving state: {err}");
			}
		}

		let report = report::report(
			cluster,
			&observed,
			state,
			reason,
			report::last_archived(Some(&record)),
		);
		Some(Found {
			sweep: SweepCluster {
				port,
				connection,
				pool,
			},
			report,
			record,
		})
	}

	/// Turn archiving off for a cluster no definition names any longer, and
	/// forget it.
	async fn release(&self, inner: &mut Inner, record: &ClusterRecord) {
		if record.prepared {
			// The definition that said how to reach it is gone, so it is reached
			// the way any cluster without a URL is: over its socket, as postgres.
			let connection = connection_by_port(record);
			let pool = match &connection {
				Some(connection) => inner.pools.pool(&record.data_dir, connection).await,
				None => None,
			};
			let Some(pool) = pool else {
				debug!(
					id = %record.system_identifier,
					"cannot reach a cluster whose definition is gone to turn its archiving off yet"
				);
				return;
			};
			let Ok(client) = pool.get().await else {
				return;
			};
			let observed = match release_view(&client, record).await {
				Some(observed) => observed,
				None => return,
			};
			match settings::apply(&client, &observed, &settings::disabled()).await {
				Ok(_) => info!(
					id = %record.system_identifier,
					"turned archiving off for a cluster no definition names"
				),
				Err(err) => {
					warn!(id = %record.system_identifier, "could not turn archiving off: {err}");
					return;
				}
			}
		}
		let _records = self.records.lock().await;
		if let Err(err) = ClusterRecord::remove_in(&self.dir, &record.system_identifier) {
			warn!("could not forget a cluster: {err}");
		}
	}

	/// Note that a segment reached the archive.
	pub(super) async fn note_archived(&self, system_identifier: &str, segment: &str) {
		let _records = self.records.lock().await;
		for mut record in ClusterRecord::read_all_in(&self.dir) {
			if record.system_identifier == system_identifier {
				record.last_archived = Some(bestool_canopy::wal_archive::Archived {
					segment: segment.to_owned(),
					at: Timestamp::now(),
				});
				if let Err(err) = record.write_in(&self.dir) {
					warn!("could not record the archived segment: {err}");
				}
			}
		}
	}
}

struct Found {
	sweep: SweepCluster,
	report: WalArchiveReport,
	record: ClusterRecord,
}

fn state_name(state: ArchiveState) -> &'static str {
	match state {
		ArchiveState::NotReady => "not-ready",
		ArchiveState::Ready => "ready",
		ArchiveState::WaitingRestart => "waiting-restart",
		ArchiveState::Archiving => "archiving",
	}
}

/// The path of the binary the daemon runs from, which `archive_command` names.
fn executable() -> PathBuf {
	std::env::current_exe().unwrap_or_else(|_| PathBuf::from("bestool"))
}

/// The cluster's control file, read again only once it has changed.
async fn control_of(inner: &mut Inner, cluster: &Cluster) -> Option<ControlData> {
	let modified = std::fs::metadata(cluster.data_dir.join("global").join("pg_control"))
		.and_then(|meta| meta.modified())
		.ok();
	if let (Some(modified), Some(cached)) = (modified, inner.controls.get(&cluster.data_dir))
		&& cached.modified == modified
	{
		return Some(cached.control.clone());
	}
	match cluster::control_data(cluster).await {
		Ok(control) => {
			if let Some(modified) = modified {
				inner.controls.insert(
					cluster.data_dir.clone(),
					ControlCache {
						modified,
						control: control.clone(),
					},
				);
			}
			Some(control)
		}
		Err(err) => {
			debug!(
				data_dir = %cluster.data_dir.display(),
				"could not read the cluster's control file: {}",
				bes_errors::one_line(&err)
			);
			None
		}
	}
}

/// What can be told of a cluster: from the server when it answers, and from its
/// files when it doesn't.
async fn observe(
	cluster: &Cluster,
	control: &ControlData,
	files: &super::conf::Settings,
	port: u16,
	pool: Option<&bestool_postgres::pool::PgPool>,
) -> Observed {
	if let Some(pool) = pool
		&& let Ok(client) = pool.get().await
	{
		match cluster::observe_running(cluster, control, port, &client).await {
			Ok(observed) => return observed,
			Err(err) => debug!(
				"could not read the running cluster: {}",
				bes_errors::one_line(&err)
			),
		}
	}
	cluster::observe_stopped(cluster, control, files, port)
}

fn connection_by_port(record: &ClusterRecord) -> Option<ClusterConnection> {
	#[cfg(unix)]
	{
		Some(ClusterConnection::Peer(
			bestool_postgres::pool::PeerTarget {
				user: "postgres".into(),
				socket_dir: PathBuf::from("/var/run/postgresql"),
				port: record.port,
			},
		))
	}
	#[cfg(not(unix))]
	{
		let _ = record;
		None
	}
}

/// The settings of a running cluster whose definition is gone, as far as
/// turning its archiving off needs them.
async fn release_view(client: &tokio_postgres::Client, record: &ClusterRecord) -> Option<Observed> {
	let probe = Cluster {
		types: vec![String::new()],
		config: crate::actions::canopy::backup::method::PostgresqlConfig {
			cluster: String::new(),
			data_dir: Some(record.data_dir.clone()),
			version: None,
			connection_url: None,
			port: Some(record.port),
			socket: None,
			strategy: None,
			staging_dir: None,
			service_name: None,
			archive_timeout: None,
		},
		resolved: resolve::ResolvedCluster {
			data_dir: record.data_dir.clone(),
			version: String::new(),
			cluster: String::new(),
		},
		data_dir: record.data_dir.clone(),
	};
	let control = ControlData {
		system_identifier: record.system_identifier.parse().ok()?,
		timeline: 1,
		checkpoint_location: String::new(),
		segment_size: 0,
	};
	cluster::observe_running(&probe, &control, record.port, client)
		.await
		.ok()
}
