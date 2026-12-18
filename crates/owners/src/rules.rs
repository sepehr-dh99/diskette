//! Built-in owner rules and the attribution pass.
//!
//! Every node gets exactly one owner (0 = unattributed). A node's owner is,
//! in order of precedence: an exact path rule, a folder-name rule (for project
//! build folders), a "children of" rule on its parent, or its parent's owner.
//! Owner totals sum each node's own bytes, so nested rules never double count.

use diskette_core::{NodeId, ROOT, Tree};
use std::collections::HashMap;
use std::path::Path;

pub type OwnerId = u16;
pub const UNATTRIBUTED: OwnerId = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Risk {
    /// Caches the owner rebuilds silently.
    Safe,
    /// Build outputs and packages a command can recreate.
    Rebuildable,
    /// Might hold work; check before removing.
    Review,
    /// Your own data; the app only reveals it.
    Personal,
}

impl Risk {
    pub fn label(self) -> &'static str {
        match self {
            Risk::Safe => "SAFE",
            Risk::Rebuildable => "REBUILDABLE",
            Risk::Review => "REVIEW",
            Risk::Personal => "PERSONAL",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    DevTool,
    Cache,
    App,
    Project,
    System,
    Personal,
    Unknown,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::DevTool => "Developer",
            Category::Cache => "Cache",
            Category::App => "Apps",
            Category::Project => "Projects",
            Category::System => "System",
            Category::Personal => "Personal",
            Category::Unknown => "Unknown",
        }
    }

    /// Index into a six-colour palette.
    pub fn color_index(self) -> usize {
        match self {
            Category::DevTool => 0,
            Category::Cache => 1,
            Category::App => 2,
            Category::Project => 3,
            Category::Personal => 4,
            Category::System | Category::Unknown => 5,
        }
    }
}

/// A folder name that marks a project build folder, wherever it appears.
#[derive(Clone, Copy, Debug)]
pub struct DirRule {
    pub name: &'static str,
    /// A file that must exist next to the folder (e.g. `Cargo.toml` for `target`).
    pub sibling: Option<&'static str>,
    /// A file that must exist inside the folder (e.g. `pyvenv.cfg`).
    pub inside: Option<&'static str>,
}

#[derive(Debug)]
pub struct OwnerDef {
    pub key: &'static str,
    pub name: &'static str,
    pub category: Category,
    pub risk: Risk,
    pub hint: &'static str,
    /// Exact folders (`~` is the home folder).
    pub paths: &'static [&'static str],
    /// Every direct child of these folders is a separate item of this owner.
    pub children_of: &'static [&'static str],
    pub dir_names: &'static [DirRule],
}

const fn def(
    key: &'static str,
    name: &'static str,
    category: Category,
    risk: Risk,
    hint: &'static str,
    paths: &'static [&'static str],
) -> OwnerDef {
    OwnerDef {
        key,
        name,
        category,
        risk,
        hint,
        paths,
        children_of: &[],
        dir_names: &[],
    }
}

pub static UNATTRIBUTED_DEF: OwnerDef = def(
    "unattributed",
    "Unattributed",
    Category::Unknown,
    Risk::Review,
    "Space no rule recognises yet. Open it in Explorer to see what it is.",
    &[],
);

use Category as C;
use Risk as R;

