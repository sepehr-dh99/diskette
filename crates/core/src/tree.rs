//! Flat arena tree of scanned directories and large files.

use std::path::{Path, PathBuf};

pub type NodeId = u32;
pub const ROOT: NodeId = 0;
pub const NO_PARENT: NodeId = u32::MAX;

/// Bit flags on a [`Node`].
pub mod flags {
    /// The folder could not be read (permissions or Full Disk Access).
    pub const LOCKED: u16 = 1 << 0;
    /// Allocated size is far below logical size (VM disks, Docker.raw).
    pub const SPARSE: u16 = 1 << 1;
    /// Shares blocks with an APFS clone; only private bytes are charged here.
    pub const CLONED: u16 = 1 << 2;
    /// Lives in iCloud and is not downloaded.
    pub const DATALESS: u16 = 1 << 3;
    /// A mount point of another filesystem; not scanned.
    pub const OTHER_DEVICE: u16 = 1 << 4;
    /// Transparently compressed by the filesystem.
    pub const COMPRESSED: u16 = 1 << 5;
    /// Not read on purpose: macOS protects it and reading would prompt.
    pub const SKIPPED: u16 = 1 << 6;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Dir,
    File,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub name: Box<str>,
    pub parent: NodeId,
    pub kind: NodeKind,
    pub flags: u16,
    /// Owner id assigned by attribution; 0 means unattributed.
    pub owner: u16,
    /// Bytes held by this node itself. For a directory these are the small
    /// files folded into it (they get no node of their own).
    pub own_alloc: u64,
    pub own_logical: u64,
    pub own_files: u64,
    /// Totals for the whole subtree, filled in by [`Tree::finalize`].
    pub alloc: u64,
    pub logical: u64,
    pub files: u64,
    /// Children sorted by `alloc`, largest first. Filled in by [`Tree::finalize`].
    pub children: Vec<NodeId>,
}

impl Node {
    pub fn new(name: impl Into<Box<str>>, parent: NodeId, kind: NodeKind) -> Self {
        Node {
            name: name.into(),
            parent,
            kind,
            flags: 0,
            owner: 0,
            own_alloc: 0,
            own_logical: 0,
            own_files: 0,
            alloc: 0,
            logical: 0,
            files: 0,
            children: Vec::new(),
        }
    }

    pub fn is_dir(&self) -> bool {
        self.kind == NodeKind::Dir
    }

    pub fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }
}

#[derive(Clone, Debug)]
pub struct Tree {
    pub nodes: Vec<Node>,
    /// Absolute path of the root node.
    pub root: PathBuf,
}

