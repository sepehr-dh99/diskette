//! Owner attribution, tool probes and cleanup suggestions.

pub mod json;
pub mod probes;
pub mod rules;
pub mod suggest;

pub use probes::{
    DockerReport, DockerRow, SimDevice, VmDisk, probe_docker, probe_simulators, probe_snapshots,
};
pub use rules::{
    Attribution, Category, OwnerDef, OwnerId, Risk, UNATTRIBUTED, attribute, owner_def, owner_id,
};
pub use suggest::{ActionSpec, SuggestInput, Suggestion, suggestions};
