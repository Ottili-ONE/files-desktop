//! The server's Files service in small, with the same rules for names, conditions and its log.

use ottili_files_sync::name::{self, Name};
use ottili_files_sync::{Change, Content, Failure, Goal, Kind, Outcome, RemoteId, RemoteNode, What};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub const SPACE: &str = "space";

#[derive(Clone, Debug)]
pub struct Entry { pub kind: Kind, pub parent: RemoteId, pub name: Name, pub change: u64, pub versions: Vec<Content>, pub trashed: bool, pub fixed: bool }

pub struct Server {
    nodes: BTreeMap<RemoteId, Entry>,
    log: Vec<Change>,
    done: BTreeMap<Arc<str>, u64>,
    /// Every content it ever took. Nothing is taken from it again.
    pub ever: BTreeSet<[u8; 32]>,
    next: u64,
    /// In these folders the people at their computers may only look.
    locked: BTreeSet<RemoteId>,
    /// Changes whenever what somebody may do does.
    pub view: u64,
    /// Files that are not given out: being checked, or found unsafe.
    held: BTreeSet<RemoteId>,
}

/// Reading a whole tree takes a while, and the tree changes meanwhile.
pub struct Walk { left: Vec<RemoteId>, nodes: Vec<(RemoteId, RemoteNode)>, position: u64, below: bool }

impl Default for Server { fn default() -> Self { Self::new() } }

impl Server {
    pub fn new() -> Self {
        let space = Entry { kind: Kind::Folder, parent: RemoteId::top(), name: "Files".into(), change: 0, versions: vec![], trashed: false, fixed: true };
        Server { nodes: BTreeMap::from([(SPACE.into(), space)]), log: vec![], done: BTreeMap::new(), ever: BTreeSet::new(), next: 0, locked: BTreeSet::new(), view: 0, held: BTreeSet::new() }
    }

    pub fn head(&self) -> u64 { self.log.len() as u64 }
    fn alive(&self, id: &RemoteId) -> bool {
        let mut at = id;
        while !at.is_top() { match self.nodes.get(at) { Some(node) if !node.trashed => at = &node.parent, _ => return false } }
        true
    }
    fn within(&self, id: &RemoteId, above: &RemoteId) -> bool { let mut at = id; while !at.is_top() { if at == above { return true; } at = &self.nodes[at].parent; } false }
    fn children<'a>(&'a self, id: &'a RemoteId) -> impl Iterator<Item = (&'a RemoteId, &'a Entry)> { self.nodes.iter().filter(move |(_, node)| node.parent == *id && !node.trashed) }
    fn named<'a>(&'a self, parent: &'a RemoteId, name: &str) -> Option<&'a RemoteId> { let key = name::key(name); self.children(parent).find(|(_, node)| name::key(&node.name) == key).map(|(id, _)| id) }
    fn image(&self, id: &RemoteId) -> RemoteNode {
        let node = &self.nodes[id];
        RemoteNode { kind: node.kind, parent: node.parent.clone(), name: node.name.clone(), change: node.change, version: node.versions.len() as u64, content: node.versions.last().copied().filter(|_| !self.held.contains(id)), listed: true, fixed: node.fixed, writable: self.may_write(id) }
    }
    fn may_write(&self, id: &RemoteId) -> bool { !self.locked.iter().any(|one| self.within(id, one)) }
    fn note(&mut self, id: &RemoteId, what: What, key: Option<&Arc<str>>, left: bool) -> u64 {
        let seq = self.head() + 1;
        self.nodes.get_mut(id).expect("it is there").change = seq;
        let after = (!left).then(|| self.image(id));
        self.log.push(Change { seq, key: key.cloned(), id: id.clone(), what, after });
        if let Some(key) = key { self.done.insert(key.clone(), seq); }
        seq
    }
    fn add(&mut self, kind: Kind, parent: &RemoteId, name: &Name, content: Option<Content>, key: Option<&Arc<str>>) -> Result<u64, Failure> {
        if !self.alive(parent) || self.nodes[parent].kind != Kind::Folder || !name::is_valid(name) || self.named(parent, name).is_some() { return Err(Failure::Refused); }
        self.next += 1;
        let id = RemoteId(format!("n{}", self.next).into());
        self.ever.extend(content.map(|c| c.digest));
        self.nodes.insert(id.clone(), Entry { kind, parent: parent.clone(), name: name.clone(), change: 0, versions: content.into_iter().collect(), trashed: false, fixed: false });
        Ok(self.note(&id, What::Created, key, false))
    }
    fn answer(result: Result<u64, Failure>) -> Outcome { match result { Ok(seq) => Outcome::Accepted { seq }, Err(failure) => Outcome::Failed(failure) } }
    fn again(&self, key: &Arc<str>) -> Option<Outcome> { self.done.get(key).map(|seq| Outcome::Accepted { seq: *seq }) }