impl Tree {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let name = root.to_string_lossy().into_owned();
        Tree {
            nodes: vec![Node::new(name, NO_PARENT, NodeKind::Dir)],
            root,
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    pub fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id as usize]
    }

    /// Appends a node. Children must be added after their parent.
    pub fn push(&mut self, node: Node) -> NodeId {
        debug_assert!(node.parent == NO_PARENT || (node.parent as usize) < self.nodes.len());
        self.nodes.push(node);
        (self.nodes.len() - 1) as NodeId
    }

    /// Computes subtree totals and sorted child lists. Relies on every child
    /// having a larger id than its parent, which the scanner guarantees.
    pub fn finalize(&mut self) {
        for n in &mut self.nodes {
            n.alloc = n.own_alloc;
            n.logical = n.own_logical;
            n.files = n.own_files;
            n.children.clear();
        }
        for id in (1..self.nodes.len()).rev() {
            let (alloc, logical, files, parent) = {
                let n = &self.nodes[id];
                (n.alloc, n.logical, n.files, n.parent)
            };
            if parent == NO_PARENT {
                continue;
            }
            let p = &mut self.nodes[parent as usize];
            p.alloc += alloc;
            p.logical += logical;
            p.files += files;
        }
        for id in 1..self.nodes.len() {
            let parent = self.nodes[id].parent;
            if parent != NO_PARENT {
                self.nodes[parent as usize].children.push(id as NodeId);
            }
        }
        let sizes: Vec<u64> = self.nodes.iter().map(|n| n.alloc).collect();
        for n in &mut self.nodes {
            n.children
                .sort_by(|a, b| sizes[*b as usize].cmp(&sizes[*a as usize]));
        }
    }

    /// Cuts a node and its subtree out of the tree (after a delete). Ids of
    /// other nodes stay valid. Call [`Tree::finalize`] afterwards.
    pub fn detach(&mut self, id: NodeId) {
        if id != ROOT {
            self.nodes[id as usize].parent = NO_PARENT;
        }
    }

    /// Whether a node is still reachable from the root.
    pub fn is_attached(&self, id: NodeId) -> bool {
        let mut cur = id;
        loop {
            if cur == ROOT {
                return true;
            }
            match self.nodes[cur as usize].parent {
                NO_PARENT => return false,
                p => cur = p,
            }
        }
    }

    /// Adds a freshly scanned subtree under `parent`, its root named `name`.
    /// Returns the id of the grafted root. Call [`Tree::finalize`] afterwards.
    pub fn graft(&mut self, parent: NodeId, sub: &Tree, name: &str) -> NodeId {
        let offset = self.nodes.len() as NodeId;
        for (i, n) in sub.nodes.iter().enumerate() {
            let mut n = n.clone();
            n.children.clear();
            if i == 0 {
                n.parent = parent;
                n.name = name.into();
            } else if n.parent != NO_PARENT {
                n.parent += offset;
            }
            self.nodes.push(n);
        }
        offset
    }

    /// Ids from the root down to `id`, inclusive.
    pub fn ancestry(&self, id: NodeId) -> Vec<NodeId> {
        let mut chain = vec![id];
        let mut cur = id;
        while let Some(p) = self.parent(cur) {
            chain.push(p);
            cur = p;
        }
        chain.reverse();
        chain
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        let p = self.nodes[id as usize].parent;
        (p != NO_PARENT).then_some(p)
    }

    /// Absolute filesystem path of a node.
    pub fn path(&self, id: NodeId) -> PathBuf {
        let mut path = self.root.clone();
        for &n in self.ancestry(id).iter().skip(1) {
            path.push(&*self.nodes[n as usize].name);
        }
        path
    }

    /// Path as the user knows it (Data volume prefix removed).
    pub fn display_path(&self, id: NodeId) -> String {
        crate::display_path(&self.path(id))
    }

    /// Finds the node for an absolute path, accepting either the real path or
    /// the display path form.
    pub fn find(&self, path: &Path) -> Option<NodeId> {
        let rel = path
            .strip_prefix(&self.root)
            .ok()
            .map(Path::to_path_buf)
            .or_else(|| {
                let shown = crate::display_path(&self.root);
                path.strip_prefix(&shown).ok().map(Path::to_path_buf)
            })?;
        let mut cur = crate::tree::ROOT;
        for comp in rel.components() {
            let name = comp.as_os_str().to_string_lossy();
            cur = *self.nodes[cur as usize]
                .children
                .iter()
                .find(|c| *self.nodes[**c as usize].name == *name)?;
        }
        Some(cur)
    }

    /// Visits `id` and its descendants depth first.
    pub fn walk(&self, id: NodeId, mut f: impl FnMut(NodeId, &Node)) {
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            let node = &self.nodes[n as usize];
            f(n, node);
            stack.extend(node.children.iter().rev().copied());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Tree {
        let mut t = Tree::new("/data");
        let a = t.push(Node::new("a", ROOT, NodeKind::Dir));
        let b = t.push(Node::new("b", ROOT, NodeKind::Dir));
        let mut f = Node::new("big.bin", a, NodeKind::File);
        f.own_alloc = 700;
        f.own_files = 1;
        t.push(f);
        t.node_mut(a).own_alloc = 10;
        t.node_mut(a).own_files = 3;
        t.node_mut(b).own_alloc = 900;
        t.node_mut(ROOT).own_alloc = 5;
        t.finalize();
        t
    }

    #[test]
    fn finalize_sums_and_sorts() {
        let t = sample();
        assert_eq!(t.node(ROOT).alloc, 5 + 10 + 700 + 900);
        assert_eq!(t.node(1).alloc, 710);
        assert_eq!(t.node(ROOT).files, 4);
        // b (900) sorts before a (710)
        assert_eq!(t.node(ROOT).children, vec![2, 1]);
        // every folder equals its own bytes plus its children (SCAN-02)
        for n in &t.nodes {
            let sum: u64 = n.children.iter().map(|c| t.node(*c).alloc).sum();
            assert_eq!(n.alloc, n.own_alloc + sum);
        }
    }

    #[test]
    fn detach_and_graft_update_totals() {
        let mut t = sample();
        // remove folder a (710 bytes)
        t.detach(1);
        t.finalize();
        assert_eq!(t.node(ROOT).alloc, 5 + 900);
        assert!(!t.is_attached(3));
        assert_eq!(t.find(Path::new("/data/a")), None);
        // rescan b: now 50 bytes in a new subfolder
        let mut sub = Tree::new("/data/b");
        let mut x = Node::new("x", ROOT, NodeKind::Dir);
        x.own_alloc = 50;
        sub.push(x);
        sub.finalize();
        t.detach(2);
        let nb = t.graft(ROOT, &sub, "b");
        t.finalize();
        assert_eq!(t.node(ROOT).alloc, 5 + 50);
        assert_eq!(t.find(Path::new("/data/b/x")), Some(nb + 1));
        assert_eq!(t.path(nb + 1), PathBuf::from("/data/b/x"));
        for n in t.nodes.iter().filter(|n| n.parent != NO_PARENT) {
            let sum: u64 = n.children.iter().map(|c| t.node(*c).alloc).sum();
            assert_eq!(n.alloc, n.own_alloc + sum);
        }
    }

    #[test]
    fn paths_and_find() {
        let t = sample();
        assert_eq!(t.path(3), PathBuf::from("/data/a/big.bin"));
        assert_eq!(t.find(Path::new("/data/a/big.bin")), Some(3));
        assert_eq!(t.find(Path::new("/data")), Some(ROOT));
        assert_eq!(t.find(Path::new("/data/zzz")), None);
        assert_eq!(t.ancestry(3), vec![0, 1, 3]);
    }
}
