//! A disk in memory, as strict as a real one and as careless as its user.

use ottili_files_sync::name::{self, Name};
use ottili_files_sync::{Content, Failure, Found, Kind, LocalId, Outcome, Print, Spot};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const ROOT: u64 = 1;
/// Above everything that was put aside.
const ASIDE: u64 = 2;
/// Times on a disk are coarse. Two writes within one tick leave the same time.
const TICK: u64 = 10;

#[derive(Clone, Debug)]
pub struct Entry { pub kind: Kind, pub born: u64, pub parent: u64, pub name: Name, pub content: Option<Content>, pub modified: u64, pub changed: u64 }

pub struct Disk {
    nodes: BTreeMap<u64, Entry>,
    children: BTreeMap<u64, BTreeMap<Name, u64>>,
    free: Vec<u64>,
    next: u64,
    stages: BTreeMap<u64, Content>,
    pub now: u64,
    pub folds: bool,
    /// Folders in which something changed, as the system tells it.
    pub notices: VecDeque<LocalId>,
    /// What the engine took from the disk. The server has to have it.
    pub taken: Vec<Content>,
}

impl Disk {
    pub fn new(folds: bool) -> Self {
        let mut disk = Disk { nodes: BTreeMap::new(), children: BTreeMap::new(), free: vec![], next: 10, stages: BTreeMap::new(), now: 100, folds, notices: VecDeque::new(), taken: vec![] };
        for id in [ROOT, ASIDE] { disk.nodes.insert(id, Entry { kind: Kind::Folder, born: 0, parent: 0, name: "".into(), content: None, modified: 0, changed: 0 }); disk.children.insert(id, BTreeMap::new()); }
        disk
    }
    pub fn root() -> LocalId { LocalId(ROOT, 0) }
    pub fn is_aside(id: u64) -> bool { id == ASIDE }

    fn id(&self, ino: u64) -> LocalId { LocalId(ino, self.nodes[&ino].born) }
    fn print(&self, ino: u64) -> Print {
        let node = &self.nodes[&ino];
        if node.kind == Kind::Folder { return Print::default(); }
        Print { size: node.content.map_or(0, |c| c.size), modified: (node.modified / TICK) as i128, changed: (node.changed / TICK) as i128 }
    }
    fn named(&self, dir: u64, name: &str) -> Option<u64> {
        let all = self.children.get(&dir)?;
        all.get(name).copied().or_else(|| if self.folds { let key = name::key(name); all.iter().find(|(other, _)| name::key(other) == key).map(|(_, ino)| *ino) } else { None })
    }
    fn is_within(&self, id: u64, above: u64) -> bool { let mut at = id; while at != 0 { if at == above { return true; } at = self.nodes[&at].parent; } false }

    fn make(&mut self, dir: u64, name: Name, kind: Kind, content: Option<Content>, reuse: bool) -> u64 {
        let ino = if reuse { self.free.pop() } else { None }.unwrap_or_else(|| { self.next += 1; self.next });
        self.nodes.insert(ino, Entry { kind, born: self.now, parent: dir, name: name.clone(), content, modified: self.now, changed: self.now });
        if kind == Kind::Folder { self.children.insert(ino, BTreeMap::new()); }
        self.children.get_mut(&dir).expect("a folder").insert(name, ino);
        self.notice(dir);
        ino
    }
    fn unlink(&mut self, ino: u64) {
        let node = self.nodes.remove(&ino).expect("it is there");
        self.children.get_mut(&node.parent).expect("a folder").remove(&node.name);
        self.children.remove(&ino);
        self.free.push(ino);
        self.notice(node.parent);
    }
    fn relink(&mut self, ino: u64, dir: u64, name: Name) {
        let (parent, old) = { let node = &self.nodes[&ino]; (node.parent, node.name.clone()) };
        self.children.get_mut(&parent).expect("a folder").remove(&old);
        self.children.get_mut(&dir).expect("a folder").insert(name.clone(), ino);
        let now = self.now;
        let node = self.nodes.get_mut(&ino).expect("it is there");
        node.parent = dir; node.name = name; node.changed = now;
        self.notice(parent);
        if dir != parent { self.notice(dir); }
    }
    fn notice(&mut self, dir: u64) { if dir != ASIDE { let id = self.id(dir); if self.notices.back() != Some(&id) { self.notices.push_back(id); } } }

