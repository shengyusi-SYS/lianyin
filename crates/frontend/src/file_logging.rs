//! ECS adapters only. The executable owns the logging runtime and file worker.
use bevy::prelude::*;

#[derive(Resource, Clone, Deref)]
pub(crate) struct LogFiles(pub lianyin_logging::LogFiles);

#[derive(Resource, Clone, Deref)]
pub(crate) struct ProcessLogControl(pub lianyin_logging::LogControl);
