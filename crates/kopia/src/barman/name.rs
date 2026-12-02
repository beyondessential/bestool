//! Postgres WAL file names, timelines, WAL positions and segment arithmetic.

// spec: WAL

use std::{fmt, num::NonZeroU32, str::FromStr};

use snafu::Snafu;
use winnow::{
	ModalResult, Parser,
	combinator::{alt, opt, preceded, terminated},
	token::take_while,
};

/// A postgres timeline, which is never zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timeline(NonZeroU32);

impl Timeline {
	/// The timeline a cluster starts on at `initdb`.
	pub const FIRST: Self = Self(NonZeroU32::MIN);

	/// The timeline with this id, or `None` for zero.
	pub const fn new(id: u32) -> Option<Self> {
		match NonZeroU32::new(id) {
			Some(id) => Some(Self(id)),
			None => None,
		}
	}

	pub const fn get(self) -> u32 {
		self.0.get()
	}
}

/// Decimal, as postgres prints a timeline outside of file names.
impl fmt::Display for Timeline {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Display::fmt(&self.0, f)
	}
}

impl fmt::UpperHex for Timeline {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::UpperHex::fmt(&self.0, f)
	}
}

/// A position in the WAL (an LSN), written `X/Y` with the high and low 32 bits
/// in hex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WalPosition(pub u64);

impl WalPosition {
	/// The log id: the high 32 bits.
	pub const fn log_id(self) -> u32 {
		(self.0 >> 32) as u32
	}
}

impl fmt::Display for WalPosition {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{:X}/{:X}", self.0 >> 32, self.0 as u32)
	}
}

#[derive(Debug, Clone, PartialEq, Eq, Snafu)]
#[snafu(display("invalid WAL position {input:?}"))]
pub struct InvalidWalPosition {
	pub input: String,
}

impl FromStr for WalPosition {
	type Err = InvalidWalPosition;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		wal_position
			.parse(s)
			.map_err(|_| InvalidWalPositionSnafu { input: s }.build())
	}
}

/// A WAL segment's identity: its timeline, log id and position within the log
/// id. Formats as the 24-character uppercase-hex segment name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SegmentName {
	pub timeline: Timeline,
	pub log: u32,
	pub seg: u32,
}

impl SegmentName {
	/// The first 16 characters of the name (timeline and log id), which is the
	/// segment's directory in the archive.
	pub fn dir(&self) -> String {
		format!("{:08X}{:08X}", self.timeline, self.log)
	}
}

impl fmt::Display for SegmentName {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{:08X}{:08X}{:08X}", self.timeline, self.log, self.seg)
	}
}

impl FromStr for SegmentName {
	type Err = InvalidWalName;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		segment_name
			.parse(s)
			.map_err(|_| InvalidWalNameSnafu { name: s }.build())
	}
}

/// A file in the WAL archive, by the name postgres gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WalFile {
	/// A full WAL segment: `<segment>`.
	Segment(SegmentName),
	/// A timeline history file: `<timeline>.history`.
	TimelineHistory(Timeline),
	/// A backup history file: `<segment>.<offset>.backup`.
	BackupHistory { segment: SegmentName, offset: u32 },
	/// A partial segment left at the end of a timeline: `<segment>.partial`.
	Partial(SegmentName),
}

impl WalFile {
	pub fn timeline(&self) -> Timeline {
		match self {
			Self::TimelineHistory(timeline) => *timeline,
			Self::Segment(segment)
			| Self::BackupHistory { segment, .. }
			| Self::Partial(segment) => segment.timeline,
		}
	}

	/// The segment the file names, for every kind but timeline history.
	pub fn segment(&self) -> Option<SegmentName> {
		match self {
			Self::TimelineHistory(_) => None,
			Self::Segment(segment)
			| Self::BackupHistory { segment, .. }
			| Self::Partial(segment) => Some(*segment),
		}
	}
}

impl fmt::Display for WalFile {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Segment(segment) => write!(f, "{segment}"),
			Self::TimelineHistory(timeline) => write!(f, "{timeline:08X}.history"),
			Self::BackupHistory { segment, offset } => write!(f, "{segment}.{offset:08X}.backup"),
			Self::Partial(segment) => write!(f, "{segment}.partial"),
		}
	}
}

