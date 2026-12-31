//! Which layout describes an account, and where shared layouts are kept.
//!
//! This crate owns the way from verified source to a Layout File
//! ([`from_source`]), the choice of a layout for the code an account runs at
//! a point in a block ([`Layouts`]), what a contract says of itself when nobody
//! else does ([`Getters`]), and the registry: a directory of files
//! that any static web server can hand out ([`Registry`]). A registry has no
//! service behind it. Every file is checked against one hash, so it does not
//! matter who serves it. Who made it does: see [`Registry`].

#![forbid(unsafe_code)]

#[cfg(feature = "ops")]
mod archive;
mod choose;
#[cfg(feature = "ops")]
mod gate;
mod getters;
#[cfg(feature = "ops")]
mod ingest;
#[cfg(feature = "ops")]
mod names;
#[cfg(feature = "ops")]
mod probe;
#[cfg(feature = "ops")]
mod publish;
#[cfg(feature = "ops")]
mod recipes;
mod registry;
#[cfg(feature = "ops")]
mod score;
#[cfg(feature = "ops")]
mod seal;
mod snapshot;
mod solc;
#[cfg(feature = "ops")]
mod trace;
mod tree;

#[cfg(feature = "ops")]
pub use archive::{Archive, ArchiveError, Archived, Compared, Going, Kept, Round, compare};
pub use choose::{ChooseError, Described, Given, InRegistry, LayoutGrade, Layouts};
#[cfg(feature = "ops")]
pub use gate::{Gate, Judged, Proposal, Reason, Untested};
pub use getters::Getters;
#[cfg(feature = "ops")]
pub use ingest::{IngestError, Ingested, ingest_answers, ingest_export};
#[cfg(feature = "ops")]
pub use names::{NameCheck, Said, check_names, note_names};
#[cfg(feature = "ops")]
pub use probe::{ProbeFailed, Probed, plan, probe};
#[cfg(feature = "ops")]
pub use publish::Added;
pub use registry::{Candidate, Pinned, Registry, select};
#[cfg(feature = "ops")]
pub use score::{CHECKED, Dark, NameCounts, Row, Tier, score, score_alone, worklist};
#[cfg(feature = "ops")]
pub use seal::{seal, verify};
pub use snapshot::{Snapshot, SnapshotId, TreeRoot};
pub use solc::{Converted, SolcError, from_source};
#[cfg(feature = "ops")]
pub use trace::{RecordedTraces, TraceNode, TraceSource, Traced, collect_hints};
pub use tree::{HttpTree, LocalTree, RegistryError, RegistrySource};
