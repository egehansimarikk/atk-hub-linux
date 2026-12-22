//! atk-hub-core: hidraw discovery, COMPX framing, decoders and backends for the
//! VXE R1 SE+ behind the 373B:1085 1K dongle. See ../PROTOCOL.md.

pub mod backend;
pub mod buttons;
pub mod decode;
pub mod descriptor;
pub mod discover;
pub mod dpi;
pub mod link;
pub mod macros;
pub mod profile;
pub mod summary;
pub mod proto;
pub mod transport;

pub use backend::{
    BackendError, CommandKey, MacroSlot, MacroSlotRead, MacroState, MacroSurvey, MACRO_HEADER_EXPECTED, MACRO_MAX_EVENTS, DemoBackend, DeviceBackend, LinkStatus, PlannedFrame, ReadOnlyBackend, ReadWriteBackend, Snapshot, Stage,
    BlockResult, BlockStatus, WriteCommand, WriteOutcome, WriteReport,
};
pub use profile::{ProfileFile, ProfileSettings};
pub use dpi::Sensor;
pub use decode::{DpiLight, DpiLightMode};

pub use macros::{Edge, EventKind, MacroEvent, MacroImage, MacroMode};

#[cfg(test)]
mod macro_tests;
#[cfg(test)]
mod profile_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wired_tests;