    // --------------------------------------------------------------------------------- what a computer asks for

    pub fn create_folder(&mut self, key: &Arc<str>, parent: &RemoteId, name: &Name) -> Outcome {
        if let Some(outcome) = self.again(key) { return outcome; }
        if !self.nodes.contains_key(parent) || !self.may_write(parent) { return Outcome::Failed(Failure::Refused); }
        Self::answer(self.add(Kind::Folder, parent, name, None, Some(key)))
    }
    pub fn upload(&mut self, key: &Arc<str>, goal: &Goal, content: Content) -> Outcome {
        if let Some(outcome) = self.again(key) { return outcome; }
        let place = match goal { Goal::New { parent, .. } => parent, Goal::Version { id, .. } => id };
        if !self.nodes.contains_key(place) || !self.may_write(place) { return Outcome::Failed(Failure::Refused); }
        match goal {
            Goal::New { parent, name } => Self::answer(self.add(Kind::File, parent, name, Some(content), Some(key))),
            Goal::Version { id, base } => {
                if !self.alive(id) || self.nodes[id].versions.len() as u64 != *base { return Outcome::Failed(Failure::Refused); }
                self.ever.insert(content.digest);
                self.nodes.get_mut(id).expect("alive").versions.push(content);
                Outcome::Accepted { seq: self.note(id, What::Content, Some(key), false) }
            }
        }
    }
    pub fn move_there(&mut self, key: &Arc<str>, id: &RemoteId, parent: &RemoteId, name: &Name, change: u64) -> Outcome {
        if let Some(outcome) = self.again(key) { return outcome; }
        if !self.alive(id) || self.nodes[id].change != change || !self.may_write(id) || !self.nodes.contains_key(parent) || !self.may_write(parent) { return Outcome::Failed(Failure::Refused); }
        Self::answer(self.place(id, parent, name, Some(key)))
    }
    fn place(&mut self, id: &RemoteId, parent: &RemoteId, name: &Name, key: Option<&Arc<str>>) -> Result<u64, Failure> {
        if self.nodes[id].fixed || !self.alive(parent) || self.nodes[parent].kind != Kind::Folder || self.within(parent, id) || !name::is_valid(name) || self.named(parent, name).is_some_and(|other| other != id) { return Err(Failure::Refused); }
        let node = self.nodes.get_mut(id).expect("alive");
        node.parent = parent.clone(); node.name = name.clone();
        Ok(self.note(id, What::Place, key, false))
    }
    pub fn trash(&mut self, key: &Arc<str>, id: &RemoteId, as_of: u64) -> Outcome {
        if let Some(outcome) = self.again(key) { return outcome; }
        if !self.alive(id) || self.nodes[id].fixed || self.below(id).iter().any(|one| !self.may_write(one)) || self.below(id).iter().any(|one| self.nodes[one].change > as_of) { return Outcome::Failed(Failure::Refused); }
        self.nodes.get_mut(id).expect("alive").trashed = true;
        Outcome::Accepted { seq: self.note(id, What::Other, Some(key), true) }
    }
    fn below(&self, id: &RemoteId) -> Vec<RemoteId> {
        let mut all = vec![id.clone()];
        let mut at = 0;
        while at < all.len() { let more: Vec<_> = self.children(&all[at]).map(|(id, _)| id.clone()).collect(); all.extend(more); at += 1; }
        all
    }
    pub fn fetch(&self, id: &RemoteId, version: u64, content: Content) -> Result<Content, Failure> {
        if self.alive(id) && !self.held.contains(id) && version > 0 && self.nodes[id].versions.get(version as usize - 1) == Some(&content) { Ok(content) } else { Err(Failure::Refused) }
    }
    pub fn read_log(&self, after: u64, most: usize) -> Outcome {
        let changes: Vec<Change> = self.log[after as usize..].iter().take(most).cloned().collect();
        let position = after + changes.len() as u64;
        Outcome::Log { changes, position, more: position < self.head(), whole: true }
    }
    pub fn what_became_of(&self, keys: &[Arc<str>]) -> Outcome { Outcome::Became(keys.iter().filter_map(|key| self.done.get(key)).map(|seq| self.log[*seq as usize - 1].clone()).collect()) }
    pub fn begin_walk(&self, below: Option<&RemoteId>) -> Result<Walk, Failure> {
        match below {
            Some(id) if !self.alive(id) => Err(Failure::Refused),
            Some(id) => Ok(Walk { left: vec![id.clone()], nodes: vec![], position: self.head(), below: true }),
            None => { let space: RemoteId = SPACE.into(); Ok(Walk { left: vec![space.clone()], nodes: vec![(space.clone(), self.image(&space))], position: self.head(), below: false }) }
        }
    }
    /// One more folder. `None` as long as there are others.
    pub fn go_on(&self, walk: &mut Walk) -> Option<Outcome> {
        if let Some(dir) = walk.left.pop() {
            if self.alive(&dir) { for (id, node) in self.children(&dir) { walk.nodes.push((id.clone(), self.image(id))); if node.kind == Kind::Folder { walk.left.push(id.clone()); } } }
        }
        if !walk.left.is_empty() { return None; }
        let nodes = std::mem::take(&mut walk.nodes);
        Some(if walk.below { Outcome::Below { nodes, until: self.head() } } else { Outcome::All { nodes, position: walk.position, until: self.head() } })
    }

