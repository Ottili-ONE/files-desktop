//! Turns events into commands. Holds the state and remembers what is on its way, nothing else.

use crate::decide::{Action, Fix, Look, Node, Problem, Step};
use crate::name::{self, Name, Naming};
use crate::trees::*;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

/// Milliseconds of a clock that never goes back.
pub type Time = u64;

#[derive(Clone, Debug)]
pub struct Config {
    /// Names every change of this computer in the log. Never the same for two computers.
    pub key: Arc<str>,
    /// How a person calls this computer. Part of the name of a copy.
    pub device: Arc<str>,
    pub conflict_word: Arc<str>,
    pub naming: Naming,
    pub folds: bool,
    /// Does the disk tell about every change? If not, only two full passes prove that something is gone.
    pub notices: bool,
    /// How long something has to be missing, and a file unchanged, before that is believed.
    pub quiet: Time,
    pub uploads: usize,
    pub downloads: usize,
    /// The emergency brake: this many files, and this share of all of them, in per cent.
    pub brake_files: usize,
    pub brake_share: usize,
    pub first_retry: Time,
    pub last_retry: Time,
}

// ------------------------------------------------------------------------------------------------- the state

/// A new file or folder on its way to the server.
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Creating { pub local: LocalId, pub kind: Kind }

/// Everything that has to survive. Rebuilt exactly by applying the records in their order.
#[derive(Clone, PartialEq, Debug)]
pub struct State {
    pub remote: Remote,
    pub local: Local,
    pub agreed: AgreedTree,
    /// Changes that were asked for and not yet seen in the log. Of something new it says what it was made from.
    pub pending: BTreeMap<Arc<str>, Option<Creating>>,
    pub arriving: BTreeMap<RemoteId, (u64, Content)>,
    pub skipped: BTreeSet<RemoteId>,
    pub counter: u64,
    pub asked: Option<Asked>,
}

/// One change of the state. All of them go through [`State::apply`], so what is stored cannot differ from what is in memory.
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Record {
    RemoteClear,
    RemoteSet(RemoteId, RemoteNode),
    RemoteRemove(RemoteId),
    Position { position: u64, until: u64 },
    LocalSet(LocalId, LocalNode),
    LocalRemove(LocalId),
    Agree(RemoteId, Agreed),
    Forget(RemoteId),
    Pending(Arc<str>, Option<Creating>),
    Settled(Arc<str>),
    Arriving(RemoteId, Option<(u64, Content)>),
    Skip(RemoteId, bool),
    Counter(u64),
    Asked(Option<Asked>),
}

impl State {
    pub fn new(root: LocalId) -> Self {
        let mut agreed = AgreedTree::default();
        agreed.set(RemoteId::top(), Agreed { local: root, kind: Kind::Folder, parent: RemoteId::top(), name: "".into(), version: 0, content: None });
        State { remote: Remote::unread(), local: Local::new(root), agreed, pending: BTreeMap::new(), arriving: BTreeMap::new(), skipped: BTreeSet::new(), counter: 0, asked: None }
    }

    /// The shortest list of records that makes this state again, from [`State::new`] with the same root.
    pub fn records(&self) -> Vec<Record> {
        let mut all = vec![Record::Counter(self.counter), Record::Asked(self.asked)];
        all.extend(self.skipped.iter().map(|id| Record::Skip(id.clone(), true)));
        all.extend(self.remote.iter().map(|(id, node)| Record::RemoteSet(id.clone(), node.clone())));
        all.push(Record::Position { position: self.remote.position, until: self.remote.until });
        all.extend(self.local.iter().map(|(id, node)| Record::LocalSet(*id, node.clone())));
        all.extend(self.agreed.iter().map(|(id, agreed)| Record::Agree(id.clone(), agreed.clone())));
        all.extend(self.pending.iter().map(|(key, one)| Record::Pending(key.clone(), one.clone())));
        all.extend(self.arriving.iter().map(|(id, one)| Record::Arriving(id.clone(), Some(*one))));
        all
    }

    pub fn apply(&mut self, record: Record) {
        match record {
            Record::RemoteClear => self.remote = Remote::unread(),
            Record::RemoteSet(id, node) => self.remote.set(id, node),
            Record::RemoteRemove(id) => self.remote.remove(&id),
            Record::Position { position, until } => { self.remote.position = position; self.remote.until = until; }
            Record::LocalSet(id, node) => self.local.set(id, node),
            Record::LocalRemove(id) => self.local.remove(id),
            Record::Agree(id, agreed) => self.agreed.set(id, agreed),
            Record::Forget(id) => { self.agreed.remove(&id); }
            Record::Pending(key, one) => { self.pending.insert(key, one); }
            Record::Settled(key) => { self.pending.remove(&key); }
            Record::Arriving(id, Some(one)) => { self.arriving.insert(id, one); }
            Record::Arriving(id, None) => { self.arriving.remove(&id); }
            Record::Skip(id, true) => { self.skipped.insert(id); }
            Record::Skip(id, false) => { self.skipped.remove(&id); }
            Record::Counter(n) => self.counter = n,
            Record::Asked(asked) => self.asked = asked,
        }
    }
}

// ------------------------------------------------------------------------------------------ commands and events

#[derive(Clone, PartialEq, Debug)]
pub enum Goal { New { parent: RemoteId, name: Name }, Version { id: RemoteId, base: u64 } }

/// What the engine wants to have done. Commands about the disk name what they expect to find, and must not do anything
/// if they find something else.
#[derive(Clone, PartialEq, Debug)]
pub enum Command {
    /// Store these, for good, before anything that comes after. The only command without an answer.
    Save(Vec<Record>),
    List { dir: LocalId, spot: Spot },
    /// What was put aside.
    ListAside,
    Read { id: LocalId, spot: Spot, print: Print },
    MakeFolder { dir: LocalId, spot: Spot, name: Name },
    Move { id: LocalId, from: Spot, dir: LocalId, to: Spot, name: Name },
    PutAside { id: LocalId, from: Spot },
    /// Remove a file that still looks like `print`, or an empty folder.
    Remove { id: LocalId, kind: Kind, spot: Spot, print: Print },
    /// Get a content and keep it beside the tree. `like` is a file here that may already have parts of it.
    Fetch { id: RemoteId, version: u64, content: Content, like: Option<Spot> },
    /// Put a fetched content in its place, instead of `over` if that is still what it was. The new file must not carry
    /// the present as its time of modification: clocks of disks are coarse, and whatever a person writes into it in the
    /// same moment has to show.
    Put { stage: u64, dir: LocalId, spot: Spot, name: Name, over: Option<(LocalId, Print)> },
    Discard { stage: u64 },
    ReadLog { after: u64, wait: bool },
    ReadAll,
    ReadBelow { id: RemoteId },
    /// What became of changes whose answer got lost, or came before the log was read?
    WhatBecameOf { keys: Vec<Arc<str>> },
    CreateFolder { key: Arc<str>, parent: RemoteId, name: Name },
    Upload { key: Arc<str>, from: LocalId, spot: Spot, print: Print, content: Content, goal: Goal },
    MoveThere { key: Arc<str>, id: RemoteId, parent: RemoteId, name: Name, change: u64 },
    /// Only if nothing in it changed after `as_of`.
    Trash { key: Arc<str>, id: RemoteId, as_of: u64 },
}

#[derive(Clone, PartialEq, Debug)]
pub struct Job { pub token: u64, pub command: Command }

