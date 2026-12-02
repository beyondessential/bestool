//! How far an archive replays without a break.

// spec: WAL

use std::collections::{BTreeMap, btree_map::Entry};

use jiff::Timestamp;
use snafu::{OptionExt as _, Snafu, ensure};

use super::{
	history::{PathStep, TimelineHistory},
	layout::{ArchivedObject, Classified},
	name::{SegmentName, SegmentSize, Timeline, WalFile, WalPosition},
};

/// Where replay starts: the timeline and WAL position of a base backup's start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Start {
	pub timeline: Timeline,
	pub position: WalPosition,
}

/// How far an archive replays from a start towards a target timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reachability {
	/// The last segment replay reaches without a break, or `None` when the
	/// segment holding the start is missing.
	pub last: Option<Reached>,
	/// Every run of missing segments beyond `last`, in replay order.
	pub gaps: Vec<Gap>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reached {
	pub segment: SegmentName,
	pub uploaded: Timestamp,
}

/// A run of consecutive segments replay needs on one timeline that the archive
/// does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
	pub timeline: Timeline,
	pub first: SegmentName,
	pub last: SegmentName,
	/// How many segments the gap spans.
	pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Snafu)]
#[non_exhaustive]
pub enum ReachError {
	#[snafu(display("start {position} on timeline {timeline} is not on the path to the target"))]
	StartOffPath {
		timeline: Timeline,
		position: WalPosition,
	},
	#[snafu(display("the history of timeline {timeline} is needed but not available"))]
	MissingHistory { timeline: Timeline },
	#[snafu(display(
		"the history given is for timeline {given}, not the target timeline {target}"
	))]
	HistoryMismatch { target: Timeline, given: Timeline },
}

/// Report how far the archive in `listing` replays from `start` to `target`.
///
/// `history` is the target timeline's parsed history file. It is required when
/// `target` differs from the start's timeline, in which case the listing must
/// also hold that history file, since replay fetches it. The start must lie on
/// the path: on one of its timelines, no earlier than where replay enters that
/// timeline and no later than where it leaves it.
///
/// Replay follows the path to `target`. On each timeline it leaves, it needs
/// every segment from where it entered that timeline up to the one before the
/// segment holding the switch point. That segment is taken from the next
/// timeline, or, where the next timeline has no copy, from the full copy on
/// the timeline being left. On the target timeline, it needs every segment
/// from where it entered onward.
///
/// Only full segments under a supported compression count: a `.partial`
/// segment never fills a gap, and a segment this library cannot decompress
/// breaks replay as if it were missing. Where a segment is stored under more
/// than one compression, its earliest upload time is used.
///
/// The archive's end is the last needed segment present: missing segments
/// with no needed segment present beyond them are where the archive ends, and
/// are not reported as gaps. A missing switch-point segment is reported on
/// the timeline replay would first read it from, the one being entered.
pub fn reachability<'a>(
	listing: impl IntoIterator<Item = &'a ArchivedObject>,
	start: Start,
	target: Timeline,
	history: Option<&TimelineHistory>,
	size: SegmentSize,
) -> Result<Reachability, ReachError> {
	let listing: Vec<&ArchivedObject> = listing.into_iter().collect();
	let path = path(&listing, start, target, history)?;
	let segments = Segments::new(&listing, size);

	let mut scan = Scan {
		segments: &segments,
		size,
		cursor: size.segment_number_at(start.position),
		carried: Vec::new(),
		last: None,
		broken: false,
		pending: Vec::new(),
		gaps: Vec::new(),
	};
	for step in &path {
		match step.leaves_at {
			Some(leaves_at) => scan.leave(step.timeline, size.segment_number_at(leaves_at)),
			None => scan.finish(step.timeline),
		}
	}

	Ok(Reachability {
		last: scan.last,
		gaps: scan.gaps,
	})
}

