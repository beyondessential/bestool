//! Compression codecs over synchronous readers.

// spec: WAL

use std::io::{self, BufReader, Read};

use flate2::read::MultiGzDecoder;
use snafu::Snafu;

use super::layout::{Compression, UnsupportedCompression};

/// The zstd level every file is written at.
pub const ZSTD_LEVEL: i32 = 1;

const ZSTD_WINDOW_LOG: u32 = 19;

/// Compress `source` with zstd, yielding the compressed bytes as they are read.
///
/// The parameters are fixed (level 1, single-threaded, a fixed window, the
/// content checksum flag set, no dictionary, no content size), so compressing
/// the same input twice gives identical bytes.
pub fn zstd_encoder<R: Read>(source: R) -> io::Result<impl Read> {
	let mut encoder = zstd::stream::read::Encoder::new(source, ZSTD_LEVEL)?;
	encoder.include_checksum(true)?;
	encoder.include_contentsize(false)?;
	encoder.include_dictid(false)?;
	encoder.long_distance_matching(false)?;
	encoder.window_log(ZSTD_WINDOW_LOG)?;
	Ok(encoder)
}

#[derive(Debug, Snafu)]
#[non_exhaustive]
pub enum DecoderError {
	#[snafu(transparent)]
	Unsupported { source: UnsupportedCompression },
	#[snafu(display("starting decompression"), context(false))]
	Io { source: io::Error },
}

/// Decompress `source`, stored under `compression`, yielding the original
/// bytes as they are read.
pub fn decoder<'a, R: Read + Send + 'a>(
	compression: Compression,
	source: R,
) -> Result<Box<dyn Read + Send + 'a>, DecoderError> {
	Ok(match compression {
		Compression::Zstd => Box::new(zstd::stream::read::Decoder::new(source)?),
		Compression::Gzip => Box::new(MultiGzDecoder::new(BufReader::new(source))),
		Compression::None => Box::new(source),
		Compression::Unsupported(unsupported) => return Err(unsupported.into()),
	})
}

#[cfg(test)]
mod tests {
	use std::io::Write as _;

	use flate2::{Compression as GzLevel, write::GzEncoder};

	use super::*;

	/// Compressible but not trivially so: a repeating ramp with a pseudo-random
	/// byte mixed in.
	fn sample() -> Vec<u8> {
		let mut state = 0x2545_f491_u32;
		(0..3 << 20)
			.map(|i: u32| {
				state ^= state << 13;
				state ^= state >> 17;
				state ^= state << 5;
				if i.is_multiple_of(7) {
					state as u8
				} else {
					(i / 64) as u8
				}
			})
			.collect()
	}

	fn read_all(mut reader: impl Read) -> Vec<u8> {
		let mut out = Vec::new();
		reader.read_to_end(&mut out).unwrap();
		out
	}

	fn zstd(input: &[u8]) -> Vec<u8> {
		read_all(zstd_encoder(input).unwrap())
	}

	#[test]
	fn zstd_is_deterministic() {
		let input = sample();
		let first = zstd(&input);
		assert!(first.len() < input.len());
		assert_eq!(first, zstd(&input));
	}

	#[test]
	fn zstd_sets_the_checksum_flag() {
		let compressed = zstd(b"hello");
		assert_eq!(&compressed[..4], &[0x28, 0xB5, 0x2F, 0xFD]);
		let descriptor = compressed[4];
		assert_ne!(descriptor & 0b0000_0100, 0, "content checksum flag");
		assert_eq!(descriptor & 0b0000_0011, 0, "dictionary id flag");
		assert_eq!(descriptor & 0b1100_0000, 0, "content size flag");
	}

	#[test]
	fn zstd_round_trip() {
		let input = sample();
		let compressed = zstd(&input);
		let decoded = read_all(decoder(Compression::Zstd, compressed.as_slice()).unwrap());
		assert_eq!(decoded, input);
	}

	#[test]
	fn zstd_round_trip_empty() {
		let compressed = zstd(b"");
		let decoded = read_all(decoder(Compression::Zstd, compressed.as_slice()).unwrap());
		assert!(decoded.is_empty());
	}

	#[test]
	fn gzip_round_trip() {
		let input = sample();
		let mut encoder = GzEncoder::new(Vec::new(), GzLevel::default());
		encoder.write_all(&input).unwrap();
		let compressed = encoder.finish().unwrap();
		let decoded = read_all(decoder(Compression::Gzip, compressed.as_slice()).unwrap());
		assert_eq!(decoded, input);
	}

	#[test]
	fn identity_round_trip() {
		let input = sample();
		let decoded = read_all(decoder(Compression::None, input.as_slice()).unwrap());
		assert_eq!(decoded, input);
	}

	#[test]
	fn unsupported_is_refused() {
		let Err(error) = decoder(
			Compression::Unsupported(UnsupportedCompression::Lz4),
			&b""[..],
		) else {
			panic!("lz4 decoder");
		};
		assert!(matches!(
			error,
			DecoderError::Unsupported {
				source: UnsupportedCompression::Lz4
			}
		));
	}

	#[test]
	fn corrupt_zstd_fails_to_read() {
		let mut compressed = zstd(&sample());
		let middle = compressed.len() / 2;
		compressed[middle] ^= 0xFF;
		let mut reader = decoder(Compression::Zstd, compressed.as_slice()).unwrap();
		assert!(reader.read_to_end(&mut Vec::new()).is_err());
	}
}
