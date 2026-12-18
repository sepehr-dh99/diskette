//! Diskette core: a parallel, syscall-level disk scanner that counts every
//! allocated byte once and keeps the result in a compact arena tree.
//!
//! Accounting rules (see the spec, "Size accounting model"):
//! - sizes are allocated (on-disk) bytes; logical size is kept as a second figure
//! - hard links are counted once per inode
//! - APFS clones are charged their private bytes; shared bytes are reported once
//! - iCloud files that are not downloaded count as 0 bytes locally
//! - the scan never crosses into another filesystem and never follows symlinks

mod entries;
pub mod format;
pub mod scan;
pub mod tree;
pub mod treemap;
pub mod volume;

pub use entries::debug_entries;
pub use scan::{
    Progress, ScanHandle, ScanOptions, ScanResult, ScanStats, scan_blocking, start_scan,
};
pub use tree::{NO_PARENT, Node, NodeId, NodeKind, ROOT, Tree, flags};

/// The APFS Data volume. Scanning it instead of `/` avoids counting firmlinked
/// folders twice and skips the read-only system volume.
pub const MAC_DATA_VOLUME: &str = "/System/Volumes/Data";

/// The default root for a whole-disk scan on this machine.
pub fn default_disk_root() -> std::path::PathBuf {
    let data = std::path::Path::new(MAC_DATA_VOLUME);
    if cfg!(target_os = "macos") && data.is_dir() {
        data.to_path_buf()
    } else {
        std::path::PathBuf::from("/")
    }
}

/// Turns a path on the Data volume into the path users see (`/Users/...`).
pub fn display_path(path: &std::path::Path) -> String {
    let s = path.to_string_lossy();
    match s.strip_prefix(MAC_DATA_VOLUME) {
        Some("") => "/".to_string(),
        Some(rest) if rest.starts_with('/') => rest.to_string(),
        _ => s.into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn display_path_strips_data_volume() {
        assert_eq!(display_path(Path::new("/System/Volumes/Data")), "/");
        assert_eq!(
            display_path(Path::new("/System/Volumes/Data/Users/a")),
            "/Users/a"
        );
        assert_eq!(
            display_path(Path::new("/System/Volumes/DataX")),
            "/System/Volumes/DataX"
        );
        assert_eq!(display_path(Path::new("/tmp/x")), "/tmp/x");
    }
}
