use std::{
	collections::{HashMap, HashSet},
	path::{Path, PathBuf},
	sync::Arc,
};

use bes_errors::one_line;
use bestool_canopy::{
	CanopyClient,
	schema::{
		ApplicationReport, CheckResult, CheckSeverity, HealthCheck, StatusPayload, StatusResponse,
		TargetReport,
	},
};
use futures::{
	future::BoxFuture,
	stream::{FuturesUnordered, StreamExt},
};
use semver::Version;
use serde_json::{Map, Value};
use snafu::{ResultExt as _, Snafu};
use tokio_postgres::Client as PgClient;
use tracing::{debug, warn};

use bestool_tamanu::{
	ApiServerKind,
	config::{Database, TamanuConfig},
	server_info::get_or_create_machine_id,
	services::Supervisor,
};

use crate::{
	check::{Check, CheckOutcome, OverallResult},
	checks, heal, mobile_usage, msupply,
	ownership::HostApplication,
	progress::{DoctorEvent, ProgressSender},
	runtime, server_info,
	server_info::ServerFacts,
	store,
	subject::{ApplicationKind, ApplicationRef, Subject},
	sweep_cache::SweepCache,
	tupaia,
};

/// Why a sweep could not be set up or its report assembled.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("discovering the Tamanu install"))]
	DiscoverTamanu { source: bestool_tamanu::Error },
	#[snafu(display("loading the Tamanu config under {}", root.display()))]
	LoadConfig {
		root: PathBuf,
		source: bestool_tamanu::config::LoadError,
	},
	#[snafu(display("reading the database URL to sweep"))]
	ParseDatabaseUrl {
		source: bestool_tamanu::config::DatabaseUrlError,
	},
	#[snafu(display(
		"unknown check `{name}` in {flag}; checks are named by subject, e.g. `machine:disk_free`"
	))]
	UnknownBareCheck { name: String, flag: String },
	#[snafu(display("`{name}` in {flag} needs the subject it reports for: {}", forms.join(", ")))]
	UnqualifiedCheck {
		name: String,
		flag: String,
		forms: Vec<String>,
	},
	#[snafu(display("unknown check `{name}` in {flag}; known checks: {}", known.join(", ")))]
	UnknownCheck {
		name: String,
		flag: String,
		known: Vec<String>,
	},
	#[snafu(display("serialising the machine's facts"))]
	SerialiseMachineFacts { source: serde_json::Error },
	#[snafu(display("serialising the facts of application {key}"))]
	SerialiseApplicationFacts {
		key: String,
		source: serde_json::Error,
	},
}

/// A result defaulting to this module's [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The name bestool's daemon reports under.
///
/// Canopy attributes a push without one to `alertd` today, but the field is
/// becoming mandatory, so it is always sent.
///
/// spec: SUBJ
pub const REPORTING_SOURCE: &str = "alertd";

/// Ceiling applied to a check that canopy's severity map doesn't mention.
///
/// A check absent from the map is one canopy doesn't yet know about (it's newer
/// than the deployment), which canopy's own contract classifies as `warn` until
/// it catches up. Matching that here keeps a local sweep's verdict in step with
/// what canopy would show.
const ABSENT_CHECK_SEVERITY: CheckSeverity = CheckSeverity::Warn;

/// The ceiling to apply to the check named `name`, honouring the absent-check
/// default ([`ABSENT_CHECK_SEVERITY`]).
pub fn severity_ceiling(severities: &HashMap<String, CheckSeverity>, name: &str) -> CheckSeverity {
	severities
		.get(name)
		.copied()
		.unwrap_or(ABSENT_CHECK_SEVERITY)
}

/// Environment variable holding a generic (non-Tamanu) `postgresql://` URL.
///
/// Consulted only when there is no Tamanu install and no
/// [`TAMANU_DATABASE_URL`] override: the sweep still gets a database to run
/// the generic postgres checks against, while Tamanu-specific checks skip.
///
/// [`TAMANU_DATABASE_URL`]: bestool_tamanu::config::DATABASE_URL_ENV
pub const GENERIC_DATABASE_URL_ENV: &str = "DATABASE_URL";

/// The [`GENERIC_DATABASE_URL_ENV`] fallback, if set to a non-empty value.
fn generic_database_url() -> Option<String> {
	std::env::var(GENERIC_DATABASE_URL_ENV)
		.ok()
		.filter(|s| !s.is_empty())
}

/// What a sweep found on this host beyond the machine itself.
///
/// There is always a database to report a Postgres application for — that is
/// what makes these targets exist at all — and a Tamanu deployment using it
/// where the host has one.
///
/// spec: SUBJ
#[derive(Clone)]
pub struct SweepTargets {
	/// The connection string the Postgres application is reached and keyed by.
	pub database_url: String,
	/// The configuration the sweep resolved: the deployment's own where there is
	/// an install to read it from, otherwise one carrying nothing but the
	/// database section synthesised from the URL.
	pub config: Arc<TamanuConfig>,
	/// The Tamanu deployment on this host. `None` when the URL came from the
	/// generic [`GENERIC_DATABASE_URL_ENV`] fallback: it points at a postgres
	/// that isn't necessarily Tamanu's, so the sweep reports a Postgres
	/// application and no Tamanu one. Every Tamanu check is then absent by
	/// subject rather than reported against a database it cannot read.
	pub tamanu: Option<SweepTamanu>,
}

/// A local Postgres cluster a backup definition names, reported as a Postgres
/// application whether or not a deployment uses it.
///
/// spec: SUBJ
#[derive(Clone)]
pub struct SweepCluster {
	/// The port the cluster answers on, which keys its application: a cluster
	/// sharing the deployment's port is that application.
	pub port: u16,
	/// How its checks connect to it, if they can: the definition's URL, or the
	/// OS user its socket authenticates by peer.
	pub connection: Option<ClusterConnection>,
	/// A pool over that connection, when the cluster could be reached.
	pub pool: Option<bestool_postgres::pool::PgPool>,
}

/// How a cluster is connected to.
#[derive(Clone)]
pub enum ClusterConnection {
	/// A connection URL.
	Url(String),
	/// An OS user, over the cluster's Unix socket.
	Peer(bestool_postgres::pool::PeerTarget),
}

/// The Tamanu deployment a sweep runs against.
#[derive(Clone)]
pub struct SweepTamanu {
	pub version: Version,
	/// Where the install's files sit, when there are any. `None` when this was
	/// synthesised from a database URL with no install on the host: DB checks
	/// run, but install-dependent ones (the install metadata, local HTTP,
	/// caddy, services, kopia) have nothing on disk to read.
	pub root: Option<PathBuf>,
}

/// Discover the host's Tamanu install and resolve the sweep's database context
/// from it, honouring an explicit `root` override.
///
/// Cheap enough to redo before every sweep, which is what the daemon does: an
/// in-place upgrade changes the version, the install root, and the config, and
/// only re-running discovery picks that up.
pub async fn discover_sweep_targets(root: Option<&Path>) -> Result<Option<SweepTargets>> {
	resolve_sweep_targets(
		bestool_tamanu::try_find_tamanu(root)
			.await
			.context(DiscoverTamanuSnafu)?,
	)
}

/// Resolve the database context for a sweep from an optionally-discovered
/// install.
///
/// * `Some(install)` → a real install: its config is loaded and its root is
///   recorded.
/// * no install but [`TAMANU_DATABASE_URL`] set → a Tamanu known only through
///   that URL (no root) so DB checks still run against it.
/// * no install but [`GENERIC_DATABASE_URL_ENV`] set → a Postgres application
///   and no Tamanu one: the generic DB checks run, and every Tamanu check is
///   absent rather than reported.
/// * none of those → `None`: machine checks only.
///
/// [`TAMANU_DATABASE_URL`]: bestool_tamanu::config::DATABASE_URL_ENV
pub fn resolve_sweep_targets(install: Option<(Version, PathBuf)>) -> Result<Option<SweepTargets>> {
	resolve_sweep_targets_from(
		install,
		bestool_tamanu::config::database_url_override(),
		generic_database_url(),
	)
}

/// [`resolve_sweep_targets`] with the environment reads made explicit, so the
/// resolution order is testable without mutating process-global env vars.
fn resolve_sweep_targets_from(
	install: Option<(Version, PathBuf)>,
	tamanu_url: Option<String>,
	generic_url: Option<String>,
) -> Result<Option<SweepTargets>> {
	use bestool_tamanu::config::{Database, TamanuConfig, load_config};

	match install {
		Some((version, root)) => {
			let config = load_config(&root, None).context(LoadConfigSnafu { root: &root })?;
			let database_url = config.database_url();
			Ok(Some(SweepTargets {
				database_url,
				config: Arc::new(config),
				tamanu: Some(SweepTamanu {
					version,
					root: Some(root),
				}),
			}))
		}
		None => {
			// A Tamanu URL names a Tamanu's own database, so there is a
			// deployment behind it even with no install to read. The generic
			// fallback names a postgres that is nobody's in particular, so it
			// yields a cluster and no Tamanu.
			let (url, behind_it_is_a_tamanu) = match (tamanu_url, generic_url) {
				(Some(url), _) => (url, true),
				(None, Some(url)) => (url, false),
				(None, None) => return Ok(None),
			};
			let db = Database::from_url(&url).context(ParseDatabaseUrlSnafu)?;
			Ok(Some(SweepTargets {
				config: Arc::new(TamanuConfig::from_database(db)),
				// No install to read a version from, and the sweep fills it in
				// from what Tamanu last recorded in its own database.
				tamanu: behind_it_is_a_tamanu.then(|| SweepTamanu {
					version: Version::new(0, 0, 0),
					root: None,
				}),
				database_url: url,
			}))
		}
	}
}

/// Every check's severity ceiling, split by the subject it was filed against.
///
/// Canopy answers per target, keyed by bare check name, so a machine check and
/// an application check sharing a name are graded separately.
#[derive(Debug, Clone, Default)]
pub struct SplitSeverities {
	pub machine: HashMap<String, CheckSeverity>,
	/// Keyed by application key, as the push named them.
	pub applications: HashMap<String, HashMap<String, CheckSeverity>>,
	/// Applied to any application the map does not name, for the ungrouped
	/// endpoint that answers by bare check name alone.
	pub fallback: Option<HashMap<String, CheckSeverity>>,
}

impl SplitSeverities {
	/// One map governing every subject alike.
	///
	/// For the ungrouped `status_check_severities` endpoint, which predates the
	/// split and answers by bare check name alone: the same ceiling applies
	/// wherever that name is filed.
	pub fn flat(severities: HashMap<String, CheckSeverity>) -> Self {
		Self {
			machine: severities.clone(),
			applications: HashMap::new(),
			fallback: Some(severities),
		}
	}

	/// The ceilings governing `subject`, or `None` when canopy said nothing
	/// about it — in which case every check falls to the absent-check default.
	pub fn for_subject(&self, subject: &Subject) -> Option<&HashMap<String, CheckSeverity>> {
		match subject.key() {
			None => Some(&self.machine),
			Some(key) => self.applications.get(key).or(self.fallback.as_ref()),
		}
	}
}

/// Read canopy's per-target severity ceilings out of a status response.
///
/// A canopy that predates the split format answers with neither a `machine` nor
/// an `applications` target, only the ungrouped top-level map. Both grains fall
/// back to it in that case, because the alternative is every check dropping to
/// the absent-check ceiling and a genuine failure rendering as a warning.
///
/// When canopy *does* answer per target, a key it omits is an application it
/// does not yet hold — freshly reported — and its checks are genuinely unknown
/// to canopy, so the absent-check default is the right answer and no fallback
/// applies.
pub fn split_severities(response: &StatusResponse) -> SplitSeverities {
	SplitSeverities {
		machine: response
			.machine
			.as_ref()
			.map(|t| t.check_severities.clone())
			.unwrap_or_else(|| response.check_severities.clone()),
		applications: response
			.applications
			.iter()
			.flatten()
			.map(|(key, target)| (key.clone(), target.check_severities.clone()))
			.collect(),
		fallback: response
			.applications
			.is_none()
			.then(|| response.check_severities.clone()),
	}
}

#[derive(Clone)]
pub struct SweepResult {
	/// This machine's Canopy identity. Not the OS `/etc/machine-id`.
	pub machine_id: Option<String>,
	pub results: Vec<CheckOutcome>,
	pub overall: OverallResult,
	pub payload: StatusPayload,
	/// `SELECT version()` result observed during this sweep, available so
	/// callers (e.g. the daemon plugin) can cache it across ticks instead of
	/// re-querying every minute.
	pub pg_version: Option<String>,
}

impl SweepResult {
	/// Lower each check's status to canopy's effective-severity ceiling for the
	/// subject it was filed against, then re-derive the overall result and each
	/// target's wire `health[]` to match.
	///
	/// This is a display-time transform for local consumers (the `doctor` CLI):
	/// the payload posted to canopy is always the raw one, since canopy is the
	/// source of truth for severities and applies the mapping itself. See
	/// [`CheckStatus::cap_to`](crate::check::CheckStatus::cap_to) for the
	/// ceiling semantics and [`severity_ceiling`] for the absent-check default.
	pub fn apply_severities(&mut self, severities: &SplitSeverities) {
		let empty = HashMap::new();
		for outcome in &mut self.results {
			let map = severities.for_subject(&outcome.subject).unwrap_or(&empty);
			let ceiling = severity_ceiling(map, outcome.check.name);
			outcome.check.status = outcome.check.status.clone().cap_to(ceiling);
		}
		self.overall = OverallResult::from_statuses(self.results.iter().map(|o| &o.check.status));
		refresh_wire_health(&mut self.payload, &self.results);
	}
}

