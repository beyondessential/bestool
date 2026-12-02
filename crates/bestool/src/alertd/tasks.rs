use std::{collections::BTreeMap, sync::Arc, time::Duration};

use futures::{future::BoxFuture, stream::BoxStream};
use serde_json::Value;

use bes_errors::Result;
use bestool_alertd::canopy::CanopyClient;

use crate::alertd::context::InternalContext;

/// Shared resources passed to background tasks on every tick.
///
/// The `reqwest::Client` is shared with the daemon's other consumers so its
/// connection pool stays warm across tick intervals.
#[derive(Clone)]
pub struct TaskContext {
	pub http_client: reqwest::Client,
	pub canopy_client: Option<Arc<CanopyClient>>,
	/// Bumped on each reload request (SIGHUP/SIGUSR1); a task can
	/// `reload.changed().await` to refresh its state without a restart.
	pub reload: tokio::sync::watch::Receiver<u64>,
	/// Handle to ask the daemon to restart itself, for a task that has replaced
	/// the running binary. `None` in detached test contexts. Only the Windows
	/// self-update task replaces the binary.
	#[cfg(windows)]
	pub restart: Option<crate::alertd::daemon::RestartTrigger>,
	/// Query parameters of the request, for HTTP endpoint handlers. Empty on the
	/// periodic `run` tick.
	pub query: BTreeMap<String, String>,
}

impl TaskContext {
	pub(crate) fn from_internal(ctx: &InternalContext) -> Self {
		Self {
			http_client: ctx.http_client.clone(),
			canopy_client: ctx.canopy_client.clone(),
			reload: ctx.reload.clone(),
			#[cfg(windows)]
			restart: ctx.restart.clone(),
			query: BTreeMap::new(),
		}
	}
}

/// A periodic background task registered with the daemon.
///
/// The daemon spawns one tokio task per registered plugin at startup and ticks
/// it at `interval()`. Each tick counts as activity for the watchdog. Errors
/// returned from `run` are logged but don't kill the daemon.
///
/// Tasks can optionally expose HTTP endpoints (e.g. to surface their latest
/// computed state, or to trigger an on-demand re-run) via [`Self::http_endpoints`].
/// The daemon mounts each at `/tasks/{task-name}/{endpoint-name}` and routes
/// matching requests to the handler.
pub trait BackgroundTask: Send + Sync + 'static {
	fn name(&self) -> &'static str;
	fn interval(&self) -> Duration;
	fn run<'a>(&'a self, ctx: &'a TaskContext) -> BoxFuture<'a, Result<()>>;
	/// Endpoints this task wants the daemon to expose under
	/// `/tasks/{self.name()}/{endpoint.name}`.
	///
	/// Default is "no endpoints". Endpoint handlers are 'static closures, so
	/// they should capture an `Arc` of whatever shared state they need rather
	/// than borrowing from `self`.
	fn http_endpoints(&self) -> Vec<TaskEndpoint> {
		Vec::new()
	}
}

/// One HTTP endpoint a `BackgroundTask` exposes through the daemon.
pub struct TaskEndpoint {
	/// Name segment appended after `/tasks/{task}/` to form the URL path.
	pub name: &'static str,
	pub handler: TaskEndpointHandler,
	/// Whether the endpoint changes state beyond the daemon, and so answers only
	/// to the superuser, and only over POST.
	///
	/// The daemon binds loopback, which makes every local process a caller: an
	/// unguarded endpoint that repointed a production DNS record would be
	/// reachable by any unprivileged user on the box, and — being a GET — by a
	/// fire-and-forget `<img src>` in any page loaded in a browser on the host,
	/// which needs no CORS permission to take effect. POST closes the second and
	/// identifying the caller closes the first.
	pub guarded: bool,
	/// Whether the endpoint answers only to a POST, whoever the caller is.
	///
	/// For an endpoint that any local user may reach but that changes state,
	/// such as one the postgres user's archive command calls: the method keeps
	/// a page loaded in a browser on the host from triggering it, and what the
	/// endpoint does is limited by what it checks of the request, not by who
	/// asks. Always true of a [`guarded`](Self::guarded) endpoint.
	pub post_only: bool,
}

impl TaskEndpoint {
	/// An endpoint that only reports, which any local caller may read.
	pub fn open(name: &'static str, handler: TaskEndpointHandler) -> Self {
		Self {
			name,
			handler,
			guarded: false,
			post_only: false,
		}
	}

	/// An endpoint any local caller may POST to. See [`TaskEndpoint::post_only`].
	pub fn posted(name: &'static str, handler: TaskEndpointHandler) -> Self {
		Self {
			name,
			handler,
			guarded: false,
			post_only: true,
		}
	}

	/// An endpoint that changes state. See [`TaskEndpoint::guarded`].
	pub fn guarded(name: &'static str, handler: TaskEndpointHandler) -> Self {
		Self {
			name,
			handler,
			guarded: true,
			post_only: true,
		}
	}
}

/// Handler invoked when a request hits `/tasks/{task}/{endpoint}`.
///
/// The daemon hands the handler a fresh `TaskContext` (built from the
/// daemon's own resources) and awaits the future.
pub type TaskEndpointHandler =
	Arc<dyn Fn(TaskContext) -> BoxFuture<'static, TaskEndpointResponse> + Send + Sync + 'static>;

/// What an endpoint handler returns to the daemon for it to serialise.
///
/// `JsonLines` is for streaming: the daemon writes each yielded `Value` as a
/// JSON-encoded line followed by `\n`, with `Content-Type:
/// application/x-ndjson`. That's how the doctor's "recompute" endpoint
/// surfaces per-check progress to consumers like `bestool tamanu doctor`.
pub enum TaskEndpointResponse {
	Json(Value),
	JsonLines(BoxStream<'static, Value>),
	/// 4xx / 5xx response with a plain-text body.
	Error {
		status: u16,
		message: String,
	},
}
