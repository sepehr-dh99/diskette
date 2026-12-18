//! Scan and cleanup jobs that run off the UI thread.

use diskette_actions::DeleteService;
use diskette_core::format::bytes;
use diskette_core::volume::{Reconciliation, volume_info};
use diskette_core::{
    Progress, ScanOptions, ScanResult, ScanStats, Tree, default_disk_root, display_path, start_scan,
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

/// Runs cleanup steps one after another on a background thread.
pub struct ActionJob {
    pub current: Arc<Mutex<String>>,
    pub done: Arc<Mutex<Option<Vec<String>>>>,
}

impl ActionJob {
    pub fn start(
        steps: Vec<(String, ActionSpec)>,
        service: Arc<DeleteService>,
        home: PathBuf,
    ) -> ActionJob {
        let current = Arc::new(Mutex::new(String::new()));
        let done = Arc::new(Mutex::new(None));
        let (cur, out) = (current.clone(), done.clone());
        std::thread::Builder::new()
            .name("diskette-cleanup".into())
            .spawn(move || {
                let volume_root = default_disk_root();
                let before = volume_info(&volume_root).map(|v| v.available);
                let mut lines = Vec::new();
                for (title, spec) in steps {
                    *cur.lock().unwrap() = title.clone();
                    match spec {
                        ActionSpec::Trash(paths) => {
                            let outcomes = service.trash_all(&paths);
                            let freed: u64 = outcomes.iter().filter_map(|o| o.result.as_ref().ok()).sum();
                            let failed: Vec<String> =
                                outcomes.into_iter().filter_map(|o| o.result.err()).collect();
                            if failed.is_empty() {
                                lines.push(format!("OK    {title}: {} moved to Trash", bytes(freed)));
                            } else {
                                lines.push(format!("PART  {title}: {} moved, {} refused", bytes(freed), failed.len()));
                                for f in failed.iter().take(5) {
                                    lines.push(format!("        {f}"));
                                }
                            }
                        }
                        ActionSpec::Command { program, args } => {
                            let o = service.run_command(&program, &args, Duration::from_secs(20 * 60));
                            let status = if o.ok { "OK  " } else if o.timed_out { "TIME" } else { "FAIL" };
                            lines.push(format!("{status}  {title}"));
                            if !o.ok {
                                for l in o.output_tail.lines().rev().take(3).collect::<Vec<_>>().into_iter().rev() {
                                    lines.push(format!("        {l}"));
                                }
                            }
                        }
                        ActionSpec::Reveal(_) => {}
                    }
                }
                if let (Some(b), Some(a)) = (before, volume_info(&volume_root).map(|v| v.available)) {
                    lines.push(String::new());
                    lines.push(format!(
                        "Free space: {} -> {} ({} freed). Items in the Trash still use space until you empty it.",
                        bytes(b),
                        bytes(a),
                        bytes(a.saturating_sub(b))
                    ));
                }
                let _ = home;
                *out.lock().unwrap() = Some(lines);
            })
            .expect("spawn cleanup thread");
        ActionJob { current, done }
    }
}
