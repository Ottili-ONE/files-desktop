//! The three trees. Each one can only hold what can be true of it: a node has one parent, an agreement joins
//! exactly one node of the server with one of the disk.

use crate::name::{self, Name};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub type Digest = [u8; 32];

/// How the server calls a file or folder. The empty one is the top, above the spaces.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoteId(pub Arc<str>);

impl RemoteId {
    pub fn top() -> Self { RemoteId("".into()) }
    pub fn is_top(&self) -> bool { self.0.is_empty() }
}
impl From<&str> for RemoteId { fn from(id: &str) -> Self { RemoteId(id.into()) } }

/// How the disk tells one file from another, whatever its name: on Linux the number of the inode and when it was born.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub struct LocalId(pub u64, pub u64);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, serde::Serialize, serde::Deserialize)]
pub enum Kind { File, Folder }

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Content { pub digest: Digest, pub size: u64 }

/// What of a file can be seen without reading it. If it is the same as before, so is the content.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Print { pub size: u64, pub modified: i128, pub changed: i128 }

// ---------------------------------------------------------------------------------------------------- the server

#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoteNode {
    pub kind: Kind,
    pub parent: RemoteId,
    pub name: Name,
    /// The number of its last change in the log.
    pub change: u64,
    pub version: u64,
    /// Of a file, once it is known to be safe. A file that is still being checked, or was found unsafe, has none.
    pub content: Option<Content>,
    /// A folder that came back from the trash or into view is announced alone. Until what is in it was read, nothing
    /// can be concluded from what is not there.
    pub listed: bool,
    /// The top of a space. It cannot be renamed, moved or deleted.
    pub fixed: bool,
    pub writable: bool,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Remote {
    nodes: BTreeMap<RemoteId, RemoteNode>,
    children: BTreeMap<RemoteId, BTreeSet<(Name, RemoteId)>>,
    unlisted: BTreeSet<RemoteId>,
    /// Up to where the log was read.
    pub position: u64,
    /// Up to where it has to be read before the tree is whole. Nothing is decided earlier.
    pub until: u64,
}

impl Remote {
    /// Nothing is known yet, and nothing can be concluded from that.
    pub fn unread() -> Self { Remote { until: u64::MAX, ..Remote::default() } }
    pub fn get(&self, id: &RemoteId) -> Option<&RemoteNode> { self.nodes.get(id) }
    pub fn iter(&self) -> impl Iterator<Item = (&RemoteId, &RemoteNode)> { self.nodes.iter() }
    pub fn len(&self) -> usize { self.nodes.len() }
    pub fn is_empty(&self) -> bool { self.nodes.is_empty() }
    pub fn unlisted(&self) -> impl Iterator<Item = &RemoteId> { self.unlisted.iter() }
    /// Is everything known that was so at one moment?
    pub fn is_whole(&self) -> bool { self.position >= self.until && self.unlisted.is_empty() }

    pub fn children(&self, id: &RemoteId) -> impl Iterator<Item = &RemoteId> {
        self.children.get(id).into_iter().flatten().map(|(_, id)| id)
    }

    /// Who has this name in a folder?
    pub fn named(&self, parent: &RemoteId, name: &str) -> Option<&RemoteId> {
        let key = name::key(name);
        let from = (key.clone(), RemoteId::top());
        self.children.get(parent)?.range(from..).next().filter(|(k, _)| *k == key).map(|(_, id)| id)
    }

    /// Is `id` the same as `above`, or somewhere below it?
    pub fn is_within(&self, id: &RemoteId, above: &RemoteId) -> bool {
        let mut at = id;
        for _ in 0..=self.nodes.len() {
            if at == above { return true; }
            match self.nodes.get(at) { Some(node) => at = &node.parent, None => return false }
        }
        false
    }

    /// `id` and everything below it, parents first.
    pub fn below(&self, id: &RemoteId) -> Vec<RemoteId> {
        let mut found = vec![id.clone()];
        let mut at = 0;
        while at < found.len() { let more: Vec<_> = self.children(&found[at]).cloned().collect(); found.extend(more); at += 1; }
        found
    }

    pub fn set(&mut self, id: RemoteId, node: RemoteNode) {
        self.detach(&id);
        self.children.entry(node.parent.clone()).or_default().insert((name::key(&node.name), id.clone()));
        if node.kind == Kind::Folder && !node.listed { self.unlisted.insert(id.clone()); } else { self.unlisted.remove(&id); }
        self.nodes.insert(id, node);
    }

    /// Take a node away, with everything below it.
    pub fn remove(&mut self, id: &RemoteId) {
        for one in self.below(id).into_iter().rev() {
            self.detach(&one);
            self.nodes.remove(&one);
            self.children.remove(&one);
            self.unlisted.remove(&one);
        }
    }

    fn detach(&mut self, id: &RemoteId) {
        let Some(old) = self.nodes.get(id) else { return };
        let empty = match self.children.get_mut(&old.parent) { Some(set) => { set.remove(&(name::key(&old.name), id.clone())); set.is_empty() } None => false };
        if empty { self.children.remove(&old.parent); }
    }
}

// ------------------------------------------------------------------------------------------------------ the disk

/// Where on the disk something is: names from the root down, or from something that was put aside.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Spot { pub aside: Option<LocalId>, pub path: Vec<Name> }

#[derive(Clone, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Whereabouts {
    In(LocalId, Name),
    /// Put aside by the engine itself, on its way to another place.
    Limbo,
    /// It was not where it had been, and it is not yet known whether it is anywhere else.
    Missing,
}