/// Rewrite each target's `health[]` from the current results, leaving every
/// `detail` block as it was.
fn refresh_wire_health(payload: &mut StatusPayload, results: &[CheckOutcome]) {
	if let Some(machine) = payload.machine.as_mut() {
		machine.health = Some(health_for(results, None));
	}
	if let Some(apps) = payload.applications.as_mut() {
		for (key, report) in apps.iter_mut() {
			report.health = Some(health_for(results, Some(key)));
		}
	}
}

/// Spawns a prepared check's heal attempt against the context the check ran
/// with, already bound. Boxed because the two arms close over different context
/// types.
type SpawnHeal = Box<dyn FnOnce() + Send>;

/// Build the context for one Postgres cluster.
///
/// A cluster is described by the URL it is keyed and connected by, and by
/// nothing else. It carries none of a Tamanu's parameters even where the sweep
/// found the cluster through one: filling those in would file one subject's
/// readings under another's, which is the confusion the split exists to
/// prevent, and there is now no field to fill them into.
///
/// spec: SUBJ
fn pg_context(
	app: &ApplicationRef,
	targets: &SweepTargets,
	pool: &Option<bestool_postgres::pool::PgPool>,
) -> checks::PgCx {
	checks::PgCx {
		app: app.clone(),
		// Derived from the URL the cluster is keyed and connected by, so that
		// what a check reports about it and what it connected to cannot
		// disagree. Taking it from the deployment's config would read a second
		// time from the environment and could answer for a different database
		// than the pool opened.
		//
		// A URL this cannot parse is one the sweep cannot connect with either:
		// `postgres_ref` has already warned about it and `connect` reports the
		// failure, so the name carried here is cosmetic. Same reasoning as
		// `postgres_ref`'s own fallback.
		database: Database::from_url(&targets.database_url)
			.unwrap_or_else(|_| targets.config.db.clone()),
		database_url: targets.database_url.clone(),
		peer: None,
		pool: pool.clone(),
		runtime: Arc::new(runtime::pg::PgRuntime::new(
			&app.key,
			pool.clone(),
			database_is_local(&targets.database_url),
		)),
		store: Arc::new(store::FileStore::for_subject(&Subject::Application(
			app.clone(),
		))),
	}
}

/// Build the context for a cluster a backup definition names, which no
/// deployment uses.
///
/// The cluster is described by what it is connected by, and by nothing of the
/// deployment's: there may be no deployment at all.
///
/// spec: SUBJ
fn cluster_context(app: &ApplicationRef, cluster: &SweepCluster) -> checks::PgCx {
	let (url, peer) = match &cluster.connection {
		Some(ClusterConnection::Url(url)) => (url.clone(), None),
		Some(ClusterConnection::Peer(peer)) => (String::new(), Some(peer.clone())),
		None => (String::new(), None),
	};
	let described = if url.is_empty() {
		format!("postgresql://localhost:{}/postgres", cluster.port)
	} else {
		url.clone()
	};
	checks::PgCx {
		app: app.clone(),
		database: Database::from_url(&described)
			.or_else(|_| Database::from_url("postgresql://localhost/postgres"))
			.expect("a fixed URL parses"),
		peer,
		runtime: Arc::new(runtime::pg::PgRuntime::new(
			&app.key,
			cluster.pool.clone(),
			url.is_empty() || database_is_local(&url),
		)),
		database_url: url,
		pool: cluster.pool.clone(),
		store: Arc::new(store::FileStore::for_subject(&Subject::Application(
			app.clone(),
		))),
	}
}

/// Build the context for one Tamanu deployment: its own version, configuration
/// and install root, and nothing describing another subject.
///
/// spec: SUBJ
fn tamanu_context(
	app: &ApplicationRef,
	targets: &SweepTargets,
	tamanu: &Option<ResolvedTamanu>,
	pool: &Option<bestool_postgres::pool::PgPool>,
	canopy: &Option<Arc<CanopyClient>>,
	sweep: &Arc<SweepCache>,
) -> checks::TamanuCx {
	let tamanu = tamanu.as_ref();
	// `0.0.0` is the sweep's marker for a version it could not resolve, which
	// `version_drift` reads as "nothing to compare against".
	let version = tamanu.map_or_else(|| Version::new(0, 0, 0), |t| t.version.clone());
	checks::TamanuCx {
		app: app.clone(),
		version: version.clone(),
		config: targets.config.clone(),
		install_root: tamanu.and_then(|t| t.root.clone()),
		database_url: targets.database_url.clone(),
		pool: pool.clone(),
		canopy: canopy.clone(),
		runtime: tamanu_runtime(app, &version),
		traffic: Arc::new(runtime::caddy::CaddyRuntime::new(sweep.clone())),
		sweep: sweep.clone(),
		store: Arc::new(store::FileStore::for_subject(&Subject::Application(
			app.clone(),
		))),
	}
}

/// Drop an application's state that does not outlive its compute, where this
/// sweep observes the compute to be off.
///
/// Done once for the application rather than by each check, because the
/// condition is the application's: a check that had to notice it for itself
/// could omit the clearing, and a stale baseline then produces a plausible
/// delta on waking with no error and no signal.
///
/// spec: SUB#check-state
async fn discard_state_held_until_compute(
	runtime: &dyn runtime::ServiceRuntime,
	store: &dyn store::CheckStore,
) {
	if runtime.compute().await.is_switched_off() {
		store.discard_until_compute().await;
	}
}

/// What is running a Tamanu deployment on this machine.
///
/// Resolved per application rather than per machine: the same box can run this
/// deployment under one supervisor and a Postgres cluster under another, so
/// there is no one answer for the host.
///
/// A platform with neither supervisor gets a runtime that can list nothing,
/// which reads as a substrate that cannot serve the reading — the checks that
/// need one skip saying so, rather than the sweep having no context to hand
/// them at all.
fn tamanu_runtime(app: &ApplicationRef, version: &Version) -> Arc<dyn runtime::ServiceRuntime> {
	match Supervisor::current() {
		Some(Supervisor::Systemd) => Arc::new(runtime::systemd::SystemdRuntime::new(
			if app.kind == ApplicationKind::TamanuFacility {
				ApiServerKind::Facility
			} else {
				ApiServerKind::Central
			},
		)),
		Some(Supervisor::Pm2) => Arc::new(runtime::pm2::Pm2Runtime::new(
			(*version != Version::new(0, 0, 0)).then(|| version.to_string()),
		)),
		None => Arc::new(runtime::Unsupported::new(
			"no supported service supervisor on this platform",
		)),
	}
}

/// The key a check's heal attempts are tracked under: the check's name together
/// with the *instance* it reports for.
///
/// Never the selection name, which is type-level on purpose so that
/// `--check postgres:connect` reaches every cluster. Keying attempts on it
/// would collapse two clusters onto one rate limit and one in-flight slot, and
/// whichever failed first would take the slot while the other went unrepaired.
///
/// spec: CHK#self-healing
fn heal_key(subject: &Subject, name: &str) -> String {
	subject.identify(name)
}

/// Bind a check's heal to the key its attempts are tracked under and the
/// context the check ran with, so the dispatcher can spawn it later without
/// knowing which arm it came from.
fn bind_heal<Cx: Clone + Send + 'static>(
	action: Option<heal::HealAction<Cx>>,
	key: String,
	cx: &Cx,
) -> Option<SpawnHeal> {
	let action = action?;
	let cx = cx.clone();
	Some(Box::new(move || heal::spawn_if_due(key, action, cx)))
}

/// A single check ready to run: its registry index, the subject it reports for
/// and its wire flag, the future that produces its result, and the heal attempt
/// to spawn should it fail (when the sweep enables healing and the check has
/// one).
struct PreparedCheck {
	idx: usize,
	name: &'static str,
	subject: Subject,
	on_wire: bool,
	fut: BoxFuture<'static, Check>,
	heal: Option<SpawnHeal>,
}

/// The Tamanu deployment's parameters, resolved once for the sweep and shared
/// by the machine's view of it and by the Tamanu application's own context.
struct ResolvedTamanu {
	version: Version,
	kind: bestool_tamanu::ApiServerKind,
	root: Option<PathBuf>,
}

/// One run of a check: the runner to call, and the subject it reports for,
/// resolved together out of the same registry arm.
///
/// Pairing them here is what stops the two disagreeing: a runner and a subject
/// carried separately could be matched up again wrongly, and the dispatcher
/// would need a branch for a combination that should not exist.
enum Dispatch<'a> {
	Machine(&'a checks::Runner<checks::MachineCx>),
	Postgres(&'a checks::Runner<checks::PgCx>, ApplicationRef),
	Tamanu(&'a checks::Runner<checks::TamanuCx>, ApplicationRef),
	Hosted(&'a checks::Runner<checks::HostedCx>, ApplicationRef),
}

impl Dispatch<'_> {
	/// The subject this run reports for.
	fn subject(&self) -> Subject {
		match self {
			Self::Machine(_) => Subject::Machine,
			Self::Postgres(_, app) | Self::Tamanu(_, app) | Self::Hosted(_, app) => {
				Subject::Application(app.clone())
			}
		}
	}
}

/// Every run a check produces on this sweep. Empty when the sweep has no
/// subject the check reports for, so it is not run at all.
///
/// A machine is always present. An application is present only when the host
/// has one, so on a host with no Tamanu every Tamanu check is simply absent
/// rather than reported as skipped, and likewise for Postgres. One entry runs
/// once per application that admits it, so a check on a machine with two
/// Postgres clusters produces one run per cluster.
///
/// spec: SUBJ
fn dispatches_for<'a>(
	run: &'a checks::Run,
	applications: &[ApplicationRef],
	unconnected: &HashSet<ApplicationRef>,
) -> Vec<Dispatch<'a>> {
	match run {
		checks::Run::Machine(runner) => vec![Dispatch::Machine(runner)],
		checks::Run::Postgres(needs, runner) => applications
			.iter()
			.filter(|app| app.kind == ApplicationKind::Postgres)
			.filter(|app| *needs == checks::PgNeeds::Nothing || !unconnected.contains(*app))
			.cloned()
			.map(|app| Dispatch::Postgres(runner, app))
			.collect(),
		checks::Run::Tamanu(scope, runner) => applications
			.iter()
			.filter(|app| scope.admits(app))
			.cloned()
			.map(|app| Dispatch::Tamanu(runner, app))
			.collect(),
		checks::Run::Hosted(scope, runner) => applications
			.iter()
			.filter(|app| scope.admits(app))
			.cloned()
			.map(|app| Dispatch::Hosted(runner, app))
			.collect(),
	}
}

/// The applications whose Caddy sites and DNS names the sweep can attribute:
/// the Tamanu it resolved and mSupply where installed.
fn host_applications(
	targets: Option<&SweepTargets>,
	tamanu: Option<&ResolvedTamanu>,
	msupply_installed: bool,
) -> Vec<HostApplication> {
	let mut out = Vec::new();
	if let (Some(targets), Some(t)) = (targets, tamanu) {
		out.push(HostApplication::tamanu(t.kind, &targets.config));
	}
	if msupply_installed {
		out.push(HostApplication::msupply());
	}
	out
}

/// The applications a sweep reports for, in the order they are reported.
///
/// A Tamanu deployment is one; the Postgres under it is another, whether a
/// Tamanu uses it or the host has nothing but a `DATABASE_URL`. A cluster
/// reached at a remote address is still reported, keyed apart so no key claims
/// this machine hosts it. mSupply and Tupaia stand apart from both: each is
/// reported wherever it is installed, with no database and no targets at all.
///
/// spec: SUBJ
fn sweep_applications(
	targets: Option<&SweepTargets>,
	tamanu_kind: Option<ApiServerKind>,
	clusters: &[SweepCluster],
	msupply_installed: bool,
	tupaia_installed: bool,
) -> Vec<ApplicationRef> {
	let mut applications = Vec::new();
	if let Some(targets) = targets {
		if let Some(kind) = tamanu_kind {
			applications.push(ApplicationRef::tamanu(ApplicationKind::from(kind)));
		}
		applications.push(postgres_ref(&targets.database_url));
	}
	// A cluster a backup definition names is an application of its own unless it
	// answers on the deployment's port, when it is that one.
	for cluster in clusters {
		let app = ApplicationRef::local_postgres(cluster.port);
		if !applications.contains(&app) {
			applications.push(app);
		}
	}
	if msupply_installed {
		applications.push(ApplicationRef::msupply());
	}
	if tupaia_installed {
		applications.push(ApplicationRef::tupaia());
	}
	applications
}