/// A name that is not one of the four WAL file kinds in postgres's
/// uppercase-hex form.
#[derive(Debug, Clone, PartialEq, Eq, Snafu)]
#[snafu(display("not a WAL file name: {name:?}"))]
pub struct InvalidWalName {
	pub name: String,
}

impl FromStr for WalFile {
	type Err = InvalidWalName;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		wal_file
			.parse(s)
			.map_err(|_| InvalidWalNameSnafu { name: s }.build())
	}
}

/// The cluster's WAL segment size: a power of two from 1 MiB to 1 GiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SegmentSize(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Snafu)]
#[snafu(display(
	"invalid WAL segment size {bytes} bytes: must be a power of two from 1 MiB to 1 GiB"
))]
pub struct InvalidSegmentSize {
	pub bytes: u64,
}

const LOG_ID_SPAN: u64 = 0x1_0000_0000;

impl SegmentSize {
	pub const MIN: Self = Self(1 << 20);
	pub const MAX: Self = Self(1 << 30);
	/// Postgres's default segment size, 16 MiB.
	pub const DEFAULT: Self = Self(16 << 20);

	pub fn new(bytes: u64) -> Result<Self, InvalidSegmentSize> {
		if bytes.is_power_of_two() && (Self::MIN.0..=Self::MAX.0).contains(&bytes) {
			Ok(Self(bytes))
		} else {
			InvalidSegmentSizeSnafu { bytes }.fail()
		}
	}

	pub fn bytes(self) -> u64 {
		self.0
	}

	/// How many segments make up one log id.
	pub fn segments_per_log_id(self) -> u32 {
		(LOG_ID_SPAN / self.0) as u32
	}

	/// The segment's absolute number, counted from the start of the WAL, or
	/// `None` when its position within the log id is past the last segment of
	/// a log id at this size.
	pub fn segment_number(self, name: SegmentName) -> Option<u64> {
		let per_log = self.segments_per_log_id();
		(name.seg < per_log).then(|| u64::from(name.log) * u64::from(per_log) + u64::from(name.seg))
	}

	/// The segment with this absolute number on a timeline, or `None` past the
	/// end of the WAL.
	pub fn segment_name(self, timeline: Timeline, number: u64) -> Option<SegmentName> {
		let per_log = u64::from(self.segments_per_log_id());
		Some(SegmentName {
			timeline,
			log: u32::try_from(number / per_log).ok()?,
			seg: (number % per_log) as u32,
		})
	}

	/// The segment on a timeline holding a WAL position.
	pub fn segment_at(self, timeline: Timeline, position: WalPosition) -> SegmentName {
		let number = position.0 / self.0;
		let per_log = u64::from(self.segments_per_log_id());
		SegmentName {
			timeline,
			log: position.log_id(),
			seg: (number % per_log) as u32,
		}
	}

	/// The absolute number of the segment holding a WAL position.
	pub fn segment_number_at(self, position: WalPosition) -> u64 {
		position.0 / self.0
	}

	/// The segment after this one on the same timeline, rolling over into the
	/// next log id.
	pub fn next(self, name: SegmentName) -> Option<SegmentName> {
		let number = self.segment_number(name)?.checked_add(1)?;
		self.segment_name(name.timeline, number)
	}

	/// The segment before this one on the same timeline, rolling back into the
	/// previous log id.
	pub fn previous(self, name: SegmentName) -> Option<SegmentName> {
		let number = self.segment_number(name)?.checked_sub(1)?;
		self.segment_name(name.timeline, number)
	}

	/// The segments from `first` to `last` inclusive, which must be on the same
	/// timeline and valid at this size. Empty when `last` comes before `first`.
	pub fn range(self, first: SegmentName, last: SegmentName) -> Option<SegmentRange> {
		if first.timeline != last.timeline {
			return None;
		}
		Some(SegmentRange {
			size: self,
			timeline: first.timeline,
			next: self.segment_number(first)?,
			last: self.segment_number(last)?,
		})
	}
}

/// An inclusive run of segments on one timeline.
#[derive(Debug, Clone)]
pub struct SegmentRange {
	size: SegmentSize,
	timeline: Timeline,
	next: u64,
	last: u64,
}

