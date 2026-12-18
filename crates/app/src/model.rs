//! Scan and cleanup jobs that run off the UI thread.

use diskette_actions::DeleteService;
use diskette_core::format::bytes;
use diskette_core::volume::{Reconciliation, volume_info};
use diskette_core::{
    Progress, ROOT, ScanOptions, ScanResult, ScanStats, Tree, default_disk_root, display_path,
    scan_blocking, start_scan,
};
use diskette_owners::{
    ActionSpec, Attribution, DockerReport, SimDevice, SuggestInput, Suggestion, attribute,
    probe_docker, probe_simulators, probe_snapshots, suggestions,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Disk,
    Home,
}

impl Scope {
    pub fn root(self, home: &std::path::Path) -> PathBuf {
        match self {
            Scope::Disk => default_disk_root(),
            Scope::Home => home.to_path_buf(),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Scope::Disk => "WHOLE DISK",
            Scope::Home => "HOME FOLDER",
        }
    }
}

#[derive(Clone)]
pub struct Analysis {
    pub scope: Scope,
    pub tree: Tree,
    pub stats: ScanStats,
    pub attribution: Attribution,
    pub recon: Option<Reconciliation>,
    pub docker: DockerReport,
    pub sims: Vec<SimDevice>,
    pub snapshots: Vec<String>,
    pub suggestions: Vec<Suggestion>,
    pub cancelled: bool,
}

pub struct RunningScan {
    pub scope: Scope,
    pub progress: Arc<Progress>,
    pub started: Instant,
    pub stage: Arc<Mutex<String>>,
    pub result: Arc<Mutex<Option<Analysis>>>,
}

impl RunningScan {
    /// `skip`: display paths of folders not to read (see
    /// `diskette_platform::protected_folders`).
    pub fn start(scope: Scope, home: PathBuf, skip: Vec<String>) -> RunningScan {
        let root = scope.root(&home);
        let mut opts = ScanOptions::new(&root);
        opts.skip = skip;
        let handle = start_scan(opts);
        let progress = handle.progress.clone();
        let stage = Arc::new(Mutex::new("Reading folders".to_string()));
        let result = Arc::new(Mutex::new(None));
        let (stage2, result2) = (stage.clone(), result.clone());
        std::thread::Builder::new()
            .name("diskette-analyse".into())
            .spawn(move || {
                let ScanResult {
                    mut tree,
                    stats,
                    cancelled,
                } = handle.join();
                *stage2.lock().unwrap() = "Matching space to apps and tools".into();
                let attribution = attribute(&mut tree, &display_path(&home));
                let recon = (scope == Scope::Disk)
                    .then(|| volume_info(&root))
                    .flatten()
                    .map(|v| Reconciliation::new(&v, stats.alloc, stats.clone_shared));
                *stage2.lock().unwrap() = "Asking Docker, simulators and Time Machine".into();
                let docker = probe_docker(&home);
                let sims = probe_simulators(&home);
                let snapshots = probe_snapshots();
                let suggestions = suggestions(&SuggestInput {
                    tree: &tree,
                    attribution: &attribution,
                    docker: &docker,
                    sims: &sims,
                    home: &home,
                });
                *result2.lock().unwrap() = Some(Analysis {
                    scope,
                    tree,
                    stats,
                    attribution,
                    recon,
                    docker,
                    sims,
                    snapshots,
                    suggestions,
                    cancelled,
                });
            })
            .expect("spawn analysis thread");
        RunningScan {
            scope,
            progress,
            started: Instant::now(),
            stage,
            result,
        }
    }
}

/// What a cleanup did, for the report sheet.
pub struct CleanupReport {
    pub headline: String,
    pub lines: Vec<String>,
    pub had_problems: bool,
    /// Paths now in the Trash: cut out of the tree without a rescan.
    pub moved_paths: Vec<PathBuf>,
    /// Whether a tool command or Empty Trash ran (their folders get re-measured).
    pub ran_commands: bool,
}

/// Runs cleanup steps one after another on a background thread.
pub struct ActionJob {
    pub current: Arc<Mutex<String>>,
    pub done: Arc<Mutex<Option<CleanupReport>>>,
}

