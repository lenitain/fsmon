use std::path::Path;

use crate::common::FileEvent;
use crate::common::fid_parser::mark_mask_from_options;
use crate::common::filters::{self, PathOptions};

use super::Monitor;

impl Monitor {
    /// Get all PathOptions for a path from monitored_entries (single source of truth).
    pub(crate) fn opts_for_path(&self, path: &Path) -> Vec<&PathOptions> {
        self.monitored_entries
            .iter()
            .filter(|(p, _)| p == path)
            .map(|(_, o)| o)
            .collect()
    }

    /// Get the first PathOptions entry for a path (for mask calculation, recursive flag, etc.).
    pub(crate) fn first_opt_for_path(&self, path: &Path) -> Option<&PathOptions> {
        self.monitored_entries
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, o)| o)
    }

    /// The kernel mark mask for one configured path: the union of every cmd
    /// group's output mask plus the structural events needed to maintain it.
    pub(crate) fn mark_mask_for_path(&self, path: &Path) -> u64 {
        self.monitored_entries
            .iter()
            .filter(|(p, _)| p == path)
            .map(|(_, opts)| mark_mask_from_options(opts))
            .fold(0, |a, b| a | b)
    }

    #[cfg(test)]
    pub(crate) fn should_output(&self, event: &FileEvent) -> bool {
        let opts = self.get_matching_path_options(&event.path);
        filters::should_output(opts, event)
    }

    /// Check output filters using a specific PathOptions instead of auto-detecting.
    pub(crate) fn should_output_for_opts(&self, event: &FileEvent, opts: &PathOptions) -> bool {
        filters::should_output(Some(opts), event)
    }

    #[cfg(test)]
    pub(crate) fn is_path_in_scope(&self, path: &Path) -> bool {
        filters::is_path_in_scope(&self.paths, &self.monitored_entries, path)
    }

    /// Check if an event path is within the scope of one matched entry.
    ///
    /// The matched root matters: `max_depth` is relative to it, and a second
    /// path with the same cmd/recursive flags must not widen this entry's
    /// scope. `matching_opts_for_event` already selected the entry by path;
    /// this is the depth and non-recursive shape check.
    pub(crate) fn is_path_in_scope_for_entry(
        &self,
        event_path: &Path,
        root: &Path,
        opts: &PathOptions,
    ) -> bool {
        if !opts.recursive {
            return event_path == root || event_path.parent() == Some(root);
        }
        let Ok(relative) = event_path.strip_prefix(root) else {
            return false;
        };
        if let Some(max_depth) = opts.max_depth
            && relative.components().count() as u32 > max_depth
        {
            return false;
        }
        true
    }
}
