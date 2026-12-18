//! Probes ask tools what they hold: Docker, iOS simulators, Time Machine.

use crate::json::Json;
use diskette_core::format::parse_human;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Output of a command run with a time limit.
#[derive(Clone, Debug, Default)]
pub struct CmdOutput {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Runs a program and kills it if it takes longer than `timeout`.
pub fn run_with_timeout(
    program: &Path,
    args: &[&str],
    timeout: Duration,
) -> std::io::Result<CmdOutput> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = out.read_to_end(&mut s);
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = err.read_to_end(&mut s);
        s
    });
    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            timed_out = true;
            break None;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let stdout = String::from_utf8_lossy(&t_out.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&t_err.join().unwrap_or_default()).into_owned();
    Ok(CmdOutput {
        ok: status.is_some_and(|s| s.success()),
        stdout,
        stderr,
        timed_out,
    })
}

/// Finds a command-line tool. Apps launched from Finder get a minimal PATH, so
/// the usual install locations are checked first.
pub fn find_tool(name: &str, home: &Path) -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("/opt/homebrew/bin").join(name),
        PathBuf::from("/usr/local/bin").join(name),
        home.join(".docker/bin").join(name),
        home.join(".homebrew/bin").join(name),
        PathBuf::from("/Applications/Docker.app/Contents/Resources/bin").join(name),
        PathBuf::from("/usr/bin").join(name),
    ];
    if let Some(p) = candidates.into_iter().find(|p| p.is_file()) {
        return Some(p);
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    })
}

#[derive(Clone, Debug, Default)]
pub struct DockerRow {
    /// Images, Containers, Local Volumes, Build Cache.
    pub kind: String,
    pub total: String,
    pub active: String,
    pub size: u64,
    pub reclaimable: u64,
}

#[derive(Clone, Debug, Default)]
pub struct VmDisk {
    pub path: PathBuf,
    pub alloc: u64,
    pub logical: u64,
}

#[derive(Clone, Debug, Default)]
pub struct DockerReport {
    pub cli: Option<PathBuf>,
    pub vm_disk: Option<VmDisk>,
    /// True when the daemon answered.
    pub running: bool,
    pub rows: Vec<DockerRow>,
    pub error: Option<String>,
}

impl DockerReport {
    pub fn installed(&self) -> bool {
        self.cli.is_some() || self.vm_disk.is_some()
    }

    /// Space Docker reports as used inside the VM.
    pub fn used_inside(&self) -> u64 {
        self.rows.iter().map(|r| r.size).sum()
    }

    pub fn reclaimable(&self) -> u64 {
        self.rows.iter().map(|r| r.reclaimable).sum()
    }

    /// Bytes the VM disk holds beyond what Docker reports as used: freed inside
    /// the VM but not yet returned to macOS.
    pub fn vm_slack(&self) -> u64 {
        match (&self.vm_disk, self.running) {
            (Some(d), true) => d.alloc.saturating_sub(self.used_inside()),
            _ => 0,
        }
    }
}

pub fn docker_vm_disk(home: &Path) -> Option<VmDisk> {
    use std::os::unix::fs::MetadataExt;
    let bases = [
        home.join("Library/Containers/com.docker.docker/Data/vms/0/data"),
        home.join(".docker/desktop/vms/0/data"),
        home.join("Library/Containers/com.docker.docker/Data/com.docker.driver.amd64-linux"),
    ];
    for base in bases {
        for file in ["Docker.raw", "Docker.qcow2"] {
            let p = base.join(file);
            if let Ok(md) = std::fs::symlink_metadata(&p) {
                return Some(VmDisk {
                    path: p,
                    alloc: md.blocks() * 512,
                    logical: md.len(),
                });
            }
        }
    }
    None
}

pub fn probe_docker(home: &Path) -> DockerReport {
    let mut rep = DockerReport {
        cli: find_tool("docker", home),
        vm_disk: docker_vm_disk(home),
        ..Default::default()
    };
    let Some(cli) = rep.cli.clone() else {
        return rep;
    };
    let fmt = "{{.Type}}\t{{.TotalCount}}\t{{.Active}}\t{{.Size}}\t{{.Reclaimable}}";
    match run_with_timeout(
        &cli,
        &["system", "df", "--format", fmt],
        Duration::from_secs(15),
    ) {
        Ok(out) if out.ok => {
            rep.running = true;
            rep.rows = parse_docker_df(&out.stdout);
        }
        Ok(out) if out.timed_out => rep.error = Some("Docker did not answer within 15 s".into()),
        Ok(out) => {
            let msg = out
                .stderr
                .lines()
                .next()
                .unwrap_or("Docker is not running")
                .to_string();
            rep.error = Some(msg);
        }
        Err(e) => rep.error = Some(e.to_string()),
    }
    rep
}

