//! Shared CPU shader binding synchronization for merge tests.

use std::sync::Mutex;

/// Serialize CPU shader table bindings across merge tests.
pub static MERGE_TEST_LOCK: Mutex<()> = Mutex::new(());
