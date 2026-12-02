//! Idempotency keys for writes that queue work (L3-13, from L5's retry audit).
//!
//! `POST /v1/backup/jobs` takes an `Idempotency-Key` header: the same key
//! and request return the job already queued instead of a second one. One key
//! belongs to one user action (method, path and body). It is kept across that
//! action's automatic retry and the owner's re-clicks until a definite answer
//! arrives, then forgotten, so the next deliberate action gets a new key.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// The Controller accepts keys of 1..=128 characters.
pub const MAX_KEY: usize = 128;

pub struct Keys {
    prefix: String,
    counter: u64,
    open: HashMap<String, String>,
}

impl Default for Keys {
    fn default() -> Self {
        Self::new()
    }
}

impl Keys {
    /// Keys look like `desktop-<pid>-<start ns, hex>-<n>`: unique per app run
    /// and per action. They are not secrets.
    pub fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        Self {
            prefix: format!("desktop-{}-{nanos:x}", std::process::id()),
            counter: 0,
            open: HashMap::new(),
        }
    }

    /// The key for this action: the open one if an earlier attempt had no
    /// definite answer, else a new one.
    pub fn key_for(&mut self, action: &str) -> String {
        if let Some(key) = self.open.get(action) {
            return key.clone();
        }
        self.counter += 1;
        let key = format!("{}-{}", self.prefix, self.counter);
        debug_assert!(key.len() <= MAX_KEY);
        self.open.insert(action.to_string(), key.clone());
        key
    }

    /// After an attempt: a definite answer (accepted or refused) closes the
    /// action; an unclear one keeps its key for the re-click.
    pub fn settle(&mut self, action: &str, definite: bool) {
        if definite {
            self.open.remove(action);
        }
    }

    #[cfg(test)]
    pub fn is_open(&self, action: &str) -> bool {
        self.open.contains_key(action)
    }
}

/// What makes two clicks "the same action".
pub fn action(method: &str, path: &str, body: Option<&serde_json::Value>) -> String {
    match body {
        Some(body) => format!("{method} {path} {body}"),
        None => format!("{method} {path}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn one_key_per_action_until_a_definite_answer() {
        let mut keys = Keys::new();
        let restore = action(
            "POST",
            "/v1/backup/jobs",
            Some(&json!({"kind": "restore", "archiveId": "a1"})),
        );
        let other = action(
            "POST",
            "/v1/backup/jobs",
            Some(&json!({"kind": "restore", "archiveId": "a2"})),
        );
        let first = keys.key_for(&restore);
        assert!(first.starts_with("desktop-") && first.len() <= MAX_KEY);
        // No answer (timeout): the re-click reuses the key.
        keys.settle(&restore, false);
        assert_eq!(keys.key_for(&restore), first);
        // A different archive is a different action.
        assert_ne!(keys.key_for(&other), first);
        // Answered: the next deliberate restore of the same archive is new.
        keys.settle(&restore, true);
        assert!(!keys.is_open(&restore));
        assert_ne!(keys.key_for(&restore), first);
    }
}