/// The part of the path to `target` from the start's timeline onward, after
/// checking the start lies on it.
fn path(
	listing: &[&ArchivedObject],
	start: Start,
	target: Timeline,
	history: Option<&TimelineHistory>,
) -> Result<Vec<PathStep>, ReachError> {
	if let Some(history) = history
		&& history.timeline() != target
	{
		return HistoryMismatchSnafu {
			target,
			given: history.timeline(),
		}
		.fail();
	}

	if target != start.timeline {
		let archived = listing.iter().any(|object| {
			matches!(
				object.classified,
				Classified::Wal {
					file: WalFile::TimelineHistory(timeline),
					compression,
				} if timeline == target && compression.is_supported()
			)
		});
		ensure!(
			history.is_some() && archived,
			MissingHistorySnafu { timeline: target }
		);
	}

	let mut path = history.map_or_else(
		|| {
			vec![PathStep {
				timeline: target,
				enters_at: None,
				leaves_at: None,
			}]
		},
		TimelineHistory::path,
	);

	let off_path = StartOffPathSnafu {
		timeline: start.timeline,
		position: start.position,
	};
	let index = path
		.iter()
		.position(|step| step.timeline == start.timeline)
		.context(off_path)?;
	let step = path[index];
	ensure!(
		!step.enters_at.is_some_and(|enters| start.position < enters)
			&& !step.leaves_at.is_some_and(|leaves| start.position > leaves),
		off_path
	);

	Ok(path.split_off(index))
}

/// Upload times of the full segments in a listing, by timeline and segment
/// number.
struct Segments(BTreeMap<Timeline, BTreeMap<u64, Timestamp>>);

impl Segments {
	fn new(listing: &[&ArchivedObject], size: SegmentSize) -> Self {
		let mut segments: BTreeMap<Timeline, BTreeMap<u64, Timestamp>> = BTreeMap::new();
		for object in listing {
			let Classified::Wal {
				file: WalFile::Segment(segment),
				compression,
			} = object.classified
			else {
				continue;
			};
			let Some(number) = size
				.segment_number(segment)
				.filter(|_| compression.is_supported())
			else {
				continue;
			};
			match segments.entry(segment.timeline).or_default().entry(number) {
				Entry::Vacant(entry) => {
					entry.insert(object.uploaded);
				}
				Entry::Occupied(mut entry) => {
					if object.uploaded < *entry.get() {
						entry.insert(object.uploaded);
					}
				}
			}
		}
		Self(segments)
	}

	fn get(&self, timeline: Timeline, number: u64) -> Option<Timestamp> {
		self.0.get(&timeline)?.get(&number).copied()
	}

	/// Present segments on a timeline from `first`, before `end` if given.
	fn present(
		&self,
		timeline: Timeline,
		first: u64,
		end: Option<u64>,
	) -> impl Iterator<Item = (u64, Timestamp)> + '_ {
		self.0
			.get(&timeline)
			.into_iter()
			.flat_map(move |numbers| numbers.range(first..))
			.map(|(number, uploaded)| (*number, *uploaded))
			.take_while(move |(number, _)| end.is_none_or(|end| *number < end))
	}
}

/// A run of missing segments not yet known to be a gap.
struct Missing {
	timeline: Timeline,
	first: u64,
	last: u64,
}

struct Scan<'s> {
	segments: &'s Segments,
	size: SegmentSize,
	/// The next segment replay needs.
	cursor: u64,
	/// Timelines left within the segment at `cursor`, newest first, any of
	/// which may supply it after the timeline being entered.
	carried: Vec<Timeline>,
	last: Option<Reached>,
	broken: bool,
	pending: Vec<Missing>,
	gaps: Vec<Gap>,
}

