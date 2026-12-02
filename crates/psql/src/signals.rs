use std::sync::atomic::{AtomicBool, Ordering};

use snafu::{ResultExt as _, Snafu};

#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(display("registering the Ctrl-C handler"))]
	RegisterHandler { source: ctrlc::Error },
}

static SIGINT_RECEIVED: AtomicBool = AtomicBool::new(false);

pub(crate) fn sigint_received() -> bool {
	SIGINT_RECEIVED.load(Ordering::SeqCst)
}

pub(crate) fn reset_sigint() {
	SIGINT_RECEIVED.store(false, Ordering::SeqCst);
}

pub fn register_sigint_handler() -> Result<(), Error> {
	ctrlc::set_handler(move || {
		SIGINT_RECEIVED.store(true, Ordering::SeqCst);
	})
	.context(RegisterHandlerSnafu)
}
