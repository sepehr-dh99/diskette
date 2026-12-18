//! The parallel scanner.
//!
//! Workers pull directories off a shared stack, read each one in a single
//! batch, fold small files into their parent's totals, and push subdirectories
//! back. Only directories and large files become tree nodes, which keeps memory
//! small on disks with millions of files.

use crate::entries::{self, Entry, EntryKind, SF_DATALESS, UF_COMPRESSED};
use crate::tree::{Node, NodeId, NodeKind, ROOT, Tree, flags};
use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const SHARDS: usize = 32;
const MAX_LOCKED_PATHS: usize = 2000;
/// Files whose logical size is at least this much bigger than their allocation
/// are flagged sparse.
const SPARSE_MIN_LOGICAL: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct ScanOptions {
    pub root: PathBuf,
    /// Worker threads; 0 picks one per core.
    pub threads: usize,
    /// Files at or above this many allocated bytes get their own node.
    pub keep_file_threshold: u64,
    /// Never descend into another mounted filesystem.
    pub one_filesystem: bool,
    /// Use `getattrlistbulk` on macOS.
    pub use_bulk: bool,
    /// Folders not to read, as display paths (`/Users/me/Desktop`). Used
    /// without Full Disk Access so macOS does not prompt for each one.
    pub skip: Vec<String>,
}

impl ScanOptions {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        ScanOptions {
            root: root.into(),
            threads: 0,
            keep_file_threshold: 1024 * 1024,
            one_filesystem: true,
            use_bulk: true,
            skip: Vec::new(),
        }
    }

    fn thread_count(&self) -> usize {
        if self.threads > 0 {
            return self.threads;
        }
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 16)
    }
}

/// Live counters a UI can read while a scan runs.
#[derive(Default, Debug)]
pub struct Progress {
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    pub alloc: AtomicU64,
    pub locked: AtomicU64,
    pub done: AtomicBool,
    cancel: AtomicBool,
    tops: Mutex<Vec<(String, u64)>>,
}

impl Progress {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Running totals of the root's direct subfolders, largest first.
    pub fn top_folders(&self, limit: usize) -> Vec<(String, u64)> {
        let mut v = self.tops.lock().unwrap().clone();
        v.sort_by_key(|t| std::cmp::Reverse(t.1));
        v.truncate(limit);
        v
    }
}

#[derive(Clone, Debug, Default)]
pub struct ScanStats {
    pub files: u64,
    pub dirs: u64,
    pub alloc: u64,
    pub logical: u64,
    pub locked_count: u64,
    pub locked_paths: Vec<PathBuf>,
    pub hardlink_dups: u64,
    pub hardlink_bytes_skipped: u64,
    /// Bytes shared between APFS clones, counted once.
    pub clone_shared: u64,
    pub cloned_files: u64,
    pub dataless_files: u64,
    pub dataless_logical: u64,
    pub sparse_files: u64,
    pub skipped_mounts: u64,
    pub read_errors: u64,
    pub elapsed: Duration,
    pub threads: usize,
}

pub struct ScanResult {
    pub tree: Tree,
    pub stats: ScanStats,
    pub cancelled: bool,
}

pub struct ScanHandle {
    pub progress: Arc<Progress>,
    join: Option<JoinHandle<ScanResult>>,
}

impl ScanHandle {
    pub fn is_finished(&self) -> bool {
        self.join.as_ref().is_none_or(|j| j.is_finished())
    }

    pub fn cancel(&self) {
        self.progress.cancel();
    }

    /// Blocks until the scan ends.
    pub fn join(mut self) -> ScanResult {
        self.join
            .take()
            .expect("scan already joined")
            .join()
            .expect("scan thread panicked")
    }
}

struct Job {
    path: PathBuf,
    node: NodeId,
    /// Index into `Progress::tops`, or `usize::MAX` for the root itself.
    top: usize,
}

