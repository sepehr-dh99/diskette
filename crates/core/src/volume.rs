//! Volume capacity and the reconciliation between what the filesystem reports
//! and what the scan found.

use std::path::Path;
use std::process::Command;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VolumeInfo {
    pub mount: String,
    /// Size of the volume (on APFS: of the whole container).
    pub capacity: u64,
    /// Free space available to the user.
    pub available: u64,
    /// Bytes used by this volume alone.
    pub used: u64,
}

impl VolumeInfo {
    /// Bytes used across the whole container (all APFS volumes).
    pub fn container_used(&self) -> u64 {
        self.capacity.saturating_sub(self.available)
    }
}

/// Reads capacity and usage with `df -kP`, which reports the same numbers on
/// macOS and Linux.
pub fn volume_info(path: &Path) -> Option<VolumeInfo> {
    let out = Command::new("/bin/df").arg("-kP").arg(path).output().ok()?;
    if !out.status.success() {
        return None;
    }
    parse_df(&String::from_utf8_lossy(&out.stdout))
}

pub(crate) fn parse_df(text: &str) -> Option<VolumeInfo> {
    let line = text.lines().nth(1)?;
    let cols: Vec<&str> = line.split_whitespace().collect();
    if cols.len() < 6 {
        return None;
    }
    let kb = |s: &str| s.parse::<u64>().ok().map(|v| v * 1024);
    Some(VolumeInfo {
        capacity: kb(cols[1])?,
        used: kb(cols[2])?,
        available: kb(cols[3])?,
        mount: cols[5..].join(" "),
    })
}

/// How the container's used space breaks down. All parts add up to
/// `container_used` exactly (ACCT-07).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reconciliation {
    pub capacity: u64,
    pub available: u64,
    pub container_used: u64,
    /// Bytes the scan counted in files.
    pub scanned: u64,
    /// Bytes shared by APFS clones, counted once.
    pub clone_shared: u64,
    /// System, VM (swap), Preboot, Recovery and other volumes in the container.
    pub other_volumes: u64,
    /// Used on the scanned volume but not seen in files: local snapshots,
    /// locked folders, filesystem metadata. Negative if the scan saw more than
    /// the volume reports (e.g. a scan of a subfolder).
    pub residual: i64,
}

impl Reconciliation {
    pub fn new(vol: &VolumeInfo, scanned: u64, clone_shared: u64) -> Self {
        let container_used = vol.container_used();
        let other_volumes = container_used.saturating_sub(vol.used);
        let residual = vol.used as i64 - scanned as i64 - clone_shared as i64;
        Reconciliation {
            capacity: vol.capacity,
            available: vol.available,
            container_used,
            scanned,
            clone_shared,
            other_volumes,
            residual,
        }
    }

    /// Share of used space the scan could not explain, 0.0 to 1.0.
    pub fn residual_share(&self) -> f64 {
        if self.container_used == 0 {
            0.0
        } else {
            self.residual.max(0) as f64 / self.container_used as f64
        }
    }

    pub fn adds_up(&self) -> bool {
        self.scanned as i128
            + self.clone_shared as i128
            + self.other_volumes as i128
            + self.residual as i128
            == self.container_used as i128
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mac_df() {
        let text = "Filesystem     1024-blocks      Used Available Capacity  Mounted on\n\
                    /dev/disk3s5     971350180 612345678 312345678    67%    /System/Volumes/Data\n";
        let v = parse_df(text).unwrap();
        assert_eq!(v.capacity, 971350180 * 1024);
        assert_eq!(v.used, 612345678 * 1024);
        assert_eq!(v.available, 312345678 * 1024);
        assert_eq!(v.mount, "/System/Volumes/Data");
    }

    #[test]
    fn reconciliation_adds_up() {
        let v = VolumeInfo {
            mount: "/".into(),
            capacity: 1000,
            available: 300,
            used: 600,
        };
        let r = Reconciliation::new(&v, 550, 20);
        assert_eq!(r.container_used, 700);
        assert_eq!(r.other_volumes, 100);
        assert_eq!(r.residual, 30);
        assert!(r.adds_up());
        let sub = Reconciliation::new(&v, 900, 0);
        assert_eq!(sub.residual, -300);
        assert!(sub.adds_up());
    }

    #[test]
    fn reads_real_df() {
        let v = volume_info(Path::new("/")).expect("df works");
        assert!(v.capacity > 0 && v.capacity >= v.available);
    }
}
