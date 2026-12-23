//! What to do about one node, from the three trees alone.
//!
//! The rules in short:
//! - What only one side changed is done on the other side.
//! - A changed content always beats a deletion, whichever side it is on.
//! - Two different contents are both kept. The one of the server keeps the name, the one of this disk becomes a copy.
//! - If both sides moved or renamed the same thing differently, it goes where the server has it.
//! - Nothing is taken from the disk that the server does not have.

use crate::name::{self, Name, Naming};
use crate::trees::{Agreed, AgreedTree, Content, Kind, Local, LocalId, LocalNode, Remote, RemoteId, RemoteNode, Whereabouts};
use std::collections::{BTreeMap, BTreeSet};

/// A node, by the name one of the sides has for it.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Node { There(RemoteId), Here(LocalId) }

/// A correction of what is known. It touches neither server nor disk.
#[derive(Clone, PartialEq, Debug)]
pub enum Fix {
    /// They are the same.
    Agree(RemoteId, Agreed),
    /// They have nothing to do with each other any more.
    Forget(RemoteId),
}

#[derive(Clone, PartialEq, Debug)]
pub enum Action {
    // on the disk
    MakeFolder { id: RemoteId, dir: LocalId, name: Name },
    /// Get the content of a file and put it in its place, instead of `over` if there is something to replace.
    Download { id: RemoteId, dir: LocalId, name: Name, over: Option<LocalId> },
    MoveHere { id: LocalId, dir: LocalId, name: Name },
    /// Put aside, because two things want each other's place.
    PutAside { id: LocalId },
    RemoveHere { id: LocalId },
    /// Read a file to know its content.
    Read { id: LocalId },
    // on the server
    CreateFolder { from: LocalId, parent: RemoteId, name: Name },
    UploadNew { from: LocalId, parent: RemoteId, name: Name },
    UploadVersion { from: LocalId, id: RemoteId, base: u64 },
    MoveThere { id: RemoteId, parent: RemoteId, name: Name },
    Trash { id: RemoteId },
}

/// Why something stays different. A person has to look at it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Problem {
    /// The server cannot take this name.
    Name,
    /// The person may look at this place but not change it.
    ReadOnly,
    /// The server does not give out this file: it is still being checked, or is not safe.
    NotServed,
}

/// What a waiting node needs from the other one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    /// To be there on both sides.
    Exists,
    /// To go away, or to be decided on first.
    Leaves,
    /// The name it has on the server.
    NameThere,
    /// The place it has on the disk.
    PlaceHere,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Step {
    /// Nothing to do.
    Rest,
    /// The disk has to be looked at again first.
    Wait,
    /// Another node has to do something first.
    WaitFor(Node, Why),
    Fix(Vec<Fix>),
    Do(Action),
    Stuck(Problem),
}

pub struct Look<'a> {
    pub remote: &'a Remote,
    pub local: &'a Local,
    pub agreed: &'a AgreedTree,
    /// Folders of the server that this computer should not have.
    pub skipped: &'a BTreeSet<RemoteId>,
    /// What was about to be put in place when the engine last stopped.
    pub arriving: &'a BTreeMap<RemoteId, (u64, Content)>,
    /// Does the disk take `a` and `A` for the same name?
    pub folds: bool,
    pub naming: Naming,
    pub word: &'a str,
    pub device: &'a str,
}

/// Where something should be on both sides.
struct Target { parent: RemoteId, name: Name }
enum Aim { At(Target), Step(Step) }

/// Longer chains of things that wait for each other are not looked at. The next plan sees a shorter one.
const DEPTH: usize = 1_000;