struct Shared {
    opts: ScanOptions,
    skip: HashSet<String>,
    root_dev: u64,
    queue: Mutex<Vec<Job>>,
    cv: Condvar,
    pending: AtomicUsize,
    arena: Mutex<Vec<Node>>,
    links: Vec<Mutex<HashSet<u64>>>,
    /// clone id -> (largest shared bytes, logical size, files seen)
    clones: Mutex<HashMap<u64, (u64, u64, u32)>>,
    locked_paths: Mutex<Vec<PathBuf>>,
    progress: Arc<Progress>,
    hardlink_dups: AtomicU64,
    hardlink_bytes: AtomicU64,
    cloned_files: AtomicU64,
    dataless_files: AtomicU64,
    dataless_logical: AtomicU64,
    sparse_files: AtomicU64,
    skipped_mounts: AtomicU64,
    read_errors: AtomicU64,
    logical: AtomicU64,
}

/// Starts a scan on background threads and returns at once.
pub fn start_scan(opts: ScanOptions) -> ScanHandle {
    let progress = Arc::new(Progress::default());
    let p = progress.clone();
    let join = std::thread::Builder::new()
        .name("diskette-scan".into())
        .spawn(move || run(opts, p))
        .expect("spawn scan thread");
    ScanHandle {
        progress,
        join: Some(join),
    }
}

/// Runs a scan on the calling thread (using worker threads) and returns the result.
pub fn scan_blocking(opts: ScanOptions) -> ScanResult {
    run(opts, Arc::new(Progress::default()))
}

fn run(opts: ScanOptions, progress: Arc<Progress>) -> ScanResult {
    let started = Instant::now();
    let threads = opts.thread_count();
    let root_dev = std::fs::symlink_metadata(&opts.root)
        .map(|m| m.dev())
        .unwrap_or(0);
    let tree = Tree::new(opts.root.clone());
    let shared = Arc::new(Shared {
        root_dev,
        queue: Mutex::new(vec![Job {
            path: opts.root.clone(),
            node: ROOT,
            top: usize::MAX,
        }]),
        cv: Condvar::new(),
        pending: AtomicUsize::new(1),
        arena: Mutex::new(tree.nodes),
        links: (0..SHARDS).map(|_| Mutex::new(HashSet::new())).collect(),
        clones: Mutex::new(HashMap::new()),
        locked_paths: Mutex::new(Vec::new()),
        progress: progress.clone(),
        hardlink_dups: AtomicU64::new(0),
        hardlink_bytes: AtomicU64::new(0),
        cloned_files: AtomicU64::new(0),
        dataless_files: AtomicU64::new(0),
        dataless_logical: AtomicU64::new(0),
        sparse_files: AtomicU64::new(0),
        skipped_mounts: AtomicU64::new(0),
        read_errors: AtomicU64::new(0),
        logical: AtomicU64::new(0),
        skip: opts.skip.iter().map(|p| p.trim_end_matches('/').to_string()).collect(),
        opts,
    });

    let workers: Vec<_> = (0..threads)
        .map(|i| {
            let sh = shared.clone();
            std::thread::Builder::new()
                .name(format!("diskette-walk-{i}"))
                .spawn(move || worker(&sh))
                .expect("spawn worker")
        })
        .collect();
    for w in workers {
        let _ = w.join();
    }

    let cancelled = progress.is_cancelled();
    let nodes = std::mem::take(&mut *shared.arena.lock().unwrap());
    let mut tree = Tree {
        nodes,
        root: shared.opts.root.clone(),
    };
    tree.finalize();

    let root = tree.node(ROOT);
    let stats = ScanStats {
        files: root.files,
        dirs: tree.nodes.iter().filter(|n| n.is_dir()).count() as u64,
        alloc: root.alloc,
        logical: shared.logical.load(Ordering::Relaxed),
        locked_count: progress.locked.load(Ordering::Relaxed),
        locked_paths: std::mem::take(&mut *shared.locked_paths.lock().unwrap()),
        hardlink_dups: shared.hardlink_dups.load(Ordering::Relaxed),
        hardlink_bytes_skipped: shared.hardlink_bytes.load(Ordering::Relaxed),
        clone_shared: clone_shared_total(&shared.clones.lock().unwrap()),
        cloned_files: shared.cloned_files.load(Ordering::Relaxed),
        dataless_files: shared.dataless_files.load(Ordering::Relaxed),
        dataless_logical: shared.dataless_logical.load(Ordering::Relaxed),
        sparse_files: shared.sparse_files.load(Ordering::Relaxed),
        skipped_mounts: shared.skipped_mounts.load(Ordering::Relaxed),
        read_errors: shared.read_errors.load(Ordering::Relaxed),
        elapsed: started.elapsed(),
        threads,
    };
    progress.done.store(true, Ordering::SeqCst);
    ScanResult {
        tree,
        stats,
        cancelled,
    }
}