#[derive(Clone, PartialEq, Debug)]
pub struct Found { pub name: Name, pub id: LocalId, pub kind: Kind, pub print: Print }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum What { Created, Place, Content, Other }

/// One entry of the log. Without `after` the thing left: it is in the trash, or out of sight.
#[derive(Clone, PartialEq, Debug)]
pub struct Change { pub seq: u64, pub key: Option<Arc<str>>, pub id: RemoteId, pub what: What, pub after: Option<RemoteNode> }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Failure {
    /// It is not there, or not the one that was expected.
    Gone,
    /// The name is taken.
    Taken,
    /// It changed since it was last looked at, or while it was read.
    Changed,
    NotEmpty,
    /// Another program has it.
    Busy,
    /// No room on the disk.
    Full,
    /// The server said no.
    Refused,
    /// Nobody knows whether it happened.
    Network,
    /// The log does not go back that far.
    Expired,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Outcome {
    Listed(Vec<Found>),
    /// `settled` is false if the file changed so recently that another change might not show.
    Content { print: Print, content: Content, settled: bool },
    Placed { id: LocalId, print: Print },
    Done,
    Staged(u64),
    /// The server did it, as this number in the log.
    Accepted { seq: u64 },
    Log { changes: Vec<Change>, position: u64, more: bool, whole: bool },
    All { nodes: Vec<(RemoteId, RemoteNode)>, position: u64, until: u64 },
    Below { nodes: Vec<(RemoteId, RemoteNode)>, until: u64 },
    /// The changes that did happen. The others did not.
    Became(Vec<Change>),
    Failed(Failure),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer { GoOn, PutBack }

#[derive(Clone, PartialEq, Debug)]
pub enum Event {
    Done(u64, Outcome),
    /// Something changed in these folders.
    Noticed(Vec<LocalId>),
    /// The disk could not keep up with telling.
    NoticesLost,
    Answered(Answer),
    Skip(RemoteId, bool),
}

/// The emergency brake was pulled: so many files would be deleted on the server, deleted here, or get a new content.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Asked { pub trash: usize, pub remove: usize, pub overwrite: usize, pub allowed: bool }

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Status {
    pub reading_disk: bool,
    pub reading_server: bool,
    pub offline: bool,
    pub waiting: usize,
    pub running: usize,
    pub problems: Vec<(Node, Problem)>,
    pub asked: Option<Asked>,
}

/// What kind of work something that is not done yet is, for people.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Work {
    /// To the server.
    Upload,
    /// To this computer.
    Download,
    /// Reading a file to know whether, and where to, it has to go.
    Check,
    /// A folder, a new name or place, or a removal.
    Change,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpenState {
    Waiting,
    /// The token of the job that does it.
    Running(u64),
    /// It did not work. The engine tries again later.
    Failed(Failure),
    /// It will not work until a person does something.
    Stuck(Problem),
}

/// Where one file or folder of this disk stands, for a mark next to it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathState {
    /// The same on both sides.
    Synced,
    /// On its way, being read, or not looked at yet.
    Pending,
    /// It did not work, or cannot work until a person does something.
    Problem,
    /// It is never mirrored.
    Excluded,
}

/// What [`Engine::look_up`] found.
#[derive(Clone, PartialEq, Debug)]
pub struct Looked {
    pub state: PathState,
    /// How the server calls it, and the folder it is in there, once both sides know it.
    pub id: Option<RemoteId>,
    pub parent: Option<RemoteId>,
    pub folder: bool,
    /// Of a file: what it looked like when the engine last saw it. Another look on the disk means another change.
    pub print: Option<Print>,
}

/// Something that is not done yet. Only for showing it: the engine does not read this back.
#[derive(Clone, PartialEq, Debug)]
pub struct Open { pub path: String, pub work: Work, pub state: OpenState }

// ------------------------------------------------------------------------------------------------- the engine

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Lane { Disk, Read, Up, Down, Tree }

#[derive(Debug)]
struct Running { command: Command, nodes: Vec<Node>, lane: Option<Lane> }

#[derive(Debug)]
struct Pass { started: Time, left: BTreeSet<LocalId>, disturbed: bool }

#[derive(Debug, Clone, Copy)]
struct Hold { until: Time, position: Option<u64> }

pub struct Engine {
    config: Config,
    state: State,
    unsaved: Vec<Record>,
    next_token: u64,
    running: BTreeMap<u64, Running>,
    ready: Option<Job>,
    /// Done on the server, but the log was not read that far yet.
    settling: BTreeMap<Node, u64>,
    /// Nothing is decided before it is known what became of what was on its way.
    ask_first: bool,
    /// What the log said while a folder was read.
    meanwhile: Vec<Change>,
    holds: BTreeMap<Node, Hold>,
    turns: BTreeMap<Node, u32>,
    /// Fetched and waiting for its place: the node, its version and content, and where the bytes are.
    staged: VecDeque<(RemoteId, u64, Content, u64)>,
    discard: Vec<u64>,
    to_list: BTreeSet<LocalId>,
    /// Could not be read, because they were not where they had been. They are read as soon as they are found again.
    unread: BTreeSet<LocalId>,
    pass: Option<Pass>,
    aside_listed: bool,
    seen_disk: bool,
    missing_since: BTreeMap<LocalId, Time>,
    lost_notices: bool,
    server_quiet_until: Time,
    server_turns: u32,
    disk_quiet_until: Option<Time>,
    /// Something changed since the last plan.
    stale: bool,
    planned_at: Time,
    lanes: BTreeMap<Lane, VecDeque<Node>>,
    problems: Vec<(Node, Problem)>,
    /// Why something is held back, to tell people about it.
    failed: BTreeMap<Node, (Failure, Work)>,
}

impl Engine {
    /// Start from what was stored, or from [`State::new`].
    pub fn new(config: Config, state: State) -> Self {
        let state = State { asked: state.asked.map(|asked| Asked { allowed: false, ..asked }), ..state };
        let ask_first = !state.pending.is_empty();
        let missing = state.local.missing().map(|id| (*id, 0)).collect();
        Engine {
            config, state, unsaved: vec![], next_token: 1, running: BTreeMap::new(), ready: None, settling: BTreeMap::new(), ask_first, meanwhile: vec![], holds: BTreeMap::new(), turns: BTreeMap::new(),
            staged: VecDeque::new(), discard: vec![], to_list: BTreeSet::new(), unread: BTreeSet::new(), pass: None, aside_listed: false, seen_disk: false, missing_since: missing, lost_notices: true,
            server_quiet_until: 0, server_turns: 0, disk_quiet_until: None, stale: true, planned_at: 0, lanes: BTreeMap::new(), problems: vec![], failed: BTreeMap::new(),
        }
    }

    pub fn state(&self) -> &State { &self.state }

    pub fn status(&self) -> Status {
        Status {
            reading_disk: !self.seen_disk,
            reading_server: !self.state.remote.is_whole(),
            offline: self.server_turns > 0,
            waiting: self.lanes.values().map(VecDeque::len).sum::<usize>() + self.staged.len(),
            running: self.running.values().filter(|one| one.lane.is_some()).count(),
            problems: self.problems.clone(),
            asked: self.state.asked.filter(|asked| !asked.allowed),
        }
    }

