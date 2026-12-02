//! Error handling shared by BES tools.
//!
//! Libraries define their own error types with [`snafu`]. Application code (binaries, and the
//! command entry points libraries export for them) returns [`AppError`], which carries a message,
//! an optional cause, and the place it was raised. Build one with [`snafu::whatever!`] or
//! [`snafu::ResultExt::whatever_context`], which work with any function returning [`Result`].
//!
//! [`one_line`] renders any error and its causes on a single line, for log lines and status
//! fields.

use std::{
	error::Error as StdError,
	fmt::{self, Display},
	panic::Location,
};

use snafu::{CleanedErrorText, Snafu};

/// An application error: a message, an optional cause, and where it was raised.
#[derive(Debug, Snafu)]
#[snafu(whatever, display("{message}"))]
pub struct AppError {
	#[snafu(source(from(Box<dyn StdError + Send + Sync>, Some)))]
	source: Option<Box<dyn StdError + Send + Sync>>,
	message: String,
	#[snafu(implicit)]
	location: snafu::Location,
}

impl AppError {
	/// Where the error was raised.
	pub fn location(&self) -> &'static Location<'static> {
		self.location
	}
}

/// A result defaulting to [`AppError`].
pub type Result<T, E = AppError> = std::result::Result<T, E>;

/// Renders an error and its causes on one line.
///
/// Each link in the chain is separated by `": "`. A link whose message already ends with its
/// cause's message is trimmed, so `Display` impls that embed their source are not repeated, and a
/// link left empty by that is skipped. An [`AppError`] link is followed by where it was raised;
/// use [`OneLine::without_locations`] for text that leaves this machine.
pub fn one_line<'a>(err: &'a (dyn StdError + 'static)) -> OneLine<'a> {
	OneLine {
		err,
		locations: true,
	}
}

/// See [`one_line`].
pub struct OneLine<'a> {
	err: &'a (dyn StdError + 'static),
	locations: bool,
}

impl<'a> OneLine<'a> {
	/// Leaves out where each [`AppError`] was raised.
	///
	/// For text that leaves this machine or is read by someone who cannot act on a source
	/// position: a report field sent to canopy, a status payload, a message shown to an operator.
	/// Log lines keep the locations.
	pub fn without_locations(self) -> Self {
		Self {
			locations: false,
			..self
		}
	}
}

impl Display for OneLine<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let links = std::iter::successors(Some(self.err), |&err| err.source());
		let mut first = true;
		for (link, (_, text, _)) in links.zip(CleanedErrorText::new(self.err)) {
			let location = self
				.locations
				.then(|| link.downcast_ref::<AppError>().map(AppError::location))
				.flatten();
			if text.is_empty() && location.is_none() {
				continue;
			}

			if !first {
				f.write_str(": ")?;
			}
			first = false;

			f.write_str(&text)?;
			if let Some(location) = location {
				if !text.is_empty() {
					f.write_str(" ")?;
				}
				write!(f, "(at {}:{})", location.file(), location.line())?;
			}
		}
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use snafu::{whatever, ResultExt};

	use super::*;

	#[derive(Debug, Snafu)]
	#[snafu(display("reading the config"))]
	struct ReadConfig {
		source: std::io::Error,
	}

	#[derive(Debug, Snafu)]
	#[snafu(display("loading: {source}"))]
	struct Load {
		source: ReadConfig,
	}

	fn io_error() -> std::io::Error {
		std::io::Error::new(std::io::ErrorKind::NotFound, "no such file")
	}

	#[test]
	fn joins_the_chain() {
		let err = ReadConfig { source: io_error() };
		assert_eq!(
			one_line(&err).to_string(),
			"reading the config: no such file"
		);
	}

	#[test]
	fn trims_a_message_that_embeds_its_source() {
		let err = Load {
			source: ReadConfig { source: io_error() },
		};
		assert_eq!(
			one_line(&err).to_string(),
			"loading: reading the config: no such file"
		);
	}

	#[test]
	fn appends_where_an_app_error_was_raised() {
		fn fails() -> Result<()> {
			Err(io_error()).whatever_context("starting up")
		}

		let err = fails().unwrap_err();
		// The path separator is the compiling platform's, so take it from the location.
		let at = format!("{}:{}", err.location().file(), err.location().line());
		assert_eq!(
			one_line(&err).to_string(),
			format!("starting up (at {at}): no such file")
		);
	}

	#[test]
	fn without_locations_leaves_the_position_out() {
		fn fails() -> Result<()> {
			Err(io_error()).whatever_context("starting up")
		}

		let err = fails().unwrap_err();
		assert_eq!(
			one_line(&err).without_locations().to_string(),
			"starting up: no such file"
		);
	}

	#[test]
	fn app_error_without_a_source() {
		fn fails() -> Result<()> {
			whatever!("nothing to do");
		}

		let err = fails().unwrap_err();
		assert!(err.source().is_none());
		assert!(one_line(&err).to_string().starts_with("nothing to do (at "));
	}
}
