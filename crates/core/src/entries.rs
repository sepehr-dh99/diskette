//! Reading one directory's entries with their sizes, as fast as the OS allows.
//!
//! On macOS this uses `getattrlistbulk(2)`, which returns names, types, inode
//! numbers, link counts, sizes and APFS clone information for a whole batch of
//! entries in one syscall. Elsewhere (and as a fallback) it uses `std::fs`.

use std::io;
use std::path::Path;

/// `st_flags` bit: the file's data lives in iCloud and is not downloaded.
pub(crate) const SF_DATALESS: u32 = 0x4000_0000;
/// `st_flags` bit: the file is transparently compressed.
pub(crate) const UF_COMPRESSED: u32 = 0x0000_0020;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub name: String,
    pub kind: EntryKind,
    pub ino: u64,
    pub nlink: u32,
    pub logical: u64,
    pub alloc: u64,
    /// Bytes not shared with any APFS clone (macOS only).
    pub private: Option<u64>,
    /// Identifies a clone family (macOS only).
    pub clone_id: Option<u64>,
    /// How many files reference this file's data (macOS only).
    pub clone_refcnt: Option<u32>,
    pub bsd_flags: u32,
}

/// Reads all entries of `path` into `out` (which is cleared first).
pub(crate) fn read_dir(path: &Path, out: &mut Vec<Entry>, use_bulk: bool) -> io::Result<()> {
    out.clear();
    #[cfg(target_os = "macos")]
    if use_bulk {
        match bulk::read_dir(path, out) {
            Ok(()) => return Ok(()),
            Err(e) if is_permission(&e) || e.kind() == io::ErrorKind::NotFound => return Err(e),
            Err(_) => out.clear(), // fall back to std below
        }
    }
    let _ = use_bulk;
    read_dir_std(path, out)
}

pub(crate) fn is_permission(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(1) | Some(13))
}

