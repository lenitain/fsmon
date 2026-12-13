use std::path::Path;

use crate::debug_log;

use crate::common::fid_parser::{
    FsGroup, mark_directory_at, mark_mask_from_options, open_dir_safe,
};
use crate::common::filters::PathOptions;

use super::{Monitor, TempParentMark};

impl Monitor {
    /// Add a temporary fanotify inode mark on the nearest existing ancestor
    /// of `target_path`, so that events during the recreate window are captured.
    pub(crate) fn add_temp_parent_mark(&mut self, target_path: &Path) -> bool {
        let parent = match Self::nearest_existing_ancestor(target_path) {
            Some(p) => p,
            None => return false,
        };
        if parent == *target_path {
            return false;
        }

        let canonical = parent.canonicalize().unwrap_or_else(|_| parent.clone());

        let saved_entries: Vec<_> = self
            .monitored_entries
            .iter()
            .filter(|(p, _)| p == target_path)
            .cloned()
            .collect();
        let pending_opts: Vec<PathOptions> = self
            .inotify_state
            .pending_paths
            .iter()
            .filter(|(p, _)| p == target_path)
            .filter_map(|(_, entry)| PathOptions::try_from(entry).ok())
            .collect();

        if saved_entries.is_empty() && pending_opts.is_empty() {
            return false;
        }

        let path_mask: u64 = saved_entries
            .iter()
            .map(|(_, o)| mark_mask_from_options(o))
            .chain(pending_opts.iter().map(mark_mask_from_options))
            .fold(0, |a, b| a | b);

        if path_mask == 0 {
            return false;
        }

        let dev_id = std::fs::metadata(&canonical)
            .ok()
            .map(|m| std::os::linux::fs::MetadataExt::st_dev(&m))
            .unwrap_or(0);

        let Some(factory) = self.fanotify.factory.clone() else {
            return false;
        };

        let group_key = if let Some((key, _)) = self
            .fanotify
            .groups
            .iter()
            .find(|(_, g)| g.dev_id == dev_id)
        {
            let fan_fd = &self.fanotify.groups[key].fan_fd;
            let dir_fd = match open_dir_safe(&canonical) {
                Ok(fd) => fd,
                Err(_) => return false,
            };
            if mark_directory_at(&factory, fan_fd, &dir_fd, path_mask).is_err() {
                return false;
            }
            self.fanotify.groups[key].ref_count += 1;
            key
        } else {
            let dir_fd = match open_dir_safe(&canonical) {
                Ok(fd) => fd,
                Err(_) => return false,
            };
            let new_fd =
                match factory.create_group_and_mark(&dir_fd, self.group_init_flags(), path_mask) {
                    Ok(fd) => fd,
                    Err(_) => return false,
                };
            let key = self.fanotify.groups.insert(FsGroup {
                dev_id,
                fan_fd: new_fd,
                ref_count: 1,
            });
            self.spawn_fd_reader(key);
            key
        };

        debug_log!(
            self.debug,
            "temp parent mark: {} ← watching for {}",
            canonical.display(),
            target_path.display()
        );
        self.inotify_state.temp_parent_marks.insert(
            target_path.to_path_buf(),
            TempParentMark {
                parent: canonical,
                group: group_key,
                mask: path_mask,
            },
        );
        true
    }

    /// Remove all temporary parent marks whose target path is now actively monitored.
    pub(crate) fn cleanup_temp_parent_marks(&mut self) {
        let to_remove: Vec<_> = self
            .inotify_state
            .temp_parent_marks
            .keys()
            .filter(|target| self.paths.contains(target))
            .cloned()
            .collect();
        for target in to_remove {
            self.remove_temp_parent_mark(&target);
        }
    }

    /// Remove a single temporary parent mark and tear down its fanotify resources.
    pub(crate) fn remove_temp_parent_mark(&mut self, target_path: &Path) {
        let Some(mark) = self
            .inotify_state
            .temp_parent_marks
            .get(target_path)
            .cloned()
        else {
            return;
        };

        // The temp mark is one owner among others on the parent inode. Compute
        // the union with and without it, and remove only what this owner added.
        let old_mask = self.mask_for_inode(&self.monitored_entries, &mark.parent, mark.group);
        self.inotify_state.temp_parent_marks.remove(target_path);
        let new_mask = self.mask_for_inode(&self.monitored_entries, &mark.parent, mark.group);
        self.apply_mask_delta(&mark.parent, mark.group, old_mask, new_mask);

        if let Some(group) = self.fanotify.groups.get_mut(mark.group) {
            group.ref_count = group.ref_count.saturating_sub(1);
        }
        if self
            .fanotify
            .groups
            .get(mark.group)
            .is_some_and(|g| g.ref_count == 0)
        {
            self.fanotify.groups.remove(mark.group);
        }
        debug_log!(
            self.debug,
            "temp parent mark removed: {} (for {})",
            mark.parent.display(),
            target_path.display()
        );
    }
}
