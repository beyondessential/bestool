//! The archive's object layout, which follows barman-cloud's: key building
//! and key classification.

// spec: WAL

use jiff::Timestamp;
use winnow::{
	ModalResult, Parser,
	combinator::{alt, eof, terminated},
	token::take,
};

use super::{
	destination::ServerRoot,
	name::{SegmentName, Timeline, WalFile, wal_file},
};

/// The suffix every object's key ends with: zstd, then age.
pub const SUFFIX: &str = ".zst.age";

/// What a key under a server's root holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Classified {
	/// A WAL file in the layout.
	Wal { file: WalFile },
	/// Anything else: off the layout, its suffix included.
	Foreign,
}

impl Classified {
	pub fn file(&self) -> Option<&WalFile> {
		match self {
			Self::Wal { file, .. } => Some(file),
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
pub fn key(root: &ServerRoot, file: &WalFile) -> String {
	match file.segment() {
		Some(segment) => format!("{root}wals/{}/{file}{SUFFIX}", segment.dir()),
		None => format!("{root}wals/{file}{SUFFIX}"),
	}
}

/// Classify a key under a server's root without asking the store.
pub fn classify(root: &ServerRoot, key: &str) -> Classified {
	key.strip_prefix(root.as_str())
		.and_then(|rest| rest.strip_prefix("wals/"))
		.and_then(|rest| wal_key.parse(rest).ok())
		.map_or(Classified::Foreign, |file| Classified::Wal { file })
}

/// The part of a key after `wals/`: either a timeline history file directly,
/// or `<dir>/<file>` where `<dir>` is the start of the file's segment name.
fn wal_key(input: &mut &str) -> ModalResult<WalFile> {
	alt((
		terminated(wal_file, (SUFFIX, eof)).verify(|file| file.segment().is_none()),
		(
			terminated(take(16usize), '/'),
			terminated(wal_file, (SUFFIX, eof)),
		)
			.verify(|(dir, file)| file.segment().is_some_and(|segment| segment.dir() == *dir))
			.map(|(_, file)| file),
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
			key(&root, &segment),
			"wal/db/wals/0000000100000002/0000000100000002000000A3.zst.age"
		);
		assert_eq!(key(&root, &history), "wal/db/wals/00000002.history.zst.age");
		assert_eq!(
			key(&root, &backup),
			"wal/db/wals/0000000100000000/000000010000000000000002.00000028.backup.zst.age"
		);
		assert_eq!(
			key(&root, &partial),
			"wal/db/wals/0000000100000000/00000001000000000000000F.partial.zst.age"
		);
	}

	#[test]
	fn classify_round_trips_every_kind() {
		let root = root();
		for file in files() {
			let key = key(&root, &file);
			let classified = classify(&root, &key);
			assert_eq!(classified, Classified::Wal { file }, "{key}");
			assert_eq!(classified.timeline(), Some(file.timeline()));
			assert_eq!(classified.segment(), file.segment());
		}
	}

	#[test]
	fn classify_foreign() {
		let root = root();
		for key in [
			"wal/db/wals/0000000100000002/0000000100000002000000a3.zst.age",
			"wal/db/wals/0000000100000002/0000000100000002000000A3",
			"wal/db/wals/0000000100000002/0000000100000002000000A3.zst",
			"wal/db/wals/0000000100000002/0000000100000002000000A3.gz",
			"wal/db/wals/0000000100000002/0000000100000002000000A3.age",
			"wal/db/wals/0000000100000002/0000000100000002000000A3.gz.age",
			"wal/db/wals/0000000100000002/0000000100000002000000A3.bz2",
			"wal/db/wals/0000000100000002/0000000100000002000000A3.zst.age.tmp",
			"wal/db/wals/0000000000000002/0000000000000002000000A3.zst.age",
			"wal/db/wals/0000000100000001/0000000100000002000000A3.zst.age",
			"wal/db/wals/0000000200000002/0000000100000002000000A3.zst.age",
			"wal/db/wals/0000000100000002000000A3.zst.age",
			"wal/db/wals/0000000100000002/00000002.history.zst.age",
			"wal/db/wals/00000000.history.zst.age",
			"wal/db/wals/00000002.history",
			"wal/db/wals/0000000100000002/",
			"wal/db/wals/0000000100000002/x/0000000100000002000000A3.zst.age",
			"wal/db/wals/",
			"wal/db/base/20240101T000000/backup.info",
			"wal/db/0000000100000002000000A3.zst.age",
			"wal/other/wals/00000002.history.zst.age",
			"elsewhere/db/wals/00000002.history.zst.age",
		] {
			assert_eq!(classify(&root, key), Classified::Foreign, "{key}");
		}
	}
}