    /// The files and folders that are not done yet, each path once: what is being done first, then what did not
    /// work, then what waits. At most `limit`.
    pub fn open_work(&self, limit: usize) -> Vec<Open> {
        let mut seen = BTreeSet::new();
        let mut all = Vec::new();
        let mut add = |all: &mut Vec<Open>, node: &Node, work: Work, state: OpenState| {
            if all.len() >= limit { return; }
            let Some(path) = self.path_of(node) else { return };
            if seen.insert(path.clone()) { all.push(Open { path, work, state }); }
        };
        for (token, one) in &self.running {
            let (Some(lane), Some(node)) = (one.lane, one.nodes.first()) else { continue };
            add(&mut all, node, work_of(lane), OpenState::Running(*token));
        }
        for (node, (failure, work)) in &self.failed { add(&mut all, node, *work, OpenState::Failed(*failure)); }
        for (node, problem) in &self.problems { add(&mut all, node, Work::Change, OpenState::Stuck(*problem)); }
        for one in &self.staged { add(&mut all, &Node::There(one.0.clone()), Work::Download, OpenState::Waiting); }
        for lane in [Lane::Up, Lane::Down, Lane::Tree, Lane::Read, Lane::Disk] {
            for node in self.lanes.get(&lane).into_iter().flatten() {
                if all.len() >= limit { return all; }
                add(&mut all, node, work_of(lane), OpenState::Waiting);
            }
        }
        all
    }

    /// What one file or folder of this disk is, for a mark in the file manager. `path` goes from the top of the
    /// mirrored folder, in the names of this disk. Only for showing it: nothing is decided or changed here.
    pub fn look_up(&self, path: &[&str]) -> Looked {
        let none = Looked { state: PathState::Pending, id: None, parent: None, folder: false, print: None };
        if path.iter().any(|name| name::is_ignored(name)) { return Looked { state: PathState::Excluded, ..none }; }
        let mut at = self.state.local.root();
        for name in path {
            // What was not noticed yet is on its way.
            let Some(next) = self.state.local.named(at, name, self.config.folds) else { return none };
            at = next;
        }
        let Some(node) = self.state.local.get(at) else {
            // The top of the mirrored folder itself.
            let state = if self.is_idle() && self.problems.is_empty() && self.failed.is_empty() { PathState::Synced } else if self.problems.is_empty() && self.failed.is_empty() { PathState::Pending } else { PathState::Problem };
            return Looked { state, id: None, parent: None, folder: true, print: None };
        };
        let there = self.state.agreed.of_local(at);
        let folder = node.kind == Kind::Folder;
        let looked = |state| Looked {
            state, folder, print: (!folder).then_some(node.print),
            id: there.cloned(), parent: there.and_then(|id| self.state.remote.get(id)).map(|there| there.parent.clone()),
        };
        // Is `other` this node, or, for a folder, something in it?
        let touches = |other: &Node| {
            let local = match other {
                Node::Here(id) => Some(*id),
                Node::There(id) => self.state.agreed.get(id).map(|known| known.local),
            };
            match (local, other) {
                (Some(local), _) => local == at || (folder && self.state.local.is_within(local, at)),
                // Something the server has and this disk does not have yet.
                (None, Node::There(id)) => folder && there.is_some_and(|mine| self.state.remote.is_within(id, mine) && !self.look().is_skipped(id)),
                _ => false,
            }
        };
        if self.problems.iter().any(|(node, _)| touches(node)) || self.failed.keys().any(touches) { return looked(PathState::Problem); }
        let busy = self.running.values().filter(|one| one.lane.is_some()).any(|one| one.nodes.iter().any(touches))
            || self.lanes.values().flatten().any(touches)
            || self.staged.iter().any(|one| touches(&Node::There(one.0.clone())))
            || self.settling.keys().any(touches)
            // Held back after it did not get through, to be tried again.
            || self.holds.keys().any(touches);
        if busy { return looked(PathState::Pending); }
        if folder { if let Some(state) = self.first_unsettled_below(at) { return looked(state); } }
        match there {
            Some(id) if self.look().step(&Node::There(id.clone())) == Step::Rest => looked(PathState::Synced),
            _ => looked(PathState::Pending),
        }
    }

    /// Is something in this folder not in agreement? The lists of what is to do are only as new as the last plan,
    /// so the folder is also looked through. Not for ever: of a very large one the lists have to do.
    fn first_unsettled_below(&self, folder: LocalId) -> Option<PathState> {
        const LOOKS: usize = 5_000;
        let look = self.look();
        let mut todo = vec![folder];
        let mut looks = 0;
        while let Some(dir) = todo.pop() {
            for (_, child) in self.state.local.children(dir) {
                looks += 1;
                if looks > LOOKS { return None; }
                let Some(there) = self.state.agreed.of_local(child) else { return Some(PathState::Pending) };
                match look.step(&Node::There(there.clone())) {
                    Step::Rest => {}
                    Step::Stuck(_) => return Some(PathState::Problem),
                    _ => return Some(PathState::Pending),
                }
                if self.state.local.is_folder(child) { todo.push(child); }
            }
        }
        None
    }

    /// The way to a node as a person knows it: where it is on this disk, or where the server has it.
    fn path_of(&self, node: &Node) -> Option<String> {
        let here = |id: LocalId| self.state.local.spot(id).filter(|spot| spot.aside.is_none() && !spot.path.is_empty())
            .map(|spot| spot.path.iter().map(|name| &**name).collect::<Vec<_>>().join("/"));
        match node {
            Node::Here(id) => here(*id),
            Node::There(id) => self.state.agreed.get(id).and_then(|known| here(known.local)).or_else(|| self.remote_path(id)),
        }
    }

    /// Where the server has something, from the top of the mirrored folder. `None` if it is not known.
    pub fn remote_path(&self, id: &RemoteId) -> Option<String> {
        let mut names = Vec::new();
        let mut at = id;
        while !at.is_top() {
            let node = self.state.remote.get(at)?;
            names.push(self.config.naming.to_disk(&node.name));
            if names.len() > self.state.remote.len() { return None; }
            at = &node.parent;
        }
        names.reverse();
        (!names.is_empty()).then(|| names.iter().map(|name| &**name).collect::<Vec<_>>().join("/"))
    }

    /// Is there nothing left to do but wait for news?
    pub fn is_idle(&self) -> bool {
        self.seen_disk && self.state.remote.is_whole() && !self.stale && self.pass.is_none() && self.to_list.is_empty() && self.missing_since.is_empty() && self.staged.is_empty() && self.discard.is_empty()
            && self.settling.is_empty() && self.state.pending.is_empty() && self.holds.is_empty() && self.lanes.values().all(VecDeque::is_empty) && self.running.values().all(|one| matches!(one.command, Command::ReadLog { .. }))
    }

    /// What is not in agreement and why nothing happens about it, for a report.
    pub fn explain(&self) -> Vec<String> {
        let nodes = self.state.agreed.iter().map(|(id, _)| Node::There(id.clone()))
            .chain(self.state.local.iter().filter(|(id, _)| self.state.agreed.of_local(**id).is_none()).map(|(id, _)| Node::Here(*id)))
            .chain(self.state.remote.iter().filter(|(id, _)| self.state.agreed.get(id).is_none()).map(|(id, _)| Node::There(id.clone())));
        nodes.map(|node| (self.look().step(&node), node)).filter(|(step, _)| *step != Step::Rest)
            .map(|(step, node)| {
                let (there, here) = match &node { Node::There(id) => (Some(id.clone()), self.state.agreed.get(id).map(|known| known.local)), Node::Here(id) => (None, Some(*id)) };
                format!("{node:?}: {step:?}{}\n      server {:?}\n      disk {:?}\n      agreed {:?}", if self.is_busy(&node) { ", busy" } else { "" },
                    there.as_ref().and_then(|id| self.state.remote.get(id)).map(|one| (&one.parent, &one.name, one.version)), here.and_then(|id| self.state.local.get(id)).map(|one| &one.at),
                    there.as_ref().and_then(|id| self.state.agreed.get(id)).map(|one| (&one.parent, &one.name, one.version, one.local)))
            }).collect()
    }

