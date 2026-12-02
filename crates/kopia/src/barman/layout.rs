//! barman-cloud's object layout: compression suffixes, key building and key
//! classification.

// spec: WAL

use jiff::Timestamp;
use snafu::Snafu;
use winnow::{
	ModalResult, Parser,
	combinator::{alt, empty, eof, terminated},
	token::take,
};

use super::{
	destination::ServerRoot,
	name::{SegmentName, Timeline, WalFile, wal_file},
};

/// The compression an object is stored under, named by its key's suffix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Compression {
	/// `.zst`, which this library writes.
	Zstd,
	/// `.gz`.
	Gzip,
	/// No suffix: stored uncompressed.
	None,
	/// A suffix barman-cloud writes that this library does not read.
	Unsupported(UnsupportedCompression),
}

impl Compression {
	pub fn suffix(self) -> &'static str {
		match self {
			Self::Zstd => ".zst",
			Self::Gzip => ".gz",
			Self::None => "",
			Self::Unsupported(unsupported) => unsupported.suffix(),
		}
	}

	pub fn is_supported(self) -> bool {
		!matches!(self, Self::Unsupported(_))
	}
}

/// A compression barman-cloud writes that this library does not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Snafu)]
#[non_exhaustive]
pub enum UnsupportedCompression {
	#[snafu(display("unsupported compression bzip2 (.bz2)"))]
	Bzip2,
	#[snafu(display("unsupported compression xz (.xz)"))]
	Xz,
	#[snafu(display("unsupported compression snappy (.snappy)"))]
	Snappy,
	#[snafu(display("unsupported compression lz4 (.lz4)"))]
	Lz4,
}

impl UnsupportedCompression {
	pub fn suffix(self) -> &'static str {
		match self {
			Self::Bzip2 => ".bz2",
			Self::Xz => ".xz",
			Self::Snappy => ".snappy",
			Self::Lz4 => ".lz4",
		}
	}
}

/// What a key under a server's root holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Classified {
	/// A WAL file in the layout, under a compression barman-cloud writes.
	Wal {
		file: WalFile,
		compression: Compression,
	},
	/// Anything else: off the layout, or with a suffix barman-cloud does not
	/// write.
	Foreign,
}

impl Classified {
	pub fn file(&self) -> Option<&WalFile> {
		match self {
			Self::Wal { file, .. } => Some(file),
			Self::Foreign => None,
		}
	}

	pub fn compression(&self) -> Option<Compression> {
		match self {
			Self::Wal { compression, .. } => Some(*compression),
			Self::Foreign => None,
		}
	}

	pub fn timeline(&self) -> Option<Timeline> {
		self.file().map(WalFile::timeline)
	}

	/// The segment named, for the segment, backup history and partial kinds.
	pub fn segment(&self) -> Option<SegmentName> {
		self.file().and_then(WalFile::segment)
	}
}

/// An object in a server's archive, as a listing returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedObject {
	pub key: String,
	pub classified: Classified,
	pub size: u64,
	pub uploaded: Timestamp,
}

/// The key a WAL file is stored at under a server's root.
///
/// Segments, backup history files and partial segments go in
/// `wals/<first 16 characters of the segment name>/`; timeline history files go
/// directly in `wals/`.
pub fn key(root: &ServerRoot, file: &WalFile, compression: Compression) -> String {
	let suffix = compression.suffix();
	match file.segment() {
		Some(segment) => format!("{root}wals/{}/{file}{suffix}", segment.dir()),
		None => format!("{root}wals/{file}{suffix}"),
	}
}

/// Classify a key under a server's root without asking the store.
pub fn classify(root: &ServerRoot, key: &str) -> Classified {
	key.strip_prefix(root.as_str())
		.and_then(|rest| rest.strip_prefix("wals/"))
		.and_then(|rest| wal_key.parse(rest).ok())
		.map_or(Classified::Foreign, |(file, compression)| Classified::Wal {
			file,
			compression,
		})
}

/// The part of a key after `wals/`: either a timeline history file directly,
/// or `<dir>/<file>` where `<dir>` is the start of the file's segment name.
fn wal_key(input: &mut &str) -> ModalResult<(WalFile, Compression)> {
	alt((
		terminated((wal_file, compression), eof).verify(|(file, _)| file.segment().is_none()),
		terminated((terminated(take(16usize), '/'), wal_file, compression), eof)
			.verify(|(dir, file, _)| file.segment().is_some_and(|segment| segment.dir() == *dir))
			.map(|(_, file, compression)| (file, compression)),
	))
	.parse_next(input)
}

