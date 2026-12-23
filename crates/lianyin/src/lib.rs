//! Android shared-library entry point; desktop builds use the binary target.

// Android includes main.rs as a module, so its crate-level limit belongs here too.
#![recursion_limit = "256"]

#[cfg(target_os = "android")]
#[path = "main.rs"]
mod application;
