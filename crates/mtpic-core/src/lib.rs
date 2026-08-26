//! Platform-independent domain model and persistence for MTPic.

mod database;
mod filtering;
mod pathing;
mod progress;
mod types;

pub use database::{Database, DatabaseError, RecoveryAction};
pub use filtering::{classify_media, is_excluded_directory};
pub use pathing::{
    collision_path, destination_path, destination_roots_match, partial_path, sanitize_component,
};
pub use progress::{ControlDecision, ControlFlags, ProgressCounter};
pub use types::*;

/// Returns the first eight lowercase hexadecimal characters of a stable BLAKE3 digest.
pub fn short_fingerprint(parts: &[&str]) -> String {
    let mut hasher = blake3::Hasher::new();
    for part in parts {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.finalize().to_hex()[..8].to_owned()
}