impl ActionJob {
    pub fn start(steps: Vec<(String, ActionSpec)>, service: Arc<DeleteService>) -> ActionJob {
        let current = Arc::new(Mutex::new(String::new()));
        let done = Arc::new(Mutex::new(None));
        let (cur, out) = (current.clone(), done.clone());
        std::thread::Builder::new()
            .name("diskette-cleanup".into())
            .spawn(move || {
                let volume_root = default_disk_root();
                let before = volume_info(&volume_root).map(|v| v.available);
                let mut lines = Vec::new();
                let mut moved = 0u64;
                let mut moved_paths = Vec::new();
                let mut gone = 0usize;
                let mut commands_ok = 0usize;
                let mut emptied: Option<u64> = None;
                let mut problems = 0usize;
                let mut ran_commands = false;
                for (title, spec) in steps {
                    *cur.lock().unwrap() = title.clone();
                    match spec {
                        ActionSpec::Trash(paths) => {
                            let mut step_bytes = 0u64;
                            let mut failed = Vec::new();
                            for o in service.trash_all(&paths) {
                                match o.result {
                                    Ok(b) => {
                                        step_bytes += b;
                                        moved_paths.push(o.path);
                                    }
                                    Err(_) if o.already_gone => {
                                        gone += 1;
                                        moved_paths.push(o.path);
                                    }
                                    Err(e) => failed.push(e),
                                }
                            }
                            moved += step_bytes;
                            if failed.is_empty() {
                                if step_bytes > 0 {
                                    lines.push(format!("OK    {title}  ({})", bytes(step_bytes)));
                                }
                            } else {
                                problems += 1;
                                lines.push(format!("FAIL  {title}: {} not moved", failed.len()));
                                for f in failed.iter().take(3) {
                                    lines.push(format!("        {f}"));
                                }
                            }
                        }
                        ActionSpec::Command { program, args } => {
                            ran_commands = true;
                            let o =
                                service.run_command(&program, &args, Duration::from_secs(20 * 60));
                            if o.ok {
                                commands_ok += 1;
                                lines.push(format!("OK    {title}"));
                            } else {
                                problems += 1;
                                let why = if o.timed_out { "timed out" } else { "failed" };
                                lines.push(format!("FAIL  {title}: {why}"));
                                let tail: Vec<&str> = o.output_tail.lines().collect();
                                for l in &tail[tail.len().saturating_sub(3)..] {
                                    lines.push(format!("        {l}"));
                                }
                            }
                        }
                        ActionSpec::EmptyTrash => {
                            ran_commands = true;
                            let (freed, errors) = service.empty_trash();
                            emptied = Some(emptied.unwrap_or(0) + freed);
                            if errors.is_empty() {
                                lines.push(format!("OK    Emptied the Trash  ({})", bytes(freed)));
                            } else {
                                problems += 1;
                                lines.push(format!(
                                    "FAIL  Emptied the Trash ({}), {} items could not be deleted",
                                    bytes(freed),
                                    errors.len()
                                ));
                                for e in errors.iter().take(3) {
                                    lines.push(format!("        {e}"));
                                }
                            }
                        }
                        ActionSpec::Reveal(_) => {}
                    }
                }
                let mut parts = Vec::new();
                if moved > 0 || !moved_paths.is_empty() {
                    parts.push(format!(
                        "moved {} to the Trash ({} items)",
                        bytes(moved),
                        diskette_core::format::count(moved_paths.len().saturating_sub(gone) as u64)
                    ));
                }
                if commands_ok > 0 {
                    parts.push(format!("ran {commands_ok} cleanup command(s)"));
                }
                if let Some(e) = emptied {
                    parts.push(format!("freed {} by emptying the Trash", bytes(e)));
                }
                let mut headline = if parts.is_empty() {
                    "Nothing to do".to_string()
                } else {
                    parts.join(", ")
                };
                headline = format!("{}{}.", headline[..1].to_uppercase(), &headline[1..]);
                if gone > 0 {
                    lines.push(format!(
                        "{gone} items were already gone, so there was nothing to do for them."
                    ));
                }
                if let (Some(b), Some(a)) = (before, volume_info(&volume_root).map(|v| v.available))
                {
                    let mut l = format!("Free space now {} (was {}).", bytes(a), bytes(b));
                    if moved > 0 && emptied.is_none() {
                        l.push_str(&format!(
                            " Empty the Trash to free the {} moved there.",
                            bytes(moved)
                        ));
                    }
                    lines.push(l);
                }
                *out.lock().unwrap() = Some(CleanupReport {
                    headline,
                    lines,
                    had_problems: problems > 0,
                    moved_paths,
                    ran_commands,
                });
            })
            .expect("spawn cleanup thread");
        ActionJob { current, done }
    }
}

/// Brings an analysis up to date after a cleanup without scanning the whole
/// disk: deleted paths are cut out of the tree, and only the folders a
/// command or the Trash touched are measured again.
pub struct RefreshJob {
    pub done: Arc<Mutex<Option<Analysis>>>,
}

impl RefreshJob {
    pub fn start(
        mut a: Analysis,
        removed: Vec<PathBuf>,
        rescan: Vec<PathBuf>,
        reprobe: bool,
        home: PathBuf,
    ) -> RefreshJob {
        let done = Arc::new(Mutex::new(None));
        let out = done.clone();
        std::thread::Builder::new()
            .name("diskette-refresh".into())
            .spawn(move || {
                for p in &removed {
                    if let Some(id) = a.tree.find(p) {
                        a.tree.detach(id);
                    }
                }
                for p in &rescan {
                    remeasure(&mut a.tree, p);
                }
                a.tree.finalize();
                a.attribution = attribute(&mut a.tree, &display_path(&home));
                let root = a.tree.node(ROOT);
                a.stats.alloc = root.alloc;
                a.stats.files = root.files;
                if a.scope == Scope::Disk {
                    a.recon = volume_info(&a.tree.root)
                        .map(|v| Reconciliation::new(&v, a.stats.alloc, a.stats.clone_shared));
                }
                if reprobe {
                    a.docker = probe_docker(&home);
                    a.sims = probe_simulators(&home);
                }
                a.suggestions = suggestions(&SuggestInput {
                    tree: &a.tree,
                    attribution: &a.attribution,
                    docker: &a.docker,
                    sims: &a.sims,
                    home: &home,
                });
                *out.lock().unwrap() = Some(a);
            })
            .expect("spawn refresh thread");
        RefreshJob { done }
    }
}

/// Scans one folder again and swaps it into the tree in place.
fn remeasure(tree: &mut Tree, path: &std::path::Path) {
    let existing = tree.find(path).filter(|id| *id != ROOT);
    let (parent, name) = match existing {
        Some(id) => (tree.parent(id), tree.node(id).name.to_string()),
        None => (
            path.parent().and_then(|p| tree.find(p)),
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
    };
    let Some(parent) = parent else { return };
    let real = tree.path(parent).join(&name);
    if let Some(id) = existing {
        tree.detach(id);
    }
    if std::fs::symlink_metadata(&real).is_ok_and(|m| m.is_dir()) {
        let res = scan_blocking(ScanOptions::new(&real));
        tree.graft(parent, &res.tree, &name);
    }
}