/// The Postgres application a connection string reaches.
///
/// Identified by the port it answers on, never by its version: an in-place
/// major upgrade must not read as one application stopping and another
/// starting. The port is the one identifier every connection form carries — a
/// Unix socket is named `.s.PGSQL.<port>` — and libpq's 5432 default applies
/// when the string leaves it out.
///
/// A cluster reached at an address that is not this machine is keyed apart, so
/// the `host-` prefix never claims the machine hosts something it does not.
///
/// spec: SUBJ
fn postgres_ref(url: &str) -> ApplicationRef {
	use tokio_postgres::config::Host;

	// A string this cannot parse is one the sweep cannot connect with either, so
	// the cluster is reported at the default port and `connect` fails loudly.
	// Reporting nothing would drop the database's reachability check entirely,
	// and being unable to alert on the database is the one thing alertd must
	// never do.
	let Ok(config) = url.parse::<tokio_postgres::Config>() else {
		warn!("database connection string is unparseable; reporting it at the default port");
		return ApplicationRef::local_postgres(5432);
	};

	let hosts = config.get_hosts();

	// The first host that is not this machine's names the cluster. Checking for
	// one rather than requiring every host to be remote keeps this in step with
	// `database_is_local`, which treats a list as local only when all of it is.
	let remote = hosts
		.iter()
		.enumerate()
		.find_map(|(index, host)| match host {
			Host::Tcp(name) if !host_is_local(name) => Some((index, name.as_str())),
			_ => None,
		});

	match remote {
		Some((index, host)) => ApplicationRef::remote_postgres(host, port_at(&config, index)),
		None => ApplicationRef::local_postgres(port_at(&config, 0)),
	}
}

/// The port serving the host at `index`.
///
/// A connection string carries either one port for every host or one per host,
/// so the port must be taken at the chosen host's position rather than from the
/// front of the list. Absent, it is libpq's 5432.
fn port_at(config: &tokio_postgres::Config, index: usize) -> u16 {
	let ports = config.get_ports();
	ports
		.get(index)
		.or_else(|| ports.first())
		.copied()
		.unwrap_or(5432)
}

/// Whether a TCP host name refers to this machine.
fn host_is_local(name: &str) -> bool {
	name.is_empty()
		|| name.eq_ignore_ascii_case("localhost")
		|| name
			.parse::<std::net::IpAddr>()
			.is_ok_and(|ip| ip.is_loopback())
}

/// Whether a database connection string points at this machine.
///
/// A Postgres is only this machine's application when it actually runs here: a
/// deployment pointed at a database on another box hosts no Postgres, and
/// grading that server's tuning against this machine's memory would be wrong
/// rather than merely imprecise.
///
/// Parsed with the same connection-string parser used to open the connection,
/// so every form that connects — Unix sockets, host lists, percent-encoded
/// credentials — is judged the way it will actually be reached.
///
/// spec: SUBJ
pub fn database_is_local(url: &str) -> bool {
	use tokio_postgres::config::Host;

	let Ok(config) = url.parse::<tokio_postgres::Config>() else {
		// Unparseable means the sweep cannot connect either, so there is nothing
		// here to call a local application.
		return false;
	};

	let hosts = config.get_hosts();
	if hosts.is_empty() {
		// No host at all is libpq's default of a local socket.
		return true;
	}

	hosts.iter().all(|host| match host {
		// A socket is on the machine that serves it, by construction. The variant
		// only exists on platforms that have Unix sockets, so the arm is gated to
		// match — on Windows a host list is TCP or nothing.
		#[cfg(unix)]
		Host::Unix(_) => true,
		Host::Tcp(name) => host_is_local(name),
	})
}

/// Every `subject:name` the registry can produce, in registry order.
///
/// Answers from the registry rather than from what this host runs, so the same
/// invocation is an error for the same reason on every machine.
pub fn known_qualified_names(registry: &[checks::CheckEntry]) -> Vec<String> {
	registry
		.iter()
		.flat_map(|entry| {
			entry
				.possible_slugs()
				.into_iter()
				.map(|slug| format!("{slug}:{}", entry.name))
		})
		.collect()
}

/// Reject a selection flag that names a check bestool cannot file.
///
/// A bare name is an error rather than a wildcard: a name identifies a check
/// only together with its subject. The error names the qualified forms that do
/// exist, so an operator who types a bare name is told what to write instead.
///
/// spec: DOC
pub fn validate_selection(
	registry: &[checks::CheckEntry],
	names: &[String],
	flag: &str,
) -> Result<()> {
	// The default path names nothing, so building the known-name list would be
	// pure waste — and this runs twice per sweep and twice more in the CLI.
	if names.is_empty() {
		return Ok(());
	}

	let known: HashSet<String> = known_qualified_names(registry).into_iter().collect();
	for name in names {
		if !name.contains(':') {
			let forms: Vec<String> = registry
				.iter()
				.filter(|entry| entry.name == name)
				.flat_map(|entry| {
					entry
						.possible_slugs()
						.into_iter()
						.map(|slug| format!("{slug}:{}", entry.name))
				})
				.collect();
			return Err(if forms.is_empty() {
				UnknownBareCheckSnafu { name, flag }.build()
			} else {
				UnqualifiedCheckSnafu { name, flag, forms }.build()
			});
		}
		if !known.contains(name) {
			let mut sorted: Vec<String> = known.into_iter().collect();
			sorted.sort_unstable();
			return UnknownCheckSnafu {
				name,
				flag,
				known: sorted,
			}
			.fail();
		}
	}
	Ok(())
}

/// Longer than a check queueing for the sweep pool's slot and connecting, shorter than the
/// daemon's default watchdog, so a hung check can't stop the sweep reporting.
const CHECK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(240);

/// Drive a set of checks concurrently, each on its own task.
///
/// spec: CHK
///
/// Spawning rather than pushing bare futures into one `FuturesUnordered` keeps
/// the checks off a single shared driver task: a blocking call in one check
/// can't stall another's in-flight future and corrupt its latency measurement
/// (an `Instant` straddling an `.await` counts wall-clock spent unpolled). A
/// panicking check surfaces as a `broken` result for that check alone rather
/// than taking the whole sweep down.
///
/// spec: DOC
async fn run_checks_concurrently(
	checks: Vec<PreparedCheck>,
	progress: Option<&ProgressSender>,
) -> Vec<(usize, CheckOutcome)> {
	let mut pending = FuturesUnordered::new();
	for PreparedCheck {
		idx,
		name,
		subject,
		on_wire,
		fut,
		heal,
	} in checks
	{
		let task = tokio::spawn(async move {
			let result = match tokio::time::timeout(CHECK_DEADLINE, fut).await {
				Ok(result) => result,
				Err(_) => {
					warn!(
						check = name,
						"doctor check did not finish within its deadline"
					);
					Check::broken(
						name,
						"check did not finish",
						format!("still running after {}s", CHECK_DEADLINE.as_secs()),
					)
				}
			};
			if let Some(spawn_heal) = heal
				&& result.status.is_fatal()
			{
				spawn_heal();
			}
			result
		});
		pending.push(async move { (idx, name, subject, on_wire, task.await) });
	}

	let mut completed: Vec<(usize, CheckOutcome)> = Vec::with_capacity(pending.len());
	while let Some((idx, name, subject, on_wire, joined)) = pending.next().await {
		let check = match joined {
			Ok(check) => check,
			Err(err) => {
				warn!(check = name, error = %err, "doctor check task did not complete");
				Check::broken(name, "check did not complete", err.to_string())
			}
		};
		let outcome = CheckOutcome {
			subject,
			check,
			on_wire,
		};
		if let Some(tx) = progress {
			let _ = tx.send(DoctorEvent::Completed(outcome.clone()));
		}
		completed.push((idx, outcome));
	}
	completed
}

