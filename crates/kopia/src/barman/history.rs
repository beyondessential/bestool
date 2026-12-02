//! Timeline history files, the path to a timeline, and the latest timeline in
//! a listing.

// spec: WAL

use snafu::Snafu;
use winnow::{
	ModalResult, Parser,
	ascii::{digit1, space1},
	combinator::{opt, preceded},
	token::rest,
};

use super::{
	layout::Classified,
	name::{Timeline, WalFile, WalPosition, wal_position},
};

/// A point where a timeline branched from one of its ancestors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchPoint {
	/// The ancestor timeline replay leaves.
	pub timeline: Timeline,
	/// Where the next timeline branched from it.
	pub position: WalPosition,
	pub reason: String,
}

/// A parsed timeline history file: the switch points of every ancestor of a
/// timeline, oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineHistory {
	timeline: Timeline,
	switch_points: Vec<SwitchPoint>,
}

/// One timeline on the path to a target timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathStep {
	pub timeline: Timeline,
	/// Where replay enters this timeline, or `None` for the first on the path.
	pub enters_at: Option<WalPosition>,
	/// Where replay leaves this timeline for the next, or `None` for the
	/// target itself.
	pub leaves_at: Option<WalPosition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Snafu)]
#[snafu(display("timeline history file {file}: line {line}: {problem}"))]
pub struct HistoryError {
	/// The history file's name, e.g. `00000003.history`.
	pub file: String,
	/// The 1-based line number.
	pub line: usize,
	pub problem: HistoryProblem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Snafu)]
#[non_exhaustive]
pub enum HistoryProblem {
	#[snafu(display("expected `<timeline> <position> <reason>`"))]
	Syntax,
	#[snafu(display(
		"timeline {timeline} is not above the previous line's and below the file's own"
	))]
	TimelineOrder { timeline: Timeline },
	#[snafu(display("switch point {position} comes before the previous line's"))]
	PositionOrder { position: WalPosition },
}

impl TimelineHistory {
	/// Parse the content of `timeline`'s history file.
	///
	/// Each line holds an ancestor timeline in decimal, the WAL position where
	/// the next timeline branched from it, and a free-text reason, separated
	/// by tabs or spaces. Blank lines and lines starting with `#` are skipped.
	/// The ancestors must increase and stay below `timeline`, and the switch
	/// points must not go backwards.
	pub fn parse(timeline: Timeline, content: &str) -> Result<Self, HistoryError> {
		let error = |line: usize, problem| {
			HistorySnafu {
				file: WalFile::TimelineHistory(timeline).to_string(),
				line: line + 1,
				problem,
			}
			.build()
		};

		let mut switch_points: Vec<SwitchPoint> = Vec::new();
		for (line, text) in content.lines().enumerate() {
			let text = text.trim_start();
			if text.is_empty() || text.starts_with('#') {
				continue;
			}

			let point = history_line
				.parse(text)
				.map_err(|_| error(line, SyntaxSnafu.build()))?;

			let previous = switch_points.last();
			if point.timeline >= timeline
				|| previous.is_some_and(|previous| point.timeline <= previous.timeline)
			{
				return Err(error(
					line,
					TimelineOrderSnafu {
						timeline: point.timeline,
					}
					.build(),
				));
			}
			if previous.is_some_and(|previous| point.position < previous.position) {
				return Err(error(
					line,
					PositionOrderSnafu {
						position: point.position,
					}
					.build(),
				));
			}
			switch_points.push(point);
		}

		Ok(Self {
			timeline,
			switch_points,
		})
	}

	/// The timeline this is the history of.
	pub fn timeline(&self) -> Timeline {
		self.timeline
	}

	pub fn switch_points(&self) -> &[SwitchPoint] {
		&self.switch_points
	}

	/// The timelines replay follows from the first to this one, each with
	/// where replay enters and leaves it.
	pub fn path(&self) -> Vec<PathStep> {
		let mut enters_at = None;
		let mut path = Vec::with_capacity(self.switch_points.len() + 1);
		for point in &self.switch_points {
			path.push(PathStep {
				timeline: point.timeline,
				enters_at,
				leaves_at: Some(point.position),
			});
			enters_at = Some(point.position);
		}
		path.push(PathStep {
			timeline: self.timeline,
			enters_at,
			leaves_at: None,
		});
		path
	}
}

fn history_line(input: &mut &str) -> ModalResult<SwitchPoint> {
	(
		digit1.parse_to::<u32>().verify_map(Timeline::new),
		space1,
		wal_position,
		opt(preceded(space1, rest)),
	)
		.map(|(timeline, _, position, reason)| SwitchPoint {
			timeline,
			position,
			reason: reason.unwrap_or_default().trim_end().to_owned(),
		})
		.parse_next(input)
}

