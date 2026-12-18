//! Cleanup suggestions built from attribution and probes.

use crate::probes::{DockerReport, SimDevice, find_tool};
use crate::rules::{Attribution, OwnerId, Risk, owner_def, owner_id};
use diskette_core::{NodeId, Tree};
use std::path::{Path, PathBuf};

const MIN_ITEM_BYTES: u64 = 20 * 1000 * 1000;

#[derive(Clone, Debug, PartialEq)]
pub enum ActionSpec {
    /// Move these paths to the Trash.
    Trash(Vec<PathBuf>),
    /// Run a tool's own cleanup command.
    Command { program: PathBuf, args: Vec<String> },
    /// Nothing to run; show it in Finder.
    Reveal(PathBuf),
    /// Permanently delete everything in the user's Trash.
    EmptyTrash,
}

#[derive(Clone, Debug)]
pub struct Suggestion {
    pub title: String,
    pub detail: String,
    pub owner: OwnerId,
    pub risk: Risk,
    /// Estimated bytes freed.
    pub bytes: u64,
    pub action: ActionSpec,
    pub checked_by_default: bool,
}

impl Suggestion {
    pub fn is_actionable(&self) -> bool {
        !matches!(self.action, ActionSpec::Reveal(_)) && self.risk != Risk::Personal
    }
}

pub struct SuggestInput<'a> {
    pub tree: &'a Tree,
    pub attribution: &'a Attribution,
    pub docker: &'a DockerReport,
    pub sims: &'a [SimDevice],
    pub home: &'a Path,
}

fn trash(
    title: String,
    detail: String,
    owner: OwnerId,
    risk: Risk,
    bytes: u64,
    paths: Vec<PathBuf>,
) -> Suggestion {
    Suggestion {
        title,
        detail,
        owner,
        risk,
        bytes,
        action: ActionSpec::Trash(paths),
        checked_by_default: risk == Risk::Safe,
    }
}

/// Trash the contents of each item folder (keeping the folder itself, which
/// the owning tool expects to exist).
fn contents_of(tree: &Tree, items: &[NodeId]) -> (Vec<PathBuf>, u64) {
    let mut paths = Vec::new();
    let mut bytes = 0;
    for &it in items {
        let node = tree.node(it);
        if node.is_dir() && !node.children.is_empty() {
            for &c in &node.children {
                if tree.node(c).alloc > 0 {
                    paths.push(tree.path(c));
                    bytes += tree.node(c).alloc;
                }
            }
        } else if node.alloc > 0 {
            paths.push(tree.path(it));
            bytes += node.alloc;
        }
    }
    (paths, bytes)
}

fn rel_to_home(path: &str, home: &Path) -> String {
    let h = home.to_string_lossy();
    match path.strip_prefix(h.as_ref()) {
        Some(rest) => format!("~{rest}"),
        None => path.to_string(),
    }
}