impl SegmentRange {
	/// How many segments remain in the range.
	pub fn len(&self) -> u64 {
		(self.last + 1).saturating_sub(self.next)
	}

	pub fn is_empty(&self) -> bool {
		self.len() == 0
	}
}

impl Iterator for SegmentRange {
	type Item = SegmentName;

	fn next(&mut self) -> Option<SegmentName> {
		if self.next > self.last {
			return None;
		}
		let name = self.size.segment_name(self.timeline, self.next)?;
		self.next += 1;
		Some(name)
	}
}

fn upper_hex8(input: &mut &str) -> ModalResult<u32> {
	take_while(8, |c: char| matches!(c, '0'..='9' | 'A'..='F'))
		.try_map(|s| u32::from_str_radix(s, 16))
		.parse_next(input)
}

fn timeline_hex(input: &mut &str) -> ModalResult<Timeline> {
	upper_hex8.verify_map(Timeline::new).parse_next(input)
}

fn segment_name(input: &mut &str) -> ModalResult<SegmentName> {
	(timeline_hex, upper_hex8, upper_hex8)
		.map(|(timeline, log, seg)| SegmentName { timeline, log, seg })
		.parse_next(input)
}

/// One of the four WAL file kinds, without a compression suffix.
pub(crate) fn wal_file(input: &mut &str) -> ModalResult<WalFile> {
	#[derive(Clone)]
	enum Tail {
		Partial,
		Backup(u32),
	}

	alt((
		terminated(timeline_hex, ".history").map(WalFile::TimelineHistory),
		(
			segment_name,
			opt(alt((
				".partial".value(Tail::Partial),
				preceded('.', terminated(upper_hex8, ".backup")).map(Tail::Backup),
			))),
		)
			.map(|(segment, tail)| match tail {
				None => WalFile::Segment(segment),
				Some(Tail::Partial) => WalFile::Partial(segment),
				Some(Tail::Backup(offset)) => WalFile::BackupHistory { segment, offset },
			}),
	))
	.parse_next(input)
}