    // ------------------------------------------------------------------------------------ what the engine asks for

    fn resolve(&self, spot: &Spot) -> Option<u64> {
        let mut at = match spot.aside { Some(id) => { let node = self.nodes.get(&id.0)?; if node.parent != ASIDE || node.born != id.1 { return None; } id.0 } None => ROOT };
        for name in &spot.path { at = *self.children.get(&at)?.get(name)?; }
        Some(at)
    }
    fn expect(&self, spot: &Spot, id: LocalId) -> Option<u64> { self.resolve(spot).filter(|ino| self.id(*ino) == id) }

    pub fn list(&self, dir: LocalId, spot: &Spot) -> Outcome {
        match self.expect(spot, dir) { Some(ino) if self.nodes[&ino].kind == Kind::Folder => self.found(ino), _ => Outcome::Failed(Failure::Gone) }
    }
    pub fn list_aside(&self) -> Outcome { self.found(ASIDE) }
    fn found(&self, ino: u64) -> Outcome {
        Outcome::Listed(self.children[&ino].iter().map(|(name, one)| Found { name: name.clone(), id: self.id(*one), kind: self.nodes[one].kind, print: self.print(*one) }).collect())
    }
    pub fn read(&self, id: LocalId, spot: &Spot, print: Print) -> Outcome {
        let Some(ino) = self.expect(spot, id) else { return Outcome::Failed(Failure::Gone) };
        if self.print(ino) != print { return Outcome::Failed(Failure::Changed); }
        let node = &self.nodes[&ino];
        let Some(content) = node.content else { return Outcome::Failed(Failure::Gone) };
        Outcome::Content { print, content, settled: node.changed / TICK < self.now / TICK }
    }
    pub fn make_folder(&mut self, dir: LocalId, spot: &Spot, name: &Name) -> Outcome {
        let Some(at) = self.expect(spot, dir) else { return Outcome::Failed(Failure::Gone) };
        if self.named(at, name).is_some() { return Outcome::Failed(Failure::Taken); }
        let ino = self.make(at, name.clone(), Kind::Folder, None, true);
        Outcome::Placed { id: self.id(ino), print: self.print(ino) }
    }
    pub fn rename(&mut self, id: LocalId, from: &Spot, dir: LocalId, to: &Spot, name: &Name) -> Outcome {
        let (Some(ino), Some(at)) = (self.expect(from, id), self.expect(to, dir)) else { return Outcome::Failed(Failure::Gone) };
        if self.named(at, name).is_some_and(|other| other != ino) { return Outcome::Failed(Failure::Taken); }
        if self.is_within(at, ino) { return Outcome::Failed(Failure::Gone); }
        self.relink(ino, at, name.clone());
        Outcome::Done
    }
    pub fn put_aside(&mut self, id: LocalId, from: &Spot) -> Outcome {
        let Some(ino) = self.expect(from, id) else { return Outcome::Failed(Failure::Gone) };
        self.relink(ino, ASIDE, format!("{ino}").into());
        Outcome::Done
    }
    pub fn remove(&mut self, id: LocalId, kind: Kind, spot: &Spot, print: Print) -> Outcome {
        let Some(ino) = self.expect(spot, id).filter(|ino| self.nodes[ino].kind == kind) else { return Outcome::Failed(Failure::Gone) };
        if kind == Kind::Folder { if !self.children[&ino].is_empty() { return Outcome::Failed(Failure::NotEmpty); } }
        else if self.print(ino) != print { return Outcome::Failed(Failure::Changed); }
        self.taken.extend(self.nodes[&ino].content);
        self.unlink(ino);
        Outcome::Done
    }
    pub fn stage(&mut self, content: Content) -> Outcome { self.next += 1; self.stages.insert(self.next, content); Outcome::Staged(self.next) }
    pub fn discard(&mut self, stage: u64) { self.stages.remove(&stage); }
    /// After a crash nobody knows what the fetched contents were for.
    pub fn forget_stages(&mut self) { self.stages.clear(); }
    pub fn put(&mut self, stage: u64, dir: LocalId, spot: &Spot, name: &Name, over: Option<(LocalId, Print)>) -> Outcome {
        let Some(at) = self.expect(spot, dir) else { return Outcome::Failed(Failure::Gone) };
        let here = self.named(at, name);
        match (here, over) {
            (None, None) => {}
            (Some(ino), Some((id, print))) if self.id(ino) == id => {
                if self.print(ino) != print { return Outcome::Failed(Failure::Changed); }
                self.taken.extend(self.nodes[&ino].content);
                self.unlink(ino);
            }
            (Some(_), _) => return Outcome::Failed(Failure::Taken),
            (None, Some(_)) => return Outcome::Failed(Failure::Gone),
        }
        let Some(content) = self.stages.remove(&stage) else { return Outcome::Failed(Failure::Gone) };
        let ino = self.make(at, name.clone(), Kind::File, Some(content), false);
        self.nodes.get_mut(&ino).expect("just made").modified = self.now.saturating_sub(5 * TICK);
        Outcome::Placed { id: self.id(ino), print: self.print(ino) }
    }

