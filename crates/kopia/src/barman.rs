//! A postgres WAL archive in object storage, in barman-cloud's layout.
//!
//! The layout layer here makes no requests: it names and classifies keys,
//! does segment and timeline arithmetic, parses timeline history files,
//! works out how far an archive replays, and compresses and decompresses
//! files over synchronous readers. The [`Client`] makes the signed requests
//! to the store, over which [`archive`], [`fetch`], [`list`] and [`servers`]
//! work on an archive.

// spec: WAL

pub use self::{
	archive::{ArchiveError, ArchiveOutcome, archive},
	client::{
		Client, Error, ListedObject, Listing, Object, ObjectBody, ObjectMeta, PutOutcome,
		SetupError, Upload,
	},
	codec::{DecoderError, ZSTD_LEVEL, decoder, zstd_encoder},
	destination::{Destination, InvalidServerName, ServerName, ServerRoot},
	fetch::{Corruption, FetchError, FetchOutcome, fetch},
	history::{
		HistoryError, HistoryProblem, PathStep, SwitchPoint, TimelineHistory, latest_timeline,
	},
	layout::{ArchivedObject, Classified, Compression, UnsupportedCompression, classify, key},
	listing::{list, servers},
	name::{
		InvalidSegmentSize, InvalidWalName, InvalidWalPosition, SegmentName, SegmentRange,
		SegmentSize, Timeline, WalFile, WalPosition,
	},
	reach::{Gap, ReachError, Reachability, Reached, Start, reachability},
};

mod archive;
mod client;
mod codec;
mod destination;
mod fetch;
mod history;
mod layout;
mod listing;
mod name;
mod reach;
mod transfer;