pub fn suggestions(input: &SuggestInput) -> Vec<Suggestion> {
    let SuggestInput {
        tree,
        attribution: a,
        docker,
        sims,
        home,
    } = *input;
    let mut out = Vec::new();
    let id = |k: &str| owner_id(k).expect("known owner key");

    // Whole-owner cleanups that empty a cache or build folder.
    for key in [
        "xcode-deriveddata",
        "node-caches",
        "python-caches",
        "homebrew-cache",
        "logs",
        "xcode-devicesupport",
        "cargo",
        "jvm-caches",
    ] {
        let o = id(key);
        let (paths, bytes) = contents_of(tree, a.items(o));
        if bytes >= MIN_ITEM_BYTES {
            let d = owner_def(o);
            out.push(trash(
                format!("Clear {}", d.name),
                d.hint.to_string(),
                o,
                d.risk,
                bytes,
                paths,
            ));
        }
    }

    // Go: its module cache is read-only, so use the Go tool.
    let go = id("go");
    if a.total(go) >= MIN_ITEM_BYTES
        && let Some(prog) = find_tool("go", home)
    {
        out.push(Suggestion {
            title: "Clear Go module and build cache".into(),
            detail: "Runs go clean -cache -modcache.".into(),
            owner: go,
            risk: Risk::Rebuildable,
            bytes: a.total(go),
            action: ActionSpec::Command {
                program: prog,
                args: vec!["clean".into(), "-cache".into(), "-modcache".into()],
            },
            checked_by_default: false,
        });
    }

    // One suggestion per large app cache.
    let caches = id("app-caches");
    for &it in a.items(caches).iter().take(20) {
        let n = tree.node(it);
        if n.alloc < MIN_ITEM_BYTES {
            break;
        }
        out.push(trash(
            format!("Clear cache: {}", n.name),
            "Quit the app first. It rebuilds the cache as you use it.".into(),
            caches,
            Risk::Safe,
            n.alloc,
            vec![tree.path(it)],
        ));
    }

    // Project build folders.
    let projects = id("projects");
    for &it in a.items(projects).iter().take(40) {
        let n = tree.node(it);
        if n.alloc < MIN_ITEM_BYTES {
            break;
        }
        let project = tree
            .parent(it)
            .map(|p| tree.display_path(p))
            .unwrap_or_default();
        out.push(trash(
            format!("{} in {}", n.name, rel_to_home(&project, home)),
            "Rebuild or reinstall the project to get it back.".into(),
            projects,
            Risk::Rebuildable,
            n.alloc,
            vec![tree.path(it)],
        ));
    }

    // Docker, through its own CLI only (never by touching Docker.raw).
    let dk = id("docker");
    if let (Some(cli), true) = (&docker.cli, docker.running) {
        let row = |kind: &str| {
            docker
                .rows
                .iter()
                .find(|r| r.kind == kind)
                .map(|r| r.reclaimable)
                .unwrap_or(0)
        };
        let cmd = |args: &[&str]| ActionSpec::Command {
            program: cli.clone(),
            args: args.iter().map(|s| s.to_string()).collect(),
        };
        let basic = row("Containers") + row("Build Cache");
        if basic > 0 {
            out.push(Suggestion {
                title: "Docker: remove stopped containers and build cache".into(),
                detail:
                    "Runs docker system prune -f. Also removes unused networks and dangling images."
                        .into(),
                owner: dk,
                risk: Risk::Rebuildable,
                bytes: basic,
                action: cmd(&["system", "prune", "-f"]),
                checked_by_default: false,
            });
        }
        if row("Images") > 0 {
            out.push(Suggestion {
                title: "Docker: remove all unused images".into(),
                detail: "Runs docker image prune -a -f. Images are pulled again when needed."
                    .into(),
                owner: dk,
                risk: Risk::Review,
                bytes: row("Images"),
                action: cmd(&["image", "prune", "-a", "-f"]),
                checked_by_default: false,
            });
        }
        if row("Local Volumes") > 0 {
            out.push(Suggestion {
                title: "Docker: remove unused anonymous volumes".into(),
                detail: "Runs docker volume prune -f. Volumes can hold databases: check first."
                    .into(),
                owner: dk,
                risk: Risk::Review,
                bytes: row("Local Volumes"),
                action: cmd(&["volume", "prune", "-f"]),
                checked_by_default: false,
            });
        }
        if docker.vm_slack() >= 1_000_000_000 {
            out.push(Suggestion {
                title: "Docker: return freed space to macOS".into(),
                detail: "Space freed inside Docker stays in Docker.raw until reclaimed. Runs Docker's reclaim-space helper.".into(),
                owner: dk,
                risk: Risk::Review,
                bytes: docker.vm_slack(),
                action: cmd(&["run", "--rm", "--privileged", "--pid=host", "docker/desktop-reclaim-space"]),
                checked_by_default: false,
            });
        }
    }

    // Simulators that no runtime can boot any more.
    let sim = id("simulators");
    let dead: u64 = sims
        .iter()
        .filter(|d| !d.available)
        .filter_map(|d| tree.find(&d.device_dir()).map(|n| tree.node(n).alloc))
        .sum();
    if dead > 0 {
        out.push(Suggestion {
            title: "Delete unavailable simulators".into(),
            detail: "Runs xcrun simctl delete unavailable.".into(),
            owner: sim,
            risk: Risk::Rebuildable,
            bytes: dead,
            action: ActionSpec::Command {
                program: "/usr/bin/xcrun".into(),
                args: vec!["simctl".into(), "delete".into(), "unavailable".into()],
            },
            checked_by_default: false,
        });
    }

    // Homebrew keeps old versions around.
    let brew_owner = id("homebrew");
    if a.total(brew_owner) > 0
        && let Some(brew) = find_tool("brew", home)
    {
        out.push(Suggestion {
            title: "Homebrew: remove old versions and downloads".into(),
            detail: "Runs brew cleanup -s.".into(),
            owner: brew_owner,
            risk: Risk::Rebuildable,
            bytes: a.total(id("homebrew-cache")),
            action: ActionSpec::Command {
                program: brew,
                args: vec!["cleanup".into(), "-s".into()],
            },
            checked_by_default: false,
        });
    }

    // Things to look at, not to delete.
    // The Trash, including hidden items Finder doesn't show.
    let trash = id("trash");
    if a.total(trash) >= MIN_ITEM_BYTES {
        out.push(Suggestion {
            title: "Empty the Trash".into(),
            detail: "Deletes everything in the Trash for good, including hidden items Finder doesn't show. Can't be undone.".into(),
            owner: trash,
            risk: Risk::Review,
            bytes: a.total(trash),
            action: ActionSpec::EmptyTrash,
            checked_by_default: false,
        });
    }

    for key in ["downloads", "xcode-archives"] {
        let o = id(key);
        if a.total(o) >= 1_000_000_000
            && let Some(&it) = a.items(o).first()
        {
            let d = owner_def(o);
            out.push(Suggestion {
                title: format!("Review {}", d.name),
                detail: d.hint.to_string(),
                owner: o,
                risk: Risk::Review,
                bytes: a.total(o),
                action: ActionSpec::Reveal(tree.path(it)),
                checked_by_default: false,
            });
        }
    }

    out.sort_by(|x, y| x.risk.cmp(&y.risk).then(y.bytes.cmp(&x.bytes)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::attribute;
    use diskette_core::{Node, NodeKind, ROOT};

    #[test]
    fn builds_safe_and_review_suggestions() {
        let mut t = Tree::new("/");
        let users = t.push(Node::new("Users", ROOT, NodeKind::Dir));
        let me = t.push(Node::new("sam", users, NodeKind::Dir));
        let lib = t.push(Node::new("Library", me, NodeKind::Dir));
        let caches = t.push(Node::new("Caches", lib, NodeKind::Dir));
        let mut chrome = Node::new("com.google.Chrome", caches, NodeKind::Dir);
        chrome.own_alloc = 900_000_000;
        t.push(chrome);
        let mut tiny = Node::new("tiny.app", caches, NodeKind::Dir);
        tiny.own_alloc = 1_000;
        t.push(tiny);
        let dev = t.push(Node::new("Developer", lib, NodeKind::Dir));
        let xc = t.push(Node::new("Xcode", dev, NodeKind::Dir));
        let dd = t.push(Node::new("DerivedData", xc, NodeKind::Dir));
        for i in 0..3 {
            let mut p = Node::new(format!("Proj-{i}"), dd, NodeKind::Dir);
            p.own_alloc = 2_000_000_000;
            t.push(p);
        }
        let mut dl = Node::new("Downloads", me, NodeKind::Dir);
        dl.own_alloc = 5_000_000_000;
        t.push(dl);
        t.finalize();
        let a = attribute(&mut t, "/Users/sam");
        let docker = DockerReport::default();
        let s = suggestions(&SuggestInput {
            tree: &t,
            attribution: &a,
            docker: &docker,
            sims: &[],
            home: Path::new("/Users/sam"),
        });

        let titles: Vec<_> = s.iter().map(|x| x.title.as_str()).collect();
        assert_eq!(
            titles,
            vec![
                "Clear Xcode DerivedData",
                "Clear cache: com.google.Chrome",
                "Review Downloads"
            ]
        );
        assert_eq!(s[0].bytes, 6_000_000_000);
        match &s[0].action {
            ActionSpec::Trash(p) => {
                assert_eq!(p.len(), 3);
                assert!(p[0].starts_with("/Users/sam/Library/Developer/Xcode/DerivedData/"));
            }
            other => panic!("{other:?}"),
        }
        assert!(s[0].checked_by_default);
        assert!(!s[2].is_actionable());
    }
}