    fn put(&mut self, record: Record) {
        self.state.apply(record.clone());
        self.unsaved.push(record);
        self.stale = true;
    }

    fn look(&self) -> Look<'_> {
        Look {
            remote: &self.state.remote, local: &self.state.local, agreed: &self.state.agreed, skipped: &self.state.skipped, arriving: &self.state.arriving,
            folds: self.config.folds, naming: self.config.naming, word: &self.config.conflict_word, device: &self.config.device,
        }
    }

    // ------------------------------------------------------------------------------------------- what is next

    /// The next thing to do, or `None` until something happens or [`Engine::wake_at`] has come.
    pub fn next(&mut self, now: Time) -> Option<Job> {
        if let Some(job) = self.ready.take() { return Some(job); }
        self.pass_time(now);
        if let Some((command, nodes, lane)) = self.about_server(now).or_else(|| self.about_disk(now)).or_else(|| self.act(now)) {
            let token = self.next_token;
            self.next_token += 1;
            self.running.insert(token, Running { command: command.clone(), nodes, lane });
            self.ready = Some(Job { token, command });
        }
        // What a job rests on is stored before the job is given out.
        if !self.unsaved.is_empty() { return Some(Job { token: 0, command: Command::Save(std::mem::take(&mut self.unsaved)) }); }
        self.ready.take()
    }

    /// When to ask again even if nothing happens.
    pub fn wake_at(&self) -> Option<Time> {
        let holds = self.holds.values().map(|hold| hold.until);
        let missing = self.missing_since.values().map(|since| since + self.config.quiet);
        let server = (self.server_turns > 0).then_some(self.server_quiet_until);
        let plan = self.stale.then_some(self.planned_at + REPLAN);
        holds.chain(missing).chain(server).chain(plan).chain(self.disk_quiet_until).min()
    }

    fn pass_time(&mut self, now: Time) {
        let position = self.state.remote.position;
        let before = self.holds.len();
        self.holds.retain(|_, hold| now < hold.until && hold.position.is_none_or(|at| at == position));
        if self.holds.len() != before { self.stale = true; }
        if self.disk_quiet_until.is_some_and(|until| now >= until) { self.disk_quiet_until = None; }
        self.believe_missing(now);
    }

    fn is_running(&self, what: impl Fn(&Command) -> bool) -> bool { self.running.values().any(|one| what(&one.command)) }
    fn in_lane(&self, lane: Lane) -> usize { self.running.values().filter(|one| one.lane == Some(lane)).count() }

    fn about_server(&mut self, now: Time) -> Option<(Command, Vec<Node>, Option<Lane>)> {
        if now < self.server_quiet_until || self.is_running(|c| matches!(c, Command::ReadAll)) { return None; }
        let remote = &self.state.remote;
        if remote.until == u64::MAX {
            // Whatever else is asked may still answer with the old tree in mind.
            return if self.is_running(|c| matches!(c, Command::ReadLog { .. } | Command::ReadBelow { .. })) { None } else { Some((Command::ReadAll, vec![], None)) };
        }
        if !self.is_running(|c| matches!(c, Command::ReadBelow { .. })) {
            if let Some(id) = remote.unlisted().find(|id| !self.holds.contains_key(&Node::There((*id).clone()))) { return Some((Command::ReadBelow { id: id.clone() }, vec![], None)); }
        }
        if self.ask_first && remote.is_whole() && !self.is_running(|c| matches!(c, Command::WhatBecameOf { .. })) && self.in_lane(Lane::Tree) + self.in_lane(Lane::Up) == 0 {
            if self.state.pending.is_empty() { self.ask_first = false; } else { return Some((Command::WhatBecameOf { keys: self.state.pending.keys().cloned().collect() }, vec![], None)); }
        }
        if self.is_running(|c| matches!(c, Command::ReadLog { .. })) { return None; }
        let remote = &self.state.remote;
        let wait = self.settling.is_empty() && remote.is_whole() && self.holds.values().all(|hold| hold.position.is_none());
        Some((Command::ReadLog { after: remote.position, wait }, vec![], None))
    }

    fn about_disk(&mut self, now: Time) -> Option<(Command, Vec<Node>, Option<Lane>)> {
        if self.in_lane(Lane::Disk) > 0 || self.disk_quiet_until.is_some() { return None; }
        if !self.aside_listed { return Some((Command::ListAside, vec![], Some(Lane::Disk))); }
        let root = self.state.local.root();
        if self.pass.is_none() && (self.lost_notices || (!self.config.notices && !self.missing_since.is_empty())) {
            self.lost_notices = false;
            self.pass = Some(Pass { started: now, left: BTreeSet::from([root]), disturbed: false });
        }
        loop {
            let dir = self.to_list.pop_first().or_else(|| self.pass.as_mut().and_then(|pass| pass.left.pop_first()))?;
            if let Some(spot) = self.state.local.spot(dir).filter(|_| self.state.local.is_folder(dir)) {
                return Some((Command::List { dir, spot }, vec![], Some(Lane::Disk)));
            }
            if self.state.local.get(dir).is_some() { self.unread.insert(dir); }
            self.end_pass(now);
        }
    }

    // ------------------------------------------------------------------------------------------------- acting

    fn is_busy(&self, node: &Node) -> bool {
        let is = |node: &Node| self.running.values().any(|one| one.nodes.contains(node)) || self.settling.contains_key(node) || self.holds.contains_key(node);
        if is(node) { return true; }
        match node {
            Node::There(id) => self.staged.iter().any(|one| one.0 == *id) || self.state.agreed.get(id).is_some_and(|known| is(&Node::Here(known.local))),
            Node::Here(id) => self.state.agreed.of_local(*id).is_some_and(|there| is(&Node::There(there.clone())) || self.staged.iter().any(|one| one.0 == *there)),
        }
    }

    fn act(&mut self, now: Time) -> Option<(Command, Vec<Node>, Option<Lane>)> {
        if let Some(stage) = self.discard.pop() { return Some((Command::Discard { stage }, vec![], None)); }
        if !self.seen_disk || !self.state.remote.is_whole() || self.ask_first { return None; }
        if let Some(put) = self.put_staged() { return Some(put); }
        loop {
            let online = now >= self.server_quiet_until;
            for lane in [Lane::Disk, Lane::Tree, Lane::Read, Lane::Down, Lane::Up] {
                let room = match lane { Lane::Disk => if self.disk_quiet_until.is_some() { 0 } else { 1 }, Lane::Read => 1, Lane::Tree => 4, Lane::Up => self.config.uploads, Lane::Down => self.config.downloads };
                if self.in_lane(lane) >= room || (!online && matches!(lane, Lane::Tree | Lane::Up | Lane::Down)) { continue; }
                while let Some(node) = self.lanes.get_mut(&lane).and_then(VecDeque::pop_front) {
                    if self.is_busy(&node) { continue; }
                    // The plan is some moments old. What counts is what is so now.
                    match self.look().step(&node) {
                        Step::Do(action) if lane_of(&action) != lane => { self.lanes.entry(lane_of(&action)).or_default().push_back(node); }
                        Step::Do(action) => if let Some((command, nodes)) = self.command(node, action) { return Some((command, nodes, Some(lane))); },
                        Step::Fix(fixes) => self.fix(fixes),
                        _ => {}
                    }
                }
            }
            let empty = self.lanes.values().all(VecDeque::is_empty);
            if !self.stale || !(empty || now >= self.planned_at + REPLAN) { return None; }
            self.plan(now);
        }
    }