impl Scan<'_> {
	/// Replay a timeline up to the one before the segment numbered `switch`,
	/// which holds the point where replay leaves it.
	fn leave(&mut self, timeline: Timeline, switch: u64) {
		if switch == self.cursor {
			self.carried.insert(0, timeline);
		} else {
			self.enter(timeline);
			self.range(timeline, self.cursor, Some(switch));
			self.cursor = switch;
			self.carried.push(timeline);
		}
	}

	/// Replay the target timeline up to the last segment present.
	fn finish(&mut self, timeline: Timeline) {
		self.enter(timeline);
		self.range(timeline, self.cursor, None);
	}

	/// Take the switch-point segment carried from the timelines left, from
	/// the timeline being entered first.
	fn enter(&mut self, timeline: Timeline) {
		if self.carried.is_empty() {
			return;
		}
		let number = self.cursor;
		let found = std::iter::once(timeline)
			.chain(self.carried.drain(..))
			.find_map(|timeline| Some((timeline, self.segments.get(timeline, number)?)));
		match found {
			Some((from, uploaded)) => self.found(from, number, uploaded),
			None => self.missing(timeline, number, number),
		}
		self.cursor += 1;
	}

	/// Every segment on a timeline from `first`, before `end` if given, or up
	/// to the last one present otherwise.
	fn range(&mut self, timeline: Timeline, first: u64, end: Option<u64>) {
		let mut cursor = first;
		for (number, uploaded) in self.segments.present(timeline, first, end) {
			if number > cursor {
				self.missing(timeline, cursor, number - 1);
			}
			self.found(timeline, number, uploaded);
			cursor = number + 1;
		}
		if let Some(end) = end
			&& cursor < end
		{
			self.missing(timeline, cursor, end - 1);
		}
	}

	fn name(&self, timeline: Timeline, number: u64) -> SegmentName {
		self.size
			.segment_name(timeline, number)
			.expect("segment numbers are at most a present segment's")
	}

	fn found(&mut self, timeline: Timeline, number: u64, uploaded: Timestamp) {
		for missing in std::mem::take(&mut self.pending) {
			self.gaps.push(Gap {
				timeline: missing.timeline,
				first: self.name(missing.timeline, missing.first),
				last: self.name(missing.timeline, missing.last),
				count: missing.last - missing.first + 1,
			});
		}
		if !self.broken {
			self.last = Some(Reached {
				segment: self.name(timeline, number),
				uploaded,
			});
		}
	}

	fn missing(&mut self, timeline: Timeline, first: u64, last: u64) {
		self.broken = true;
		match self.pending.last_mut() {
			Some(previous) if previous.timeline == timeline && previous.last + 1 == first => {
				previous.last = last;
			}
			_ => self.pending.push(Missing {
				timeline,
				first,
				last,
			}),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::barman::layout::{Compression, UnsupportedCompression};

	fn tl(id: u32) -> Timeline {
		Timeline::new(id).unwrap()
	}

	fn pos(s: &str) -> WalPosition {
		s.parse().unwrap()
	}

	fn name(timeline: u32, log: u32, seg: u32) -> SegmentName {
		SegmentName {
			timeline: tl(timeline),
			log,
			seg,
		}
	}

	fn at(second: i64) -> Timestamp {
		Timestamp::from_second(second).unwrap()
	}

	fn object(file: WalFile, compression: Compression, uploaded: i64) -> ArchivedObject {
		ArchivedObject {
			key: format!("wals/{file}{}", compression.suffix()),
			classified: Classified::Wal { file, compression },
			size: 0,
			uploaded: at(uploaded),
		}
	}

	/// Full zstd segments on log id 0, each uploaded at its segment number.
	fn segments(timeline: u32, segs: impl IntoIterator<Item = u32>) -> Vec<ArchivedObject> {
		segs.into_iter()
			.map(|seg| {
				object(
					WalFile::Segment(name(timeline, 0, seg)),
					Compression::Zstd,
					seg.into(),
				)
			})
			.collect()
	}

	fn history_object(timeline: u32) -> ArchivedObject {
		object(WalFile::TimelineHistory(tl(timeline)), Compression::Zstd, 0)
	}

	fn partial(timeline: u32, seg: u32) -> ArchivedObject {
		object(
			WalFile::Partial(name(timeline, 0, seg)),
			Compression::Zstd,
			0,
		)
	}

	fn start(timeline: u32, position: &str) -> Start {
		Start {
			timeline: tl(timeline),
			position: pos(position),
		}
	}

	fn reached(segment: SegmentName, uploaded: i64) -> Option<Reached> {
		Some(Reached {
			segment,
			uploaded: at(uploaded),
		})
	}

	fn gap(timeline: u32, first: u32, last: u32) -> Gap {
		Gap {
			timeline: tl(timeline),
			first: name(timeline, 0, first),
			last: name(timeline, 0, last),
			count: u64::from(last - first + 1),
		}
	}

	fn history(timeline: u32, content: &str) -> TimelineHistory {
		TimelineHistory::parse(tl(timeline), content).unwrap()
	}

	/// Timeline 2 branched from timeline 1 within segment 5.
	fn tl2() -> TimelineHistory {
		history(2, "1\t0/5000028\tno recovery target specified\n")
	}

	#[test]
	fn one_timeline_without_gaps() {
		let mut listing = segments(1, 2..=5);
		listing.push(partial(1, 6));
		listing.push(ArchivedObject {
			key: "base/backup.info".into(),
			classified: Classified::Foreign,
			size: 0,
			uploaded: at(99),
		});
		let report = reachability(
			&listing,
			start(1, "0/2000028"),
			tl(1),
			None,
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(
			report,
			Reachability {
				last: reached(name(1, 0, 5), 5),
				gaps: vec![],
			}
		);
	}

	#[test]
	fn rollover_at_16_mib() {
		let listing = [(0, 0xFE), (0, 0xFF), (1, 0), (1, 1)]
			.map(|(log, seg)| object(WalFile::Segment(name(1, log, seg)), Compression::Gzip, 1));
		let report = reachability(
			&listing,
			start(1, "0/FE000000"),
			tl(1),
			None,
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(report.last, reached(name(1, 1, 1), 1));
		assert_eq!(report.gaps, []);
	}

	#[test]
	fn rollover_at_1_gib() {
		let listing = [(0, 2), (0, 3), (1, 0), (1, 1), (1, 7)]
			.map(|(log, seg)| object(WalFile::Segment(name(1, log, seg)), Compression::None, 1));
		let report = reachability(
			&listing,
			start(1, "0/80000000"),
			tl(1),
			None,
			SegmentSize::MAX,
		)
		.unwrap();
		assert_eq!(report.last, reached(name(1, 1, 1), 1));
		assert_eq!(report.gaps, []);
	}

	#[test]
	fn switch_point_on_the_new_timeline() {
		let mut listing = segments(1, 2..=4);
		listing.push(partial(1, 5));
		listing.extend(segments(2, 5..=7));
		listing.push(history_object(2));
		let report = reachability(
			&listing,
			start(1, "0/2000028"),
			tl(2),
			Some(&tl2()),
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(report.last, reached(name(2, 0, 7), 7));
		assert_eq!(report.gaps, []);
	}

	#[test]
	fn switch_point_from_the_old_timelines_full_copy() {
		let mut listing = segments(1, 2..=5);
		listing.extend(segments(2, 6..=7));
		listing.push(history_object(2));
		let report = reachability(
			&listing,
			start(1, "0/2000028"),
			tl(2),
			Some(&tl2()),
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(report.last, reached(name(2, 0, 7), 7));
		assert_eq!(report.gaps, []);
	}

	#[test]
	fn old_timeline_past_the_switch_point_is_not_used() {
		let mut listing = segments(1, 2..=8);
		listing.extend(segments(2, [5, 7]));
		listing.push(history_object(2));
		let report = reachability(
			&listing,
			start(1, "0/2000028"),
			tl(2),
			Some(&tl2()),
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(report.last, reached(name(2, 0, 5), 5));
		assert_eq!(report.gaps, [gap(2, 6, 6)]);
	}

	#[test]
	fn partial_never_fills_a_gap() {
		let mut listing = segments(1, 2..=4);
		listing.push(partial(1, 5));
		listing.push(partial(2, 5));
		listing.extend(segments(2, 6..=7));
		listing.push(history_object(2));
		let report = reachability(
			&listing,
			start(1, "0/2000028"),
			tl(2),
			Some(&tl2()),
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(report.last, reached(name(1, 0, 4), 4));
		assert_eq!(report.gaps, [gap(2, 5, 5)]);
	}

	#[test]
	fn several_gaps_on_named_timelines() {
		let tl2 = history(2, "1\t0/A000000\treason\n");
		let mut listing = segments(1, [2, 3, 5, 6, 9]);
		listing.extend(segments(2, [10, 12, 13]));
		listing.push(history_object(2));
		let report = reachability(
			&listing,
			start(1, "0/2000028"),
			tl(2),
			Some(&tl2),
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(report.last, reached(name(1, 0, 3), 3));
		assert_eq!(report.gaps, [gap(1, 4, 4), gap(1, 7, 8), gap(2, 11, 11)]);
	}

	#[test]
	fn gap_through_a_switch_point() {
		let tl2 = history(2, "1\t0/A000000\treason\n");
		let mut listing = segments(1, 2..=7);
		listing.extend(segments(2, [12]));
		listing.push(history_object(2));
		let report = reachability(
			&listing,
			start(1, "0/2000028"),
			tl(2),
			Some(&tl2),
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(report.last, reached(name(1, 0, 7), 7));
		assert_eq!(report.gaps, [gap(1, 8, 9), gap(2, 10, 11)]);
	}

	#[test]
	fn missing_segments_at_the_end_are_not_gaps() {
		let mut listing = segments(1, [2, 3]);
		listing.push(history_object(2));
		let report = reachability(
			&listing,
			start(1, "0/2000028"),
			tl(2),
			Some(&tl2()),
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(report.last, reached(name(1, 0, 3), 3));
		assert_eq!(report.gaps, []);
	}

	#[test]
	fn missing_start_segment() {
		let listing = segments(1, [3, 4]);
		let report = reachability(
			&listing,
			start(1, "0/2000028"),
			tl(1),
			None,
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(report.last, None);
		assert_eq!(report.gaps, [gap(1, 2, 2)]);
	}

	#[test]
	fn several_switches_within_one_segment() {
		let tl3 = history(3, "1\t0/5000028\ta\n2\t0/5000100\tb\n");
		let mut listing = segments(1, 2..=5);
		listing.extend(segments(3, [6]));
		listing.push(history_object(3));
		let report = reachability(
			&listing,
			start(1, "0/2000028"),
			tl(3),
			Some(&tl3),
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(report.last, reached(name(3, 0, 6), 6));
		assert_eq!(report.gaps, []);

		let report = reachability(
			&listing,
			start(2, "0/5000050"),
			tl(3),
			Some(&tl3),
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(report.last, None);
		assert_eq!(report.gaps, [gap(3, 5, 5)]);
	}

	#[test]
	fn unsupported_compression_breaks_replay_and_duplicates_take_the_earliest() {
		let mut listing = segments(1, [2, 4]);
		listing.push(object(
			WalFile::Segment(name(1, 0, 2)),
			Compression::Gzip,
			1,
		));
		listing.push(object(
			WalFile::Segment(name(1, 0, 3)),
			Compression::Unsupported(UnsupportedCompression::Xz),
			3,
		));
		let report = reachability(
			&listing,
			start(1, "0/2000028"),
			tl(1),
			None,
			SegmentSize::DEFAULT,
		)
		.unwrap();
		assert_eq!(report.last, reached(name(1, 0, 2), 1));
		assert_eq!(report.gaps, [gap(1, 3, 3)]);
	}

	#[test]
	fn start_off_the_path() {
		let tl3 = history(3, "1\t0/5000000\ta\n");
		let mut listing = segments(1, 2..=5);
		listing.push(history_object(3));
		for (timeline, position) in [(2, "0/3000000"), (1, "0/5000001"), (3, "0/4000000")] {
			assert_eq!(
				reachability(
					&listing,
					start(timeline, position),
					tl(3),
					Some(&tl3),
					SegmentSize::DEFAULT,
				),
				Err(ReachError::StartOffPath {
					timeline: tl(timeline),
					position: pos(position),
				}),
				"{timeline} {position}"
			);
		}
		assert!(
			reachability(
				&listing,
				start(1, "0/5000000"),
				tl(3),
				Some(&tl3),
				SegmentSize::DEFAULT,
			)
			.is_ok()
		);
	}

	#[test]
	fn target_history_must_be_given_and_archived() {
		let listing = segments(1, 2..=5);
		assert_eq!(
			reachability(
				&listing,
				start(1, "0/2000028"),
				tl(2),
				None,
				SegmentSize::DEFAULT,
			),
			Err(ReachError::MissingHistory { timeline: tl(2) })
		);
		assert_eq!(
			reachability(
				&listing,
				start(1, "0/2000028"),
				tl(2),
				Some(&tl2()),
				SegmentSize::DEFAULT,
			),
			Err(ReachError::MissingHistory { timeline: tl(2) })
		);

		let mut listing = listing;
		listing.push(object(
			WalFile::TimelineHistory(tl(2)),
			Compression::Unsupported(UnsupportedCompression::Bzip2),
			0,
		));
		assert_eq!(
			reachability(
				&listing,
				start(1, "0/2000028"),
				tl(2),
				Some(&tl2()),
				SegmentSize::DEFAULT,
			),
			Err(ReachError::MissingHistory { timeline: tl(2) })
		);

		listing.push(history_object(3));
		assert_eq!(
			reachability(
				&listing,
				start(1, "0/2000028"),
				tl(3),
				Some(&tl2()),
				SegmentSize::DEFAULT,
			),
			Err(ReachError::HistoryMismatch {
				target: tl(3),
				given: tl(2),
			})
		);
	}
}