fn worker(sh: &Shared) {
    let mut entries = Vec::with_capacity(256);
    loop {
        let job = {
            let mut q = sh.queue.lock().unwrap();
            loop {
                if sh.progress.is_cancelled() {
                    break None;
                }
                if let Some(j) = q.pop() {
                    break Some(j);
                }
                if sh.pending.load(Ordering::SeqCst) == 0 {
                    break None;
                }
                q = sh.cv.wait_timeout(q, Duration::from_millis(50)).unwrap().0;
            }
        };
        let Some(job) = job else {
            sh.cv.notify_all();
            return;
        };
        process(sh, job, &mut entries);
        if sh.pending.fetch_sub(1, Ordering::SeqCst) == 1 {
            sh.cv.notify_all();
        }
    }
}

struct NewNode {
    name: String,
    kind: NodeKind,
    flags: u16,
    alloc: u64,
    logical: u64,
    descend: bool,
}

fn process(sh: &Shared, job: Job, entries: &mut Vec<Entry>) {
    if sh.opts.one_filesystem
        && job.node != ROOT
        && let Ok(md) = std::fs::symlink_metadata(&job.path)
        && md.dev() != sh.root_dev
    {
        sh.skipped_mounts.fetch_add(1, Ordering::Relaxed);
        sh.arena.lock().unwrap()[job.node as usize].flags |= flags::OTHER_DEVICE;
        return;
    }

    if !sh.skip.is_empty() && sh.skip.contains(&crate::display_path(&job.path)) {
        sh.progress.locked.fetch_add(1, Ordering::Relaxed);
        sh.locked_paths.lock().unwrap().push(job.path.clone());
        sh.arena.lock().unwrap()[job.node as usize].flags |= flags::LOCKED | flags::SKIPPED;
        return;
    }

    if let Err(e) = entries::read_dir(&job.path, entries, sh.opts.use_bulk) {
        if entries::is_permission(&e) {
            sh.progress.locked.fetch_add(1, Ordering::Relaxed);
            let mut lp = sh.locked_paths.lock().unwrap();
            if lp.len() < MAX_LOCKED_PATHS {
                lp.push(job.path.clone());
            }
            sh.arena.lock().unwrap()[job.node as usize].flags |= flags::LOCKED;
        } else {
            sh.read_errors.fetch_add(1, Ordering::Relaxed);
        }
        return;
    }

    let threshold = sh.opts.keep_file_threshold;
    let (mut own_alloc, mut own_logical, mut own_files) = (0u64, 0u64, 0u64);
    let mut new_nodes: Vec<NewNode> = Vec::new();
    let mut files_seen = 0u64;

    for e in entries.drain(..) {
        match e.kind {
            EntryKind::Dir => {
                let dataless = e.bsd_flags & SF_DATALESS != 0;
                new_nodes.push(NewNode {
                    name: e.name,
                    kind: NodeKind::Dir,
                    flags: if dataless { flags::DATALESS } else { 0 },
                    alloc: 0,
                    logical: 0,
                    // Reading a dataless folder would make iCloud download it.
                    descend: !dataless,
                });
            }
            _ => {
                files_seen += 1;
                let (alloc, fl) = account(sh, &e);
                sh.logical.fetch_add(e.logical, Ordering::Relaxed);
                let keep = e.kind == EntryKind::File
                    && (alloc >= threshold
                        || fl & flags::SPARSE != 0
                        || e.logical >= threshold * 64);
                if keep {
                    new_nodes.push(NewNode {
                        name: e.name,
                        kind: NodeKind::File,
                        flags: fl,
                        alloc,
                        logical: e.logical,
                        descend: false,
                    });
                } else {
                    own_alloc += alloc;
                    own_logical += e.logical;
                    own_files += 1;
                }
            }
        }
    }

    let batch_alloc: u64 = own_alloc + new_nodes.iter().map(|n| n.alloc).sum::<u64>();
    let mut jobs = Vec::new();
    {
        let mut arena = sh.arena.lock().unwrap();
        let me = &mut arena[job.node as usize];
        me.own_alloc += own_alloc;
        me.own_logical += own_logical;
        me.own_files += own_files;
        let mut tops = if job.node == ROOT {
            Some(sh.progress.tops.lock().unwrap())
        } else {
            None
        };
        for nn in new_nodes {
            let id = arena.len() as NodeId;
            let mut node = Node::new(nn.name.as_str(), job.node, nn.kind);
            node.flags = nn.flags;
            if nn.kind == NodeKind::File {
                node.own_alloc = nn.alloc;
                node.own_logical = nn.logical;
                node.own_files = 1;
            }
            arena.push(node);
            if nn.descend {
                let top = match tops.as_mut() {
                    Some(t) => {
                        t.push((nn.name.clone(), 0));
                        t.len() - 1
                    }
                    None => job.top,
                };
                jobs.push(Job {
                    path: job.path.join(&nn.name),
                    node: id,
                    top,
                });
            }
        }
    }

    if job.top != usize::MAX
        && batch_alloc > 0
        && let Some(t) = sh.progress.tops.lock().unwrap().get_mut(job.top)
    {
        t.1 += batch_alloc;
    }
    sh.progress.files.fetch_add(files_seen, Ordering::Relaxed);
    sh.progress.dirs.fetch_add(1, Ordering::Relaxed);
    sh.progress.alloc.fetch_add(batch_alloc, Ordering::Relaxed);

    if !jobs.is_empty() {
        let n = jobs.len();
        sh.pending.fetch_add(n, Ordering::SeqCst);
        sh.queue.lock().unwrap().extend(jobs);
        if n == 1 {
            sh.cv.notify_one();
        } else {
            sh.cv.notify_all();
        }
    }
}