#[expect(
	clippy::too_many_arguments,
	reason = "a sweep's inputs; grouping them into a params struct is a separate refactor"
)]
pub async fn perform_sweep(
	binary_version: &str,
	targets: Option<SweepTargets>,
	http_client: reqwest::Client,
	selected_names: &[String],
	skip_names: &[String],
	cached_pg_version: Option<String>,
	progress: Option<ProgressSender>,
	canopy: Option<Arc<CanopyClient>>,
	enable_heal: bool,
	pg_pool: Option<bestool_postgres::pool::PgPool>,
	clusters: &[SweepCluster],
) -> Result<SweepResult> {
	// One connection for the sweep's own setup queries — server kind, Tamanu
	// version, server facts. The checks each take their own from the pool, so
	// their queries run in parallel rather than queueing behind this one.
	//
	// `None` when there's no pool at all, or the database can't be reached. This
	// is the sweep's one warning for that; `db_connect` opens its own connection
	// and is what actually reports the outage.
	let setup_db = match &pg_pool {
		Some(pool) => match pool.get().await {
			Ok(conn) => Some(conn),
			Err(err) => {
				warn!(
					err = %one_line(&err),
					"doctor could not take a Tamanu DB connection; DB-dependent checks will skip"
				);
				None
			}
		},
		None => None,
	};
	let setup_client: Option<&PgClient> = setup_db.as_deref();

	// Whether the setup connection worked, kept after it is handed back so the
	// later facts query knows whether to bother asking for another.
	let db_reachable = setup_db.is_some();

	// The Tamanu deployment's resolved parameters, shared by the machine's view
	// of it and by the Tamanu application's own context.
	let tamanu = match targets.as_ref().map(|tg| (tg, tg.tamanu.as_ref())) {
		Some((targets, Some(t))) => {
			let kind =
				bestool_tamanu::detect_kind(&targets.config, setup_client, t.root.as_deref()).await;
			debug!(?kind, "detected Tamanu server kind for doctor sweep");

			// With a real install, the version is the env-file/install version.
			// Without one (a `TAMANU_DATABASE_URL`-only host), fall back to the
			// version Tamanu last recorded in its own DB (`currentVersion`), so
			// version-aware checks can still run against it.
			let version = match (&t.root, setup_client) {
				(None, Some(client)) => bestool_tamanu::versions::current_version(client)
					.await
					.unwrap_or_else(|| t.version.clone()),
				_ => t.version.clone(),
			};

			Some(ResolvedTamanu {
				version,
				kind,
				root: t.root.clone(),
			})
		}
		_ => None,
	};

	// Only when the setup connection proved the database is reachable. Handing
	// the checks a pool that cannot serve them makes each of them wait out the
	// acquire timeout in turn, delaying the whole sweep — including the
	// `db_connect` failure that is the point of the daemon when postgres is
	// down. With no pool they skip at once and the next tick tries again.
	let check_pool = db_reachable.then(|| pg_pool.clone()).flatten();

	// The setup queries are done. Give the connection back before the checks
	// start, so it isn't occupying a slot for the whole of the phase where they
	// are all asking for one.
	drop(setup_db);

	// The version resolved above (install version, or the DB's `currentVersion`
	// for a database-only host), kept for the wire payload. The server kind and
	// (when there's a real install) its root go into the top-level status facts
	// too.
	let resolved_version = tamanu.as_ref().map(|t| t.version.clone());
	let tamanu_server_kind = tamanu.as_ref().map(|t| match t.kind {
		bestool_tamanu::ApiServerKind::Central => "central",
		bestool_tamanu::ApiServerKind::Facility => "facility",
	});
	let tamanu_root = tamanu
		.as_ref()
		.and_then(|t| t.root.as_ref())
		.map(|root| root.display().to_string());

	let msupply_installed = msupply::installed();
	let applications = sweep_applications(
		targets.as_ref(),
		tamanu.as_ref().map(|t| t.kind),
		clusters,
		msupply_installed,
		tupaia::installed(),
	);

	// The machine's own context. It carries which Tamanu is installed here —
	// a machine fact — and nothing scoped to an application.
	let machine_cx = checks::MachineCx::builder()
		.http(http_client.clone())
		.maybe_canopy(canopy.clone())
		.maybe_tamanu(tamanu.as_ref().map(|t| checks::MachineTamanu {
			version: t.version.clone(),
			root: t.root.clone(),
		}))
		.store(Arc::new(store::FileStore::for_subject(&Subject::Machine)))
		.build();

	// One context per application, built for that application alone, so a check
	// filed against two applications reports each subject's own readings rather
	// than one subject's twice. A cluster and a deployment take different
	// contexts, so they are built separately and a check can only be handed the
	// one its arm names.
	//
	// The database connection is carried through as one shared pool, as it was
	// before the split: whether each application gets its own is a separate
	// question, and only becomes a live one once a host discovers more than one
	// cluster.
	//
	// A cluster and a deployment exist only where the sweep resolved targets, so
	// there is nothing to build their contexts from without them. mSupply needs
	// none: it has no database and no supervised services. Tupaia needs none
	// either, carrying no checks of its own.
	//
	// One cache per sweep, so the readings that are the machine's — Canopy's
	// entitlement, Caddy's configuration, the collected chains — are taken once
	// however many applications this host carries.
	let sweep_cache = Arc::new(SweepCache::for_sweep(
		host_applications(targets.as_ref(), tamanu.as_ref(), msupply_installed),
		canopy.clone(),
	));

	let mut pg_cxs: HashMap<ApplicationRef, checks::PgCx> = HashMap::new();
	let mut tamanu_cxs: HashMap<ApplicationRef, checks::TamanuCx> = HashMap::new();
	let mut hosted_cxs: HashMap<ApplicationRef, checks::HostedCx> = HashMap::new();
	for app in &applications {
		match (app.kind, targets.as_ref()) {
			(ApplicationKind::Postgres, targets) => {
				// The deployment's cluster is the one its URL keys; any other is a
				// cluster a backup definition names.
				let cx = match (
					targets,
					clusters
						.iter()
						.find(|c| ApplicationRef::local_postgres(c.port) == *app),
				) {
					(Some(targets), _) if postgres_ref(&targets.database_url) == *app => {
						pg_context(app, targets, &check_pool)
					}
					(_, Some(cluster)) => cluster_context(app, cluster),
					// `sweep_applications` yields a cluster only from one of these.
					_ => continue,
				};
				discard_state_held_until_compute(cx.runtime.as_ref(), cx.store.as_ref()).await;
				pg_cxs.insert(app.clone(), cx);
			}
			(ApplicationKind::TamanuCentral | ApplicationKind::TamanuFacility, Some(targets)) => {
				let cx = tamanu_context(app, targets, &tamanu, &check_pool, &canopy, &sweep_cache);
				discard_state_held_until_compute(cx.runtime.as_ref(), cx.store.as_ref()).await;
				hosted_cxs.insert(app.clone(), cx.hosted());
				tamanu_cxs.insert(app.clone(), cx);
			}
			(ApplicationKind::Msupply, _) => {
				hosted_cxs.insert(
					app.clone(),
					checks::HostedCx {
						app: app.clone(),
						canopy: canopy.clone(),
						sweep: sweep_cache.clone(),
						traffic: Arc::new(runtime::caddy::CaddyRuntime::new(sweep_cache.clone())),
					},
				);
			}
			(ApplicationKind::Tupaia, _) => {}
			// `sweep_applications` yields these only alongside targets.
			(ApplicationKind::TamanuCentral | ApplicationKind::TamanuFacility, None) => {}
		}
	}

	// A cluster with nothing to connect by has no connection for a check that
	// reads through one.
	let unconnected: HashSet<ApplicationRef> = pg_cxs
		.iter()
		.filter(|(_, cx)| !cx.has_connection())
		.map(|(app, _)| app.clone())
		.collect();

	let registry = checks::all();
	validate_selection(&registry, selected_names, "--check")?;
	validate_selection(&registry, skip_names, "--skip")?;

	// A check whose subject this sweep has no instance of is omitted outright:
	// it never runs, and never appears in any subject's report.
	let selected: Vec<(usize, &checks::CheckEntry, Dispatch<'_>)> = registry
		.iter()
		.enumerate()
		.flat_map(|(idx, entry)| {
			dispatches_for(&entry.run, &applications, &unconnected)
				.into_iter()
				.map(move |dispatch| (idx, entry, dispatch))
		})
		.filter(|(_, entry, dispatch)| {
			let qualified = dispatch.subject().qualify(entry.name);
			(selected_names.is_empty() || selected_names.contains(&qualified))
				&& !skip_names.contains(&qualified)
		})
		.collect();

	// Announce the plan before running anything, so a live display can show
	// every check pending from the start. The sweep is the only thing that knows
	// which applications the host has, having just resolved them.
	if let Some(tx) = progress.as_ref() {
		let planned = selected
			.iter()
			.map(|(_, entry, dispatch)| dispatch.subject().identify(entry.name))
			.collect();
		let _ = tx.send(DoctorEvent::Planned(planned));
	}

	// Run all selected checks concurrently. Results are collated by registry
	// index before returning, so callers see a stable order regardless of
	// completion order. A progress channel can observe results as they land.
	let prepared: Vec<PreparedCheck> = selected
		.iter()
		.map(|(idx, entry, dispatch)| {
			// Each check is handed the context built for the subject it reports
			// for, so a check filed against two applications of one kind reads
			// each in turn rather than whichever one a shared context held.
			//
			// A check's heal action is spawned in the background once its result
			// is known, when the sweep enables healing (the daemon) and the
			// check failed. `spawn_if_due` applies the per-check rate-limit and
			// the one-attempt-in-flight guard, which is why this can fire on
			// every sweep.
			let subject = dispatch.subject();
			let key = heal_key(&subject, entry.name);
			let (fut, heal) = match dispatch {
				Dispatch::Machine(runner) => {
					let cx = machine_cx.clone();
					let heal = bind_heal(runner.heal.filter(|_| enable_heal), key, &cx);
					((runner.run)(cx), heal)
				}
				Dispatch::Postgres(runner, app) => {
					let cx = pg_cxs
						.get(app)
						.expect("every cluster a check was dispatched for has a context")
						.clone();
					let heal = bind_heal(runner.heal.filter(|_| enable_heal), key, &cx);
					((runner.run)(cx), heal)
				}
				Dispatch::Tamanu(runner, app) => {
					let cx = tamanu_cxs
						.get(app)
						.expect("every deployment a check was dispatched for has a context")
						.clone();
					let heal = bind_heal(runner.heal.filter(|_| enable_heal), key, &cx);
					((runner.run)(cx), heal)
				}
				Dispatch::Hosted(runner, app) => {
					let cx = hosted_cxs
						.get(app)
						.expect("every application a check was dispatched for has a context")
						.clone();
					let heal = bind_heal(runner.heal.filter(|_| enable_heal), key, &cx);
					((runner.run)(cx), heal)
				}
			};
			PreparedCheck {
				idx: *idx,
				name: entry.name,
				subject,
				on_wire: entry.on_wire,
				fut,
				heal,
			}
		})
		.collect();
	let mut completed = run_checks_concurrently(prepared, progress.as_ref()).await;
	completed.sort_by_key(|(idx, _)| *idx);
	let results: Vec<CheckOutcome> = completed.into_iter().map(|(_, o)| o).collect();

	// Resolve via the file path first so a doctor sweep can still report to
	// canopy when the DB is down — that's exactly the moment canopy most
	// needs to hear from us.
	let machine_id = match get_or_create_machine_id().await {
		Ok(id) => Some(id),
		Err(err) => {
			warn!("could not resolve machine id: {}", one_line(&err));
			None
		}
	};

	// The checks have finished with the pool, so take a connection again for the
	// facts query rather than having held one for the whole sweep.
	let facts_db = match (db_reachable, &pg_pool) {
		(true, Some(pool)) => pool.get().await.ok(),
		_ => None,
	};
	let mut facts = collect_server_facts(
		targets.as_ref().map(|t| t.config.as_ref()),
		facts_db.as_deref(),
		cached_pg_version,
		tamanu.is_some(),
	)
	.await;
	facts.tamanu_root = tamanu_root;
	facts.tamanu_server_kind = tamanu_server_kind;
	if tamanu_server_kind == Some("central")
		&& let Some(client) = facts_db.as_deref()
	{
		let central = ApplicationRef::tamanu(ApplicationKind::TamanuCentral);
		let store = store::FileStore::for_subject(&Subject::Application(central));
		facts.active_mobile_devices = mobile_usage::active_devices(client, &store).await;
	}
	let pg_version = facts.pg_version.clone();
	// `binary_version` is the running binary's (bestool's) version, threaded in
	// by the caller. Evaluating `env!("CARGO_PKG_VERSION")` here would resolve
	// to this library's version instead, which is the wrong answer for the wire
	// payload. On hosts with no Tamanu (including generic-database-only hosts),
	// `tamanuVersion` is omitted from the payload entirely. A Tamanu
	// database-only host reports the version resolved from its DB.
	let tamanu_version = resolved_version.map(|v| v.to_string());
	let (machine_info, tamanu_info, postgres_info) =
		server_info::gather(binary_version, tamanu_version, facts).await;

	// Each application's detail comes from its own fact block, so no application
	// carries a fact belonging to another.
	let deployment_cluster = targets.as_ref().map(|t| postgres_ref(&t.database_url));
	let mut application_details: Vec<(ApplicationRef, Value)> = Vec::new();
	for app in &applications {
		// Matched exhaustively: a new application kind must state which facts
		// are its own rather than silently inheriting another's.
		let info = match app.kind {
			// The deployment's cluster carries the facts read through its own
			// connection. Any other is described by what its own pool says.
			ApplicationKind::Postgres if deployment_cluster.as_ref() == Some(app) => {
				serde_json::to_value(&postgres_info)
			}
			ApplicationKind::Postgres => {
				let pool = clusters
					.iter()
					.find(|c| ApplicationRef::local_postgres(c.port) == *app)
					.and_then(|c| c.pool.as_ref());
				serde_json::to_value(&server_info::PostgresInfo {
					pg_version: cluster_version(pool).await,
				})
			}
			ApplicationKind::TamanuCentral | ApplicationKind::TamanuFacility => {
				serde_json::to_value(&tamanu_info)
			}
			ApplicationKind::Msupply => serde_json::to_value(&server_info::MsupplyInfo {
				msupply_version: msupply::version(),
			}),
			ApplicationKind::Tupaia => serde_json::to_value(&server_info::TupaiaInfo {
				tupaia_version: tupaia::version(),
			}),
		};
		let info = info.context(SerialiseApplicationFactsSnafu { key: &app.key })?;
		application_details.push((app.clone(), info));
	}

	let overall = OverallResult::from_statuses(results.iter().map(|o| &o.check.status));
	let payload = build_payload(&machine_info, &application_details, &results)?;

	Ok(SweepResult {
		machine_id,
		results,
		overall,
		payload,
		pg_version,
	})
}

/// The version a cluster reports, read through its own pool. `None` while it
/// can't be reached: the fact is left out rather than guessed.
async fn cluster_version(pool: Option<&bestool_postgres::pool::PgPool>) -> Option<String> {
	let conn = pool?.get().await.ok()?;
	conn.query_one("SELECT version()", &[])
		.await
		.ok()?
		.try_get(0)
		.ok()
}

async fn collect_server_facts(
	config: Option<&TamanuConfig>,
	db: Option<&tokio_postgres::Client>,
	cached_pg_version: Option<String>,
	// Whether a Tamanu deployment sits behind this database, and so whether it
	// has a sync tick to read.
	tamanu_behind_the_database: bool,
) -> ServerFacts {
	let mut facts = ServerFacts {
		canonical_url: config
			.and_then(|c| c.canonical_url())
			.map(|u| u.to_string()),
		timezone: config
			.and_then(|c| c.primary_time_zone())
			.map(|s| s.to_string()),
		pg_version: cached_pg_version,
		..Default::default()
	};

	let Some(client) = db else {
		return facts;
	};

	if facts.pg_version.is_none() {
		match client.query_one("SELECT version()", &[]).await {
			Ok(row) => match row.try_get::<_, String>(0) {
				Ok(v) => facts.pg_version = Some(v),
				Err(err) => warn!("decoding pg_version: {err}"),
			},
			Err(err) => warn!("SELECT version() failed: {err}"),
		}
	}

	// `local_system_facts` is a Tamanu table; a generic database has no
	// sync tick to read.
	if tamanu_behind_the_database {
		match client
			.query_opt(
				"SELECT value FROM local_system_facts WHERE key = 'currentSyncTick'",
				&[],
			)
			.await
		{
			Ok(Some(row)) => match row.try_get::<_, String>(0) {
				Ok(tick) => facts.current_sync_tick = Some(tick),
				Err(err) => warn!("decoding currentSyncTick: {err}"),
			},
			Ok(None) => {}
			Err(err) => warn!("querying currentSyncTick: {err}"),
		}
	}

	facts
}

/// The sweep's overall result, across every subject the payload describes.
///
/// A failing application makes the sweep failing just as a failing machine
/// does: the operator is looking at one host either way.
pub fn overall_from_payload(payload: &StatusPayload) -> OverallResult {
	let per_target = payload
		.machine
		.iter()
		.map(|m| &m.health)
		.chain(
			payload
				.applications
				.iter()
				.flat_map(|a| a.values())
				.map(|a| &a.health),
		)
		.flatten()
		.flatten();

	// The ungrouped array is read too. A sweep of this vintage always sends it
	// empty, but one from a daemon that predates the split puts every check
	// there and describes no targets — and reading only the targets would call
	// that sweep healthy however much of it had failed.
	//
	// One walk, matching the typed result rather than formatting it: the payload
	// was previously traversed twice and a string allocated per check just to
	// compare against a literal.
	//
	// An instanced check carries no result of its own, so its instances' are
	// read in its place.
	let mut failing = false;
	let mut degraded = false;
	for result in payload.health.iter().chain(per_target).flat_map(|c| {
		c.result.iter().chain(
			c.instances
				.iter()
				.flat_map(|instances| instances.values())
				.map(|instance| &instance.result),
		)
	}) {
		match result {
			CheckResult::Failed => failing = true,
			CheckResult::Warning | CheckResult::Broken => degraded = true,
			CheckResult::Passed | CheckResult::Skipped => {}
		}
	}

	if failing {
		OverallResult::Failing
	} else if degraded {
		OverallResult::Degraded
	} else {
		OverallResult::Healthy
	}
}

/// Assemble the split status push: the machine's checks and detail, each
/// application's checks and detail, and the name of the agent reporting.
///
/// The top-level `health[]` is sent empty. It is the legacy flat form, and a
/// source that files its checks per target has none to put there; canopy reads
/// an empty array as "this source currently reports no ungrouped checks".
///
/// spec: SUBJ
fn build_payload(
	machine_info: &server_info::MachineInfo,
	applications: &[(ApplicationRef, Value)],
	results: &[CheckOutcome],
) -> Result<StatusPayload> {
	let machine = TargetReport::builder()
		.detail(detail_for(
			serde_json::to_value(machine_info).context(SerialiseMachineFactsSnafu)?,
			results,
			&Subject::Machine,
		))
		.health(health_for(results, None))
		.build();

	let reports: HashMap<String, ApplicationReport> = applications
		.iter()
		.map(|(app, info)| {
			let subject = Subject::Application(app.clone());
			let report = ApplicationReport::builder()
				.type_(app.kind.type_slug().to_owned())
				.detail(detail_for(info.clone(), results, &subject))
				.health(health_for(results, Some(&app.key)))
				.build();
			(app.key.clone(), report)
		})
		.collect();

	let mut payload = StatusPayload::builder()
		.health(Vec::new())
		.machine(machine)
		.source(REPORTING_SOURCE.to_owned())
		.build();
	payload.applications = (!reports.is_empty()).then_some(reports);
	Ok(payload)
}

/// One subject's `detail`: its own facts, plus the `payload_extras` lifted from
/// the checks filed against it.
///
/// An extra travels with its check's subject, so the machine's addresses land
/// on the machine and an application's service inventory on the application.
fn detail_for(info: Value, results: &[CheckOutcome], subject: &Subject) -> Map<String, Value> {
	let mut detail: Map<String, Value> = match info {
		Value::Object(obj) => obj,
		_ => Map::new(),
	};
	for outcome in results.iter().filter(|o| &o.subject == subject) {
		for (key, value) in &outcome.check.payload_extras {
			detail.insert(key.clone(), value.clone());
		}
	}
	detail
}

/// One target's `health[]`: its on-wire checks, in registry order.
///
/// `key` is the application's, or `None` for the machine — the same identity
/// canopy keys the target by, so the payload and a later refresh of it cannot
/// disagree about which checks belong where.
fn health_for(results: &[CheckOutcome], key: Option<&str>) -> Vec<HealthCheck> {
	results
		.iter()
		.filter(|o| o.on_wire && o.subject.key() == key)
		.map(|o| o.check.to_health_check())
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::subject::{ApplicationKind, TamanuScope};

	fn outcome(subject: Subject, check: Check) -> CheckOutcome {
		CheckOutcome {
			subject,
			check,
			on_wire: true,
		}
	}

	fn machine(check: Check) -> CheckOutcome {
		outcome(Subject::Machine, check)
	}

	fn central(check: Check) -> CheckOutcome {
		outcome(
			Subject::Application(ApplicationRef::tamanu(ApplicationKind::TamanuCentral)),
			check,
		)
	}

	fn postgres(check: Check) -> CheckOutcome {
		outcome(
			Subject::Application(ApplicationRef::local_postgres(5432)),
			check,
		)
	}

	const CENTRAL_KEY: &str = "host-tamanu-central";
	const POSTGRES_KEY: &str = "host-postgres-5432";

	fn details(apps: &[(ApplicationRef, Value)]) -> Vec<(ApplicationRef, Value)> {
		apps.to_vec()
	}

	fn central_and_postgres() -> Vec<(ApplicationRef, Value)> {
		details(&[
			(
				ApplicationRef::tamanu(ApplicationKind::TamanuCentral),
				serde_json::to_value(application_info()).unwrap(),
			),
			(
				ApplicationRef::local_postgres(5432),
				serde_json::to_value(postgres_info()).unwrap(),
			),
		])
	}

	fn machine_info() -> server_info::MachineInfo {
		server_info::MachineInfo {
			bestool_version: Some("0.0.0-test".into()),
			hostname: Some("box".into()),
			os_timezone: Some("Pacific/Auckland".into()),
			uptime_secs: Some(1),
			cpu_cores: Some(1),
			total_memory_bytes: Some(1),
			os_kind: "linux",
			os_name: None,
			os_version: None,
			kernel: None,
			arch: "x86_64".into(),
			virtualised: None,
			virtualisation: None,
			filesystems: Vec::new(),
			ipv4: Some(true),
			ipv6: Some(false),
			nat64: Some(false),
			instance_tags: None,
		}
	}

	fn application_info() -> server_info::TamanuInfo {
		server_info::TamanuInfo {
			tamanu_version: Some("2.0.0".into()),
			tamanu_server_kind: Some("central"),
			..Default::default()
		}
	}

	fn postgres_info() -> server_info::PostgresInfo {
		server_info::PostgresInfo {
			pg_version: Some("16.1".into()),
		}
	}

	/// A canopy status response with just the fields these tests turn on.
	fn status_response(
		check_severities: HashMap<String, CheckSeverity>,
		applications: Option<HashMap<String, bestool_canopy::schema::TargetResponse>>,
	) -> StatusResponse {
		use bestool_canopy::schema::{Entitlements, TagMap};

		let mut response = StatusResponse::builder()
			.backup_now(Vec::new())
			.check_severities(check_severities)
			.wal_archive(Vec::new())
			.names(
				Entitlements::builder()
					.applications(Vec::new())
					.certificates(Vec::new())
					.domains(Vec::new())
					.may_manage_dns(false)
					.may_manage_tls(false)
					.paused(false)
					.registered_names(Vec::new())
					.build(),
			)
			.tags(TagMap(Default::default()))
			.build();
		response.applications = applications;
		response
	}

	fn target_response(
		check_severities: HashMap<String, CheckSeverity>,
	) -> bestool_canopy::schema::TargetResponse {
		bestool_canopy::schema::TargetResponse::builder()
			.check_severities(check_severities)
			.tags(bestool_canopy::schema::TagMap(Default::default()))
			.build()
	}

	fn wire_names(health: &Option<Vec<HealthCheck>>) -> Vec<String> {
		health.iter().flatten().map(|c| c.check.clone()).collect()
	}

	fn result_of(health: &Option<Vec<HealthCheck>>, name: &str) -> Option<String> {
		health
			.iter()
			.flatten()
			.find(|c| c.check == name)
			.and_then(|c| c.result.as_ref())
			.map(|r| r.to_string())
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
	async fn blocking_check_does_not_inflate_a_sibling_latency() {
		use std::time::{Duration, Instant};

		// One check blocks its executor thread the way a synchronous subprocess
		// spawn (pm2 jlist on Windows) does inside an async fn.
		const BLOCK_MS: u64 = 500;
		fn blocking_check(_ctx: checks::MachineCx) -> BoxFuture<'static, Check> {
			Box::pin(async move {
				tokio::task::yield_now().await;
				std::thread::sleep(Duration::from_millis(BLOCK_MS));
				Check::pass("blocker", "blocked")
			})
		}

		// A sibling measures its own wall-clock latency across an await, exactly
		// as db_connect does around the connect call. With the checks driven on
		// one shared task, the blocker stalls this future while its `Instant` is
		// running and the reported latency balloons toward BLOCK_MS; on its own
		// task it stays near the real 20ms.
		fn timed_check(_ctx: checks::MachineCx) -> BoxFuture<'static, Check> {
			Box::pin(async move {
				let start = Instant::now();
				tokio::time::sleep(Duration::from_millis(20)).await;
				let latency_ms = start.elapsed().as_millis() as u64;
				Check::pass("timed", "ok").with_detail("latency_ms", latency_ms)
			})
		}

		let ctx = checks::MachineCx::builder()
			.http(reqwest::Client::new())
			.store(Arc::new(store::MemoryStore::new()))
			.build();
		let prepared = vec![
			PreparedCheck {
				idx: 0,
				name: "blocker",
				subject: Subject::Machine,
				on_wire: true,
				fut: blocking_check(ctx.clone()),
				heal: None,
			},
			PreparedCheck {
				idx: 1,
				name: "timed",
				subject: Subject::Machine,
				on_wire: true,
				fut: timed_check(ctx.clone()),
				heal: None,
			},
		];

		let results = run_checks_concurrently(prepared, None).await;
		let (_, timed) = results
			.iter()
			.find(|(idx, _)| *idx == 1)
			.expect("timed check result");
		let latency = timed
			.check
			.details
			.get("latency_ms")
			.and_then(Value::as_u64)
			.expect("latency_ms detail");
		assert!(
			latency < BLOCK_MS / 2,
			"timed check reported {latency}ms latency — a blocking sibling inflated it (checks are not isolated)"
		);
	}

	#[tokio::test(start_paused = true)]
	async fn a_hung_check_is_broken_and_the_rest_still_report() {
		let prepared = vec![
			PreparedCheck {
				idx: 0,
				name: "hung",
				subject: Subject::Machine,
				on_wire: true,
				fut: Box::pin(std::future::pending()),
				heal: None,
			},
			PreparedCheck {
				idx: 1,
				name: "quick",
				subject: Subject::Machine,
				on_wire: true,
				fut: Box::pin(async { Check::pass("quick", "ok") }),
				heal: None,
			},
		];

		let results = run_checks_concurrently(prepared, None).await;
		let status_of = |idx: usize| {
			&results
				.iter()
				.find(|(i, _)| *i == idx)
				.expect("every check reports")
				.1
				.check
				.status
		};
		assert!(matches!(status_of(0), crate::check::CheckStatus::Broken(_)));
		assert!(!matches!(
			status_of(1),
			crate::check::CheckStatus::Broken(_)
		));
	}

	#[tokio::test]
	async fn sweep_without_tamanu_omits_application_checks() {
		// No Tamanu means no application subject, so an application check is not
		// run and appears nowhere — neither on the wire nor in the results. A
		// machine check still runs.
		let sweep = perform_sweep(
			"0.0.0-test",
			None,
			reqwest::Client::new(),
			&["tamanu-central:tamanu_http".into(), "machine:memory".into()],
			&[],
			None,
			None,
			None,
			false,
			None,
			&[],
		)
		.await
		.unwrap();

		assert!(
			!sweep.results.iter().any(|o| o.check.name == "tamanu_http"),
			"an application check must be absent, not skipped, when there is no application",
		);
		let memory = sweep
			.results
			.iter()
			.find(|o| o.check.name == "memory")
			.expect("machine check should run");
		assert_eq!(memory.subject, Subject::Machine);
		assert!(!memory.check.status.is_skip());

		// And nothing describes an application at all.
		assert!(sweep.payload.applications.is_none());
		let machine = sweep.payload.machine.as_ref().expect("machine target");
		assert!(!wire_names(&machine.health).contains(&"tamanu_http".to_string()));
	}

	#[tokio::test]
	async fn a_central_sweep_reports_its_active_mobile_devices() {
		const URL: &str = "postgresql://localhost/tamanu-central";
		let Ok(pool) = bestool_postgres::pool::create_pool_sized(
			URL,
			"bestool-alertd-test",
			checks::POOL_SIZE,
			bestool_postgres::pool::Prompt::Never,
		)
		.await
		else {
			return;
		};

		let sweep = perform_sweep(
			"0.0.0-test",
			Some(targets_for(URL, true)),
			reqwest::Client::new(),
			&["machine:memory".into()],
			&[],
			None,
			None,
			None,
			false,
			Some(pool),
			&[],
		)
		.await
		.unwrap();

		let apps = sweep.payload.applications.as_ref().expect("applications");
		let central = apps
			.values()
			.find(|app| app.type_ == "tamanu-central")
			.expect("central application");
		assert!(central.detail.get("activeMobileDevices").is_some());
	}

	#[tokio::test]
	async fn the_sweep_announces_its_plan_before_any_result() {
		// The display cannot know which applications the host has, so the sweep
		// says what it will run — and says it before the first result lands.
		let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
		perform_sweep(
			"0.0.0-test",
			None,
			reqwest::Client::new(),
			&["machine:memory".into(), "machine:load".into()],
			&[],
			None,
			Some(tx),
			None,
			false,
			None,
			&[],
		)
		.await
		.unwrap();

		let first = rx.try_recv().expect("an event");
		let DoctorEvent::Planned(planned) = first else {
			panic!("the plan must arrive before any result");
		};
		assert_eq!(planned, vec!["machine:memory", "machine:load"]);
	}

	#[test]
	fn a_planned_name_matches_the_result_it_will_receive() {
		// The plan and the results must agree on identity or rows never fill.
		let outcome = postgres(Check::pass("connect", "ok"));
		assert_eq!(
			outcome.subject.identify(outcome.check.name),
			outcome.row_id()
		);
		assert_eq!(outcome.row_id(), "postgres-5432:connect");
		// And the selection name stays type-level, reaching every cluster.
		assert_eq!(outcome.qualified_name(), "postgres:connect");
	}

	/// A stand-in machine arm, for resolving subjects without a real check.
	fn machine_run() -> checks::Run {
		checks::Run::Machine(checks::Runner {
			run: |_| Box::pin(async { Check::pass("stand_in", "ok") }),
			heal: None,
		})
	}

	/// A stand-in Tamanu arm filed against the deployments `scope` admits.
	fn tamanu_run(scope: TamanuScope) -> checks::Run {
		checks::Run::Tamanu(
			scope,
			checks::Runner {
				run: |_| Box::pin(async { Check::pass("stand_in", "ok") }),
				heal: None,
			},
		)
	}

	/// A stand-in Postgres arm, filed against every cluster the sweep has.
	fn pg_run() -> checks::Run {
		checks::Run::Postgres(
			checks::PgNeeds::Nothing,
			checks::Runner {
				run: |_| Box::pin(async { Check::pass("stand_in", "ok") }),
				heal: None,
			},
		)
	}

	/// The subjects a stand-in arm reports for, in order.
	fn subjects_for(run: &checks::Run, applications: &[ApplicationRef]) -> Vec<Subject> {
		dispatches_for(run, applications, &HashSet::new())
			.iter()
			.map(Dispatch::subject)
			.collect()
	}

	/// A Postgres cluster reports for itself, so its context carries none of
	/// the Tamanu's parameters even when the sweep found the cluster through
	/// one. Otherwise a Postgres check grading configuration would silently
	/// grade the Tamanu's.
	///
	/// spec: SUBJ
	#[test]
	fn a_cluster_context_carries_none_of_the_tamanu_s_parameters() {
		use bestool_tamanu::config::{Database, TamanuConfig};

		const URL: &str = "postgresql://u@localhost/tamanu-central";
		let targets = SweepTargets {
			database_url: URL.into(),
			config: Arc::new(TamanuConfig::from_database(
				Database::from_url(URL).unwrap(),
			)),
			tamanu: Some(SweepTamanu {
				version: Version::parse("2.55.0").unwrap(),
				root: Some(PathBuf::from("/opt/tamanu")),
			}),
		};
		let tamanu = Some(ResolvedTamanu {
			version: Version::parse("2.55.0").unwrap(),
			kind: bestool_tamanu::ApiServerKind::Central,
			root: Some(PathBuf::from("/opt/tamanu")),
		});

		// A cluster's context has no field for a version, an install root or a
		// deployment configuration, so this asserts what it does carry: the
		// database it was keyed and connected by, and nothing read for another
		// application. The absences are enforced by `PgCx`'s shape.
		let cluster = pg_context(&ApplicationRef::local_postgres(5432), &targets, &None);
		assert_eq!(cluster.database_url, URL);
		assert_eq!(cluster.database.name, "tamanu-central");

		// The Tamanu on the same host still gets its own, unchanged.
		let deployment = tamanu_context(
			&ApplicationRef::tamanu(ApplicationKind::TamanuCentral),
			&targets,
			&tamanu,
			&None,
			&None,
			&Arc::new(SweepCache::new()),
		);
		assert_eq!(deployment.install_root, Some(PathBuf::from("/opt/tamanu")));
		assert!(deployment.installed_config().is_some());
		assert_eq!(deployment.version, Version::parse("2.55.0").unwrap());
	}

	/// Two clusters of one kind each get their own heal attempts, so one
	/// cluster's repair does not consume the other's allowance or defer it
	/// behind a backoff it played no part in.
	///
	/// spec: CHK#self-healing
	#[test]
	fn two_clusters_heal_under_their_own_keys() {
		let a = Subject::Application(ApplicationRef::local_postgres(5432));
		let b = Subject::Application(ApplicationRef::local_postgres(5433));
		// The selection name reaches both on purpose, so it cannot be the key.
		assert_eq!(a.qualify("connect"), b.qualify("connect"));
		assert_ne!(heal_key(&a, "connect"), heal_key(&b, "connect"));
		assert_eq!(heal_key(&a, "connect"), "postgres-5432:connect");
	}

	#[test]
	fn subjects_for_omits_application_checks_without_an_application() {
		assert_eq!(subjects_for(&machine_run(), &[]), vec![Subject::Machine]);
		assert!(subjects_for(&tamanu_run(TamanuScope::Any), &[]).is_empty());
		assert!(subjects_for(&pg_run(), &[]).is_empty());
	}

	#[test]
	fn a_check_runs_once_per_admitting_instance() {
		// Two clusters mean two results for one registry entry, each filed
		// against its own application.
		let clusters = [
			ApplicationRef::local_postgres(5432),
			ApplicationRef::local_postgres(5433),
		];
		let subjects = subjects_for(&pg_run(), &clusters);
		assert_eq!(subjects.len(), 2);
		let keys: Vec<&str> = subjects.iter().filter_map(|s| s.key()).collect();
		assert_eq!(keys, vec!["host-postgres-5432", "host-postgres-5433"]);
		// And both are selected by the one type-level name.
		assert!(
			subjects
				.iter()
				.all(|s| s.qualify("connect") == "postgres:connect")
		);
	}

	#[test]
	fn subjects_for_files_a_central_check_against_the_central_application() {
		let central = [ApplicationRef::tamanu(ApplicationKind::TamanuCentral)];
		assert_eq!(
			subjects_for(&tamanu_run(TamanuScope::Central), &central),
			vec![Subject::Application(ApplicationRef::tamanu(
				ApplicationKind::TamanuCentral
			))],
		);
		// The same check has no subject on a facility, so it does not run there.
		let facility = [ApplicationRef::tamanu(ApplicationKind::TamanuFacility)];
		assert!(subjects_for(&tamanu_run(TamanuScope::Central), &facility).is_empty());
	}

	#[test]
	fn postgres_checks_are_filed_against_postgres_not_tamanu() {
		// The four database checks grade the server, not whatever uses it.
		let both = [
			ApplicationRef::tamanu(ApplicationKind::TamanuCentral),
			ApplicationRef::local_postgres(5432),
		];
		let subject = subjects_for(&pg_run(), &both);
		assert_eq!(subject.len(), 1);
		assert_eq!(subject[0].key(), Some("host-postgres-5432"));

		// And a check reading Tamanu's own tables is not filed against Postgres.
		let tamanu = subjects_for(&tamanu_run(TamanuScope::Any), &both);
		assert_eq!(tamanu.len(), 1);
		assert_eq!(tamanu[0].key(), Some("host-tamanu-central"));
	}

	#[test]
	fn a_local_cluster_is_resolved_from_its_connection_string() {
		for url in [
			"postgresql://u@localhost/db",
			"postgresql://u@127.0.0.1/db",
			"postgresql://u@[::1]/db",
		] {
			assert_eq!(postgres_ref(url).key, "host-postgres-5432", "{url}");
		}
	}

	/// A socket host is only a socket on a platform that has them: elsewhere the
	/// connection-string parser reads the path as an ordinary TCP name, and no
	/// such cluster could be reached anyway.
	#[cfg(unix)]
	#[test]
	fn a_socket_connection_resolves_to_the_local_cluster() {
		assert_eq!(
			postgres_ref("postgresql:///db?host=/var/run/postgresql").key,
			"host-postgres-5432",
		);
	}

	#[test]
	fn a_cluster_on_another_port_is_a_different_application() {
		let a = postgres_ref("postgresql://u@localhost:5432/db");
		let b = postgres_ref("postgresql://u@localhost:5433/db");
		assert_ne!(a.key, b.key);
	}

	#[test]
	fn a_remote_cluster_is_not_claimed_as_this_machines() {
		let app = postgres_ref("postgresql://u@db.example.com:5432/tamanu");
		assert_eq!(app.key, "remote-db.example.com-5432");
		assert!(!app.key.starts_with("host-"));
	}

	#[cfg(unix)]
	#[test]
	fn a_unix_socket_is_always_local_and_carries_its_port() {
		// The socket is named `.s.PGSQL.<port>`, so a socket connection has a
		// port and reaches the same cluster as TCP on that port.
		assert!(database_is_local(
			"postgresql:///db?host=/var/run/postgresql"
		));
		let socket = postgres_ref("postgresql:///db?host=/var/run/postgresql&port=5433");
		let tcp = postgres_ref("postgresql://u@localhost:5433/db");
		assert_eq!(socket.key, tcp.key);
	}

	#[test]
	fn bare_check_name_is_rejected_with_its_qualified_forms() {
		let registry = checks::all();
		let err = validate_selection(&registry, &["disk_free".into()], "--check")
			.expect_err("a bare name must not be accepted");
		let msg = format!("{err}");
		assert!(msg.contains("machine:disk_free"), "{msg}");
	}

	#[test]
	fn bare_unknown_name_says_names_are_qualified() {
		let registry = checks::all();
		let err = validate_selection(&registry, &["no_such_check".into()], "--check")
			.expect_err("an unknown name must be rejected");
		let msg = format!("{err}");
		assert!(msg.contains("machine:disk_free"), "{msg}");
	}

	#[test]
	fn qualified_name_for_the_wrong_subject_is_rejected() {
		// disk_free is the machine's; there is no application form of it.
		let registry = checks::all();
		assert!(
			validate_selection(&registry, &["tamanu-central:disk_free".into()], "--check").is_err()
		);
		assert!(validate_selection(&registry, &["machine:disk_free".into()], "--check").is_ok());
	}

	#[test]
	fn every_name_is_unique_within_its_subject() {
		// A name identifies a check only with its subject, so the pair must be
		// unique even though the bare name need not be.
		let registry = checks::all();
		let mut seen = std::collections::HashSet::new();
		for qualified in known_qualified_names(&registry) {
			assert!(
				seen.insert(qualified.clone()),
				"duplicate check {qualified}"
			);
		}
	}

	#[test]
	fn payload_splits_checks_by_subject() {
		let results = vec![
			machine(Check::pass("disk_free", "ok")),
			central(Check::fail("migrations", "behind", "reason")),
		];
		let payload = build_payload(&machine_info(), &central_and_postgres(), &results).unwrap();

		let machine_target = payload.machine.as_ref().unwrap();
		assert_eq!(wire_names(&machine_target.health), vec!["disk_free"]);

		let apps = payload.applications.as_ref().unwrap();
		let app = apps.get(CENTRAL_KEY).expect("central application");
		assert_eq!(app.type_, "tamanu-central");
		assert_eq!(wire_names(&app.health), vec!["migrations"]);
	}

	#[test]
	fn postgres_reports_the_server_version_and_tamanu_does_not() {
		// The Postgres version is the server's own fact, not that of whatever
		// connects to it.
		let payload = build_payload(&machine_info(), &central_and_postgres(), &[]).unwrap();
		let apps = payload.applications.as_ref().unwrap();

		let pg_detail = &apps.get(POSTGRES_KEY).unwrap().detail;
		assert_eq!(pg_detail.get("pgVersion").unwrap(), "16.1");

		let tamanu_detail = &apps.get(CENTRAL_KEY).unwrap().detail;
		assert!(!tamanu_detail.contains_key("pgVersion"));
		assert_eq!(tamanu_detail.get("tamanuVersion").unwrap(), "2.0.0");
	}

	#[test]
	fn postgres_and_tamanu_are_separate_applications() {
		let results = vec![
			central(Check::fail("migrations", "behind", "reason")),
			postgres(Check::pass("checksums", "on")),
		];
		let payload = build_payload(&machine_info(), &central_and_postgres(), &results).unwrap();
		let apps = payload.applications.as_ref().unwrap();

		assert_eq!(apps.len(), 2);
		assert_eq!(apps.get(POSTGRES_KEY).unwrap().type_, "postgres");
		assert_eq!(apps.get(CENTRAL_KEY).unwrap().type_, "tamanu-central");
		assert_eq!(
			wire_names(&apps.get(POSTGRES_KEY).unwrap().health),
			vec!["checksums"]
		);
		assert_eq!(
			wire_names(&apps.get(CENTRAL_KEY).unwrap().health),
			vec!["migrations"]
		);
	}

	#[test]
	fn the_four_postgres_checks_are_scoped_to_postgres() {
		// They grade the server, so none of them is filed against Tamanu.
		let registry = checks::all();
		for name in ["connect", "version", "tuning", "checksums"] {
			let entry = registry
				.iter()
				.find(|e| e.name == name)
				.unwrap_or_else(|| panic!("{name} should be registered"));
			assert!(matches!(entry.run, checks::Run::Postgres(..)), "{name}");
		}
	}

	#[test]
	fn an_application_reports_no_bestool_version() {
		// The bestool version is about what is installed on the machine, so it
		// is the machine's fact and no application carries it.
		let payload = build_payload(&machine_info(), &central_and_postgres(), &[]).unwrap();

		let machine_detail = &payload.machine.as_ref().unwrap().detail;
		assert!(machine_detail.contains_key("bestoolVersion"));
		assert!(machine_detail.contains_key("hostname"));

		let apps = payload.applications.as_ref().unwrap();
		let app_detail = &apps.get(CENTRAL_KEY).unwrap().detail;
		assert!(!app_detail.contains_key("bestoolVersion"));
		assert!(!app_detail.contains_key("hostname"));
		assert_eq!(app_detail.get("tamanuVersion").unwrap(), "2.0.0");
	}

	#[test]
	fn a_machine_without_bestool_reports_no_bestool_version() {
		let machine = server_info::MachineInfo {
			bestool_version: None,
			..machine_info()
		};
		let payload = build_payload(&machine, &central_and_postgres(), &[]).unwrap();
		let machine_detail = &payload.machine.as_ref().unwrap().detail;
		assert!(!machine_detail.contains_key("bestoolVersion"));
		assert!(machine_detail.contains_key("hostname"));
	}

	#[test]
	fn the_two_timezones_land_on_their_own_subjects() {
		// Tamanu's configured zone is the application's; the clock zone is the
		// machine's. Neither reports the other's as its own.
		let info = server_info::TamanuInfo {
			timezone: Some("Pacific/Fiji".into()),
			..application_info()
		};
		let payload = build_payload(
			&machine_info(),
			&details(&[(
				ApplicationRef::tamanu(ApplicationKind::TamanuCentral),
				serde_json::to_value(info).unwrap(),
			)]),
			&[],
		)
		.unwrap();

		let machine_detail = &payload.machine.as_ref().unwrap().detail;
		assert_eq!(
			machine_detail.get("osTimezone").unwrap(),
			"Pacific/Auckland"
		);
		assert!(!machine_detail.contains_key("timezone"));

		let apps = payload.applications.as_ref().unwrap();
		let app_detail = &apps.get(CENTRAL_KEY).unwrap().detail;
		assert_eq!(app_detail.get("timezone").unwrap(), "Pacific/Fiji");
		assert!(!app_detail.contains_key("osTimezone"));
	}

	#[test]
	fn payload_extras_follow_their_check_subject() {
		// `payload_extras` is for data a check wants alongside its subject's
		// facts, not in its per-check entry. It must land on the subject the
		// check was filed against.
		let results = vec![
			machine(
				Check::pass("ips", "ok")
					.with_payload_extra("lanIps", serde_json::json!(["10.0.0.1"])),
			),
			central(
				Check::pass("tamanu_service", "ok")
					.with_payload_extra("services", serde_json::json!({"supervisor": "systemd"})),
			),
		];
		let payload = build_payload(&machine_info(), &central_and_postgres(), &results).unwrap();

		let machine_detail = &payload.machine.as_ref().unwrap().detail;
		assert!(machine_detail.contains_key("lanIps"));
		assert!(!machine_detail.contains_key("services"));

		let apps = payload.applications.as_ref().unwrap();
		let app_detail = &apps.get(CENTRAL_KEY).unwrap().detail;
		assert!(app_detail.contains_key("services"));
		assert!(!app_detail.contains_key("lanIps"));
	}

	#[test]
	fn payload_names_its_source_and_sends_no_flat_health() {
		let payload = build_payload(&machine_info(), &[], &[]).unwrap();
		assert_eq!(payload.source.as_deref(), Some("alertd"));
		assert!(payload.health.is_empty());
		assert!(payload.applications.is_none());
	}

	#[test]
	fn off_wire_checks_stay_out_of_their_subjects_health() {
		let results = vec![
			machine(Check::pass("on", "ok")),
			CheckOutcome {
				on_wire: false,
				..machine(Check::pass("off", "ok"))
			},
		];
		let payload = build_payload(&machine_info(), &[], &results).unwrap();
		let machine_target = payload.machine.as_ref().unwrap();
		assert_eq!(wire_names(&machine_target.health), vec!["on"]);
	}

	#[test]
	fn overall_reads_every_subject() {
		// A failing application makes the sweep failing: the operator is looking
		// at one host either way.
		let results = vec![
			machine(Check::pass("disk_free", "ok")),
			central(Check::fail("migrations", "behind", "reason")),
		];
		let payload = build_payload(&machine_info(), &central_and_postgres(), &results).unwrap();
		assert_eq!(overall_from_payload(&payload), OverallResult::Failing);
	}

	#[test]
	fn overall_reads_the_instances_of_an_instanced_check() {
		use crate::check::Instance;

		let instanced = |instances| {
			let results = vec![machine(Check::instanced("disk_free", "s", instances))];
			let payload = build_payload(&machine_info(), &[], &results).unwrap();
			overall_from_payload(&payload)
		};
		assert_eq!(
			instanced(vec![Instance::pass("/"), Instance::fail("/srv", "full")]),
			OverallResult::Failing
		);
		assert_eq!(
			instanced(vec![
				Instance::pass("/"),
				Instance::warning("/srv", "filling")
			]),
			OverallResult::Degraded
		);
		assert_eq!(instanced(vec![Instance::pass("/")]), OverallResult::Healthy);
	}

	#[test]
	fn overall_healthy_when_every_subject_passes() {
		let results = vec![machine(Check::pass("disk_free", "ok"))];
		let payload = build_payload(&machine_info(), &[], &results).unwrap();
		assert_eq!(overall_from_payload(&payload), OverallResult::Healthy);
	}

	#[test]
	fn severities_are_applied_per_subject() {
		// The same bare name is graded separately on each subject, which is the
		// whole reason a check is identified by subject and name together.
		let results = vec![
			machine(Check::fail("shared", "bad", "reason")),
			central(Check::fail("shared", "bad", "reason")),
		];
		let payload = build_payload(&machine_info(), &central_and_postgres(), &results).unwrap();
		let mut sweep = SweepResult {
			machine_id: None,
			results,
			overall: OverallResult::Failing,
			payload,
			pg_version: None,
		};

		let mut severities = SplitSeverities::default();
		severities
			.machine
			.insert("shared".into(), CheckSeverity::Skip);
		severities.applications.insert(
			CENTRAL_KEY.into(),
			HashMap::from([("shared".to_string(), CheckSeverity::Fail)]),
		);
		sweep.apply_severities(&severities);

		let status_of = |subject: Subject| {
			sweep
				.results
				.iter()
				.find(|o| o.subject == subject)
				.map(|o| o.check.status.wire_result())
				.unwrap()
		};
		assert_eq!(status_of(Subject::Machine), "skipped");
		assert_eq!(
			status_of(Subject::Application(ApplicationRef::tamanu(
				ApplicationKind::TamanuCentral
			))),
			"failed"
		);

		// Only the application's failure survives, so the sweep still fails.
		assert_eq!(sweep.overall, OverallResult::Failing);

		// And each target's wire health tracks its own capped status.
		let machine_target = sweep.payload.machine.as_ref().unwrap();
		assert_eq!(
			result_of(&machine_target.health, "shared").unwrap(),
			"skipped"
		);
		let apps = sweep.payload.applications.as_ref().unwrap();
		assert_eq!(
			result_of(&apps.get(CENTRAL_KEY).unwrap().health, "shared").unwrap(),
			"failed"
		);
	}

	#[test]
	fn apply_severities_absent_check_defaults_to_warn() {
		// A check canopy hasn't heard of yet is capped at warn, so a computed
		// failure is shown as a warning rather than promoted or left fatal.
		let results = vec![machine(Check::fail("brand_new", "bad", "reason"))];
		let payload = build_payload(&machine_info(), &[], &results).unwrap();
		let mut sweep = SweepResult {
			machine_id: None,
			results,
			overall: OverallResult::Failing,
			payload,
			pg_version: None,
		};
		sweep.apply_severities(&SplitSeverities::default());
		assert_eq!(sweep.results[0].check.status.wire_result(), "warning");
		assert_eq!(sweep.overall, OverallResult::Degraded);
	}

	#[test]
	fn an_unsplit_response_still_governs_application_checks() {
		// A canopy that answers only the ungrouped map must not leave application
		// checks ungoverned: they would all fall to the absent-check ceiling and a
		// real failure would render as a warning.
		let split = split_severities(&status_response(
			HashMap::from([("connect".to_string(), CheckSeverity::Fail)]),
			None,
		));

		let postgres = Subject::Application(ApplicationRef::local_postgres(5432));
		let map = split
			.for_subject(&postgres)
			.expect("an unsplit response must still govern applications");
		assert_eq!(map.get("connect"), Some(&CheckSeverity::Fail));
	}

	#[test]
	fn a_split_response_leaves_an_unknown_application_to_the_default() {
		// When canopy does answer per target, a key it omits is an application it
		// does not yet hold, so its checks are genuinely unknown and the
		// absent-check default is the right answer rather than the flat map.
		let split = split_severities(&status_response(
			HashMap::from([("connect".to_string(), CheckSeverity::Fail)]),
			Some(HashMap::from([(
				CENTRAL_KEY.to_string(),
				target_response(HashMap::new()),
			)])),
		));

		let unknown = Subject::Application(ApplicationRef::local_postgres(5432));
		assert!(split.for_subject(&unknown).is_none());
	}

	#[test]
	fn an_unparseable_url_still_reports_a_cluster_to_alert_on() {
		// Reporting nothing would drop the database's reachability check, and
		// being unable to alert on the database is the one thing alertd must never
		// do.
		let app = postgres_ref("this is not a connection string");
		assert_eq!(app.kind, ApplicationKind::Postgres);
		assert_eq!(app.key, "host-postgres-5432");
	}

	#[test]
	fn a_mixed_host_list_names_the_host_that_is_actually_remote() {
		// `database_is_local` calls a list local only when all of it is, so the
		// remote name must be the one that is not local — not simply the first.
		let app = postgres_ref("postgresql://u@localhost,db.example.com/tamanu");
		assert_eq!(app.key, "remote-db.example.com-5432");
	}

	#[test]
	fn every_check_reaches_the_wire_even_with_odd_details() {
		// A check used to vanish from the push if its details would not
		// deserialise, silently ceasing to be monitored.
		let odd = Check::fail("connect", "down", "refused")
			.with_detail("check", serde_json::json!({"not": "a string"}))
			.with_detail("result", serde_json::json!(42));
		let results = vec![postgres(odd)];
		let payload = build_payload(&machine_info(), &central_and_postgres(), &results).unwrap();

		let apps = payload.applications.as_ref().unwrap();
		let health = &apps.get(POSTGRES_KEY).unwrap().health;
		assert_eq!(wire_names(health), vec!["connect"]);
		assert_eq!(result_of(health, "connect").unwrap(), "failed");
	}

	#[test]
	fn a_checks_details_and_reason_reach_the_wire() {
		let check =
			Check::warning("connect", "slow", "latency high").with_detail("latency_ms", 900);
		let results = vec![postgres(check)];
		let payload = build_payload(&machine_info(), &central_and_postgres(), &results).unwrap();
		let apps = payload.applications.as_ref().unwrap();
		let entry = apps.get(POSTGRES_KEY).unwrap().health.as_ref().unwrap()[0].clone();
		assert_eq!(entry.detail.get("latency_ms").unwrap(), 900);
		assert_eq!(entry.detail.get("summary").unwrap(), "slow");
		assert_eq!(entry.detail.get("reason").unwrap(), "latency high");
		assert!(entry.extra.is_empty(), "no field rides beside the name");
	}

	#[test]
	fn flat_severities_govern_every_subject() {
		// The ungrouped endpoint answers by bare name alone, so its map applies
		// wherever that name is filed.
		let flat =
			SplitSeverities::flat(HashMap::from([("shared".to_string(), CheckSeverity::Skip)]));
		for subject in [
			Subject::Machine,
			Subject::Application(ApplicationRef::tamanu(ApplicationKind::TamanuCentral)),
			Subject::Application(ApplicationRef::local_postgres(5432)),
		] {
			let map = flat.for_subject(&subject).expect("a map for every subject");
			assert_eq!(map.get("shared"), Some(&CheckSeverity::Skip));
		}
	}

	#[test]
	fn resolve_prefers_tamanu_url_over_generic() {
		let resolved = resolve_sweep_targets_from(
			None,
			Some("postgresql://u@localhost/tamanu".into()),
			Some("postgresql://u@localhost/other".into()),
		)
		.unwrap()
		.unwrap();
		assert_eq!(resolved.database_url, "postgresql://u@localhost/tamanu");
		let tamanu = resolved.tamanu.expect("a Tamanu behind a Tamanu URL");
		// Known only through its database, so there are no install files.
		assert!(tamanu.root.is_none());
	}

	/// A generic database URL resolves a Postgres application and no Tamanu
	/// one, so every Tamanu check is absent from the sweep by subject rather
	/// than reported against a database it cannot read.
	///
	/// spec: SUBJ
	#[test]
	fn resolve_falls_back_to_generic_database_url() {
		let resolved =
			resolve_sweep_targets_from(None, None, Some("postgresql://u@localhost/other".into()))
				.unwrap()
				.unwrap();
		assert_eq!(resolved.database_url, "postgresql://u@localhost/other");
		assert!(
			resolved.tamanu.is_none(),
			"a generic database has no Tamanu behind it"
		);
	}

	/// With no Tamanu application, a Tamanu-scoped check has no subject to run
	/// against and is omitted outright.
	///
	/// spec: SUBJ
	#[test]
	fn a_generic_database_runs_postgres_checks_and_no_tamanu_ones() {
		let applications = [postgres_ref("postgresql://u@localhost/other")];
		assert_eq!(subjects_for(&pg_run(), &applications).len(), 1);
		for scope in [
			TamanuScope::Any,
			TamanuScope::Central,
			TamanuScope::Facility,
		] {
			assert!(
				subjects_for(&tamanu_run(scope), &applications).is_empty(),
				"{scope:?} has no subject on a host with no Tamanu"
			);
		}
		// The machine is always a subject, so machine checks still run.
		assert_eq!(
			subjects_for(&machine_run(), &applications),
			vec![Subject::Machine]
		);
	}

	fn targets_for(url: &str, tamanu: bool) -> SweepTargets {
		use bestool_tamanu::config::{Database, TamanuConfig};

		SweepTargets {
			database_url: url.into(),
			config: Arc::new(TamanuConfig::from_database(
				Database::from_url(url).unwrap(),
			)),
			tamanu: tamanu.then(|| SweepTamanu {
				version: Version::new(2, 0, 0),
				root: None,
			}),
		}
	}

	/// mSupply is reported wherever it is installed, with or without a database
	/// to run Tamanu or Postgres checks against.
	///
	/// spec: SUBJ
	#[test]
	fn the_certificate_checks_are_selectable_on_msupply_and_tamanu() {
		let registry = checks::all();
		let names: Vec<String> = [
			"msupply:caddy_certs",
			"msupply:canopy_certificates",
			"tamanu-central:canopy_certificates",
			"tamanu-facility:caddy_certs",
		]
		.map(String::from)
		.into();
		validate_selection(&registry, &names, "--check").unwrap();
		assert!(validate_selection(&registry, &["msupply:migrations".into()], "--check").is_err());
		assert!(
			validate_selection(&registry, &["postgres:caddy_certs".into()], "--check").is_err()
		);
	}

	fn cluster(port: u16) -> SweepCluster {
		SweepCluster {
			port,
			connection: None,
			pool: None,
		}
	}

	/// spec: SUBJ
	#[test]
	fn a_defined_cluster_is_a_postgres_application_whether_or_not_a_deployment_uses_it() {
		assert_eq!(
			sweep_applications(None, None, &[cluster(5433)], false, false),
			vec![ApplicationRef::local_postgres(5433)]
		);

		let targets = targets_for("postgresql://u@localhost/tamanu", true);
		assert_eq!(
			sweep_applications(
				Some(&targets),
				Some(ApiServerKind::Central),
				&[cluster(5433)],
				false,
				false
			),
			vec![
				ApplicationRef::tamanu(ApplicationKind::TamanuCentral),
				ApplicationRef::local_postgres(5432),
				ApplicationRef::local_postgres(5433),
			]
		);
	}

	/// spec: SUBJ
	#[test]
	fn a_defined_cluster_on_the_deployments_port_is_that_application() {
		let targets = targets_for("postgresql://u@localhost/tamanu", true);
		let applications = sweep_applications(
			Some(&targets),
			Some(ApiServerKind::Central),
			&[cluster(5432), cluster(5432)],
			false,
			false,
		);
		assert_eq!(
			applications
				.iter()
				.filter(|app| app.kind == ApplicationKind::Postgres)
				.count(),
			1
		);
	}

	/// spec: SUBJ
	#[test]
	fn the_connection_checks_are_left_off_a_cluster_with_no_connection() {
		let applications = vec![
			ApplicationRef::local_postgres(5432),
			ApplicationRef::local_postgres(5433),
		];
		let unconnected = HashSet::from([ApplicationRef::local_postgres(5433)]);

		let registry = checks::all();
		let subjects = |name: &str| -> Vec<Subject> {
			let entry = registry.iter().find(|entry| entry.name == name).unwrap();
			dispatches_for(&entry.run, &applications, &unconnected)
				.iter()
				.map(Dispatch::subject)
				.collect()
		};
		let both = vec![
			Subject::Application(ApplicationRef::local_postgres(5432)),
			Subject::Application(ApplicationRef::local_postgres(5433)),
		];
		assert_eq!(subjects("connect"), both, "connect says there is none");
		assert_eq!(
			subjects("version"),
			vec![Subject::Application(ApplicationRef::local_postgres(5432))]
		);
		assert_eq!(subjects("tuning"), subjects("version"));
		assert_eq!(subjects("checksums"), subjects("version"));
	}

	#[test]
	fn msupply_is_an_application_even_with_no_targets() {
		assert_eq!(
			sweep_applications(None, None, &[], true, false),
			vec![ApplicationRef::msupply()]
		);
		assert!(sweep_applications(None, None, &[], false, false).is_empty());
	}

	#[test]
	fn a_tamanu_only_host_does_not_report_msupply() {
		let targets = targets_for("postgresql://u@localhost/tamanu", true);
		let applications = sweep_applications(
			Some(&targets),
			Some(ApiServerKind::Central),
			&[],
			false,
			false,
		);
		assert_eq!(
			applications,
			vec![
				ApplicationRef::tamanu(ApplicationKind::TamanuCentral),
				ApplicationRef::local_postgres(5432),
			]
		);
	}

	#[test]
	fn msupply_sits_beside_tamanu_and_postgres() {
		let targets = targets_for("postgresql://u@localhost/tamanu", true);
		let applications = sweep_applications(
			Some(&targets),
			Some(ApiServerKind::Facility),
			&[],
			true,
			false,
		);
		assert_eq!(
			applications,
			vec![
				ApplicationRef::tamanu(ApplicationKind::TamanuFacility),
				ApplicationRef::local_postgres(5432),
				ApplicationRef::msupply(),
			]
		);

		let generic = targets_for("postgresql://u@localhost/other", false);
		let applications = sweep_applications(Some(&generic), None, &[], true, false);
		assert_eq!(
			applications,
			vec![
				ApplicationRef::local_postgres(5432),
				ApplicationRef::msupply()
			]
		);
	}

	/// On a host with mSupply and nothing else, the only application checks are
	/// the two certificate checks, and every other application check is absent.
	///
	/// spec: SUBJ
	#[test]
	fn an_msupply_host_runs_exactly_the_two_certificate_checks() {
		let applications = sweep_applications(None, None, &[], true, false);
		let mut names = Vec::new();
		for entry in checks::all() {
			for dispatch in dispatches_for(&entry.run, &applications, &HashSet::new()) {
				if let Subject::Application(app) = dispatch.subject() {
					assert_eq!(app, ApplicationRef::msupply());
					names.push(entry.name);
				}
			}
		}
		assert_eq!(names, vec!["caddy_certs", "canopy_certificates"]);
	}

	#[test]
	fn a_tamanu_host_runs_the_certificate_checks_for_tamanu_only() {
		let tamanu = ApplicationRef::tamanu(ApplicationKind::TamanuCentral);
		let applications = [tamanu.clone(), ApplicationRef::local_postgres(5432)];
		for name in ["caddy_certs", "canopy_certificates"] {
			let entry = checks::all().into_iter().find(|e| e.name == name).unwrap();
			assert_eq!(
				subjects_for(&entry.run, &applications),
				vec![Subject::Application(tamanu.clone())],
				"{name}"
			);
		}
	}

	#[test]
	fn the_caddy_attribution_covers_the_applications_the_sweep_found() {
		let tamanu = Some(ResolvedTamanu {
			version: Version::new(2, 0, 0),
			kind: ApiServerKind::Facility,
			root: None,
		});
		let targets = targets_for("postgresql://u@localhost/tamanu", true);

		let slugs = |apps: Vec<HostApplication>| -> Vec<String> {
			apps.into_iter().map(|app| app.type_slug).collect()
		};
		assert_eq!(
			slugs(host_applications(Some(&targets), tamanu.as_ref(), true)),
			["tamanu-facility", "msupply"]
		);
		assert_eq!(
			slugs(host_applications(Some(&targets), tamanu.as_ref(), false)),
			["tamanu-facility"]
		);
		assert_eq!(slugs(host_applications(None, None, true)), ["msupply"]);
		assert!(host_applications(None, None, false).is_empty());
	}

	/// An mSupply application reports its type and its product version, and
	/// none of a Tamanu's or a cluster's facts.
	///
	/// spec: SUBJ
	#[test]
	fn msupply_reports_its_type_and_version_only() {
		let details = vec![(
			ApplicationRef::msupply(),
			serde_json::to_value(server_info::MsupplyInfo {
				msupply_version: Some("2.17.06".into()),
			})
			.unwrap(),
		)];
		let payload = build_payload(&machine_info(), &details, &[]).unwrap();
		let report = payload
			.applications
			.as_ref()
			.unwrap()
			.get("host-msupply")
			.unwrap();
		assert_eq!(report.type_, "msupply");
		assert_eq!(report.detail.len(), 1);
		assert_eq!(report.detail.get("msupplyVersion").unwrap(), "2.17.06");
	}

	#[test]
	fn an_unpinned_msupply_version_is_absent() {
		let info = serde_json::to_value(server_info::MsupplyInfo::default()).unwrap();
		assert_eq!(info, serde_json::json!({}));
	}

	#[test]
	fn tupaia_is_an_application_even_with_no_targets() {
		assert_eq!(
			sweep_applications(None, None, &[], false, true),
			vec![ApplicationRef::tupaia()]
		);
		let targets = targets_for("postgresql://u@localhost/tamanu", true);
		assert!(
			!sweep_applications(
				Some(&targets),
				Some(ApiServerKind::Central),
				&[],
				true,
				false
			)
			.contains(&ApplicationRef::tupaia())
		);
	}

	/// On a host with Tupaia and nothing else, no application check runs, while
	/// every machine check still does.
	///
	/// spec: SUBJ
	#[test]
	fn a_tupaia_host_runs_only_machine_checks() {
		let applications = sweep_applications(None, None, &[], false, true);
		let registry = checks::all();
		let mut machine_checks = 0;
		for entry in &registry {
			for dispatch in dispatches_for(&entry.run, &applications, &HashSet::new()) {
				match dispatch.subject() {
					Subject::Machine => machine_checks += 1,
					Subject::Application(app) => {
						panic!("{} ran for {app:?}", entry.name)
					}
				}
			}
		}
		let expected = registry
			.iter()
			.filter(|entry| matches!(entry.run, checks::Run::Machine(_)))
			.count();
		assert_eq!(machine_checks, expected);
		assert!(machine_checks > 0);
	}

	/// A Tupaia application reports its type and its checked-out commit, and
	/// none of another application's facts.
	///
	/// spec: SUBJ
	#[test]
	fn tupaia_reports_its_type_and_version_only() {
		let commit = "0123456789abcdef0123456789abcdef01234567";
		let details = vec![(
			ApplicationRef::tupaia(),
			serde_json::to_value(server_info::TupaiaInfo {
				tupaia_version: Some(commit.into()),
			})
			.unwrap(),
		)];
		let payload = build_payload(&machine_info(), &details, &[]).unwrap();
		let report = payload
			.applications
			.as_ref()
			.unwrap()
			.get("host-tupaia")
			.unwrap();
		assert_eq!(report.type_, "tupaia");
		assert_eq!(report.detail.len(), 1);
		assert_eq!(report.detail.get("tupaiaVersion").unwrap(), commit);

		let info = serde_json::to_value(server_info::TupaiaInfo::default()).unwrap();
		assert_eq!(info, serde_json::json!({}));
	}

	/// A sweep that observes an application's compute to be off drops the state
	/// that does not outlive it, and keeps the state that does. Doing it here
	/// rather than in each check is what makes it impossible to forget.
	///
	/// spec: SUB#check-state
	#[tokio::test]
	async fn a_sweep_drops_state_the_compute_carried() {
		use crate::runtime::{Compute, fake::FakeRuntime};
		use crate::store::{CheckStore, CheckStoreJson, Lifetime, MemoryStore};

		let store = MemoryStore::new();
		store
			.put("counters", b"before", Lifetime::UntilCompute)
			.await;
		store.put("queue", b"before", Lifetime::Durable).await;

		let asleep = FakeRuntime {
			compute: Some(Compute::SwitchedOff),
			..FakeRuntime::empty()
		};
		discard_state_held_until_compute(&asleep, &store).await;

		assert!(store.get("counters").await.is_none());
		assert_eq!(store.get("queue").await.as_deref(), Some(&b"before"[..]));
		// The extension trait is in scope for the store the checks are handed.
		let _: Option<u8> = store.get_json("counters").await;
	}

	/// An application whose compute is on keeps everything: nothing observed the
	/// sleep the discard exists for.
	#[tokio::test]
	async fn a_running_application_keeps_its_state() {
		use crate::runtime::fake::FakeRuntime;
		use crate::store::{CheckStore, Lifetime, MemoryStore};

		let store = MemoryStore::new();
		store
			.put("counters", b"before", Lifetime::UntilCompute)
			.await;

		discard_state_held_until_compute(&FakeRuntime::empty(), &store).await;
		assert_eq!(store.get("counters").await.as_deref(), Some(&b"before"[..]));
	}

	#[test]
	fn resolve_without_any_url_is_none() {
		assert!(
			resolve_sweep_targets_from(None, None, None)
				.unwrap()
				.is_none()
		);
	}

	#[test]
	fn payload_skip_result_on_wire() {
		// The whole point of distinguishing Skip from Fail/Warning is that
		// "we don't know" shouldn't fire alerts downstream of the wire format.
		let results = vec![
			machine(Check::pass("a", "ok")),
			machine(Check::skip("b", "not run", "reason")),
		];
		let payload = build_payload(&machine_info(), &[], &results).unwrap();
		let machine_target = payload.machine.as_ref().unwrap();
		assert_eq!(result_of(&machine_target.health, "b").unwrap(), "skipped");
	}
}