    // ------------------------------------------------------------------------------------------ what a person does

    /// Everything a person can see: number, folder it is in, kind.
    pub fn visible(&self) -> Vec<(u64, Entry)> { self.nodes.iter().filter(|(id, _)| **id != ROOT && self.is_within(**id, ROOT)).map(|(id, node)| (*id, node.clone())).collect() }
    pub fn is_free(&self, dir: u64, name: &str) -> bool { self.named(dir, name).is_none() }
    pub fn at(&self, dir: u64, name: &str) -> Option<u64> { self.named(dir, name) }
    pub fn content(&self, id: u64) -> Option<Content> { self.nodes.get(&id)?.content }
    pub fn create(&mut self, dir: u64, name: Name, content: Option<Content>, reuse: bool) -> u64 { self.make(dir, name, if content.is_some() { Kind::File } else { Kind::Folder }, content, reuse) }
    pub fn write(&mut self, id: u64, content: Content) {
        let now = self.now;
        let node = self.nodes.get_mut(&id).expect("a file");
        node.content = Some(content); node.modified = now; node.changed = now;
        let parent = node.parent;
        self.notice(parent);
    }
    /// False if it cannot be moved there.
    pub fn take_to(&mut self, id: u64, dir: u64, name: Name) -> bool {
        if self.is_within(dir, id) || self.named(dir, &name).is_some_and(|other| other != id) { return false; }
        self.relink(id, dir, name);
        true
    }
    /// Delete with everything in it. Answers the contents that are gone.
    pub fn delete(&mut self, id: u64) -> Vec<Content> {
        let mut gone = vec![];
        let below: Vec<u64> = self.children.get(&id).map(|all| all.values().copied().collect()).unwrap_or_default();
        for one in below { gone.extend(self.delete(one)); }
        gone.extend(self.nodes[&id].content);
        self.unlink(id);
        gone
    }
    pub fn swap(&mut self, a: u64, b: u64) {
        let (one, two) = (self.nodes[&a].clone(), self.nodes[&b].clone());
        self.relink(a, ASIDE, "swap".into());
        self.relink(b, one.parent, one.name);
        self.relink(a, two.parent, two.name);
    }

    /// Paths and contents, to compare with other disks and the server.
    pub fn picture(&self) -> BTreeMap<String, Option<Content>> {
        let mut all = BTreeMap::new();
        let mut open = vec![(ROOT, String::new())];
        while let Some((dir, path)) = open.pop() {
            for (name, ino) in &self.children[&dir] {
                let path = format!("{path}/{name}");
                let node = &self.nodes[ino];
                all.insert(path.clone(), node.content);
                if node.kind == Kind::Folder { open.push((*ino, path)); }
            }
        }
        all
    }
    pub fn aside_is_empty(&self) -> bool { self.children[&ASIDE].is_empty() }
    pub fn contents(&self) -> BTreeSet<[u8; 32]> { self.nodes.values().filter_map(|node| node.content.map(|c| c.digest)).collect() }
}