/// Owner definitions. Owner id = index + 1.
pub static DEFS: &[OwnerDef] = &[
    def(
        "docker",
        "Docker Desktop",
        C::DevTool,
        R::Rebuildable,
        "Images, containers, volumes and build cache all live inside one VM disk file (Docker.raw).",
        &[
            "~/Library/Containers/com.docker.docker",
            "~/.docker",
            "~/Library/Group Containers/group.com.docker",
        ],
    ),
    def(
        "orbstack",
        "OrbStack",
        C::DevTool,
        R::Review,
        "Linux machines and containers run by OrbStack.",
        &[
            "~/Library/Group Containers/HUAQ24HBR6.dev.orbstack",
            "~/.orbstack",
        ],
    ),
    def(
        "container-vms",
        "Other container VMs",
        C::DevTool,
        R::Review,
        "Colima, Lima, Minikube and Podman machines.",
        &[
            "~/.colima",
            "~/.lima",
            "~/.minikube",
            "~/.local/share/containers",
        ],
    ),
    def(
        "xcode-deriveddata",
        "Xcode DerivedData",
        C::DevTool,
        R::Safe,
        "Build products and indexes. Xcode rebuilds them on the next build.",
        &["~/Library/Developer/Xcode/DerivedData"],
    ),
    def(
        "xcode-devicesupport",
        "Xcode device support",
        C::DevTool,
        R::Rebuildable,
        "Debug symbols copied from devices. Xcode copies them again when a device connects.",
        &[
            "~/Library/Developer/Xcode/iOS DeviceSupport",
            "~/Library/Developer/Xcode/watchOS DeviceSupport",
            "~/Library/Developer/Xcode/tvOS DeviceSupport",
            "~/Library/Developer/Xcode/visionOS DeviceSupport",
        ],
    ),
    def(
        "xcode-archives",
        "Xcode archives",
        C::DevTool,
        R::Review,
        "Builds you archived for distribution. Keep the ones you may need to symbolicate crashes.",
        &["~/Library/Developer/Xcode/Archives"],
    ),
    def(
        "simulators",
        "iOS simulators",
        C::DevTool,
        R::Rebuildable,
        "Simulator devices and runtimes. Unavailable devices can be deleted with simctl.",
        &["~/Library/Developer/CoreSimulator"],
    ),
    def(
        "xcode",
        "Xcode and developer tools",
        C::DevTool,
        R::Review,
        "Xcode itself, command line tools and other developer data.",
        &[
            "~/Library/Developer",
            "/Applications/Xcode.app",
            "/Library/Developer",
        ],
    ),
    def(
        "node-caches",
        "npm, pnpm, Yarn and Bun caches",
        C::DevTool,
        R::Safe,
        "Package download caches. Installs fetch what they need again.",
        &[
            "~/.npm",
            "~/Library/pnpm",
            "~/Library/Caches/pnpm",
            "~/.pnpm-store",
            "~/Library/Caches/Yarn",
            "~/.yarn/berry/cache",
            "~/.bun/install/cache",
        ],
    ),
    def(
        "cargo",
        "Cargo registry",
        C::DevTool,
        R::Rebuildable,
        "Downloaded crate sources. Cargo downloads them again when a build needs them.",
        &["~/.cargo/registry", "~/.cargo/git"],
    ),
    def(
        "rustup",
        "Rust toolchains",
        C::DevTool,
        R::Review,
        "Installed Rust toolchains. Remove old ones with rustup toolchain uninstall.",
        &["~/.rustup"],
    ),
    def(
        "go",
        "Go module and build cache",
        C::DevTool,
        R::Rebuildable,
        "Go downloads modules and rebuilds packages as needed (go clean -cache -modcache).",
        &["~/go/pkg/mod", "~/Library/Caches/go-build"],
    ),
    def(
        "python-caches",
        "Python caches",
        C::DevTool,
        R::Safe,
        "pip, uv and Poetry download caches.",
        &[
            "~/Library/Caches/pip",
            "~/.cache/pip",
            "~/.cache/uv",
            "~/Library/Caches/pypoetry",
        ],
    ),
    def(
        "jvm-caches",
        "Gradle and Maven caches",
        C::DevTool,
        R::Rebuildable,
        "Dependency caches. Builds download them again.",
        &["~/.gradle/caches", "~/.m2/repository"],
    ),
    def(
        "homebrew-cache",
        "Homebrew downloads",
        C::DevTool,
        R::Safe,
        "Downloaded bottles and source archives (brew cleanup -s).",
        &["~/Library/Caches/Homebrew"],
    ),
    def(
        "homebrew",
        "Homebrew packages",
        C::DevTool,
        R::Review,
        "Installed formulae and casks. Old versions go with brew cleanup.",
        &[
            "/opt/homebrew",
            "/usr/local/Homebrew",
            "/usr/local/Cellar",
            "~/.homebrew",
        ],
    ),
    def(
        "ollama",
        "Ollama models",
        C::DevTool,
        R::Review,
        "Downloaded language models. Remove with ollama rm.",
        &["~/.ollama"],
    ),
    OwnerDef {
        key: "projects",
        name: "Project build folders",
        category: C::Project,
        risk: R::Rebuildable,
        hint: "node_modules, Rust target and Python virtual environments inside your projects. Reinstall or rebuild to get them back.",
        paths: &[],
        children_of: &[],
        dir_names: &[
            DirRule {
                name: "node_modules",
                sibling: Some("package.json"),
                inside: None,
            },
            DirRule {
                name: "target",
                sibling: Some("Cargo.toml"),
                inside: None,
            },
            DirRule {
                name: ".venv",
                sibling: None,
                inside: Some("pyvenv.cfg"),
            },
            DirRule {
                name: "venv",
                sibling: None,
                inside: Some("pyvenv.cfg"),
            },
            DirRule {
                name: ".next",
                sibling: Some("package.json"),
                inside: None,
            },
        ],
    },
    def(
        "ios-backups",
        "iPhone and iPad backups",
        C::Personal,
        R::Personal,
        "Local device backups. Manage them in Finder when the device is connected.",
        &["~/Library/Application Support/MobileSync/Backup"],
    ),
    def(
        "mail",
        "Mail",
        C::Personal,
        R::Personal,
        "Mail messages and attachments.",
        &["~/Library/Mail"],
    ),
    def(
        "messages",
        "Messages",
        C::Personal,
        R::Personal,
        "Messages history and attachments.",
        &["~/Library/Messages"],
    ),
    def(
        "photos",
        "Photos library",
        C::Personal,
        R::Personal,
        "Your Photos library. Manage it in Photos.",
        &["~/Pictures/Photos Library.photoslibrary"],
    ),
    def(
        "vms",
        "Virtual machines",
        C::Personal,
        R::Personal,
        "UTM, Parallels and VMware disks.",
        &[
            "~/Parallels",
            "~/Library/Containers/com.utmapp.UTM",
            "~/Virtual Machines.localized",
            "~/Library/Containers/com.parallels.desktop.console",
        ],
    ),
    def(
        "trash",
        "Trash",
        C::Cache,
        R::Review,
        "Empty the Trash in Finder to free this space.",
        &["~/.Trash"],
    ),
    OwnerDef {
        key: "app-caches",
        name: "App caches",
        category: C::Cache,
        risk: R::Safe,
        hint: "Apps rebuild their caches. Quit an app before clearing its cache.",
        paths: &[],
        children_of: &["~/Library/Caches"],
        dir_names: &[],
    },
    def(
        "logs",
        "Logs",
        C::Cache,
        R::Safe,
        "Log files from apps and the system.",
        &["~/Library/Logs"],
    ),
    def(
        "app-data",
        "App data",
        C::App,
        R::Review,
        "Application Support: settings, databases and downloads that apps keep.",
        &["~/Library/Application Support"],
    ),
    def(
        "app-containers",
        "App containers",
        C::App,
        R::Review,
        "Sandboxed app data (Containers and Group Containers).",
        &["~/Library/Containers", "~/Library/Group Containers"],
    ),
    OwnerDef {
        key: "applications",
        name: "Applications",
        category: C::App,
        risk: R::Review,
        hint: "Installed apps. Uninstall by moving an app to the Trash.",
        paths: &[],
        children_of: &["/Applications", "~/Applications"],
        dir_names: &[],
    },
    def(
        "library-other",
        "Other Library data",
        C::App,
        R::Review,
        "The rest of your Library folder.",
        &["~/Library"],
    ),
    def(
        "downloads",
        "Downloads",
        C::Personal,
        R::Review,
        "Files you downloaded.",
        &["~/Downloads"],
    ),
    def(
        "user-files",
        "Your files",
        C::Personal,
        R::Personal,
        "Documents, Desktop, media and other files in your home folder.",
        &["~"],
    ),
    def(
        "swap",
        "Swap and sleep image",
        C::System,
        R::Personal,
        "Virtual memory managed by macOS. It shrinks after a restart.",
        &["/private/var/vm"],
    ),
    def(
        "system",
        "System and shared files",
        C::System,
        R::Personal,
        "Files macOS and installers keep outside your home folder.",
        &[
            "/Library", "/private", "/usr", "/opt", "/System", "/cores", "/sw",
        ],
    ),
    OwnerDef {
        key: "other-users",
        name: "Other users",
        category: C::Personal,
        risk: R::Personal,
        hint: "Home folders of other accounts on this Mac.",
        paths: &[],
        children_of: &["/Users"],
        dir_names: &[],
    },
];

