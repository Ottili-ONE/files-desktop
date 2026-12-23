//! A world in which the test decides what happens, instead of chance. Every kind of mistake the simulator ever found
//! is told again this way in `tests/found.rs`, so that it stays a test however the simulator changes.

use crate::disk::Disk;
use crate::server::SPACE;
use crate::world::{digest, Computer, Mode, Plan, World};
use ottili_files_sync::{Command, Config, Content, Event, Kind, PathState, RemoteId, Status};
use std::collections::BTreeSet;

pub struct Story { world: World, contents: u64 }

impl Story {
    /// So many computers at rest, each with its own idea of a file name and of a disk.
    pub fn new(computers: usize, change: impl Fn(usize, &mut Config)) -> Story {
        let plan = Plan { mode: Mode::Turns, computers, steps: 0, skip: false, lock: false, brake: false, trouble: false, talk: std::env::var_os("TALK").is_some() };
        let mut world = World::new(1, plan);
        for (n, one) in world.computers.iter_mut().enumerate() {
            let mut config = Config { folds: false, notices: true, ..one.config.clone() };
            change(n, &mut config);
            *one = Computer::new(config);
        }
        let mut story = Story { world, contents: 0 };
        story.rest();
        story
    }

    pub fn content(&mut self) -> Content { self.contents += 1; Content { digest: digest(self.contents), size: 1 + self.contents % 3 } }

    // ---------------------------------------------------------------------------------------------- people

    fn now(&mut self, at: usize) -> &mut Disk {
        self.world.now += 40;
        let now = self.world.now;
        let disk = &mut self.world.computers[at].disk;
        disk.now = now;
        disk
    }
    fn find(&self, at: usize, path: &str) -> u64 {
        let disk = &self.world.computers[at].disk;
        let start = disk.at(Disk::root().0, "Files").expect("the space is on the disk");
        path.split('/').filter(|part| !part.is_empty()).fold(start, |dir, name| disk.at(dir, name).unwrap_or_else(|| panic!("no {path} on the disk")))
    }
    fn split(path: &str) -> (&str, &str) { path.rsplit_once('/').unwrap_or(("", path)) }

    pub fn write(&mut self, at: usize, path: &str) -> Content {
        let content = self.content();
        let (dir, name) = Self::split(path);
        let dir = self.find(at, dir);
        let disk = self.now(at);
        match disk.at(dir, name) { Some(id) => disk.write(id, content), None => { disk.create(dir, name.into(), Some(content), false); } }
        content
    }
    pub fn folder(&mut self, at: usize, path: &str) { let (dir, name) = Self::split(path); let dir = self.find(at, dir); self.now(at).create(dir, name.into(), None, false); }
    pub fn take(&mut self, at: usize, from: &str, to: &str) {
        let (dir, name) = Self::split(to);
        let (id, dir) = (self.find(at, from), self.find(at, dir));
        assert!(self.now(at).take_to(id, dir, name.into()), "{from} cannot go to {to}");
    }
    pub fn swap(&mut self, at: usize, a: &str, b: &str) { let (a, b) = (self.find(at, a), self.find(at, b)); self.now(at).swap(a, b); }
    pub fn delete(&mut self, at: usize, path: &str) { let id = self.find(at, path); self.now(at).delete(id); }
    /// Write into a file without the clock of the disk moving on.
    pub fn write_at_once(&mut self, at: usize, path: &str) -> Content { let content = self.content(); let id = self.find(at, path); let now = self.world.now; let disk = &mut self.world.computers[at].disk; disk.now = now; disk.write(id, content); content }