    // --------------------------------------------------------------------------- what a person does in the web app

    pub fn visible(&self) -> Vec<(RemoteId, Entry)> { self.nodes.iter().filter(|(id, node)| !node.fixed && self.alive(id)).map(|(id, node)| (id.clone(), node.clone())).collect() }
    pub fn trashed(&self) -> Vec<RemoteId> { self.nodes.iter().filter(|(_, node)| node.trashed && self.alive(&node.parent)).map(|(id, _)| id.clone()).collect() }
    pub fn web_create(&mut self, parent: &RemoteId, name: &Name, content: Option<Content>) -> bool { self.add(if content.is_some() { Kind::File } else { Kind::Folder }, parent, name, content, None).is_ok() }
    pub fn web_write(&mut self, id: &RemoteId, content: Content) {
        self.ever.insert(content.digest);
        self.nodes.get_mut(id).expect("visible").versions.push(content);
        self.note(id, What::Content, None, false);
    }
    pub fn web_place(&mut self, id: &RemoteId, parent: &RemoteId, name: &Name) -> bool { self.place(id, parent, name, None).is_ok() }
    /// Answers the contents that went into the trash.
    pub fn web_trash(&mut self, id: &RemoteId) -> Vec<Content> {
        let gone = self.below(id).iter().filter_map(|one| self.nodes[one].versions.last().copied()).collect();
        self.nodes.get_mut(id).expect("visible").trashed = true;
        self.note(id, What::Other, None, true);
        gone
    }
    pub fn web_restore(&mut self, id: &RemoteId) {
        let (parent, name) = { let node = &self.nodes[id]; (node.parent.clone(), node.name.clone()) };
        let free = (1..).map(|n| if n == 1 { name.clone() } else { Name::from(format!("{name} ({n})")) }).find(|name| self.named(&parent, name).is_none()).expect("numbers do not end");
        let node = self.nodes.get_mut(id).expect("in the trash");
        node.trashed = false; node.name = free;
        self.note(id, What::Other, None, false);
    }

    pub fn lock(&mut self, id: &RemoteId, lock: bool) { if if lock { self.locked.insert(id.clone()) } else { self.locked.remove(id) } { self.view += 1; } }
    pub fn unlock_all(&mut self) { if !self.locked.is_empty() { self.locked.clear(); self.view += 1; } }
    pub fn hold(&mut self, id: &RemoteId, hold: bool) { if if hold { self.held.insert(id.clone()) } else { self.held.remove(id) } { self.note(id, What::Other, None, false); } }
    pub fn give_out_all(&mut self) {
        // What is in the trash says nothing in the log.
        let (alive, trashed): (Vec<RemoteId>, Vec<RemoteId>) = std::mem::take(&mut self.held).into_iter().partition(|id| self.alive(id));
        for id in alive { self.note(&id, What::Other, None, false); }
        drop(trashed);
    }

    /// Paths and contents of everything that is not in one of the `skipped` folders.
    pub fn picture(&self, skipped: &BTreeSet<RemoteId>) -> BTreeMap<String, Option<Content>> {
        let mut all = BTreeMap::new();
        let mut open = vec![(RemoteId::top(), String::new())];
        while let Some((dir, path)) = open.pop() {
            for (id, node) in self.children(&dir).filter(|(id, _)| !skipped.contains(id)) {
                let path = format!("{path}/{}", node.name);
                all.insert(path.clone(), node.versions.last().copied());
                if node.kind == Kind::Folder { open.push((id.clone(), path)); }
            }
        }
        all
    }
}
