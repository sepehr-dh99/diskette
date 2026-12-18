//! macOS integration: moving items to the Trash the way Finder does, and
//! checking for Full Disk Access.

use diskette_actions::Trasher;
use std::path::{Path, PathBuf};

/// System Settings pane for Full Disk Access.
pub const FULL_DISK_ACCESS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";

/// The Trash implementation for this platform.
pub fn trasher() -> Box<dyn Trasher> {
    #[cfg(target_os = "macos")]
    {
        Box::new(mac::FinderTrash)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        Box::new(diskette_actions::FolderTrash(
            home.join(".local/share/Trash/files"),
        ))
    }
}

/// The current user's home folder.
pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Whether this process can read folders that macOS protects behind Full Disk
/// Access. Returns `None` when none of the probe folders exist.
pub fn has_full_disk_access(home: &Path) -> Option<bool> {
    let probes = [
        "Library/Mail",
        "Library/Safari",
        "Library/Messages",
        "Library/Cookies",
    ];
    let mut seen = false;
    for p in probes {
        let dir = home.join(p);
        if !dir.exists() {
            continue;
        }
        seen = true;
        match std::fs::read_dir(&dir) {
            Ok(_) => return Some(true),
            Err(e)
                if e.kind() == std::io::ErrorKind::PermissionDenied
                    || e.raw_os_error() == Some(1) =>
            {
                return Some(false);
            }
            Err(_) => {}
        }
    }
    seen.then_some(true)
}

/// Folders macOS guards with a per-folder or per-app privacy prompt. Without
/// Full Disk Access the scanner skips these, so the user isn't asked about
/// each one; with Full Disk Access everything is read and nothing prompts.
pub fn protected_folders(home: &Path) -> Vec<String> {
    let h = home.to_string_lossy().trim_end_matches('/').to_string();
    let mut v: Vec<String> = [
        "Desktop",
        "Documents",
        "Downloads",
        "Library/Mobile Documents",
        "Library/CloudStorage",
        "Library/Containers",
        "Library/Group Containers",
        "Library/Mail",
        "Library/Messages",
        "Library/Safari",
        "Library/Calendars",
        "Library/Reminders",
        "Library/Application Support/AddressBook",
        "Library/Application Support/MobileSync",
        "Library/Application Support/com.apple.TCC",
        "Pictures/Photos Library.photoslibrary",
    ]
    .iter()
    .map(|p| format!("{h}/{p}"))
    .collect();
    v.push("/Volumes".into());
    v
}

/// Path of the running app bundle (`…/Diskette.app`), if running from one.
pub fn app_bundle_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .map(Path::to_path_buf)
}

#[cfg(target_os = "macos")]
mod mac {
    use diskette_actions::Trasher;
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    use std::path::Path;

    /// Uses `-[NSFileManager trashItemAtURL:resultingItemURL:error:]`, so the
    /// item can be restored with Finder's Put Back.
    pub struct FinderTrash;

    impl Trasher for FinderTrash {
        fn trash(&self, path: &Path) -> Result<(), String> {
            let ns_path = NSString::from_str(&path.to_string_lossy());
            #[allow(unused_unsafe)]
            unsafe {
                let url = NSURL::fileURLWithPath(&ns_path);
                let fm = NSFileManager::defaultManager();
                fm.trashItemAtURL_resultingItemURL_error(&url, None)
                    .map_err(|e| e.localizedDescription().to_string())
            }
        }
    }
}