    fn there(&self, path: &str) -> RemoteId {
        let all = self.world.server.visible();
        path.split('/').filter(|part| !part.is_empty()).fold(SPACE.into(), |dir, name| all.iter().find(|(_, node)| node.parent == dir && &*node.name == name).unwrap_or_else(|| panic!("no {path} on the server")).0.clone())
    }
    pub fn web_write(&mut self, path: &str) -> Content {
        let content = self.content();
        let (dir, name) = Self::split(path);
        let dir = self.there(dir);
        let old = self.world.server.visible().into_iter().find(|(_, node)| node.parent == dir && &*node.name == name);
        match old { Some((id, _)) => self.world.server.web_write(&id, content), None => assert!(self.world.server.web_create(&dir, &name.into(), Some(content))) }
        content
    }
    pub fn web_folder(&mut self, path: &str) { let (dir, name) = Self::split(path); let dir = self.there(dir); assert!(self.world.server.web_create(&dir, &name.into(), None)); }
    pub fn web_take(&mut self, from: &str, to: &str) { let (dir, name) = Self::split(to); let (id, dir) = (self.there(from), self.there(dir)); assert!(self.world.server.web_place(&id, &dir, &name.into())); }
    pub fn web_trash(&mut self, path: &str) { let id = self.there(path); self.world.server.web_trash(&id); }
    pub fn web_restore_all(&mut self) { for id in self.world.server.trashed() { self.world.server.web_restore(&id); } }
    pub fn lock(&mut self, path: &str, lock: bool) { let id = self.there(path); self.world.server.lock(&id, lock); }
    pub fn hold(&mut self, path: &str, hold: bool) { let id = self.there(path); self.world.server.hold(&id, hold); }

    // ------------------------------------------------------------------------------------------- computers

    pub fn online(&mut self, at: usize, online: bool) { self.world.computers[at].online = online; }
    pub fn crash(&mut self, at: usize) { self.world.crash(at); }
    /// Everything the computer remembered is gone, its files are not: a reset, a folder that was moved, a folder
    /// that an earlier version of the app filled.
    pub fn forget(&mut self, at: usize) {
        self.world.crash(at);
        self.world.computers[at].stored = ottili_files_sync::State::new(Disk::root());
    }
    pub fn tell(&mut self, at: usize, event: Event) { let now = self.world.now; self.world.computers[at].engine.as_mut().expect("it runs").handle(event, now); }
    pub fn skip(&mut self, at: usize, path: &str, skip: bool) { let id = self.there(path); self.tell(at, Event::Skip(id, skip)); }
    /// What the file manager would show next to this. The path is below the space.
    pub fn look(&self, at: usize, path: &str) -> PathState {
        let names: Vec<&str> = std::iter::once("Files").chain(path.split('/').filter(|part| !part.is_empty())).collect();
        self.world.computers[at].engine.as_ref().expect("it runs").look_up(&names).state
    }
    pub fn status(&self, at: usize) -> Status { self.world.computers[at].engine.as_ref().expect("it runs").status() }

    /// So many small steps of one computer.
    pub fn work(&mut self, at: usize, steps: usize) { for _ in 0..steps { self.world.work(at).unwrap_or_else(|why| panic!("{why}")); } }
    /// Until this computer asked for something like this. It has not happened yet.
    pub fn until(&mut self, at: usize, like: impl Fn(&Command) -> bool) {
        for _ in 0..20_000 {
            if self.world.computers[at].flying.iter().any(|one| like(&one.job.command)) { return; }
            self.work(at, 1);
        }
        panic!("it never asked for that{}", self.world.pictures());
    }
    /// Until all is done and everybody has the same.
    pub fn rest(&mut self) -> &mut Self {
        self.world.rest().unwrap_or_else(|why| panic!("{why}"));
        for one in &self.world.computers {
            let engine = one.engine.as_ref().expect("at rest");
            assert_eq!(one.disk.picture(), self.world.server.picture(&engine.state().skipped), "{} differs{}\n{}", one.config.device, self.world.pictures(), engine.explain().join("\n"));
            assert!(one.disk.aside_is_empty(), "something is still put aside");
            assert!(engine.state() == &one.stored, "it stored something else than it knows");
        }
        self
    }

    // ------------------------------------------------------------------------------------------- questions

    /// `path = number of the content`, or only the path for a folder, without the space itself.
    fn show(all: std::collections::BTreeMap<String, Option<Content>>) -> Vec<String> {
        all.into_iter().filter_map(|(path, content)| Some(match content { Some(one) => format!("{} = {}", path.strip_prefix("/Files/")?, one.digest[0]), None => path.strip_prefix("/Files/")?.to_string() })).collect()
    }
    pub fn server(&self) -> Vec<String> { Self::show(self.world.server.picture(&BTreeSet::new())) }
    pub fn disk(&self, at: usize) -> Vec<String> { Self::show(self.world.computers[at].disk.picture()) }
    pub fn is_on_server(&self, content: Content) -> bool { self.world.server.visible().iter().any(|(_, node)| node.kind == Kind::File && node.versions.last() == Some(&content)) }
}