    /// Look at everything once. What can be corrected is corrected, what has to be done is put into the lanes.
    fn plan(&mut self, now: Time) {
        self.stale = false;
        self.planned_at = now;
        self.lanes.clear();
        self.problems.clear();
        let state = &self.state;
        let joined = state.agreed.iter().map(|(id, _)| Node::There(id.clone()));
        let here = state.local.iter().filter(|(id, _)| state.agreed.of_local(**id).is_none()).map(|(id, _)| Node::Here(*id));
        let there = state.remote.iter().filter(|(id, _)| state.agreed.get(id).is_none()).map(|(id, _)| Node::There(id.clone()));
        let nodes: Vec<Node> = joined.chain(here).chain(there).collect();
        let mut many = Asked::default();
        for node in nodes {
            match self.look().step(&node) {
                Step::Fix(fixes) => if !self.is_busy(&node) { self.fix(fixes) },
                Step::Stuck(problem) => self.problems.push((node, problem)),
                Step::Do(action) => {
                    match &action {
                        Action::Trash { id } => many.trash += self.state.remote.below(id).iter().filter(|one| self.state.remote.get(one).is_some_and(|node| node.kind == Kind::File)).count(),
                        Action::RemoveHere { id } if self.state.local.get(*id).is_some_and(|node| node.kind == Kind::File) && !self.is_unwanted_here(*id) => many.remove += 1,
                        Action::UploadVersion { .. } => many.overwrite += 1,
                        _ => {}
                    }
                    if !self.is_busy(&node) { self.lanes.entry(lane_of(&action)).or_default().push_back(node); }
                }
                Step::Rest | Step::Wait | Step::WaitFor(..) => {}
            }
        }
        self.brake(many);
        // What has sorted itself out is no failure any more.
        let done: Vec<Node> = self.failed.keys().filter(|node| !self.is_busy(node) && self.look().step(node) == Step::Rest).cloned().collect();
        for node in done { self.failed.remove(&node); }
    }

    /// Stop before very many files are deleted or replaced, until a person says that this is right.
    fn brake(&mut self, many: Asked) {
        let limit = self.config.brake_files.max(self.state.agreed.len() * self.config.brake_share / 100);
        let new = match self.state.asked {
            Some(asked) if asked.allowed => (many.trash + many.remove + many.overwrite > 0).then_some(asked),
            _ => [many.trash, many.remove, many.overwrite].iter().any(|n| *n > limit).then_some(many),
        };
        if new != self.state.asked { let stale = self.stale; self.put(Record::Asked(new)); self.stale = stale; }
    }
    fn is_stopped(&self, action: &Action) -> bool {
        let Some(asked) = self.state.asked.filter(|asked| !asked.allowed) else { return false };
        match action { Action::Trash { .. } => asked.trash > 0, Action::RemoveHere { id } => asked.remove > 0 && !self.is_unwanted_here(*id), Action::UploadVersion { .. } => asked.overwrite > 0, _ => false }
    }

    /// Is this in a folder a person said this computer should not have? Then it leaves because they chose so, and
    /// only what the server has in the very same bytes leaves. Nothing has to be asked about that.
    fn is_unwanted_here(&self, id: LocalId) -> bool { self.state.agreed.of_local(id).is_some_and(|there| self.look().is_skipped(there)) }

    fn fix(&mut self, fixes: Vec<Fix>) {
        for fix in fixes { self.put(match fix { Fix::Agree(id, agreed) => Record::Agree(id, agreed), Fix::Forget(id) => Record::Forget(id) }); }
    }

    /// A name for a change on the server, stored before it is asked for.
    fn key(&mut self, new: Option<Creating>) -> Arc<str> {
        self.put(Record::Counter(self.state.counter + 1));
        let key: Arc<str> = format!("{}:{}", self.config.key, self.state.counter).into();
        self.put(Record::Pending(key.clone(), new));
        key
    }

    fn command(&mut self, node: Node, action: Action) -> Option<(Command, Vec<Node>)> {
        if self.is_stopped(&action) { return None; }
        let local = &self.state.local;
        let both = |id: LocalId| { let mut all = vec![Node::Here(id)]; if let Some(there) = self.state.agreed.of_local(id) { all.push(Node::There(there.clone())); } all };
        let print = |id: LocalId| local.get(id).map(|node| node.print).unwrap_or_default();
        Some(match action {
            Action::MakeFolder { dir, name, .. } => (Command::MakeFolder { dir, spot: local.spot(dir)?, name }, vec![node]),
            Action::Download { id, over, .. } => {
                let there = self.state.remote.get(&id)?;
                let mut nodes = vec![Node::There(id.clone())];
                nodes.extend(over.map(Node::Here));
                (Command::Fetch { version: there.version, content: there.content?, like: over.and_then(|one| local.spot(one)), id }, nodes)
            }
            Action::MoveHere { id, dir, name } => {
                let nodes = both(id);
                if nodes.iter().any(|one| self.is_busy(one)) { return None; }
                (Command::Move { id, from: local.spot(id)?, dir, to: local.spot(dir)?, name }, nodes)
            }
            Action::PutAside { id } => {
                let nodes = both(id);
                if nodes.iter().any(|one| self.is_busy(one)) { return None; }
                (Command::PutAside { id, from: local.spot(id)? }, nodes)
            }
            Action::RemoveHere { id } => (Command::Remove { id, kind: local.get(id)?.kind, spot: local.spot(id)?, print: print(id) }, both(id)),
            Action::Read { id } => (Command::Read { id, spot: local.spot(id)?, print: print(id) }, both(id)),
            Action::CreateFolder { from, parent, name } => {
                let nodes = both(from);
                let key = self.key(Some(Creating { local: from, kind: Kind::Folder }));
                (Command::CreateFolder { key, parent, name }, nodes)
            }
            Action::UploadNew { from, parent, name } => {
                let (nodes, spot, print, content) = (both(from), local.spot(from)?, print(from), local.get(from)?.content?);
                let key = self.key(Some(Creating { local: from, kind: Kind::File }));
                (Command::Upload { key, from, spot, print, content, goal: Goal::New { parent, name } }, nodes)
            }
            Action::UploadVersion { from, id, base } => {
                let (nodes, spot, print, content) = (both(from), local.spot(from)?, print(from), local.get(from)?.content?);
                (Command::Upload { key: self.key(None), from, spot, print, content, goal: Goal::Version { id, base } }, nodes)
            }
            Action::MoveThere { id, parent, name } => {
                let change = self.state.remote.get(&id)?.change;
                let nodes = both(self.state.agreed.get(&id)?.local);
                (Command::MoveThere { key: self.key(None), id, parent, name, change }, nodes)
            }
            Action::Trash { id } => (Command::Trash { key: self.key(None), as_of: self.state.remote.position, id }, vec![node]),
        })
    }