/// A WAL position as postgres prints it: `X/Y`, each half one to eight hex
/// digits of either case.
pub(crate) fn wal_position(input: &mut &str) -> ModalResult<WalPosition> {
	fn half(input: &mut &str) -> ModalResult<u32> {
		take_while(1..=8, |c: char| c.is_ascii_hexdigit())
			.try_map(|s| u32::from_str_radix(s, 16))
			.parse_next(input)
	}

	(half, '/', half)
		.map(|(hi, _, lo)| WalPosition((u64::from(hi) << 32) | u64::from(lo)))
		.parse_next(input)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn tl(id: u32) -> Timeline {
		Timeline::new(id).unwrap()
	}

	fn seg(timeline: u32, log: u32, seg: u32) -> SegmentName {
		SegmentName {
			timeline: tl(timeline),
			log,
			seg,
		}
	}

	#[test]
	fn names_round_trip() {
		for (name, file) in [
			(
				"0000000100000002000000A3",
				WalFile::Segment(seg(1, 2, 0xA3)),
			),
			("0000001A.history", WalFile::TimelineHistory(tl(0x1A))),
			(
				"000000010000000000000002.00000028.backup",
				WalFile::BackupHistory {
					segment: seg(1, 0, 2),
					offset: 0x28,
				},
			),
			(
				"00000002000000000000000F.partial",
				WalFile::Partial(seg(2, 0, 0xF)),
			),
		] {
			assert_eq!(name.parse::<WalFile>().unwrap(), file, "{name}");
			assert_eq!(file.to_string(), name);
		}
	}

	#[test]
	fn names_refused() {
		for name in [
			"0000000100000002000000a3",
			"00000000000000020000000A",
			"00000000.history",
			"0000001a.history",
			"000000010000000000000002.00000028.backup.zst",
			"000000010000000000000002.0000028.backup",
			"00000001000000000000000",
			"0000000100000000000000001",
			"000000010000000000000001.partial.partial",
			"postmaster.pid",
			"",
		] {
			assert_eq!(
				name.parse::<WalFile>(),
				Err(InvalidWalName {
					name: name.to_owned()
				}),
				"{name}"
			);
		}
	}

	#[test]
	fn timeline_formats() {
		assert_eq!(Timeline::new(0), None);
		assert_eq!(tl(26).to_string(), "26");
		assert_eq!(format!("{:08X}", tl(26)), "0000001A");
	}

	#[test]
	fn wal_position_round_trip() {
		let pos: WalPosition = "16/B374D848".parse().unwrap();
		assert_eq!(pos, WalPosition(0x16_B374_D848));
		assert_eq!(pos.to_string(), "16/B374D848");
		assert_eq!("0/0".parse::<WalPosition>().unwrap(), WalPosition(0));
		assert_eq!("a/ff".parse::<WalPosition>().unwrap().to_string(), "A/FF");
		for bad in ["", "0", "0/", "/0", "1/2/3", "123456789/0", "G/0", "0/0 "] {
			assert!(bad.parse::<WalPosition>().is_err(), "{bad}");
		}
	}

	#[test]
	fn segment_size_bounds() {
		for bytes in [1 << 20, 16 << 20, 64 << 20, 1 << 30] {
			assert_eq!(SegmentSize::new(bytes).unwrap().bytes(), bytes);
		}
		for bytes in [0, 1, 1 << 19, (1 << 20) + 1, 24 << 20, 2 << 30, u64::MAX] {
			assert_eq!(SegmentSize::new(bytes), Err(InvalidSegmentSize { bytes }));
		}
	}

	#[test]
	fn segments_per_log_id() {
		assert_eq!(SegmentSize::MIN.segments_per_log_id(), 4096);
		assert_eq!(SegmentSize::DEFAULT.segments_per_log_id(), 256);
		assert_eq!(SegmentSize::MAX.segments_per_log_id(), 4);
	}

	#[test]
	fn segment_holding_a_position() {
		let size = SegmentSize::DEFAULT;
		assert_eq!(size.segment_at(tl(1), "0/0".parse().unwrap()), seg(1, 0, 0));
		assert_eq!(
			size.segment_at(tl(1), "0/2FFFFFF".parse().unwrap()),
			seg(1, 0, 2)
		);
		assert_eq!(
			size.segment_at(tl(3), "5/FF000000".parse().unwrap()),
			seg(3, 5, 0xFF)
		);
		assert_eq!(
			SegmentSize::MAX.segment_at(tl(1), "5/C0000000".parse().unwrap()),
			seg(1, 5, 3)
		);
	}

	#[test]
	fn rollover_at_16_mib() {
		let size = SegmentSize::DEFAULT;
		assert_eq!(size.next(seg(1, 0, 0xFE)), Some(seg(1, 0, 0xFF)));
		assert_eq!(size.next(seg(1, 0, 0xFF)), Some(seg(1, 1, 0)));
		assert_eq!(size.previous(seg(1, 1, 0)), Some(seg(1, 0, 0xFF)));
		assert_eq!(size.previous(seg(1, 0, 0)), None);
		assert_eq!(size.next(seg(1, 0, 0x100)), None);
	}

	#[test]
	fn rollover_at_1_gib() {
		let size = SegmentSize::MAX;
		assert_eq!(size.next(seg(2, 7, 3)), Some(seg(2, 8, 0)));
		assert_eq!(size.previous(seg(2, 8, 0)), Some(seg(2, 7, 3)));
		assert_eq!(size.segment_number(seg(2, 7, 4)), None);
		assert_eq!(size.next(seg(2, u32::MAX, 3)), None);
	}

	#[test]
	fn ranges() {
		let size = SegmentSize::DEFAULT;
		let range = size.range(seg(1, 0, 0xFE), seg(1, 1, 1)).unwrap();
		assert_eq!(range.len(), 4);
		assert_eq!(
			range.collect::<Vec<_>>(),
			[seg(1, 0, 0xFE), seg(1, 0, 0xFF), seg(1, 1, 0), seg(1, 1, 1)]
		);
		assert!(size.range(seg(1, 0, 3), seg(1, 0, 2)).unwrap().is_empty());
		assert!(size.range(seg(1, 0, 0), seg(2, 0, 1)).is_none());
	}
}
