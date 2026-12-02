use snafu::Snafu;

/// Error type for driver operations.
#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum Error {
	#[snafu(context(false), display("GPIO error, check the pin numbers"))]
	Gpio { source: rppal::gpio::Error },

	#[snafu(
		context(false),
		display("SPI error, check settings or increase spidev.bufsiz")
	)]
	Spi { source: rppal::spi::Error },

	#[snafu(context(false), display("local (non-SPI/GPIO) I/O error"))]
	Io { source: std::io::Error },
}

/// Convenience type for Results in this crate.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
	use std::error::Error as _;

	use super::*;

	#[test]
	fn io_error_converts_and_keeps_its_source() {
		fn fails() -> Result<()> {
			Err(std::io::Error::other("disk on fire"))?
		}

		let err = fails().unwrap_err();
		assert!(matches!(err, Error::Io { .. }));
		assert_eq!(err.to_string(), "local (non-SPI/GPIO) I/O error");
		assert_eq!(err.source().unwrap().to_string(), "disk on fire");
	}

	#[test]
	fn spi_error_display_carries_the_hint() {
		let err = Error::from(rppal::spi::Error::BitsPerWordNotSupported(9));
		assert_eq!(
			err.to_string(),
			"SPI error, check settings or increase spidev.bufsiz"
		);
	}
}