/// Applies the accounting rules to one file and returns the bytes to charge it.
fn account(sh: &Shared, e: &Entry) -> (u64, u16) {
    let mut fl = 0u16;
    if e.bsd_flags & SF_DATALESS != 0 {
        sh.dataless_files.fetch_add(1, Ordering::Relaxed);
        sh.dataless_logical.fetch_add(e.logical, Ordering::Relaxed);
        return (0, flags::DATALESS);
    }
    if e.bsd_flags & UF_COMPRESSED != 0 {
        fl |= flags::COMPRESSED;
    }
    let mut alloc = e.alloc;
    if e.kind == EntryKind::File && e.nlink > 1 {
        let shard = &sh.links[(e.ino as usize) % SHARDS];
        if !shard.lock().unwrap().insert(e.ino) {
            sh.hardlink_dups.fetch_add(1, Ordering::Relaxed);
            sh.hardlink_bytes.fetch_add(alloc, Ordering::Relaxed);
            return (0, fl);
        }
    }
    if let (Some(private), Some(clone_id)) = (e.private, e.clone_id)
        && private < alloc
    {
        let shared = alloc - private;
        let mut c = sh.clones.lock().unwrap();
        let slot = c.entry(clone_id).or_insert((0, e.logical, 0));
        slot.0 = slot.0.max(shared);
        slot.1 = slot.1.max(e.logical);
        slot.2 += 1;
        alloc = private;
        fl |= flags::CLONED;
        sh.cloned_files.fetch_add(1, Ordering::Relaxed);
    }
    if e.logical >= SPARSE_MIN_LOGICAL && e.logical > e.alloc.saturating_mul(2) {
        fl |= flags::SPARSE;
        sh.sparse_files.fetch_add(1, Ordering::Relaxed);
    }
    (alloc, fl)
}