    /// Something was fetched. Does it still belong where it was going to?
    fn put_staged(&mut self) -> Option<(Command, Vec<Node>, Option<Lane>)> {
        if self.in_lane(Lane::Disk) > 0 || self.disk_quiet_until.is_some() { return None; }
        let (id, version, content, stage) = self.staged.pop_front()?;
        self.stale = true;
        let node = Node::There(id.clone());
        let same = self.state.remote.get(&id).is_some_and(|there| there.version == version && there.content == Some(content));
        if same && !self.is_busy(&node) {
            if let Step::Do(Action::Download { dir, name, over, .. }) = self.look().step(&node) {
                if let Some(spot) = self.state.local.spot(dir) {
                    let over = over.and_then(|one| Some((one, self.state.local.get(one)?.print)));
                    let mut nodes = vec![node];
                    nodes.extend(over.map(|(one, _)| Node::Here(one)));
                    self.put(Record::Arriving(id, Some((version, content))));
                    return Some((Command::Put { stage, dir, spot, name, over }, nodes, Some(Lane::Disk)));
                }
            }
        }
        Some((Command::Discard { stage }, vec![], None))
    }

    // ------------------------------------------------------------------------------------------ what came of it

    pub fn handle(&mut self, event: Event, now: Time) {
        match event {
            Event::Done(token, outcome) => if let Some(job) = self.running.remove(&token) { self.stale = true; self.done(job, outcome, now) },
            Event::Noticed(dirs) => { let root = self.state.local.root(); self.to_list.extend(dirs.into_iter().filter(|dir| *dir == root || self.state.local.is_folder(*dir))); }
            Event::NoticesLost => self.lost_notices = true,
            Event::Skip(id, skip) => self.put(Record::Skip(id, skip)),
            Event::Answered(answer) => self.answered(answer),
        }
    }

    fn answered(&mut self, answer: Answer) {
        let Some(asked) = self.state.asked else { return };
        match answer {
            Answer::GoOn => self.put(Record::Asked(Some(Asked { allowed: true, ..asked }))),
            // Whatever would have been deleted or replaced is a stranger to the other side from now on. So it comes
            // back from there, goes there again as something new, or both contents are kept.
            Answer::PutBack => {
                let ids: Vec<RemoteId> = self.state.agreed.iter().map(|(id, _)| id.clone()).collect();
                for id in ids {
                    let gone = match self.look().step(&Node::There(id.clone())) {
                        // What a person chose not to have here stays chosen.
                        Step::Do(Action::RemoveHere { id: here }) if self.is_unwanted_here(here) => continue,
                        Step::Do(Action::Trash { id }) => self.state.remote.below(&id),
                        Step::Do(Action::RemoveHere { .. } | Action::UploadVersion { .. }) => vec![id],
                        _ => continue,
                    };
                    for one in gone { if self.state.agreed.get(&one).is_some() { self.put(Record::Forget(one)); } }
                }
                self.put(Record::Asked(None));
            }
        }
    }

    fn hold(&mut self, nodes: &[Node], now: Time, on_server: bool, failure: Failure, work: Work) {
        let position = on_server.then_some(self.state.remote.position);
        if let Some(node) = nodes.first() { self.failed.insert(node.clone(), (failure, work)); }
        for node in nodes {
            let turns = self.turns.entry(node.clone()).or_insert(0);
            *turns += 1;
            let until = now + (self.config.first_retry << (*turns - 1).min(16)).min(self.config.last_retry);
            self.holds.insert(node.clone(), Hold { until, position });
        }
    }

    fn relist(&mut self, id: LocalId) {
        match self.state.local.get(id).map(|node| &node.at) {
            Some(Whereabouts::In(dir, _)) => { self.to_list.insert(*dir); }
            Some(Whereabouts::Limbo) => self.aside_listed = false,
            _ => { self.to_list.insert(self.state.local.root()); }
        }
    }

