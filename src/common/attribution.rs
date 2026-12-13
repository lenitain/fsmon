//! Attribution metadata owned by fsmon, keyed by process generation.
//!
//! proc-tree owns process topology: who forked whom, and which generation a
//! TGID currently names. It deliberately does not retain presentation fields
//! for retired processes. fsmon needs `comm`, `cmd` and `user` after a process
//! exits, while a file event is still being attributed, so it keeps that
//! snapshot here.
//!
//! Entries are keyed by [`ProcessKey`], never by raw PID: a reused PID is a
//! different generation, so it cannot inherit the old process's strings.
//! Retired entries are bounded independently of proc-tree history; losing one
//! costs attribution detail, never a file event.

use std::collections::VecDeque;

use proc_tree::{ProcessKey, ProcessMetadata, ProcessTracker};
use rustc_hash::FxHashMap;

use crate::common::utils::uid_to_username;

/// Bounded number of retired generations whose attribution is retained.
pub const ATTRIBUTION_CAP: usize = 65_536;

/// The presentation fields fsmon contributes to a chain link.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attribution {
    pub comm: String,
    pub cmd: String,
    pub user: String,
}

/// Live and retired attribution snapshots, keyed by process generation.
#[derive(Debug)]
pub struct AttributionStore {
    live: FxHashMap<ProcessKey, Attribution>,
    retired: FxHashMap<ProcessKey, Attribution>,
    retired_order: VecDeque<ProcessKey>,
    cap: usize,
}

impl Default for AttributionStore {
    fn default() -> Self {
        Self::new(ATTRIBUTION_CAP)
    }
}

impl AttributionStore {
    pub fn new(cap: usize) -> Self {
        Self {
            live: FxHashMap::default(),
            retired: FxHashMap::default(),
            retired_order: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    /// Adopt the tracker's current metadata as the initial snapshot. Called
    /// once after the bootstrap tracker is built.
    pub fn seed(&mut self, tracker: &ProcessTracker) {
        let view = tracker.view();
        for key in tracker.live_keys() {
            if let Some(metadata) = view.metadata(key) {
                self.observe_metadata(key, metadata);
            }
        }
    }

    /// Record that a process generation appeared. The entry may stay empty
    /// until a COMM event or a `/proc` read fills it.
    pub fn appear(&mut self, key: ProcessKey) {
        self.live.entry(key).or_default();
    }

    /// Move a generation's snapshot out of the live map. Missing entries are
    /// intentionally not materialized: the key remains in proc-tree's
    /// lineage, and a link with an empty name is more honest than a fake one.
    pub fn retire(&mut self, key: ProcessKey) {
        let Some(attribution) = self.live.remove(&key) else {
            return;
        };
        self.retired.insert(key, attribution);
        self.retired_order.push_back(key);
        while self.retired_order.len() > self.cap {
            if let Some(oldest) = self.retired_order.pop_front() {
                self.retired.remove(&oldest);
            }
        }
    }

    /// A COMM event is the kernel's current name for this generation.
    pub fn observe_comm(&mut self, key: ProcessKey, comm: &str) {
        if comm.is_empty() {
            return;
        }
        self.entry_mut(key).comm = comm.to_string();
    }

    /// Copy the tracker's cold metadata into the store.
    pub fn observe_metadata(&mut self, key: ProcessKey, metadata: &ProcessMetadata) {
        let attribution = self.entry_mut(key);
        if let Some(comm) = &metadata.comm
            && !comm.is_empty()
        {
            attribution.comm = comm.clone();
        }
        if attribution.user.is_empty()
            && let Some(uid) = metadata.uid
        {
            attribution.user = uid_to_username(uid);
        }
    }

    /// Fill attribution from a live `/proc` read. `comm` and `cmd` are the
    /// freshest values available; `user` is only filled when empty so a
    /// file-owner fallback cannot replace the process's real user.
    pub fn observe_proc(&mut self, key: ProcessKey, comm: &str, cmd: &str, user: &str) {
        let attribution = self.entry_mut(key);
        // This runs for every recorded event; only allocate when the value
        // actually changed.
        if !comm.is_empty() && attribution.comm != comm {
            attribution.comm = comm.to_string();
        }
        if !cmd.is_empty() && attribution.cmd != cmd {
            attribution.cmd = cmd.to_string();
        }
        if attribution.user.is_empty() && !user.is_empty() {
            attribution.user = user.to_string();
        }
    }

    /// An exec changes the image: both the name and the command line must not
    /// be presented as the new image's own. A later `/proc` read fills them.
    pub fn invalidate_image(&mut self, key: ProcessKey) {
        if let Some(entry) = self.entry_mut_checked(key) {
            entry.comm.clear();
            entry.cmd.clear();
        }
    }

    pub fn get(&self, key: ProcessKey) -> Option<&Attribution> {
        self.live.get(&key).or_else(|| self.retired.get(&key))
    }

    pub fn live_len(&self) -> usize {
        self.live.len()
    }

    pub fn retired_len(&self) -> usize {
        self.retired.len()
    }

    fn entry_mut(&mut self, key: ProcessKey) -> &mut Attribution {
        if self.live.contains_key(&key) {
            return self.live.get_mut(&key).expect("live attribution");
        }
        if self.retired.contains_key(&key) {
            return self.retired.get_mut(&key).expect("retired attribution");
        }
        self.live.entry(key).or_default()
    }

    fn entry_mut_checked(&mut self, key: ProcessKey) -> Option<&mut Attribution> {
        self.live
            .get_mut(&key)
            .or_else(|| self.retired.get_mut(&key))
    }
}

#[cfg(test)]
mod tests {
    use proc_tree::{DomainId, Generation, ProcessKey, Tgid};

    use super::*;

    fn key(tgid: u32, generation: u64) -> ProcessKey {
        ProcessKey {
            domain: DomainId(1),
            tgid: Tgid(tgid),
            generation: Generation(generation),
        }
    }

    #[test]
    fn retired_metadata_survives_the_live_map() {
        let mut store = AttributionStore::new(8);
        let k = key(100, 1);
        store.appear(k);
        store.observe_proc(k, "rm", "rm /tmp/x", "root");
        store.retire(k);

        assert_eq!(store.live_len(), 0);
        assert_eq!(store.retired_len(), 1);
        let attribution = store.get(k).expect("retired attribution");
        assert_eq!(attribution.comm, "rm");
        assert_eq!(attribution.cmd, "rm /tmp/x");
        assert_eq!(attribution.user, "root");
    }

    #[test]
    fn retired_entries_are_bounded() {
        let mut store = AttributionStore::new(2);
        for generation in 1..=3 {
            let k = key(100, generation);
            store.appear(k);
            store.retire(k);
        }

        assert_eq!(store.retired_len(), 2);
        assert!(store.get(key(100, 1)).is_none(), "oldest retired entry");
        assert!(store.get(key(100, 2)).is_some());
        assert!(store.get(key(100, 3)).is_some());
    }

    #[test]
    fn exec_invalidates_the_image_fields() {
        let mut store = AttributionStore::new(8);
        let k = key(100, 1);
        store.observe_proc(k, "bash", "bash script.sh", "root");
        store.invalidate_image(k);

        let attribution = store.get(k).expect("live attribution");
        assert_eq!(attribution.comm, "");
        assert_eq!(attribution.cmd, "");
        assert_eq!(attribution.user, "root", "the user survives an exec");
    }
}
