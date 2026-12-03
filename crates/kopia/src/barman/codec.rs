//! Compression and encryption over synchronous readers and writers.

// spec: WAL

use std::io::{self, Read, Write};

use super::keys::Recipients;

/// The zstd level every file is written at.
const ZSTD_LEVEL: i32 = 1;

const ZSTD_WINDOW_LOG: u32 = 19;

/// Compress `source` with zstd, yielding the compressed bytes as they are read.
///
/// The parameters are fixed (level 1, single-threaded, a fixed window, the
/// content checksum flag set, no dictionary, no content size), so compressing
/// the same input twice gives identical bytes.
pub(super) fn zstd_encoder<R: Read>(source: R) -> io::Result<impl Read> {
	let mut encoder = zstd::stream::read::Encoder::new(source, ZSTD_LEVEL)?;
	encoder.include_checksum(true)?;
	encoder.include_contentsize(false)?;
	encoder.include_dictid(false)?;
	encoder.long_distance_matching(false)?;
	encoder.window_log(ZSTD_WINDOW_LOG)?;
	Ok(encoder)
}

/// Decompress zstd `source`, yielding the original bytes as they are read.
pub(super) fn zstd_decoder<'a, R: Read + 'a>(source: R) -> io::Result<impl Read + 'a> {
	zstd::stream::read::Decoder::new(source)
}

/// Compress `source` with zstd, then encrypt it to `recipients`, writing the
/// object's bytes to `sink`, which is returned once the object is complete.
pub(super) fn seal<W: Write>(source: impl Read, recipients: &Recipients, sink: W) -> io::Result<W> {
	let mut encrypted = recipients.encrypt(sink)?;
	io::copy(&mut zstd_encoder(source)?, &mut encrypted)?;
	encrypted.finish()
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::barman::keys::{Identities, Identity};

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
		let decoded = read_all(zstd_decoder(zstd(&input).as_slice()).unwrap());
		assert_eq!(decoded, input);
	}

	#[test]
	fn zstd_round_trip_empty() {
		let decoded = read_all(zstd_decoder(zstd(b"").as_slice()).unwrap());
		assert!(decoded.is_empty());
	}

	#[test]
	fn corrupt_zstd_fails_to_read() {
		let mut compressed = zstd(&sample());
		let middle = compressed.len() / 2;
		compressed[middle] ^= 0xFF;
		let mut reader = zstd_decoder(compressed.as_slice()).unwrap();
		assert!(reader.read_to_end(&mut Vec::new()).is_err());
	}

	#[test]
	fn sealed_objects_open_to_the_original() {
		let identity = Identity::from(age::x25519::Identity::generate());
		let recipients = Recipients::new([identity.recipient().clone()]).unwrap();
		let input = sample();
		let sealed = seal(input.as_slice(), &recipients, Vec::new()).unwrap();
		assert!(sealed.starts_with(b"age-encryption.org/v1\n"));
		assert_ne!(
			sealed,
			seal(input.as_slice(), &recipients, Vec::new()).unwrap()
		);

		let identities = Identities::new([identity]).unwrap();
		let (_, plaintext) = identities.open(sealed.as_slice()).unwrap();
		assert_eq!(read_all(zstd_decoder(plaintext).unwrap()), input);
	}
}