    fn done(&mut self, job: Running, outcome: Outcome, now: Time) {
        let remote = matches!(job.command, Command::ReadLog { .. } | Command::ReadAll | Command::ReadBelow { .. } | Command::WhatBecameOf { .. } | Command::Fetch { .. } | Command::CreateFolder { .. } | Command::Upload { .. } | Command::MoveThere { .. } | Command::Trash { .. });
        if outcome == Outcome::Failed(Failure::Network) {
            self.server_quiet_until = now + (self.config.first_retry << self.server_turns.min(16)).min(self.config.last_retry);
            self.server_turns += 1;
            self.ask_first |= matches!(job.command, Command::CreateFolder { .. } | Command::Upload { .. } | Command::MoveThere { .. } | Command::Trash { .. });
            if matches!(job.command, Command::ReadBelow { .. }) { self.meanwhile.clear(); }
            return;
        }
        if remote && !matches!(outcome, Outcome::Failed(Failure::Gone | Failure::Changed | Failure::Busy | Failure::Full)) { self.server_turns = 0; }
        if !matches!(outcome, Outcome::Failed(_)) { for node in &job.nodes { self.turns.remove(node); self.failed.remove(node); } }
        let work = job.lane.map_or(Work::Change, work_of);
        // What failed on this side never reached the server.
        if let (Command::Upload { key, .. }, Outcome::Failed(Failure::Gone | Failure::Changed | Failure::Busy)) = (&job.command, &outcome) { self.put(Record::Settled(key.clone())); }
        match (job.command, outcome) {
            (Command::List { dir, .. }, Outcome::Listed(found)) => { self.listed(dir, found, now); self.end_pass(now); }
            (Command::List { dir, .. }, Outcome::Failed(failure)) => {
                if dir == self.state.local.root() || failure == Failure::Busy {
                    // The whole folder is not there: a disk that was unplugged is not a deletion.
                    self.disk_quiet_until = Some(now + self.config.last_retry.min(self.config.first_retry * 8));
                    self.to_list.insert(dir);
                    if dir == self.state.local.root() { self.seen_disk = false; self.lost_notices = true; self.pass = None; }
                } else {
                    if let Some(pass) = &mut self.pass { pass.disturbed = true; }
                    self.unread.insert(dir);
                    self.relist(dir);
                    self.end_pass(now);
                }
            }
            (Command::ListAside, Outcome::Listed(found)) => self.listed_aside(found, now),
            (Command::Read { id, print, .. }, Outcome::Content { print: new, content, settled }) => {
                let Some(node) = self.state.local.get(id).filter(|node| node.print == print).cloned() else { return };
                self.put(Record::LocalSet(id, LocalNode { print: new, content: settled.then_some(content), ..node }));
                if !settled { self.holds.insert(Node::Here(id), Hold { until: now + self.config.quiet, position: None }); }
            }
            (Command::MakeFolder { dir, name, .. }, Outcome::Placed { id, print }) => {
                self.put(Record::LocalSet(id, LocalNode { kind: Kind::Folder, at: Whereabouts::In(dir, name.clone()), print, content: None }));
                self.to_list.insert(id);
                self.notice_missing(now);
                if let (Some(Node::There(there)), Some(parent)) = (job.nodes.first(), self.state.agreed.of_local(dir).cloned()) {
                    let version = self.state.remote.get(there).map_or(0, |node| node.version);
                    self.put(Record::Agree(there.clone(), Agreed { local: id, kind: Kind::Folder, parent, name: self.config.naming.from_disk(&name), version, content: None }));
                }
            }
            (Command::Put { dir, name, over, .. }, Outcome::Placed { id, print }) => {
                let Some(Node::There(there)) = job.nodes.first().cloned() else { return };
                let Some((version, content)) = self.state.arriving.get(&there).copied() else { return };
                if let Some((old, _)) = over { if old != id { self.put(Record::LocalRemove(old)); } }
                self.put(Record::LocalSet(id, LocalNode { kind: Kind::File, at: Whereabouts::In(dir, name.clone()), print, content: Some(content) }));
                self.notice_missing(now);
                let agreed = match self.state.agreed.get(&there) {
                    Some(known) => Some(Agreed { local: id, version, content: Some(content), ..known.clone() }),
                    None => self.state.agreed.of_local(dir).map(|parent| Agreed { local: id, kind: Kind::File, parent: parent.clone(), name: self.config.naming.from_disk(&name), version, content: Some(content) }),
                };
                if let Some(agreed) = agreed { self.put(Record::Agree(there.clone(), agreed)); }
                self.put(Record::Arriving(there, None));
            }
            (Command::Put { stage, dir, over, .. }, Outcome::Failed(failure)) => {
                self.discard.push(stage);
                self.to_list.insert(dir);
                if let Some((old, _)) = over { self.relist(old); }
                self.hold_if(&job.nodes, failure, now, Work::Download);
            }
            (Command::Move { id, dir, name, .. }, Outcome::Done) => {
                if let Some(node) = self.state.local.get(id).cloned() { self.put(Record::LocalSet(id, LocalNode { at: Whereabouts::In(dir, name), ..node })); self.notice_missing(now); }
            }
            (Command::PutAside { id, .. }, Outcome::Done) => {
                if let Some(node) = self.state.local.get(id).cloned() { self.put(Record::LocalSet(id, LocalNode { at: Whereabouts::Limbo, ..node })); }
                // It may have been written to on the way.
                self.aside_listed = false;
            }
            (Command::Remove { id, .. }, Outcome::Done) => self.put(Record::LocalRemove(id)),
            (Command::Move { id, dir, .. }, Outcome::Failed(failure)) => { self.relist(id); self.to_list.insert(dir); self.hold_if(&job.nodes, failure, now, work); }
            (Command::MakeFolder { dir, .. }, Outcome::Failed(failure)) => { self.to_list.insert(dir); self.relist(dir); self.hold_if(&job.nodes, failure, now, work); }
            (Command::Remove { id, kind, .. }, Outcome::Failed(failure)) => {
                self.relist(id);
                if kind == Kind::Folder { self.to_list.insert(id); }
                self.hold_if(&job.nodes, failure, now, work);
            }
            (Command::PutAside { id, .. } | Command::Read { id, .. } | Command::Upload { from: id, .. }, Outcome::Failed(failure @ (Failure::Gone | Failure::Changed | Failure::Busy))) => {
                self.relist(id);
                // The way to it may be wrong, and not only its last step.
                if failure == Failure::Gone { if let Some(Whereabouts::In(dir, _)) = self.state.local.get(id).map(|node| node.at.clone()) { self.relist(dir); } }
                if failure == Failure::Changed { if let Some(node) = self.state.local.get(id).cloned() { self.put(Record::LocalSet(id, LocalNode { content: None, ..node })); } }
                self.hold_if(&job.nodes, failure, now, work);
            }
            (Command::Fetch { id, version, content, .. }, Outcome::Staged(stage)) => self.staged.push_back((id, version, content, stage)),
            (Command::Fetch { .. }, Outcome::Failed(failure)) => self.hold(&job.nodes, now, true, failure, work),
            (Command::CreateFolder { .. } | Command::Upload { .. } | Command::MoveThere { .. } | Command::Trash { .. }, Outcome::Accepted { seq }) => {
                if seq > self.state.remote.position { for node in job.nodes { self.settling.insert(node, seq); } }
            }
            (Command::CreateFolder { key, .. } | Command::Upload { key, .. } | Command::MoveThere { key, .. } | Command::Trash { key, .. }, Outcome::Failed(failure)) => { self.put(Record::Settled(key)); self.hold(&job.nodes, now, true, failure, work); }
            (Command::WhatBecameOf { keys }, Outcome::Became(changes)) => {
                self.ask_first = false;
                let position = self.state.remote.position;
                for key in keys { if !changes.iter().any(|change| change.key.as_ref() == Some(&key)) { self.put(Record::Settled(key)); } }
                // What the log has not told yet, it will.
                for change in changes { if change.seq <= position { self.did(change); } }
            }
            (Command::ReadLog { after, .. }, Outcome::Log { changes, position, whole, .. }) => {
                if after != self.state.remote.position { return; }
                if !whole { return self.put(Record::RemoteClear); }
                if self.is_running(|c| matches!(c, Command::ReadBelow { .. })) { self.meanwhile.extend(changes.iter().cloned()); }
                for change in changes { if change.seq > after { self.learn(&change); self.did(change); } }
                let until = self.state.remote.until;
                if position != after { self.put(Record::Position { position, until }); }
                self.settling.retain(|_, seq| *seq > position);
            }
            (Command::ReadLog { .. }, Outcome::Failed(Failure::Expired)) => self.put(Record::RemoteClear),
            (Command::ReadAll, Outcome::All { nodes, position, until }) => {
                self.put(Record::RemoteClear);
                for (id, node) in nodes { self.put(Record::RemoteSet(id, node)); }
                self.put(Record::Position { position, until: until.max(position) });
                self.ask_first = !self.state.pending.is_empty();
                self.settling.retain(|_, seq| *seq > position);
            }
            (Command::ReadBelow { id }, Outcome::Below { nodes, until }) => {
                let meanwhile = std::mem::take(&mut self.meanwhile);
                let Some(top) = self.state.remote.get(&id).cloned() else { return };
                self.put(Record::RemoteSet(id, RemoteNode { listed: true, ..top }));
                for (one, node) in nodes { if self.state.remote.get(&one).is_none_or(|known| known.change < node.change || !known.listed) { self.put(Record::RemoteSet(one, node)); } }
                // The log may be further by now than the list was.
                for change in &meanwhile { self.learn(change); }
                let position = self.state.remote.position;
                self.put(Record::Position { position, until: self.state.remote.until.max(until) });
            }
            (Command::ReadBelow { id }, Outcome::Failed(failure)) => { self.meanwhile.clear(); self.hold(&[Node::There(id)], now, true, failure, Work::Change); }
            (_, Outcome::Failed(failure)) => self.hold(&job.nodes, now, false, failure, work),
            _ => {}
        }
    }

    fn hold_if(&mut self, nodes: &[Node], failure: Failure, now: Time, work: Work) {
        // What was only different from what was thought is looked at again at once. The rest needs time.
        let nodes = nodes.to_vec();
        if matches!(failure, Failure::Busy | Failure::Full) || nodes.iter().any(|node| self.turns.get(node).copied().unwrap_or(0) > 0) { self.hold(&nodes, now, false, failure, work); }
        else { for node in nodes { *self.turns.entry(node).or_insert(0) += 1; } }
    }

    // -------------------------------------------------------------------------------------------- the log

    fn is_ours(&self, key: &str) -> bool { key.strip_prefix(&*self.config.key).is_some_and(|rest| rest.starts_with(':')) }