/// The highest timeline with a timeline history file or a full segment among
/// these classified objects.
pub fn latest_timeline<'a>(listing: impl IntoIterator<Item = &'a Classified>) -> Option<Timeline> {
	listing
		.into_iter()
		.filter_map(|classified| match classified.file()? {
			WalFile::Segment(segment) => Some(segment.timeline),
			WalFile::TimelineHistory(timeline) => Some(*timeline),
			WalFile::BackupHistory { .. } | WalFile::Partial(_) => None,
		})
		.max()
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::barman::{layout::Compression, name::SegmentName};

	fn tl(id: u32) -> Timeline {
		Timeline::new(id).unwrap()
	}

	fn pos(s: &str) -> WalPosition {
		s.parse().unwrap()
	}

	#[test]
	fn parses_switch_points_in_order() {
		let content = "\
# written by hand
1\t0/3000000\tno recovery target specified

  # indented comment
2 0/5A000028\tat restore point \"before upgrade\"
4\t\t1/0  \n";
		let history = TimelineHistory::parse(tl(5), content).unwrap();
		assert_eq!(history.timeline(), tl(5));
		assert_eq!(
			history.switch_points(),
			[
				SwitchPoint {
					timeline: tl(1),
					position: pos("0/3000000"),
					reason: "no recovery target specified".into(),
				},
				SwitchPoint {
					timeline: tl(2),
					position: pos("0/5A000028"),
					reason: "at restore point \"before upgrade\"".into(),
				},
				SwitchPoint {
					timeline: tl(4),
					position: pos("1/0"),
					reason: String::new(),
				},
			]
		);
	}

	#[test]
	fn decimal_timelines() {
		let history = TimelineHistory::parse(tl(12), "10\t0/1000000\treason\n").unwrap();
		assert_eq!(history.switch_points()[0].timeline, tl(10));
	}

	#[test]
	fn empty_history() {
		let history = TimelineHistory::parse(tl(1), "").unwrap();
		assert!(history.switch_points().is_empty());
	}

	#[test]
	fn malformed_names_the_file() {
		for (content, line, problem) in [
			("1\t0/3000000\tok\nnonsense\n", 2, HistoryProblem::Syntax),
			("A\t0/3000000\treason\n", 1, HistoryProblem::Syntax),
			("0\t0/3000000\treason\n", 1, HistoryProblem::Syntax),
			("1\t0-3000000\treason\n", 1, HistoryProblem::Syntax),
			("1\n", 1, HistoryProblem::Syntax),
			("1\t0/3000000reason\n", 1, HistoryProblem::Syntax),
			(
				"2\t0/3000000\ta\n1\t0/4000000\tb\n",
				2,
				HistoryProblem::TimelineOrder { timeline: tl(1) },
			),
			(
				"\n\n3\t0/3000000\treason\n",
				3,
				HistoryProblem::TimelineOrder { timeline: tl(3) },
			),
			(
				"1\t0/4000000\ta\n2\t0/3000000\tb\n",
				2,
				HistoryProblem::PositionOrder {
					position: pos("0/3000000"),
				},
			),
		] {
			let error = TimelineHistory::parse(tl(3), content).unwrap_err();
			assert_eq!(
				error,
				HistoryError {
					file: "00000003.history".into(),
					line,
					problem,
				},
				"{content:?}"
			);
		}
		assert!(
			TimelineHistory::parse(tl(3), "nonsense")
				.unwrap_err()
				.to_string()
				.starts_with("timeline history file 00000003.history: line 1:")
		);
	}

	#[test]
	fn path_to_a_timeline() {
		let history = TimelineHistory::parse(tl(4), "1\t0/3000000\ta\n3\t0/5000000\tb\n").unwrap();
		assert_eq!(
			history.path(),
			[
				PathStep {
					timeline: tl(1),
					enters_at: None,
					leaves_at: Some(pos("0/3000000")),
				},
				PathStep {
					timeline: tl(3),
					enters_at: Some(pos("0/3000000")),
					leaves_at: Some(pos("0/5000000")),
				},
				PathStep {
					timeline: tl(4),
					enters_at: Some(pos("0/5000000")),
					leaves_at: None,
				},
			]
		);
	}

	fn segment(timeline: u32, seg: u32) -> Classified {
		Classified::Wal {
			file: WalFile::Segment(SegmentName {
				timeline: tl(timeline),
				log: 0,
				seg,
			}),
			compression: Compression::Zstd,
		}
	}

	fn history(timeline: u32) -> Classified {
		Classified::Wal {
			file: WalFile::TimelineHistory(tl(timeline)),
			compression: Compression::Gzip,
		}
	}

	#[test]
	fn latest_timeline_from_history_only() {
		let listing = [segment(1, 1), segment(2, 4), history(2), history(3)];
		assert_eq!(latest_timeline(&listing), Some(tl(3)));
	}

	#[test]
	fn latest_timeline_from_segments_only() {
		let listing = [segment(1, 1), history(2), segment(4, 9), segment(2, 4)];
		assert_eq!(latest_timeline(&listing), Some(tl(4)));
	}

	#[test]
	fn latest_timeline_ignores_partial_backup_and_foreign() {
		let partial = Classified::Wal {
			file: WalFile::Partial(SegmentName {
				timeline: tl(7),
				log: 0,
				seg: 1,
			}),
			compression: Compression::None,
		};
		let backup = Classified::Wal {
			file: WalFile::BackupHistory {
				segment: SegmentName {
					timeline: tl(8),
					log: 0,
					seg: 1,
				},
				offset: 0x28,
			},
			compression: Compression::None,
		};
		let listing = [segment(1, 1), partial, backup, Classified::Foreign];
		assert_eq!(latest_timeline(&listing), Some(tl(1)));
		assert_eq!(latest_timeline(&[Classified::Foreign]), None);
	}
}