pub fn owner_def(id: OwnerId) -> &'static OwnerDef {
    if id == UNATTRIBUTED {
        &UNATTRIBUTED_DEF
    } else {
        &DEFS[id as usize - 1]
    }
}

pub fn owner_id(key: &str) -> Option<OwnerId> {
    DEFS.iter()
        .position(|d| d.key == key)
        .map(|i| (i + 1) as OwnerId)
}

#[derive(Clone, Debug, Default)]
pub struct Attribution {
    /// Allocated bytes per owner id.
    pub totals: Vec<u64>,
    /// Topmost nodes of each owner (where ownership starts), per owner id.
    pub items: Vec<Vec<NodeId>>,
}

impl Attribution {
    pub fn total(&self, id: OwnerId) -> u64 {
        self.totals.get(id as usize).copied().unwrap_or(0)
    }

    pub fn items(&self, id: OwnerId) -> &[NodeId] {
        self.items
            .get(id as usize)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Owner ids with any bytes, largest first.
    pub fn ranked(&self) -> Vec<OwnerId> {
        let mut ids: Vec<OwnerId> = (0..self.totals.len() as OwnerId)
            .filter(|i| self.totals[*i as usize] > 0)
            .collect();
        ids.sort_by(|a, b| self.totals[*b as usize].cmp(&self.totals[*a as usize]));
        ids
    }

    pub fn sum(&self) -> u64 {
        self.totals.iter().sum()
    }
}

struct Compiled {
    exact: HashMap<String, OwnerId>,
    children_of: HashMap<String, OwnerId>,
    dir_rules: Vec<(DirRule, OwnerId)>,
    home: String,
}

fn expand(p: &str, home: &str) -> String {
    if p == "~" {
        home.to_string()
    } else if let Some(rest) = p.strip_prefix("~/") {
        format!("{home}/{rest}")
    } else {
        p.to_string()
    }
}

fn compile(home: &str) -> Compiled {
    let mut c = Compiled {
        exact: HashMap::new(),
        children_of: HashMap::new(),
        dir_rules: Vec::new(),
        home: home.trim_end_matches('/').to_string(),
    };
    for (i, d) in DEFS.iter().enumerate() {
        let id = (i + 1) as OwnerId;
        for p in d.paths {
            c.exact.entry(expand(p, &c.home)).or_insert(id);
        }
        for p in d.children_of {
            c.children_of.entry(expand(p, &c.home)).or_insert(id);
        }
        for r in d.dir_names {
            c.dir_rules.push((*r, id));
        }
    }
    c
}

impl Compiled {
    fn dir_rule(&self, name: &str, path: &str, parent: &str) -> Option<OwnerId> {
        let (rule, id) = self.dir_rules.iter().find(|(r, _)| r.name == name)?;
        // Only inside the home folder, outside ~/Library and hidden folders,
        // so app bundles and global tool installs are never touched.
        let rel = path.strip_prefix(&self.home)?.strip_prefix('/')?;
        let mut comps: Vec<&str> = rel.split('/').collect();
        comps.pop();
        if comps.first() == Some(&"Library") || comps.iter().any(|c| c.starts_with('.')) {
            return None;
        }
        if let Some(sib) = rule.sibling
            && !Path::new(parent).join(sib).exists()
        {
            return None;
        }
        if let Some(inside) = rule.inside
            && !Path::new(path).join(inside).exists()
        {
            return None;
        }
        Some(*id)
    }
}

fn join(parent: &str, name: &str) -> String {
    if parent.ends_with('/') {
        format!("{parent}{name}")
    } else {
        format!("{parent}/{name}")
    }
}

/// Assigns an owner to every node of `tree` and returns per-owner totals.
/// `home` is the user's home folder as shown to the user, e.g. `/Users/sam`.
pub fn attribute(tree: &mut Tree, home: &str) -> Attribution {
    let rules = compile(home);
    let n_owners = DEFS.len() + 1;
    let mut totals = vec![0u64; n_owners];
    let mut items: Vec<Vec<NodeId>> = vec![Vec::new(); n_owners];

    let root_path = tree.display_path(ROOT);
    let mut stack: Vec<(NodeId, String, OwnerId, Option<String>)> =
        vec![(ROOT, root_path, UNATTRIBUTED, None)];
    while let Some((id, path, inherited, parent)) = stack.pop() {
        let node = &tree.nodes[id as usize];
        let mut owner = inherited;
        if let Some(o) = rules.exact.get(&path) {
            owner = *o;
        } else if let Some(o) = node
            .is_dir()
            .then(|| {
                parent
                    .as_deref()
                    .and_then(|p| rules.dir_rule(&node.name, &path, p))
            })
            .flatten()
        {
            owner = o;
        } else if let Some(o) = parent.as_ref().and_then(|p| rules.children_of.get(p)) {
            owner = *o;
        }
        totals[owner as usize] += node.own_alloc;
        if owner != inherited || (id == ROOT && owner != UNATTRIBUTED) {
            items[owner as usize].push(id);
        }
        let children = node.children.clone();
        tree.nodes[id as usize].owner = owner;
        for c in children.into_iter().rev() {
            let child_path = join(&path, &tree.nodes[c as usize].name);
            stack.push((c, child_path, owner, Some(path.clone())));
        }
    }
    for list in &mut items {
        list.sort_by_key(|b| std::cmp::Reverse(tree.node(*b).alloc));
    }
    Attribution { totals, items }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diskette_core::{Node, NodeKind};

    fn dir(t: &mut Tree, parent: NodeId, name: &str, own: u64) -> NodeId {
        let mut n = Node::new(name, parent, NodeKind::Dir);
        n.own_alloc = own;
        t.push(n)
    }

    #[test]
    fn nested_rules_never_double_count() {
        let mut t = Tree::new("/");
        let users = dir(&mut t, ROOT, "Users", 0);
        let me = dir(&mut t, users, "sam", 5);
        let other = dir(&mut t, users, "kim", 70);
        let lib = dir(&mut t, me, "Library", 1);
        let dev = dir(&mut t, lib, "Developer", 2);
        let xc = dir(&mut t, dev, "Xcode", 3);
        let dd = dir(&mut t, xc, "DerivedData", 400);
        let caches = dir(&mut t, lib, "Caches", 0);
        let chrome = dir(&mut t, caches, "com.google.Chrome", 50);
        let slack = dir(&mut t, caches, "com.tinyspeck.slackmacgap", 20);
        let docs = dir(&mut t, me, "Documents", 9);
        t.finalize();
        let a = attribute(&mut t, "/Users/sam");

        let id = |k| owner_id(k).unwrap();
        assert_eq!(a.total(id("xcode-deriveddata")), 400);
        assert_eq!(a.total(id("xcode")), 2 + 3);
        assert_eq!(a.total(id("app-caches")), 70);
        assert_eq!(a.items(id("app-caches")), &[chrome, slack]);
        assert_eq!(a.total(id("other-users")), 70);
        assert_eq!(a.items(id("other-users")), &[other]);
        assert_eq!(a.total(id("library-other")), 1);
        assert_eq!(a.total(id("user-files")), 5 + 9);
        assert_eq!(t.node(dd).owner, id("xcode-deriveddata"));
        assert_eq!(t.node(docs).owner, id("user-files"));
        // OWN-10: sum of owners equals everything scanned
        assert_eq!(a.sum(), t.node(ROOT).alloc);
        assert_eq!(a.ranked()[0], id("xcode-deriveddata"));
    }

    #[test]
    fn project_folders_need_their_marker() {
        let base = std::env::temp_dir().join(format!("diskette-rules-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let proj = home.join("code/app");
        std::fs::create_dir_all(proj.join("node_modules")).unwrap();
        std::fs::create_dir_all(proj.join("target")).unwrap();
        std::fs::write(proj.join("package.json"), "{}").unwrap();
        // no Cargo.toml: target is not a Rust build folder

        let mut t = Tree::new(&home);
        let code = dir(&mut t, ROOT, "code", 0);
        let app = dir(&mut t, code, "app", 1);
        let nm = dir(&mut t, app, "node_modules", 300);
        let target = dir(&mut t, app, "target", 200);
        let hidden = dir(&mut t, ROOT, ".nvm", 0);
        let global_nm = dir(&mut t, hidden, "node_modules", 50);
        t.finalize();
        let a = attribute(&mut t, &home.to_string_lossy());
        let projects = owner_id("projects").unwrap();
        assert_eq!(a.items(projects), &[nm]);
        assert_eq!(a.total(projects), 300);
        assert_ne!(t.node(target).owner, projects);
        assert_ne!(t.node(global_nm).owner, projects);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn owner_keys_are_unique() {
        let mut keys: Vec<_> = DEFS.iter().map(|d| d.key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), DEFS.len());
    }
}
