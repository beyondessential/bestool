//! A postgres WAL archive in object storage, in barman-cloud's layout.
//!
//! The layout layer here makes no requests: it names and classifies keys,
//! does segment and timeline arithmetic, parses timeline history files,
//! works out how far an archive replays, and compresses and decompresses
//! files over synchronous readers.

// spec: WAL

pub use self::{
	codec::{DecoderError, ZSTD_LEVEL, decoder, zstd_encoder},
	destination::{Destination, InvalidServerName, ServerName, ServerRoot},
	history::{
		HistoryError, HistoryProblem, PathStep, SwitchPoint, TimelineHistory, latest_timeline,
	},
	layout::{ArchivedObject, Classified, Compression, UnsupportedCompression, classify, key},
	name::{
		InvalidSegmentSize, InvalidWalName, InvalidWalPosition, SegmentName, SegmentRange,
		SegmentSize, Timeline, WalFile, WalPosition,
	},
	reach::{Gap, ReachError, Reachability, Reached, Start, reachability},
};

mod codec;
mod destination;
mod history;
mod layout;
mod name;
mod reach;