impl Look<'_> {
    pub fn step(&self, node: &Node) -> Step {
        let step = self.alone(node);
        let Step::WaitFor(next, why) = &step else { return step };
        // Whoever waits for something that waits for it in the end would wait for ever. One of them has to step aside.
        let begin = self.same(node);
        let mut chain = vec![(self.same(next), *why)];
        loop {
            let last = &chain[chain.len() - 1].0;
            if *last == begin { break; }
            if chain.len() > DEPTH || chain[..chain.len() - 1].iter().any(|(one, _)| one == last) { return step; }
            let Step::WaitFor(next, why) = self.alone(last) else { return step };
            chain.push((self.same(&next), why));
        }
        chain.iter().filter_map(|(one, why)| self.step_aside(one, *why).map(|action| (one, action))).min_by(|a, b| a.0.cmp(b.0)).map_or(step, |(_, action)| Step::Do(action))
    }

    /// The same node has two names once both sides know it.
    fn same(&self, node: &Node) -> Node { match node { Node::Here(id) => self.there(*id).map_or(node.clone(), |there| Node::There(there.clone())), _ => node.clone() } }

    fn step_aside(&self, node: &Node, why: Why) -> Option<Action> {
        let Node::There(id) = node else { return None };
        let known = self.agreed.get(id)?;
        match why {
            Why::NameThere => {
                let there = self.remote.get(id).filter(|there| !there.fixed && there.writable)?;
                Some(Action::MoveThere { id: id.clone(), parent: there.parent.clone(), name: self.way_name(&there.parent, id) })
            }
            Why::PlaceHere => self.local.get(known.local).filter(|here| matches!(here.at, Whereabouts::In(..))).map(|_| Action::PutAside { id: known.local }),
            _ => None,
        }
    }

    fn alone(&self, node: &Node) -> Step {
        match node {
            Node::There(id) if self.agreed.get(id).is_some() => self.joined(id),
            Node::There(id) => self.only_there(id),
            Node::Here(id) => match self.agreed.of_local(*id) { Some(there) => self.joined(there), None => self.only_here(*id) },
        }
    }

    pub(crate) fn is_skipped(&self, id: &RemoteId) -> bool { !self.skipped.is_empty() && self.skipped.iter().any(|one| self.remote.is_within(id, one)) }
    fn there(&self, id: LocalId) -> Option<&RemoteId> { self.agreed.of_local(id) }
    fn on_disk(&self, name: &Name) -> Name { self.naming.to_disk(name) }

    /// A name for a copy that neither side has yet.
    fn copy_name(&self, dir: LocalId, name: &Name) -> Name {
        let plain = self.naming.from_disk(name);
        let parent = self.there(dir);
        (1..).map(|n| name::conflict(&plain, self.word, self.device, n))
            .find(|new| self.local.named(dir, &self.on_disk(new), true).is_none() && parent.is_none_or(|p| self.remote.named(p, new).is_none()))
            .expect("numbers do not end")
    }
    fn rename_copy(&self, id: LocalId, dir: LocalId, name: &Name) -> Step {
        Step::Do(Action::MoveHere { id, dir, name: self.on_disk(&self.copy_name(dir, name)) })
    }

    // ------------------------------------------------------------------------------- known to both sides

    fn joined(&self, id: &RemoteId) -> Step {
        let agreed = self.agreed.get(id).expect("asked for a joined node");
        let there = self.remote.get(id);
        let here = self.local.get(agreed.local);
        if here.is_some_and(|node| node.at == Whereabouts::Missing) { return Step::Wait; }
        if id.is_top() { return Step::Rest; }
        match (there, here) {
            (None, None) => Step::Fix(vec![Fix::Forget(id.clone())]),
            (None, Some(node)) => self.gone_there(id, agreed, node),
            (Some(node), None) => self.gone_here(id, agreed, node),
            (Some(there), Some(here)) => self.on_both(id, agreed, there, here),
        }
    }

    fn gone_there(&self, id: &RemoteId, agreed: &Agreed, here: &LocalNode) -> Step {
        match here.kind {
            Kind::File => match here.content {
                None => Step::Do(Action::Read { id: agreed.local }),
                Some(content) if Some(content) == agreed.content => Step::Do(Action::RemoveHere { id: agreed.local }),
                // Somebody worked on it here. It is a new file now.
                Some(_) => Step::Fix(vec![Fix::Forget(id.clone())]),
            },
            Kind::Folder => {
                if !self.local.has_children(agreed.local) { return Step::Do(Action::RemoveHere { id: agreed.local }); }
                // With something of its own in it, the folder has to be made again. Everything else leaves first.
                let mut first = None;
                for (_, child) in self.local.children(agreed.local) {
                    let Some(there) = self.there(child) else { return Step::Fix(vec![Fix::Forget(id.clone())]) };
                    first = first.or(Some(there));
                }
                Step::WaitFor(Node::There(first.expect("it has children").clone()), Why::Leaves)
            }
        }
    }

    fn gone_here(&self, id: &RemoteId, agreed: &Agreed, there: &RemoteNode) -> Step {
        if there.fixed || self.is_skipped(id) { return Step::Fix(vec![Fix::Forget(id.clone())]); }
        // Many programs save by writing a new file and putting it in the place of the old one.
        if let Some(dir) = self.agreed.get(&agreed.parent).map(|parent| parent.local) {
            if let Some(new) = self.local.named(dir, &self.on_disk(&agreed.name), self.folds) {
                if self.there(new).is_none() && self.local.get(new).is_some_and(|node| node.kind == agreed.kind) {
                    return Step::Fix(vec![Fix::Agree(id.clone(), Agreed { local: new, ..agreed.clone() })]);
                }
            }
        }
        if !there.writable { return Step::Fix(self.forget_below(id)); }
        let moved = there.parent != agreed.parent || there.name != agreed.name;
        if moved { return Step::Fix(self.forget_below(id)); }
        if agreed.kind == Kind::File {
            if there.content != agreed.content { return Step::Fix(vec![Fix::Forget(id.clone())]); }
        } else {
            for one in self.remote.below(id).into_iter().skip(1) {
                let node = self.remote.get(&one).expect("just listed");
                let Some(known) = self.agreed.get(&one) else { return Step::Fix(vec![Fix::Forget(id.clone())]) };
                match self.local.get(known.local) {
                    None if node.kind == Kind::File && node.content != known.content => return Step::Fix(vec![Fix::Forget(id.clone())]),
                    None => {}
                    // It is somewhere else here and leaves the folder first, unless somebody just put it in there.
                    Some(here) if here.at == Whereabouts::Limbo || node.parent != known.parent => return Step::Fix(vec![Fix::Forget(id.clone())]),
                    Some(here) if here.at == Whereabouts::Missing => return Step::Wait,
                    Some(_) => return Step::WaitFor(Node::There(one), Why::Leaves),
                }
            }
        }
        // With a whole folder gone, it is one deletion and not many.
        let above = self.agreed.get(&there.parent);
        if !there.parent.is_top() && above.is_some_and(|parent| self.local.get(parent.local).is_none()) && self.remote.get(&there.parent).is_some_and(|parent| !parent.fixed) { return Step::WaitFor(Node::There(there.parent.clone()), Why::Leaves); }
        Step::Do(Action::Trash { id: id.clone() })
    }

    /// Bring a folder back with everything that was deleted with it.
    fn forget_below(&self, id: &RemoteId) -> Vec<Fix> {
        self.remote.below(id).into_iter().filter(|one| self.agreed.get(one).is_some_and(|known| self.local.get(known.local).is_none())).map(Fix::Forget).collect()
    }

    /// Where both sides should have it. Does not ask whether the place is free.
    fn aim(&self, id: &RemoteId, agreed: &Agreed, there: &RemoteNode, here: &LocalNode) -> Aim {
        let as_there = || Target { parent: there.parent.clone(), name: there.name.clone() };
        let Whereabouts::In(dir, disk_name) = &here.at else { return Aim::At(as_there()) };
        if there.fixed || !there.writable { return Aim::At(as_there()); }
        let parent = if there.parent != agreed.parent { there.parent.clone() } else {
            match self.there(*dir) {
                Some(parent) if *parent == agreed.parent => there.parent.clone(),
                // Moved into a new folder, which the server has to learn about first.
                None => return Aim::Step(Step::WaitFor(Node::Here(*dir), Why::Exists)),
                Some(parent) => match self.remote.get(parent) {
                    // Moved into a folder that somebody deleted meanwhile. It is needed again.
                    None => return Aim::Step(Step::Fix(vec![Fix::Forget(parent.clone())])),
                    // Both sides together would put two folders into each other, or it may not be put there.
                    Some(node) if !node.writable || parent.is_top() || self.remote.is_within(parent, id) => there.parent.clone(),
                    Some(_) => parent.clone(),
                },
            }
        };
        let name = if there.name != agreed.name || *disk_name == self.on_disk(&agreed.name) { there.name.clone() } else {
            let new = self.naming.from_disk(disk_name);
            if !name::is_valid(&new) { return Aim::Step(Step::Stuck(Problem::Name)); }
            new
        };
        Aim::At(Target { parent, name })
    }

    /// Where a joined node will be on the server when it is done, if that can be said.
    fn will_be(&self, id: &RemoteId) -> Option<Target> {
        let agreed = self.agreed.get(id)?;
        match self.aim(id, agreed, self.remote.get(id)?, self.local.get(agreed.local)?) { Aim::At(target) => Some(target), Aim::Step(_) => None }
    }

    fn on_both(&self, id: &RemoteId, agreed: &Agreed, there: &RemoteNode, here: &LocalNode) -> Step {
        let target = match self.aim(id, agreed, there, here) { Aim::At(target) => target, Aim::Step(step) => return step };
        if target.parent != there.parent || target.name != there.name {
            return self.move_there(id, here, agreed.local, target);
        }
        // From here on the server has it in the right place. What this computer should not have needs none here.
        let skipped = self.is_skipped(id);
        if !skipped {
            let Some(dir) = self.agreed.get(&there.parent).map(|parent| parent.local) else { return Step::WaitFor(Node::There(there.parent.clone()), Why::Exists) };
            let disk_name = self.on_disk(&there.name);
            if here.at != Whereabouts::In(dir, disk_name.clone()) { return self.move_here(agreed.local, &there.parent, dir, disk_name); }
            if there.parent != agreed.parent || there.name != agreed.name {
                return Step::Fix(vec![Fix::Agree(id.clone(), Agreed { parent: there.parent.clone(), name: there.name.clone(), ..agreed.clone() })]);
            }
        }
        if here.kind == Kind::Folder {
            return if skipped && !self.local.has_children(agreed.local) { Step::Do(Action::RemoveHere { id: agreed.local }) } else { Step::Rest };
        }
        let Some(content) = here.content else { return Step::Do(Action::Read { id: agreed.local }) };
        let Some(served) = there.content else { return Step::Stuck(Problem::NotServed) };
        if content == served {
            if agreed.version != there.version || agreed.content != there.content {
                return Step::Fix(vec![Fix::Agree(id.clone(), Agreed { version: there.version, content: there.content, ..agreed.clone() })]);
            }
            return if skipped { Step::Do(Action::RemoveHere { id: agreed.local }) } else { Step::Rest };
        }
        if agreed.content == Some(served) {
            return if there.writable { Step::Do(Action::UploadVersion { from: agreed.local, id: id.clone(), base: there.version }) } else { Step::Stuck(Problem::ReadOnly) };
        }
        if agreed.content == Some(content) {
            if skipped { return Step::Do(Action::RemoveHere { id: agreed.local }); }
            let Whereabouts::In(dir, name) = here.at.clone() else { return Step::Wait };
            return Step::Do(Action::Download { id: id.clone(), dir, name, over: Some(agreed.local) });
        }
        if let Some((version, _)) = self.arriving.get(id).filter(|(_, arrived)| *arrived == content) {
            return Step::Fix(vec![Fix::Agree(id.clone(), Agreed { version: *version, content: Some(content), ..agreed.clone() })]);
        }
        // Both sides wrote something else. From now on these are two files.
        Step::Fix(vec![Fix::Forget(id.clone())])
    }

    fn move_there(&self, id: &RemoteId, here: &LocalNode, local: LocalId, target: Target) -> Step {
        let go = |name: Name| Step::Do(Action::MoveThere { id: id.clone(), parent: target.parent.clone(), name });
        let Some(other) = self.remote.named(&target.parent, &target.name).filter(|other| *other != id) else { return go(target.name.clone()) };
        let Whereabouts::In(dir, disk_name) = &here.at else { return Step::Wait };
        let Some(known) = self.agreed.get(other) else { return self.rename_copy(local, *dir, disk_name) };
        if self.local.get(known.local).is_some_and(|node| node.at == Whereabouts::Missing) { return Step::Wait; }
        // Does the other one stay where it is? Then this one has to look for another name.
        let stays = self.will_be(other).is_some_and(|next| next.parent == target.parent && name::key(&next.name) == name::key(&target.name));
        if stays {
            // If it was renamed there, a new name here would not change where it wants to go.
            if name::key(&self.naming.from_disk(disk_name)) != name::key(&target.name) { return go(self.copy_name(*dir, disk_name)); }
            self.rename_copy(local, *dir, disk_name)
        } else { Step::WaitFor(Node::There(other.clone()), Why::NameThere) }
    }

    /// A name for the moment in which two things change places on the server.
    fn way_name(&self, parent: &RemoteId, id: &RemoteId) -> Name {
        (0..).map(|n| Name::from(format!(".~swap-{n}-{}", id.0))).find(|name| self.remote.named(parent, name).is_none()).expect("numbers do not end")
    }

    fn move_here(&self, id: LocalId, parent: &RemoteId, dir: LocalId, name: Name) -> Step {
        if self.local.spot(dir).is_none() { return if self.local.get(dir).is_none() { Step::WaitFor(Node::There(parent.clone()), Why::Exists) } else { Step::Wait }; }
        // It cannot go into itself. What is between the two and does not belong there has to leave first.
        if self.local.is_within(dir, id) {
            let mut at = dir;
            while at != id {
                let Some(Whereabouts::In(above, _)) = self.local.get(at).map(|node| &node.at) else { return Step::Wait };
                if let Some(there) = self.there(at) {
                    if self.remote.get(there).is_some_and(|node| self.agreed.get(&node.parent).is_none_or(|known| known.local != *above)) { return Step::WaitFor(Node::There(there.clone()), Why::PlaceHere); }
                }
                at = *above;
            }
            return Step::Wait;
        }
        let Some(other) = self.local.named(dir, &name, self.folds).filter(|other| *other != id) else { return Step::Do(Action::MoveHere { id, dir, name }) };
        match self.there(other) { Some(there) => Step::WaitFor(Node::There(there.clone()), Why::PlaceHere), None => self.rename_copy(other, dir, &self.local_name(other)) }
    }

    fn local_name(&self, id: LocalId) -> Name {
        match self.local.get(id).map(|node| &node.at) { Some(Whereabouts::In(_, name)) => name.clone(), _ => "".into() }
    }

    // ----------------------------------------------------------------------------------- only on the disk

    fn only_here(&self, id: LocalId) -> Step {
        let Some(node) = self.local.get(id) else { return Step::Rest };
        let Whereabouts::In(dir, disk_name) = &node.at else {
            if node.at == Whereabouts::Missing { return Step::Wait; }
            // Put aside, then deleted on the server, and yet with something of its own in it: it comes back at the top.
            let home = self.remote.iter().find(|(id, node)| node.fixed && node.writable && self.agreed.get(id).is_some());
            let Some(dir) = home.and_then(|(id, _)| self.agreed.get(id)).map(|known| known.local) else { return Step::Wait };
            return Step::Do(Action::MoveHere { id, dir, name: self.on_disk(&self.copy_name(dir, &"Files".into())) });
        };
        let Some(parent) = self.there(*dir) else { return Step::WaitFor(Node::Here(*dir), Why::Exists) };
        // The top holds the spaces and is nothing the server lists itself.
        let folder = self.remote.get(parent);
        if folder.is_none() && !parent.is_top() { return Step::Fix(vec![Fix::Forget(parent.clone())]); }
        let name = self.naming.from_disk(disk_name);
        if !name::is_valid(&name) { return Step::Stuck(Problem::Name); }
        if let Some(other) = self.remote.named(parent, &name) {
            let Some(known) = self.agreed.get(other) else {
                // This computer should not have the other one, so the two must not become one.
                return if self.is_skipped(other) { self.rename_copy(id, *dir, disk_name) } else { self.meet(id, node, *dir, disk_name, parent, other) };
            };
            return match self.local.get(known.local).map(|node| &node.at) {
                // On this disk `a` and `A` are two files, on the server they would be one.
                Some(Whereabouts::In(at, as_)) if at == dir && name::key(&self.naming.from_disk(as_)) == name::key(&name) => self.rename_copy(id, *dir, disk_name),
                Some(Whereabouts::Missing) => Step::Wait,
                _ => Step::WaitFor(Node::There(other.clone()), Why::NameThere),
            };
        }
        // Nothing can be made at the top, only a folder that is a space's can be taken up as such (above).
        if !folder.is_some_and(|folder| folder.writable) { return Step::Stuck(Problem::ReadOnly); }
        if !self.folds {
            let key = name::key(&name);
            let first = self.local.children(*dir).filter(|(other, one)| *one != id && self.there(*one).is_none() && name::key(&self.naming.from_disk(other)) == key).map(|(other, _)| other).min();
            if first.is_some_and(|other| other < disk_name) { return self.rename_copy(id, *dir, disk_name); }
        }
        match node.kind {
            Kind::Folder => Step::Do(Action::CreateFolder { from: id, parent: parent.clone(), name }),
            Kind::File if node.content.is_none() => Step::Do(Action::Read { id }),
            Kind::File => Step::Do(Action::UploadNew { from: id, parent: parent.clone(), name }),
        }
    }

    /// Something new here and something new there have the same name.
    fn meet(&self, id: LocalId, node: &LocalNode, dir: LocalId, disk_name: &Name, parent: &RemoteId, other: &RemoteId) -> Step {
        let there = self.remote.get(other).expect("just found by its name");
        let same = |version: u64, content: Option<Content>| Step::Fix(vec![Fix::Agree(other.clone(), Agreed { local: id, kind: node.kind, parent: parent.clone(), name: there.name.clone(), version, content })]);
        match (node.kind, there.kind) {
            (Kind::Folder, Kind::Folder) => same(there.version, None),
            (Kind::File, Kind::File) if node.content.is_none() => Step::Do(Action::Read { id }),
            (Kind::File, Kind::File) if node.content == there.content => same(there.version, there.content),
            (Kind::File, Kind::File) if self.arriving.get(other).is_some_and(|(_, arrived)| Some(*arrived) == node.content) => same(self.arriving[other].0, node.content),
            _ => self.rename_copy(id, dir, disk_name),
        }
    }

    // --------------------------------------------------------------------------------- only on the server

    fn only_there(&self, id: &RemoteId) -> Step {
        let Some(node) = self.remote.get(id) else { return Step::Rest };
        if self.is_skipped(id) { return Step::Rest; }
        let Some(dir) = self.agreed.get(&node.parent).map(|parent| parent.local) else { return Step::WaitFor(Node::There(node.parent.clone()), Why::Exists) };
        if self.local.spot(dir).is_none() { return if self.local.get(dir).is_none() { Step::WaitFor(Node::There(node.parent.clone()), Why::Exists) } else { Step::Wait }; }
        let name = self.on_disk(&node.name);
        // Whoever has the name here goes first: it is on its way out, or it becomes a copy.
        if let Some(other) = self.local.named(dir, &name, self.folds) { return Step::WaitFor(Node::Here(other), Why::PlaceHere); }
        match (node.kind, node.content) {
            (Kind::Folder, _) => Step::Do(Action::MakeFolder { id: id.clone(), dir, name }),
            (Kind::File, Some(_)) => Step::Do(Action::Download { id: id.clone(), dir, name, over: None }),
            (Kind::File, None) => Step::Stuck(Problem::NotServed),
        }
    }
}
