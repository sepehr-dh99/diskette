//! The delete service. Every removal in Diskette goes through here, and the
//! safety rules live here rather than in the UI (SAFE-03, SAFE-04).

use diskette_core::display_path;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Moves one path to the Trash. The macOS implementation lives in
/// `diskette-platform` and uses NSFileManager so Finder's Put Back works.
pub trait Trasher: Send + Sync {
    fn trash(&self, path: &Path) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    NotAbsolute,
    NotFound,
    /// The path is a symlink; Diskette never removes through links.
    Symlink,
    /// The path no longer resolves to where it was when scanned.
    PathChanged(String),
    /// On the deny list.
    Protected(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::NotAbsolute => write!(f, "not an absolute path"),
            Refusal::NotFound => write!(f, "no longer exists"),
            Refusal::Symlink => write!(f, "is a symbolic link"),
            Refusal::PathChanged(p) => write!(f, "now points somewhere else ({p})"),
            Refusal::Protected(why) => write!(f, "is protected: {why}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Outcome {
    pub path: PathBuf,
    pub result: Result<u64, String>,
    /// The path did not exist any more (e.g. removed by an earlier cleanup).
    pub already_gone: bool,
}

#[derive(Clone, Debug)]
pub struct CommandOutcome {
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub output_tail: String,
    pub timed_out: bool,
}

pub struct DeleteService {
    home: String,
    log_path: PathBuf,
    trasher: Box<dyn Trasher>,
}

const DENY_PREFIXES: &[&str] = &[
    "/System",
    "/bin",
    "/sbin",
    "/usr",
    "/Library/Apple",
    "/private/var/db",
    "/private/var/vm",
    "/private/etc",
    "/dev",
    "/cores",
    "/Volumes",
];
const ALLOW_UNDER_DENIED: &[&str] = &["/usr/local", "/private/tmp", "/private/var/folders"];
const DENY_EXACT: &[&str] = &[
    "/",
    "/Users",
    "/Users/Shared",
    "/Applications",
    "/Library",
    "/private",
    "/private/var",
    "/opt",
    "/tmp",
    "/var",
    "/etc",
    "/usr/local",
    "/opt/homebrew",
];
const DENY_HOME_EXACT: &[&str] = &[
    "",
    "/Library",
    "/Library/Caches",
    "/Library/Application Support",
    "/Library/Containers",
    "/Library/Group Containers",
    "/Library/Preferences",
    "/Library/Keychains",
    "/Library/Mobile Documents",
    "/Library/CloudStorage",
    "/Desktop",
    "/Documents",
    "/Downloads",
    "/Pictures",
    "/Movies",
    "/Music",
    "/Applications",
    "/.Trash",
    "/.ssh",
    "/.config",
    "/.cargo",
    "/.rustup",
];
const DENY_HOME_PREFIXES: &[&str] = &[
    "/Library/Keychains",
    "/.ssh",
    "/.gnupg",
    "/Library/Mobile Documents",
];

fn under(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

impl DeleteService {
    pub fn new(home: &Path, log_path: PathBuf, trasher: Box<dyn Trasher>) -> Self {
        DeleteService {
            home: display_path(home).trim_end_matches('/').to_string(),
            log_path,
            trasher,
        }
    }

    /// The default log location: `~/Library/Logs/Diskette/actions.log`.
    pub fn default_log_path(home: &Path) -> PathBuf {
        home.join("Library/Logs/Diskette/actions.log")
    }

    /// Checks a path against the deny list without touching the filesystem.
    pub fn check_policy(&self, path: &str) -> Result<(), Refusal> {
        let p = path.trim_end_matches('/');
        let p = if p.is_empty() { "/" } else { p };
        if DENY_EXACT.contains(&p) {
            return Err(Refusal::Protected("top-level system folder".into()));
        }
        if DENY_PREFIXES.iter().any(|d| under(p, d))
            && !ALLOW_UNDER_DENIED.iter().any(|a| under(p, a))
        {
            return Err(Refusal::Protected("part of macOS".into()));
        }
        if under(p, "/private") && !ALLOW_UNDER_DENIED.iter().any(|a| under(p, a)) {
            return Err(Refusal::Protected("part of macOS".into()));
        }
        if let Some(rest) = p.strip_prefix(&self.home)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            if DENY_HOME_EXACT.contains(&rest) {
                return Err(Refusal::Protected("a main folder of your account".into()));
            }
            if DENY_HOME_PREFIXES.iter().any(|d| under(rest, d)) {
                return Err(Refusal::Protected("holds keys or synced files".into()));
            }
            return Ok(());
        }
        if let Some(rest) = p.strip_prefix("/Users/") {
            let user = rest.split('/').next().unwrap_or("");
            if user != "Shared" {
                return Err(Refusal::Protected("another user's home folder".into()));
            }
        }
        Ok(())
    }

    /// Full check before a removal: policy, existence, no symlink, and the path
    /// must still resolve to itself (catches a folder swapped for a link).
    pub fn check(&self, path: &Path) -> Result<PathBuf, Refusal> {
        if !path.is_absolute() {
            return Err(Refusal::NotAbsolute);
        }
        let shown = display_path(path);
        self.check_policy(&shown)?;
        let md = std::fs::symlink_metadata(path).map_err(|_| Refusal::NotFound)?;
        if md.file_type().is_symlink() {
            return Err(Refusal::Symlink);
        }
        let real = std::fs::canonicalize(path).map_err(|_| Refusal::NotFound)?;
        let real_shown = display_path(&real);
        if real_shown != shown {
            return Err(Refusal::PathChanged(real_shown));
        }
        // The resolved path must pass the policy too.
        self.check_policy(&real_shown)?;
        Ok(real)
    }

    /// Moves each path to the Trash after checking it. Returns one outcome per path.
    pub fn trash_all(&self, paths: &[PathBuf]) -> Vec<Outcome> {
        paths
            .iter()
            .map(|p| {
                let mut already_gone = false;
                let result = match self.check(p) {
                    Err(Refusal::NotFound) => {
                        already_gone = true;
                        Err(format!("{}: already gone", display_path(p)))
                    }
                    Err(r) => Err(format!("{}: {r}", display_path(p))),
                    Ok(real) => {
                        let bytes = allocated_bytes(&real);
                        match self.trasher.trash(&real) {
                            Ok(()) => {
                                self.log("trash", &display_path(&real), bytes, "ok");
                                Ok(bytes)
                            }
                            Err(e) => {
                                self.log("trash", &display_path(&real), 0, &format!("failed: {e}"));
                                Err(format!("{}: {e}", display_path(p)))
                            }
                        }
                    }
                };
                Outcome {
                    path: p.clone(),
                    result,
                    already_gone,
                }
            })
            .collect()
    }

    /// The user's Trash folder.
    pub fn trash_dir(&self) -> PathBuf {
        PathBuf::from(&self.home).join(".Trash")
    }

    /// Permanently deletes everything in the user's Trash, hidden items
    /// included. Returns the bytes freed and any items that could not go.
    pub fn empty_trash(&self) -> (u64, Vec<String>) {
        let dir = self.trash_dir();
        let mut freed = 0u64;
        let mut errors = Vec::new();
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) => return (0, vec![format!("{}: {e}", display_path(&dir))]),
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let bytes = allocated_bytes(&path);
            match remove_all(&path) {
                Ok(()) => {
                    freed += bytes;
                    self.log("empty-trash", &display_path(&path), bytes, "ok");
                }
                Err(e) => {
                    self.log("empty-trash", &display_path(&path), 0, &format!("failed: {e}"));
                    errors.push(format!("{}: {e}", display_path(&path)));
                }
            }
        }
        (freed, errors)
    }

