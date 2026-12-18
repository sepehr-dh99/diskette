//! `diskette` command-line tool.
//!
//! ```text
//! diskette scan [PATH] [--top N] [--threads N] [--no-bulk] [--owners] [--probes]
//! diskette total PATH        # allocated bytes, for comparing with `du -sk`
//! ```

use diskette_core::format::{bytes, count, duration, signed_bytes};
use diskette_core::volume::{Reconciliation, volume_info};
use diskette_core::{ROOT, ScanOptions, default_disk_root, scan_blocking};
use diskette_owners::{
    SuggestInput, attribute, owner_def, probe_docker, probe_simulators, probe_snapshots,
    suggestions,
};
use std::path::PathBuf;
use std::process::ExitCode;

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  diskette scan [PATH] [--top N] [--threads N] [--no-bulk] [--owners] [--probes]\n  diskette total PATH"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("scan") => scan(&args[1..]),
        Some("attrs") => match args.get(1) {
            Some(p) => match diskette_core::debug_entries(std::path::Path::new(p)) {
                Ok(lines) => {
                    lines.iter().for_each(|l| println!("{l}"));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{p}: {e}");
                    ExitCode::FAILURE
                }
            },
            None => usage(),
        },
        Some("total") => match args.get(1) {
            Some(p) => {
                // Prints: allocated-bytes shared-clone-bytes logical-bytes locked-folders
                let res = scan_blocking(ScanOptions::new(p));
                let s = &res.stats;
                println!(
                    "{} {} {} {}",
                    s.alloc, s.clone_shared, s.logical, s.locked_count
                );
                ExitCode::SUCCESS
            }
            None => usage(),
        },
        _ => usage(),
    }
}

fn scan(args: &[String]) -> ExitCode {
    let mut root: Option<PathBuf> = None;
    let mut top = 20usize;
    let mut opts_threads = 0usize;
    let mut bulk = true;
    let mut owners = false;
    let mut probes = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--top" => top = it.next().and_then(|v| v.parse().ok()).unwrap_or(top),
            "--threads" => opts_threads = it.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            "--no-bulk" => bulk = false,
            "--owners" => owners = true,
            "--probes" => {
                probes = true;
                owners = true;
            }
            s if s.starts_with('-') => return usage(),
            s => root = Some(PathBuf::from(s)),
        }
    }
    let root = root.unwrap_or_else(default_disk_root);
    let mut opts = ScanOptions::new(&root);
    opts.threads = opts_threads;
    opts.use_bulk = bulk;

    eprintln!("scanning {} ...", root.display());
    let mut res = scan_blocking(opts);
    let s = &res.stats;
    println!("root        {}", diskette_core::display_path(&root));
    println!("allocated   {} ({})", bytes(s.alloc), s.alloc);
    println!("logical     {}", bytes(s.logical));
    println!("files       {}   folders {}", count(s.files), count(s.dirs));
    println!(
        "time        {}   threads {}",
        duration(s.elapsed),
        s.threads
    );
    println!(
        "hard links  {} duplicates skipped ({})",
        count(s.hardlink_dups),
        bytes(s.hardlink_bytes_skipped)
    );
    println!(
        "clones      {} files, {} shared",
        count(s.cloned_files),
        bytes(s.clone_shared)
    );
    println!("sparse      {} files", count(s.sparse_files));
    println!(
        "in iCloud   {} files, {} not downloaded",
        count(s.dataless_files),
        bytes(s.dataless_logical)
    );
    println!(
        "locked      {} folders   other filesystems skipped {}",
        count(s.locked_count),
        s.skipped_mounts
    );
    for p in s.locked_paths.iter().take(5) {
        println!("              {}", diskette_core::display_path(p));
    }

    if let Some(vol) = volume_info(&root) {
        let r = Reconciliation::new(&vol, s.alloc, s.clone_shared);
        println!();
        println!(
            "volume      capacity {}   free {}   used (container) {}",
            bytes(r.capacity),
            bytes(r.available),
            bytes(r.container_used)
        );
        println!(
            "reconcile   scanned {} + shared clones {} + other volumes {} + residual {} = {}  [{}]",
            bytes(r.scanned),
            bytes(r.clone_shared),
            bytes(r.other_volumes),
            signed_bytes(r.residual),
            bytes(r.container_used),
            if r.adds_up() { "adds up" } else { "MISMATCH" }
        );
    }

    println!();
    println!("largest folders in {}", diskette_core::display_path(&root));
    let tree = &res.tree;
    for &c in tree.node(ROOT).children.iter().take(top) {
        let n = tree.node(c);
        println!(
            "  {:>10}  {}{}",
            bytes(n.alloc),
            n.name,
            if n.is_dir() { "/" } else { "" }
        );
    }

    if owners {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let home_shown = diskette_core::display_path(&home);
        let a = attribute(&mut res.tree, &home_shown);
        println!();
        println!("owners");
        for id in a.ranked().into_iter().take(top) {
            let d = owner_def(id);
            println!(
                "  {:>10}  {:<34} {:<10} {}",
                bytes(a.total(id)),
                d.name,
                d.category.label(),
                d.risk.label()
            );
        }
        if probes {
            let docker = probe_docker(&home);
            let sims = probe_simulators(&home);
            let snaps = probe_snapshots();
            println!();
            match &docker.vm_disk {
                Some(d) => println!(
                    "docker      VM disk {} allocated, {} logical  ({})",
                    bytes(d.alloc),
                    bytes(d.logical),
                    diskette_core::display_path(&d.path)
                ),
                None => println!("docker      no VM disk found"),
            }
            if docker.running {
                for r in &docker.rows {
                    println!(
                        "              {:<14} {:>10}   reclaimable {:>10}",
                        r.kind,
                        bytes(r.size),
                        bytes(r.reclaimable)
                    );
                }
                println!(
                    "              freed inside VM, not yet returned to macOS: {}",
                    bytes(docker.vm_slack())
                );
            } else if let Some(e) = &docker.error {
                println!("              {e}");
            }
            println!(
                "simulators  {} devices, {} unavailable",
                sims.len(),
                sims.iter().filter(|d| !d.available).count()
            );
            println!("snapshots   {} local", snaps.len());
            let sugg = suggestions(&SuggestInput {
                tree: &res.tree,
                attribution: &a,
                docker: &docker,
                sims: &sims,
                home: &home,
            });
            println!();
            println!("suggestions");
            for s in sugg.iter().take(top) {
                println!(
                    "  {:>10}  {:<12} {}",
                    bytes(s.bytes),
                    s.risk.label(),
                    s.title
                );
            }
        }
    }
    ExitCode::SUCCESS
}
