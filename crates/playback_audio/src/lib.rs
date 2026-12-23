//! Sample conversion, mixing, and timed PCM/Opus blocks shared by inputs and outputs.
//! Device ownership, playback scheduling, and peer I/O stay in the backend.

pub mod format;
pub mod opus;
pub mod pcm_chunk;
pub mod pcm_processing;