pub(crate) fn read_dir_std(path: &Path, out: &mut Vec<Entry>) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    for item in std::fs::read_dir(path)? {
        let Ok(item) = item else { continue };
        // DirEntry::metadata does not follow symlinks on Unix.
        let Ok(md) = item.metadata() else { continue };
        let ft = md.file_type();
        let kind = if ft.is_symlink() {
            EntryKind::Symlink
        } else if ft.is_dir() {
            EntryKind::Dir
        } else if ft.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        out.push(Entry {
            name: item.file_name().to_string_lossy().into_owned(),
            kind,
            ino: md.ino(),
            nlink: md.nlink() as u32,
            logical: md.len(),
            alloc: md.blocks().saturating_mul(512),
            private: None,
            clone_id: None,
            clone_refcnt: None,
            bsd_flags: bsd_flags(&md),
        });
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn bsd_flags(md: &std::fs::Metadata) -> u32 {
    use std::os::macos::fs::MetadataExt;
    md.st_flags()
}

#[cfg(not(target_os = "macos"))]
fn bsd_flags(_md: &std::fs::Metadata) -> u32 {
    0
}

#[cfg(target_os = "macos")]
mod bulk {
    use super::{Entry, EntryKind};
    use std::ffi::c_void;
    use std::io;
    use std::os::fd::AsRawFd;
    use std::path::Path;
    use std::sync::atomic::{AtomicU8, Ordering};

    #[repr(C)]
    struct AttrList {
        bitmapcount: u16,
        reserved: u16,
        commonattr: u32,
        volattr: u32,
        dirattr: u32,
        fileattr: u32,
        forkattr: u32,
    }

    unsafe extern "C" {
        fn getattrlistbulk(
            dirfd: i32,
            attr_list: *mut AttrList,
            attr_buf: *mut c_void,
            attr_buf_size: usize,
            options: u64,
        ) -> i32;
    }

    const ATTR_BIT_MAP_COUNT: u16 = 5;
    const ATTR_CMN_NAME: u32 = 0x0000_0001;
    const ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
    const ATTR_CMN_FLAGS: u32 = 0x0004_0000;
    const ATTR_CMN_FILEID: u32 = 0x0200_0000;
    const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
    const ATTR_FILE_LINKCOUNT: u32 = 0x0000_0001;
    const ATTR_FILE_TOTALSIZE: u32 = 0x0000_0002;
    const ATTR_FILE_ALLOCSIZE: u32 = 0x0000_0004;
    const ATTR_CMNEXT_PRIVATESIZE: u32 = 0x0000_0008;
    const ATTR_CMNEXT_CLONEID: u32 = 0x0000_0100;
    const ATTR_CMNEXT_CLONE_REFCNT: u32 = 0x0000_1000;
    const FSOPT_NOFOLLOW: u64 = 0x0000_0001;
    const FSOPT_ATTR_CMN_EXTENDED: u64 = 0x0000_0020;

    const VREG: u32 = 1;
    const VDIR: u32 = 2;
    const VLNK: u32 = 5;
    const EINVAL: i32 = 22;

    /// Which APFS clone attributes the kernel accepts: 2 = private size, clone
    /// id and clone reference count; 1 = without the count; 0 = none. Lowered
    /// the first time the kernel rejects a request.
    static CLONE_LEVEL: AtomicU8 = AtomicU8::new(2);

    thread_local! {
        static BUF: std::cell::RefCell<Vec<u64>> = std::cell::RefCell::new(vec![0u64; 32 * 1024]);
    }

    fn rd_u32(b: &[u8], at: usize) -> u32 {
        u32::from_ne_bytes(b[at..at + 4].try_into().unwrap())
    }
    fn rd_i32(b: &[u8], at: usize) -> i32 {
        i32::from_ne_bytes(b[at..at + 4].try_into().unwrap())
    }
    fn rd_u64(b: &[u8], at: usize) -> u64 {
        u64::from_ne_bytes(b[at..at + 8].try_into().unwrap())
    }

    pub(super) fn read_dir(path: &Path, out: &mut Vec<Entry>) -> io::Result<()> {
        let dir = std::fs::File::open(path)?;
        let fd = dir.as_raw_fd();
        BUF.with(|cell| {
            let mut words = cell.borrow_mut();
            let len_bytes = words.len() * 8;
            loop {
                let level = CLONE_LEVEL.load(Ordering::Relaxed);
                let ext = level > 0;
                let mut al = AttrList {
                    bitmapcount: ATTR_BIT_MAP_COUNT,
                    reserved: 0,
                    commonattr: ATTR_CMN_RETURNED_ATTRS
                        | ATTR_CMN_NAME
                        | ATTR_CMN_OBJTYPE
                        | ATTR_CMN_FLAGS
                        | ATTR_CMN_FILEID,
                    volattr: 0,
                    dirattr: 0,
                    fileattr: ATTR_FILE_LINKCOUNT | ATTR_FILE_TOTALSIZE | ATTR_FILE_ALLOCSIZE,
                    forkattr: if ext {
                        ATTR_CMNEXT_PRIVATESIZE | ATTR_CMNEXT_CLONEID
                    } else {
                        0
                    },
                };
                let opts = FSOPT_NOFOLLOW | if ext { FSOPT_ATTR_CMN_EXTENDED } else { 0 };
                // SAFETY: the buffer is valid for `len_bytes` bytes and the attr list
                // matches the layout in <sys/attr.h>.
                let n = unsafe {
                    getattrlistbulk(
                        fd,
                        &mut al,
                        words.as_mut_ptr() as *mut c_void,
                        len_bytes,
                        opts,
                    )
                };
                if n < 0 {
                    let err = io::Error::last_os_error();
                    if ext && err.raw_os_error() == Some(EINVAL) && out.is_empty() {
                        CLONE_LEVEL.store(level - 1, Ordering::Relaxed);
                        continue;
                    }
                    return Err(err);
                }
                if n == 0 {
                    return Ok(());
                }
                // SAFETY: reinterpreting the u64 buffer as bytes.
                let buf: &[u8] =
                    unsafe { std::slice::from_raw_parts(words.as_ptr() as *const u8, len_bytes) };
                let mut p = 0usize;
                for _ in 0..n {
                    let start = p;
                    let entry_len = rd_u32(buf, p) as usize;
                    if entry_len == 0 || start + entry_len > len_bytes {
                        return Err(io::Error::other("malformed getattrlistbulk entry"));
                    }
                    p += 4;
                    let r_common = rd_u32(buf, p);
                    let r_file = rd_u32(buf, p + 12);
                    let r_fork = rd_u32(buf, p + 16);
                    p += 20;

                    let mut name = String::new();
                    if r_common & ATTR_CMN_NAME != 0 {
                        let off = rd_i32(buf, p) as isize;
                        let nlen = rd_u32(buf, p + 4) as usize;
                        let s = (p as isize + off) as usize;
                        if nlen > 0 && s + nlen <= start + entry_len {
                            name = String::from_utf8_lossy(&buf[s..s + nlen - 1]).into_owned();
                        }
                        p += 8;
                    }
                    let mut objtype = 0;
                    if r_common & ATTR_CMN_OBJTYPE != 0 {
                        objtype = rd_u32(buf, p);
                        p += 4;
                    }
                    let mut flags = 0;
                    if r_common & ATTR_CMN_FLAGS != 0 {
                        flags = rd_u32(buf, p);
                        p += 4;
                    }
                    let mut ino = 0;
                    if r_common & ATTR_CMN_FILEID != 0 {
                        ino = rd_u64(buf, p);
                        p += 8;
                    }
                    let mut nlink = 1;
                    if r_file & ATTR_FILE_LINKCOUNT != 0 {
                        nlink = rd_u32(buf, p);
                        p += 4;
                    }
                    let mut logical = 0;
                    if r_file & ATTR_FILE_TOTALSIZE != 0 {
                        logical = rd_u64(buf, p);
                        p += 8;
                    }
                    let mut alloc = 0;
                    if r_file & ATTR_FILE_ALLOCSIZE != 0 {
                        alloc = rd_u64(buf, p);
                        p += 8;
                    }
                    let mut private = None;
                    if r_fork & ATTR_CMNEXT_PRIVATESIZE != 0 {
                        private = Some(rd_u64(buf, p));
                        p += 8;
                    }
                    let mut clone_id = None;
                    if r_fork & ATTR_CMNEXT_CLONEID != 0 {
                        clone_id = Some(rd_u64(buf, p));
                        p += 8;
                    }
                    let mut clone_refcnt = None;
                    if r_fork & ATTR_CMNEXT_CLONE_REFCNT != 0 {
                        clone_refcnt = Some(rd_u32(buf, p));
                    }
                    p = start + entry_len;

                    if name.is_empty() || name == "." || name == ".." {
                        continue;
                    }
                    let kind = match objtype {
                        VREG => EntryKind::File,
                        VDIR => EntryKind::Dir,
                        VLNK => EntryKind::Symlink,
                        _ => EntryKind::Other,
                    };
                    out.push(Entry {
                        name,
                        kind,
                        ino,
                        nlink,
                        logical,
                        alloc,
                        private,
                        clone_id,
                        clone_refcnt,
                        bsd_flags: flags,
                    });
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn std_reader_lists_kinds_and_sizes() {
        let dir = std::env::temp_dir().join(format!("diskette-entries-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("f.txt"), vec![7u8; 10_000]).unwrap();
        std::os::unix::fs::symlink("/etc", dir.join("link")).unwrap();
        let mut out = Vec::new();
        read_dir(&dir, &mut out, true).unwrap();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<_> = out.iter().map(|e| (e.name.as_str(), e.kind)).collect();
        assert_eq!(
            names,
            vec![
                ("f.txt", EntryKind::File),
                ("link", EntryKind::Symlink),
                ("sub", EntryKind::Dir)
            ]
        );
        let f = &out[0];
        assert_eq!(f.logical, 10_000);
        assert!(f.alloc >= 10_000);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// One line per entry of `path` with the raw attributes, for debugging.
pub fn debug_entries(path: &Path) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    read_dir(path, &mut out, true)?;
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out
        .iter()
        .map(|e| {
            format!(
                "{:<24} {:?} ino={} nlink={} logical={} alloc={} private={:?} clone_id={:?} refcnt={:?} flags={:#x}",
                e.name, e.kind, e.ino, e.nlink, e.logical, e.alloc, e.private, e.clone_id, e.clone_refcnt, e.bsd_flags
            )
        })
        .collect())
}