    /// Runs a tool's own cleanup command with a time limit and logs it.
    pub fn run_command(
        &self,
        program: &Path,
        args: &[String],
        timeout: Duration,
    ) -> CommandOutcome {
        let label = format!("{} {}", program.display(), args.join(" "));
        let outcome = run(program, args, timeout);
        let status = if outcome.timed_out {
            "timed out".to_string()
        } else {
            format!(
                "exit {}",
                outcome.exit_code.map_or("?".into(), |c| c.to_string())
            )
        };
        self.log("command", &label, 0, &status);
        outcome
    }

    fn log(&self, kind: &str, what: &str, bytes: u64, status: &str) {
        if let Some(dir) = self.log_path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
        {
            let _ = writeln!(
                f,
                "{ts}\t{kind}\t{bytes}\t{status}\t{}",
                what.replace(['\n', '\t'], " ")
            );
        }
    }
}

fn run(program: &Path, args: &[String], timeout: Duration) -> CommandOutcome {
    let child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            return CommandOutcome {
                ok: false,
                exit_code: None,
                output_tail: e.to_string(),
                timed_out: false,
            };
        }
    };
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let a = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = so.read_to_string(&mut s);
        s
    });
    let b = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = se.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                timed_out = true;
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    let text = format!(
        "{}{}",
        a.join().unwrap_or_default(),
        b.join().unwrap_or_default()
    );
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(12)..].join("\n");
    CommandOutcome {
        ok: status.is_some_and(|s| s.success()),
        exit_code: status.and_then(|s| s.code()),
        output_tail: tail,
        timed_out,
    }
}