fn compression(input: &mut &str) -> ModalResult<Compression> {
	use UnsupportedCompression::*;

	alt((
		".zst".value(Compression::Zstd),
		".gz".value(Compression::Gzip),
		".bz2".value(Compression::Unsupported(Bzip2)),
		".xz".value(Compression::Unsupported(Xz)),
		".snappy".value(Compression::Unsupported(Snappy)),
		".lz4".value(Compression::Unsupported(Lz4)),
		empty.value(Compression::None),
	))
	.parse_next(input)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::barman::destination::ServerName;

	fn root() -> ServerRoot {
		ServerRoot::new("wal", &ServerName::new("db").unwrap())
	}

	fn seg(timeline: u32, log: u32, seg: u32) -> SegmentName {
		SegmentName {
			timeline: Timeline::new(timeline).unwrap(),
			log,
			seg,
		}
	}

	fn files() -> [WalFile; 4] {
		[
			WalFile::Segment(seg(1, 2, 0xA3)),
			WalFile::TimelineHistory(Timeline::new(2).unwrap()),
			WalFile::BackupHistory {
				segment: seg(1, 0, 2),
				offset: 0x28,
			},
			WalFile::Partial(seg(1, 0, 0xF)),
		]
	}

	#[test]
	fn keys_by_kind() {
		let root = root();
		let [segment, history, backup, partial] = files();
		assert_eq!(
			key(&root, &segment, Compression::Zstd),
			"wal/db/wals/0000000100000002/0000000100000002000000A3.zst"
		);
		assert_eq!(
			key(&root, &history, Compression::Zstd),
			"wal/db/wals/00000002.history.zst"
		);
		assert_eq!(
			key(&root, &backup, Compression::Gzip),
			"wal/db/wals/0000000100000000/000000010000000000000002.00000028.backup.gz"
		);
		assert_eq!(
			key(&root, &partial, Compression::None),
			"wal/db/wals/0000000100000000/00000001000000000000000F.partial"
		);
	}

	#[test]
	fn classify_round_trips_every_kind_and_compression() {
		use UnsupportedCompression::*;

		let root = root();
		for file in files() {
			for compression in [
				Compression::Zstd,
				Compression::Gzip,
				Compression::None,
				Compression::Unsupported(Bzip2),
				Compression::Unsupported(Xz),
				Compression::Unsupported(Snappy),
				Compression::Unsupported(Lz4),
			] {
				let key = key(&root, &file, compression);
				let classified = classify(&root, &key);
				assert_eq!(classified, Classified::Wal { file, compression }, "{key}");
				assert_eq!(classified.timeline(), Some(file.timeline()));
				assert_eq!(classified.segment(), file.segment());
				assert_eq!(
					classified.compression().unwrap().is_supported(),
					compression.is_supported()
				);
			}
		}
	}

	#[test]
	fn unsupported_compression_names_itself() {
		assert_eq!(
			UnsupportedCompression::Snappy.to_string(),
			"unsupported compression snappy (.snappy)"
		);
	}

	#[test]
	fn classify_foreign() {
		let root = root();
		for key in [
			"wal/db/wals/0000000100000002/0000000100000002000000a3.zst",
			"wal/db/wals/0000000100000002/0000000100000002000000A3.zstd",
			"wal/db/wals/0000000100000002/0000000100000002000000A3.zst.gz",
			"wal/db/wals/0000000100000002/0000000100000002000000A3.br",
			"wal/db/wals/0000000000000002/0000000000000002000000A3",
			"wal/db/wals/0000000100000001/0000000100000002000000A3",
			"wal/db/wals/0000000200000002/0000000100000002000000A3",
			"wal/db/wals/0000000100000002000000A3",
			"wal/db/wals/0000000100000002/00000002.history",
			"wal/db/wals/00000000.history",
			"wal/db/wals/0000000100000002/",
			"wal/db/wals/0000000100000002/x/0000000100000002000000A3",
			"wal/db/wals/",
			"wal/db/base/20240101T000000/backup.info",
			"wal/db/0000000100000002000000A3",
			"wal/other/wals/00000002.history",
			"elsewhere/db/wals/00000002.history",
			"wal/db/wals/00000002.history.lz4.zst",
		] {
			assert_eq!(classify(&root, key), Classified::Foreign, "{key}");
		}
	}
}