    /// Bring the tree of the server up to date with one change. Hearing of it twice does no harm.
    fn learn(&mut self, change: &Change) {
        let known = self.state.remote.get(&change.id);
        if known.is_some_and(|node| node.change >= change.seq) { return; }
        match &change.after {
            Some(node) if node.parent.is_top() || self.state.remote.get(&node.parent).is_some() => {
                // What is in a folder that comes into view was not told.
                let listed = node.kind == Kind::File || change.what == What::Created || known.is_some_and(|one| one.listed);
                self.put(Record::RemoteSet(change.id.clone(), RemoteNode { change: change.seq, listed, ..node.clone() }));
            }
            _ => if known.is_some() {
                if change.key.as_deref().is_some_and(|key| self.is_ours(key)) { self.forget_thrown(&change.id); }
                self.put(Record::RemoteRemove(change.id.clone()));
            },
        }
    }

    /// What this computer threw away is a stranger from now on. Should it turn up after all, because it had only been
    /// moved, it goes to the server as something new, and is not deleted here as well.
    fn forget_thrown(&mut self, id: &RemoteId) {
        for one in self.state.remote.below(id) { if self.state.agreed.get(&one).is_some() { self.put(Record::Forget(one)); } }
    }

    /// What this computer did itself is agreed on from that moment, whatever happened to it here since.
    fn did(&mut self, change: Change) {
        let Some(key) = change.key.filter(|key| self.is_ours(key)) else { return };
        let Some(new) = self.state.pending.get(&key).cloned() else { return };
        self.put(Record::Settled(key));
        let Some(after) = change.after else { if self.state.agreed.get(&change.id).is_some() { self.put(Record::Forget(change.id)); } return };
        if let Some(one) = new {
            if self.state.agreed.get(&change.id).is_none() && self.state.agreed.of_local(one.local).is_none() {
                self.put(Record::Agree(change.id, Agreed { local: one.local, kind: one.kind, parent: after.parent, name: after.name, version: after.version, content: after.content }));
            }
            return;
        }
        let Some(known) = self.state.agreed.get(&change.id).cloned() else { return };
        match change.what {
            What::Place => self.put(Record::Agree(change.id, Agreed { parent: after.parent, name: after.name, ..known })),
            What::Content => self.put(Record::Agree(change.id, Agreed { version: after.version, content: after.content, ..known })),
            _ => {}
        }
    }

    // ------------------------------------------------------------------------------------------- the disk

    fn listed(&mut self, dir: LocalId, found: Vec<Found>, now: Time) {
        let found: Vec<Found> = found.into_iter().filter(|one| !name::is_ignored(&one.name)).collect();
        let here: BTreeSet<LocalId> = found.iter().map(|one| one.id).collect();
        let before: Vec<LocalId> = self.state.local.children(dir).map(|(_, id)| id).collect();
        for id in before.into_iter().filter(|id| !here.contains(id)) {
            if let Some(node) = self.state.local.get(id).cloned() { self.put(Record::LocalSet(id, LocalNode { at: Whereabouts::Missing, ..node })); }
        }
        for one in found {
            let at = Whereabouts::In(dir, one.name);
            let known = self.state.local.get(one.id).cloned();
            if known.as_ref().is_some_and(|node| node.kind != one.kind) {
                self.put(Record::LocalRemove(one.id));
                if let Some(there) = self.state.agreed.of_local(one.id).cloned() { self.put(Record::Forget(there)); }
            }
            let known = known.filter(|node| node.kind == one.kind);
            if one.kind == Kind::Folder {
                if known.as_ref().is_none_or(|node| node.at != at) || self.unread.remove(&one.id) { self.to_list.insert(one.id); }
                if let Some(pass) = &mut self.pass { pass.left.insert(one.id); }
            }
            let print = if one.kind == Kind::Folder { Print::default() } else { one.print };
            let content = known.as_ref().filter(|node| node.print == print).and_then(|node| node.content);
            let node = LocalNode { kind: one.kind, at, print, content };
            if known.as_ref() != Some(&node) { self.put(Record::LocalSet(one.id, node)); }
        }
        self.notice_missing(now);
    }

    fn listed_aside(&mut self, found: Vec<Found>, now: Time) {
        self.aside_listed = true;
        let here: BTreeSet<LocalId> = found.iter().map(|one| one.id).collect();
        let before: Vec<LocalId> = self.state.local.iter().filter(|(id, node)| node.at == Whereabouts::Limbo && !here.contains(id)).map(|(id, _)| *id).collect();
        for id in before { if let Some(node) = self.state.local.get(id).cloned() { self.put(Record::LocalSet(id, LocalNode { at: Whereabouts::Missing, ..node })); } }
        for one in found {
            let print = if one.kind == Kind::Folder { Print::default() } else { one.print };
            let content = self.state.local.get(one.id).filter(|node| node.print == print).and_then(|node| node.content);
            self.put(Record::LocalSet(one.id, LocalNode { kind: one.kind, at: Whereabouts::Limbo, print, content }));
        }
        self.notice_missing(now);
    }

    fn notice_missing(&mut self, now: Time) {
        let missing: BTreeSet<LocalId> = self.state.local.missing().copied().collect();
        self.missing_since.retain(|id, _| missing.contains(id));
        for id in missing { self.missing_since.entry(id).or_insert(now); }
    }

    /// A pass over the whole disk is over when no folder is left. What was missing before it began, and was not met
    /// since, is gone. What disappeared while it ran may have moved behind its back, so it takes another one.
    fn end_pass(&mut self, now: Time) {
        if !self.pass.as_ref().is_some_and(|pass| pass.left.is_empty()) { return; }
        let pass = self.pass.take().expect("just looked");
        self.notice_missing(now);
        let gone: Vec<LocalId> = self.missing_since.iter().filter(|(_, since)| **since < pass.started).map(|(id, _)| *id).collect();
        if !pass.disturbed { for id in gone { self.missing_since.remove(&id); self.put(Record::LocalRemove(id)); } }
        if pass.disturbed || (!self.missing_since.is_empty() && !(self.config.notices && !self.lost_notices && self.seen_disk)) { self.lost_notices = true; }
        self.seen_disk = true;
        self.stale = true;
    }

    /// Where the disk tells about every change, a while without news is enough.
    fn believe_missing(&mut self, now: Time) {
        if self.missing_since.is_empty() || !self.config.notices || self.lost_notices || self.pass.is_some() || !self.to_list.is_empty() || !self.seen_disk { return; }
        // The folder it went to may be the one that is being read right now.
        if self.is_running(|c| matches!(c, Command::List { .. })) { return; }
        let gone: Vec<LocalId> = self.missing_since.iter().filter(|(_, since)| now >= *since + self.config.quiet).map(|(id, _)| *id).collect();
        for id in gone { self.missing_since.remove(&id); self.put(Record::LocalRemove(id)); }
    }
}

/// A plan is made anew after this long, even if the last one is not done yet.
const REPLAN: Time = 2_000;

fn work_of(lane: Lane) -> Work {
    match lane { Lane::Up => Work::Upload, Lane::Down => Work::Download, Lane::Read => Work::Check, Lane::Disk | Lane::Tree => Work::Change }
}

fn lane_of(action: &Action) -> Lane {
    match action {
        Action::MakeFolder { .. } | Action::MoveHere { .. } | Action::PutAside { .. } | Action::RemoveHere { .. } => Lane::Disk,
        Action::Read { .. } => Lane::Read,
        Action::Download { .. } => Lane::Down,
        Action::UploadNew { .. } | Action::UploadVersion { .. } => Lane::Up,
        Action::CreateFolder { .. } | Action::MoveThere { .. } | Action::Trash { .. } => Lane::Tree,
    }
}