/// Deletes a file or folder for good. Read-only folders (Go's module cache
/// makes them) are made writable first, since their files can't be removed
/// otherwise. Symlinks are removed, never followed.
fn remove_all(path: &Path) -> std::io::Result<()> {
    let md = std::fs::symlink_metadata(path)?;
    if !md.is_dir() {
        return std::fs::remove_file(path);
    }
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            make_writable(path);
            std::fs::remove_dir_all(path)
        }
        Err(e) => Err(e),
    }
}

fn make_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(md) = std::fs::symlink_metadata(&d) else { continue };
        if !md.is_dir() {
            continue;
        }
        let mode = md.permissions().mode();
        let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode | 0o700));
        if let Ok(rd) = std::fs::read_dir(&d) {
            stack.extend(rd.flatten().map(|e| e.path()));
        }
    }
}

/// Allocated bytes under a path, hard links counted once.
pub fn allocated_bytes(path: &Path) -> u64 {
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !md.is_dir() {
        return md.blocks() * 512;
    }
    diskette_core::scan::naive_total(path)
}

/// Moves files into a folder instead of the real Trash. Used by tests and the CLI.
pub struct FolderTrash(pub PathBuf);

impl Trasher for FolderTrash {
    fn trash(&self, path: &Path) -> Result<(), String> {
        std::fs::create_dir_all(&self.0).map_err(|e| e.to_string())?;
        let name = path.file_name().ok_or("no file name")?;
        std::fs::rename(path, self.0.join(name)).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svc(home: &str) -> DeleteService {
        DeleteService::new(
            Path::new(home),
            PathBuf::from("/dev/null"),
            Box::new(FolderTrash("/nonexistent".into())),
        )
    }

    #[test]
    fn deny_list_blocks_system_paths() {
        let s = svc("/Users/sam");
        for p in [
            "/",
            "/System",
            "/System/Library/Kernels",
            "/bin/ls",
            "/usr/lib",
            "/Library",
            "/Library/Apple/x",
            "/private/var/db/x",
            "/private/etc/hosts",
            "/Users",
            "/Users/kim/Documents",
            "/Users/sam",
            "/Users/sam/Library",
            "/Users/sam/Documents",
            "/Users/sam/.ssh/id_rsa",
            "/Users/sam/Library/Keychains/login.keychain-db",
            "/Applications",
            "/opt/homebrew",
            "/System/Volumes/Data/Users/kim",
        ] {
            let shown = display_path(Path::new(p));
            assert!(s.check_policy(&shown).is_err(), "{p} should be refused");
        }
    }

    #[test]
    fn deny_list_allows_user_caches_and_projects() {
        let s = svc("/Users/sam");
        for p in [
            "/Users/sam/Library/Caches/com.google.Chrome",
            "/Users/sam/Library/Developer/Xcode/DerivedData/App-abc",
            "/Users/sam/code/app/node_modules",
            "/System/Volumes/Data/Users/sam/.npm/_cacache",
            "/usr/local/Cellar/old",
            "/Users/Shared/big.dmg",
            "/private/var/folders/xy/tmpfile",
        ] {
            let shown = display_path(Path::new(p));
            assert_eq!(s.check_policy(&shown), Ok(()), "{p} should be allowed");
        }
    }

    #[test]
    fn tricky_paths_are_not_fooled() {
        let s = svc("/Users/sam");
        // same prefix, different user
        assert!(s.check_policy("/Users/samuel/Library/Caches/x").is_err());
        // looks like System but is not under it
        assert_eq!(s.check_policy("/Users/sam/System/x"), Ok(()));
        assert!(s.check_policy("/Systemx").is_ok());
    }

    #[test]
    fn trash_moves_files_and_refuses_symlinks() {
        let base = std::fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("diskette-actions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let cache = home.join("Library/Caches/app");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("blob"), vec![1u8; 50_000]).unwrap();
        std::os::unix::fs::symlink(home.join("Documents"), home.join("Library/Caches/link"))
            .unwrap();
        let bin = base.join("trash");
        let log = base.join("actions.log");
        let s = DeleteService::new(&home, log.clone(), Box::new(FolderTrash(bin.clone())));

        let out = s.trash_all(&[
            cache.clone(),
            home.join("Library/Caches/link"),
            home.join("Library"),
        ]);
        assert!(
            out[0].result.as_ref().is_ok_and(|b| *b >= 50_000),
            "{:?}",
            out[0]
        );
        assert!(bin.join("app/blob").exists());
        assert!(!cache.exists());
        assert!(
            out[1]
                .result
                .as_ref()
                .unwrap_err()
                .contains("symbolic link")
        );
        assert!(out[2].result.as_ref().unwrap_err().contains("protected"));
        // running the same cleanup again finds the folder already gone
        let again = s.trash_all(std::slice::from_ref(&cache));
        assert!(again[0].already_gone && again[0].result.is_err());
        let logged = std::fs::read_to_string(&log).unwrap();
        assert_eq!(logged.lines().count(), 1);
        assert!(logged.contains("\ttrash\t") && logged.contains("Library/Caches/app"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn empty_trash_removes_hidden_and_read_only_items() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("diskette-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let trash = home.join(".Trash");
        std::fs::create_dir_all(trash.join(".ollama/models")).unwrap();
        std::fs::write(trash.join(".ollama/models/blob"), vec![1u8; 30_000]).unwrap();
        std::fs::create_dir_all(trash.join("gomod/pkg")).unwrap();
        std::fs::write(trash.join("gomod/pkg/a.go"), b"package a").unwrap();
        std::fs::set_permissions(trash.join("gomod/pkg"), std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::write(trash.join("note.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(home.join("Documents"), trash.join("link")).unwrap();
        std::fs::create_dir_all(home.join("Documents")).unwrap();
        std::fs::write(home.join("Documents/keep.txt"), b"keep").unwrap();

        let s = DeleteService::new(&home, base.join("log"), Box::new(FolderTrash(base.join("bin"))));
        let (freed, errors) = s.empty_trash();
        assert!(errors.is_empty(), "{errors:?}");
        assert!(freed >= 30_000);
        assert_eq!(std::fs::read_dir(&trash).unwrap().count(), 0);
        // the symlink went, what it pointed to did not
        assert!(home.join("Documents/keep.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn swapped_folder_is_refused() {
        let base = std::fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("diskette-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        std::fs::create_dir_all(home.join("real")).unwrap();
        std::fs::create_dir_all(home.join("code")).unwrap();
        // a parent folder replaced by a link: code/linked -> real
        std::os::unix::fs::symlink(home.join("real"), home.join("code/linked")).unwrap();
        std::fs::create_dir_all(home.join("real/cache")).unwrap();
        let s = DeleteService::new(
            &home,
            base.join("log"),
            Box::new(FolderTrash(base.join("bin"))),
        );
        let r = s.check(&home.join("code/linked/cache"));
        assert!(matches!(r, Err(Refusal::PathChanged(_))), "{r:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn commands_report_exit_and_output() {
        let s = svc("/Users/sam");
        let ok = s.run_command(
            Path::new("/bin/echo"),
            &["hello".into()],
            Duration::from_secs(5),
        );
        assert!(ok.ok && ok.output_tail.contains("hello"));
        let slow = s.run_command(
            Path::new("/bin/sleep"),
            &["5".into()],
            Duration::from_millis(200),
        );
        assert!(slow.timed_out && !slow.ok);
    }
}