pub(crate) fn parse_docker_df(text: &str) -> Vec<DockerRow> {
    text.lines()
        .filter_map(|line| {
            let c: Vec<&str> = line.split('\t').collect();
            if c.len() < 5 {
                return None;
            }
            let first = |s: &str| s.split_whitespace().next().unwrap_or("0").to_string();
            Some(DockerRow {
                kind: c[0].trim().to_string(),
                total: c[1].trim().to_string(),
                active: c[2].trim().to_string(),
                size: parse_human(&first(c[3])).unwrap_or(0),
                reclaimable: parse_human(&first(c[4])).unwrap_or(0),
            })
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct SimDevice {
    pub name: String,
    pub runtime: String,
    pub udid: String,
    pub available: bool,
    pub state: String,
    pub data_path: PathBuf,
}

impl SimDevice {
    /// The device folder (the parent of its data folder).
    pub fn device_dir(&self) -> PathBuf {
        self.data_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.data_path.clone())
    }
}

pub fn probe_simulators(home: &Path) -> Vec<SimDevice> {
    if !home
        .join("Library/Developer/CoreSimulator/Devices")
        .is_dir()
    {
        return Vec::new();
    }
    let xcrun = Path::new("/usr/bin/xcrun");
    match run_with_timeout(
        xcrun,
        &["simctl", "list", "devices", "-j"],
        Duration::from_secs(20),
    ) {
        Ok(out) if out.ok => parse_simctl(&out.stdout),
        _ => Vec::new(),
    }
}

pub(crate) fn parse_simctl(text: &str) -> Vec<SimDevice> {
    let Some(j) = Json::parse(text) else {
        return Vec::new();
    };
    let Some(devices) = j.get("devices") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (runtime, list) in devices.entries() {
        let rt = runtime
            .rsplit('.')
            .next()
            .unwrap_or(runtime)
            .replacen('-', " ", 1)
            .replace('-', ".");
        for d in list.as_array() {
            let s = |k: &str| d.get(k).and_then(Json::as_str).unwrap_or("").to_string();
            out.push(SimDevice {
                name: s("name"),
                runtime: rt.clone(),
                udid: s("udid"),
                available: d.get("isAvailable").and_then(Json::as_bool).unwrap_or(true),
                state: s("state"),
                data_path: PathBuf::from(s("dataPath")),
            });
        }
    }
    out
}

/// Local Time Machine snapshot names on the startup disk.
pub fn probe_snapshots() -> Vec<String> {
    match run_with_timeout(
        Path::new("/usr/bin/tmutil"),
        &["listlocalsnapshots", "/"],
        Duration::from_secs(10),
    ) {
        Ok(out) if out.ok => parse_snapshots(&out.stdout),
        _ => Vec::new(),
    }
}

pub(crate) fn parse_snapshots(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| l.starts_with("com.apple."))
        .map(|l| {
            // com.apple.TimeMachine.2026-12-18-101010.local -> 2026-12-18 10:10:10
            l.split('.')
                .find(|part| part.len() == 17 && part.as_bytes()[4] == b'-')
                .map(|d| format!("{} {}:{}:{}", &d[..10], &d[11..13], &d[13..15], &d[15..17]))
                .unwrap_or_else(|| l.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_docker_df() {
        let text = "Images\t12\t3\t10.24GB\t7.1GB (69%)\nContainers\t4\t1\t120MB\t100MB (83%)\n\
                    Local Volumes\t6\t2\t2.3GB\t1.1GB (47%)\nBuild Cache\t88\t0\t3.4GB\t3.4GB\n";
        let rows = parse_docker_df(text);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].kind, "Images");
        assert_eq!(rows[0].size, 10_240_000_000);
        assert_eq!(rows[0].reclaimable, 7_100_000_000);
        assert_eq!(rows[3].reclaimable, 3_400_000_000);
        let rep = DockerReport {
            vm_disk: Some(VmDisk {
                path: "/x".into(),
                alloc: 20_000_000_000,
                logical: 64_000_000_000,
            }),
            running: true,
            rows,
            ..Default::default()
        };
        assert_eq!(
            rep.used_inside(),
            10_240_000_000 + 120_000_000 + 2_300_000_000 + 3_400_000_000
        );
        assert_eq!(rep.vm_slack(), 20_000_000_000 - rep.used_inside());
    }

    #[test]
    fn parses_simctl() {
        let text = r#"{"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-17-2":[
          {"dataPath":"/Users/s/Library/Developer/CoreSimulator/Devices/AAA/data","udid":"AAA","isAvailable":false,"name":"iPhone 15","state":"Shutdown"}]}}"#;
        let d = parse_simctl(text);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].runtime, "iOS 17.2");
        assert!(!d[0].available);
        assert_eq!(
            d[0].device_dir(),
            PathBuf::from("/Users/s/Library/Developer/CoreSimulator/Devices/AAA")
        );
    }

    #[test]
    fn parses_snapshots() {
        let text = "Snapshots for disk /:\ncom.apple.TimeMachine.2026-12-18-101010.local\ncom.apple.os.update-ABC\n";
        let s = parse_snapshots(text);
        assert_eq!(
            s,
            vec![
                "2026-12-18 10:10:10".to_string(),
                "com.apple.os.update-ABC".to_string()
            ]
        );
    }

    #[test]
    fn timeout_kills_slow_commands() {
        let out =
            run_with_timeout(Path::new("/bin/sleep"), &["5"], Duration::from_millis(200)).unwrap();
        assert!(out.timed_out && !out.ok);
    }
}