#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct LocalNode {
    pub kind: Kind,
    pub at: Whereabouts,
    pub print: Print,
    /// Of a file, if it was read since it last changed.
    pub content: Option<Content>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Local {
    root: LocalId,
    nodes: BTreeMap<LocalId, LocalNode>,
    children: BTreeMap<LocalId, BTreeMap<Name, LocalId>>,
    missing: BTreeSet<LocalId>,
}

impl Local {
    pub fn new(root: LocalId) -> Self { Local { root, nodes: BTreeMap::new(), children: BTreeMap::new(), missing: BTreeSet::new() } }
    pub fn root(&self) -> LocalId { self.root }
    pub fn get(&self, id: LocalId) -> Option<&LocalNode> { self.nodes.get(&id) }
    pub fn iter(&self) -> impl Iterator<Item = (&LocalId, &LocalNode)> { self.nodes.iter() }
    pub fn len(&self) -> usize { self.nodes.len() }
    pub fn is_empty(&self) -> bool { self.nodes.is_empty() }
    pub fn missing(&self) -> impl Iterator<Item = &LocalId> { self.missing.iter() }
    pub fn children(&self, id: LocalId) -> impl Iterator<Item = (&Name, LocalId)> { self.children.get(&id).into_iter().flatten().map(|(name, id)| (name, *id)) }
    pub fn has_children(&self, id: LocalId) -> bool { self.children.get(&id).is_some_and(|all| !all.is_empty()) }
    pub fn is_folder(&self, id: LocalId) -> bool { id == self.root || self.nodes.get(&id).is_some_and(|node| node.kind == Kind::Folder) }

    /// Who has this name in a folder? On a disk that does not tell `a` from `A`, neither does this.
    pub fn named(&self, parent: LocalId, name: &str, folds: bool) -> Option<LocalId> {
        let all = self.children.get(&parent)?;
        if let Some(id) = all.get(name) { return Some(*id); }
        if !folds { return None; }
        let key = name::key(name);
        all.iter().find(|(other, _)| name::key(other) == key).map(|(_, id)| *id)
    }

    /// The way to a node, if it is there.
    pub fn spot(&self, id: LocalId) -> Option<Spot> {
        let mut path = Vec::new();
        let mut at = id;
        let aside = loop {
            if at == self.root { break None; }
            match &self.nodes.get(&at)?.at {
                Whereabouts::In(parent, name) => { path.push(name.clone()); at = *parent; }
                Whereabouts::Limbo => break Some(at),
                Whereabouts::Missing => return None,
            }
            if path.len() > self.nodes.len() { return None; }
        };
        path.reverse();
        Some(Spot { aside, path })
    }

    pub fn is_within(&self, id: LocalId, above: LocalId) -> bool {
        let mut at = id;
        for _ in 0..=self.nodes.len() {
            if at == above { return true; }
            match self.nodes.get(&at).map(|node| &node.at) { Some(Whereabouts::In(parent, _)) => at = *parent, _ => return false }
        }
        false
    }

    pub fn set(&mut self, id: LocalId, node: LocalNode) {
        self.detach(id);
        match &node.at {
            Whereabouts::In(parent, name) => {
                // Whoever had this place before is not there any more. Where it went is another question.
                if let Some(old) = self.children.entry(*parent).or_default().insert(name.clone(), id) {
                    if old != id { if let Some(other) = self.nodes.get_mut(&old) { other.at = Whereabouts::Missing; self.missing.insert(old); } }
                }
            }
            Whereabouts::Missing => { self.missing.insert(id); }
            Whereabouts::Limbo => {}
        }
        self.nodes.insert(id, node);
    }

    /// Forget a node, with everything below it.
    pub fn remove(&mut self, id: LocalId) {
        let below: Vec<LocalId> = self.children(id).map(|(_, id)| id).collect();
        for one in below { self.remove(one); }
        self.detach(id);
        self.children.remove(&id);
        self.nodes.remove(&id);
    }

    fn detach(&mut self, id: LocalId) {
        self.missing.remove(&id);
        if let Some(Whereabouts::In(parent, name)) = self.nodes.get(&id).map(|node| node.at.clone()) {
            if let Some(all) = self.children.get_mut(&parent) { if all.get(&name) == Some(&id) { all.remove(&name); }
                if all.is_empty() { self.children.remove(&parent); } }
        }
    }
}

// ------------------------------------------------------------------------------------------------- the agreement

/// The last state in which server and disk were the same, for one node.
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Agreed {
    pub local: LocalId,
    pub kind: Kind,
    pub parent: RemoteId,
    pub name: Name,
    pub version: u64,
    pub content: Option<Content>,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct AgreedTree {
    nodes: BTreeMap<RemoteId, Agreed>,
    by_local: BTreeMap<LocalId, RemoteId>,
}

impl AgreedTree {
    pub fn get(&self, id: &RemoteId) -> Option<&Agreed> { self.nodes.get(id) }
    pub fn iter(&self) -> impl Iterator<Item = (&RemoteId, &Agreed)> { self.nodes.iter() }
    pub fn of_local(&self, id: LocalId) -> Option<&RemoteId> { self.by_local.get(&id) }
    pub fn len(&self) -> usize { self.nodes.len() }
    pub fn is_empty(&self) -> bool { self.nodes.is_empty() }

    /// Join two nodes. Whatever either of them was joined with before is not any more.
    pub fn set(&mut self, id: RemoteId, agreed: Agreed) {
        self.remove(&id);
        if let Some(other) = self.by_local.insert(agreed.local, id.clone()) { self.nodes.remove(&other); }
        self.nodes.insert(id, agreed);
    }

    pub fn remove(&mut self, id: &RemoteId) -> Option<Agreed> {
        let old = self.nodes.remove(id)?;
        self.by_local.remove(&old.local);
        Some(old)
    }
}
