pub mod backend;
pub mod config;
pub mod error;
pub mod graph;
pub mod matcher;
pub mod planner;
pub mod volume;

pub use backend::{ApplyReport, AudioBackend, MockAudioBackend};
pub use config::{AudioProfile, PipeflowConfig, RoutingRule, VirtualBusConfig};
pub use error::{CoreError, CoreResult};
pub use graph::{
    AudioGraph, AudioLink, AudioNode, AudioPort, ClockSettings, LinkId, MeterReading, NodeId,
    NodeKind, NodeState, ObjectSerial, PortId, VIRTUAL_BUS_PREFIX,
};
pub use planner::{ActionPlan, GraphAction, ProfilePlanner};
pub use volume::{
    MAX_UI_VOLUME, cubic_to_db, cubic_to_linear, format_db, format_percent, linear_to_cubic,
    linear_to_db, parse_volume_adjustment,
};

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