/// Bytes shared between clones, each block counted once.
///
/// APFS gives pure clones the same clone id, but a clone that has been partly
/// rewritten gets an id of its own. Such a lone clone is folded into a family
/// of files with the same logical size, which is almost always the family it
/// was cloned from; if there is none, its shared bytes count on their own
/// (the other copy lies outside the scanned folder).
fn clone_shared_total(groups: &HashMap<u64, (u64, u64, u32)>) -> u64 {
    let mut by_size: HashMap<u64, u64> = HashMap::new();
    let mut lone: Vec<(u64, u64)> = Vec::new();
    for &(shared, logical, count) in groups.values() {
        if count > 1 {
            let slot = by_size.entry(logical).or_insert(0);
            *slot = (*slot).max(shared);
        } else {
            lone.push((shared, logical));
        }
    }
    // Lone clones of the same size may also be each other's partners.
    lone.sort_unstable();
    for (shared, logical) in lone {
        let slot = by_size.entry(logical).or_insert(0);
        *slot = (*slot).max(shared);
    }
    by_size.values().sum()
}

/// Total allocated bytes of a path computed the slow, simple way. Used by tests
/// and the CLI's self-check.
pub fn naive_total(path: &Path) -> u64 {
    let mut seen = HashSet::new();
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    let dev = std::fs::symlink_metadata(path)
        .map(|m| m.dev())
        .unwrap_or(0);
    while let Some(p) = stack.pop() {
        let Ok(md) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if md.dev() != dev {
            continue;
        }
        if md.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
            continue;
        }
        if md.nlink() > 1 && !seen.insert(md.ino()) {
            continue;
        }
        total += md.blocks() * 512;
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "diskette-scan-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::process::Command::new("chmod")
                .args(["-R", "u+rwx"])
                .arg(&self.0)
                .status();
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_basic(root: &Path) {
        for i in 0..20 {
            let d = root.join(format!("d{i}")).join("inner");
            fs::create_dir_all(&d).unwrap();
            for j in 0..15 {
                fs::write(
                    d.join(format!("f{j}")),
                    vec![1u8; (i * 997 + j * 131) % 50_000],
                )
                .unwrap();
            }
        }
        fs::write(root.join("big.bin"), vec![3u8; 3 * 1024 * 1024]).unwrap();
    }

    #[test]
    fn matches_naive_total() {
        let t = TempDir::new("basic");
        make_basic(&t.0);
        let res = scan_blocking(ScanOptions::new(&t.0));
        assert_eq!(res.stats.alloc, naive_total(&t.0));
        assert_eq!(res.stats.files, 20 * 15 + 1);
        // big file gets a node, small ones are folded
        let big = res.tree.find(&t.0.join("big.bin")).expect("big file node");
        assert_eq!(res.tree.node(big).kind, NodeKind::File);
        assert!(res.tree.find(&t.0.join("d0/inner/f1")).is_none());
        // invariant: each node equals own bytes plus children
        for n in &res.tree.nodes {
            let sum: u64 = n.children.iter().map(|c| res.tree.node(*c).alloc).sum();
            assert_eq!(n.alloc, n.own_alloc + sum);
        }
    }

    #[test]
    fn same_totals_with_one_or_many_threads() {
        let t = TempDir::new("threads");
        make_basic(&t.0);
        let mut one = ScanOptions::new(&t.0);
        one.threads = 1;
        let mut many = ScanOptions::new(&t.0);
        many.threads = 8;
        let a = scan_blocking(one);
        let b = scan_blocking(many);
        assert_eq!(a.stats.alloc, b.stats.alloc);
        assert_eq!(a.stats.files, b.stats.files);
        assert_eq!(a.tree.len(), b.tree.len());
    }

    #[test]
    fn hard_links_count_once() {
        let t = TempDir::new("links");
        let data = vec![5u8; 2 * 1024 * 1024];
        fs::create_dir_all(t.0.join("a")).unwrap();
        fs::create_dir_all(t.0.join("b")).unwrap();
        fs::write(t.0.join("a/orig"), &data).unwrap();
        for i in 0..4 {
            fs::hard_link(t.0.join("a/orig"), t.0.join(format!("b/link{i}"))).unwrap();
        }
        let res = scan_blocking(ScanOptions::new(&t.0));
        let one = fs::metadata(t.0.join("a/orig")).unwrap().blocks() * 512;
        assert_eq!(res.stats.alloc, one);
        assert_eq!(res.stats.hardlink_dups, 4);
    }

    #[test]
    fn sparse_files_use_allocated_size() {
        let t = TempDir::new("sparse");
        let f = fs::File::create(t.0.join("vm.raw")).unwrap();
        f.set_len(8 * 1024 * 1024 * 1024).unwrap(); // 8 GB logical, nothing written
        drop(f);
        let res = scan_blocking(ScanOptions::new(&t.0));
        assert!(
            res.stats.alloc < 1024 * 1024,
            "alloc was {}",
            res.stats.alloc
        );
        let id = res
            .tree
            .find(&t.0.join("vm.raw"))
            .expect("sparse file gets a node");
        let n = res.tree.node(id);
        assert!(n.has(flags::SPARSE));
        assert_eq!(n.logical, 8 * 1024 * 1024 * 1024);
    }

    #[test]
    fn symlinks_are_not_followed() {
        let t = TempDir::new("symlink");
        fs::create_dir_all(t.0.join("real")).unwrap();
        fs::write(t.0.join("real/x"), vec![1u8; 100_000]).unwrap();
        std::os::unix::fs::symlink("/usr", t.0.join("to-usr")).unwrap();
        std::os::unix::fs::symlink(t.0.join("loop"), t.0.join("loop")).ok();
        let res = scan_blocking(ScanOptions::new(&t.0));
        assert!(res.stats.alloc < 1024 * 1024);
        assert!(res.tree.find(&t.0.join("to-usr")).is_none());
    }

    #[test]
    fn locked_folders_are_reported() {
        if unsafe_is_root() {
            return; // root can read anything; nothing to test
        }
        let t = TempDir::new("locked");
        for i in 0..3 {
            let d = t.0.join(format!("locked{i}"));
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("secret"), b"x").unwrap();
            fs::set_permissions(&d, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
        }
        let res = scan_blocking(ScanOptions::new(&t.0));
        assert_eq!(res.stats.locked_count, 3);
        assert_eq!(res.stats.locked_paths.len(), 3);
    }

    fn unsafe_is_root() -> bool {
        std::process::Command::new("id")
            .arg("-u")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
            .unwrap_or(false)
    }

    #[test]
    fn modified_clones_join_their_family() {
        let mut g = HashMap::new();
        // orig + 2 pure clones of a 200 MB file
        g.insert(1, (200, 200, 3));
        // a clone of it with 20 MB rewritten gets its own id
        g.insert(9, (180, 200, 1));
        // an unrelated clone pair of a 50 MB file
        g.insert(5, (50, 50, 2));
        assert_eq!(clone_shared_total(&g), 250);
    }

    #[test]
    fn skip_list_is_not_read() {
        let t = TempDir::new("skip");
        make_basic(&t.0);
        let mut opts = ScanOptions::new(&t.0);
        opts.skip = vec![crate::display_path(&t.0.join("d3")), crate::display_path(&t.0.join("d7/inner"))];
        let res = scan_blocking(opts);
        assert_eq!(res.stats.locked_count, 2);
        let d3 = res.tree.find(&t.0.join("d3")).unwrap();
        assert!(res.tree.node(d3).has(flags::SKIPPED));
        assert_eq!(res.tree.node(d3).alloc, 0);
        assert!(res.stats.alloc < naive_total(&t.0));
    }

    #[test]
    fn cancel_stops_quickly() {
        let t = TempDir::new("cancel");
        make_basic(&t.0);
        let h = start_scan(ScanOptions::new(&t.0));
        h.cancel();
        let started = Instant::now();
        let _ = h.join();
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn unicode_names_survive() {
        let t = TempDir::new("unicode");
        for name in [
            "café",
            "cafe\u{301}",
            "emoji 😀",
            "new\nline",
            &"x".repeat(255),
        ] {
            let d = t.0.join(name);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("big"), vec![0u8; 1024 * 1024 + 1]).unwrap();
        }
        let res = scan_blocking(ScanOptions::new(&t.0));
        for name in ["café", "emoji 😀", "new\nline"] {
            assert!(
                res.tree.find(&t.0.join(name).join("big")).is_some(),
                "{name}"
            );
        }
    }
}
