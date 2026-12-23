//! One run: computers, a server, and people who write, move and delete while everything else goes wrong.
//!
//! What has to be true, whatever happened:
//! 1. In the end every computer and the server have the same files.
//! 2. What a person wrote and nobody deleted or replaced is still there.
//! 3. The engine never takes a content from a disk that the server does not have.
//! 4. Someone who works alone, or after everything has come to rest, never finds a copy or a changed disk.

use crate::chance::Chance;
use crate::disk::Disk;
use crate::server::{Server, Walk, SPACE};
use ottili_files_sync::name::{Name, Naming};
use ottili_files_sync::{Answer, Command, Config, Content, Engine, Event, Failure, Job, Kind, LocalId, Outcome, RemoteId, State};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Everybody at once, with crashes and a bad network.
    Wild,
    /// One computer and nobody else.
    Alone,
    /// One after the other. In between everything comes to rest.
    Turns,
}

#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub mode: Mode,
    pub computers: usize,
    pub steps: usize,
    /// Folders that some computers should not have.
    pub skip: bool,
    /// Folders where people may only look, and files that are not given out for a while.
    pub lock: bool,
    /// The emergency brake is set to a handful of files.
    pub brake: bool,
    /// Files that are in use, and full disks.
    pub trouble: bool,
    pub talk: bool,
}

impl Plan {
    /// Different runs need different worlds. The number decides.
    pub fn of(seed: u64) -> Plan {
        let mut chance = Chance::new(seed ^ 0xABCD);
        let mode = match chance.below(10) { 0 => Mode::Alone, 1 => Mode::Turns, _ => Mode::Wild };
        let wild = mode == Mode::Wild;
        let large = chance.percent(2) && mode != Mode::Turns;
        Plan {
            mode, computers: if mode == Mode::Alone { 1 } else { 1 + chance.below(if large { 5 } else { 3 }) }, steps: if large { 2000 } else { 40 + chance.below(400) },
            skip: wild && chance.percent(25), lock: wild && chance.percent(25), brake: wild && chance.percent(25), trouble: chance.percent(30), talk: false,
        }
    }
}

pub(crate) struct Flying { pub(crate) job: Job, walk: Option<Walk>, outcome: Option<Outcome>, sent: Option<Content> }

pub(crate) struct Computer { name: String, pub(crate) engine: Option<Engine>, pub(crate) stored: State, pub(crate) disk: Disk, pub(crate) flying: Vec<Flying>, pub(crate) online: bool, pub(crate) config: Config, view: u64 }

pub(crate) struct World { chance: Chance, pub(crate) server: Server, pub(crate) computers: Vec<Computer>, pub(crate) now: u64, next_content: u64, owed: BTreeSet<[u8; 32]>, plan: Plan, reuse: bool }

const NAMES: [&str; 14] = ["a", "A", "b", "c", "d.txt", "D.txt", "e.txt", "caf\u{e9}", "cafe\u{301}", "notes.md", "x", "y", "f.txt", "dir"];

pub(crate) fn digest(n: u64) -> [u8; 32] { let mut all = [0; 32]; all[..8].copy_from_slice(&n.to_le_bytes()); all }

/// Do one run. `Err` says what is wrong.
pub fn run(seed: u64, plan: Plan) -> Result<(), String> { World::new(seed, plan).live().map_err(|why| format!("seed {seed}: {why}")) }

impl World {
    pub(crate) fn new(seed: u64, plan: Plan) -> World {
        let mut chance = Chance::new(seed);
        let computers = (0..plan.computers).map(|n| {
            let folds = chance.percent(30);
            let notices = chance.percent(60);
            let config = Config {
                key: format!("pc{n}").into(), device: format!("PC{n}").into(), conflict_word: "conflict copy".into(), naming: Naming::Unix, folds, notices, quiet: 60,
                uploads: 1 + chance.below(3), downloads: 1 + chance.below(3), brake_files: if plan.brake { 2 } else { 1_000_000 }, brake_share: if plan.brake { 10 } else { 100 }, first_retry: 20, last_retry: 400,
            };
            Computer::new(config)
        }).collect();
        let reuse = chance.percent(50);
        World { chance, server: Server::new(), computers, now: 1000, next_content: 0, owed: BTreeSet::new(), plan, reuse }
    }
}

impl Computer {
    pub(crate) fn new(config: Config) -> Computer {
        let stored = State::new(Disk::root());
        Computer { name: config.device.to_string(), engine: Some(Engine::new(config.clone(), stored.clone())), stored, disk: Disk::new(config.folds), flying: vec![], online: true, config, view: 0 }
    }
}

impl World {
    fn say(&self, text: impl FnOnce() -> String) { if self.plan.talk { println!("{:>7} {}", self.now, text()); } }

    fn live(&mut self) -> Result<(), String> {
        // The space has to be on the disks before anybody can put something into it.
        self.rest()?;
        let mut before = BTreeMap::new();
        for _ in 0..self.plan.steps {
            let at = self.chance.below(self.computers.len());
            match self.plan.mode {
                Mode::Turns => { if self.chance.percent(30) && self.computers.len() > 1 { self.web(); } else { self.person(at); } self.rest()?; }
                Mode::Alone => match self.chance.below(100) { 0..15 => self.person(at), 15..17 => self.crash(at), _ => self.work(at)? },
                Mode::Wild => match self.chance.below(100) {
                    0..12 => self.person(at),
                    12..18 => self.web(),
                    18..20 => self.crash(at),
                    22..24 if self.plan.skip => self.choose_folders(at),
                    24..26 if self.plan.lock => self.rights(),
                    20..22 => { let online = &mut self.computers[at].online; *online = !*online; }
                    _ => self.work(at)?,
                },
            }
        }
        if self.plan.mode == Mode::Alone { before = self.computers[0].disk.picture(); }
        self.server.unlock_all();
        self.server.give_out_all();
        self.rest()?;
        self.check(&before)
    }

    // ------------------------------------------------------------------------------------------------ the engines

    /// A small piece of work of one computer, in no particular order.
    pub(crate) fn work(&mut self, at: usize) -> Result<(), String> {
        self.now += self.chance.below(12) as u64;
        let now = self.now;
        self.computers[at].disk.now = now;
        match self.chance.below(10) {
            0..5 => self.pull(at),
            5 => self.tell(at),
            _ => { let n = self.computers[at].flying.len(); if n > 0 { let one = self.chance.below(n); self.advance(at, one)?; } }
        }
        Ok(())
    }

    pub(crate) fn tell(&mut self, at: usize) {
        let lose = self.chance.percent(3);
        let computer = &mut self.computers[at];
        let Some(engine) = &mut computer.engine else { return };
        if computer.disk.notices.is_empty() || !computer.config.notices { return; }
        let all: Vec<LocalId> = computer.disk.notices.drain(..).collect();
        engine.handle(if lose { Event::NoticesLost } else { Event::Noticed(all) }, self.now);
    }

    pub(crate) fn pull(&mut self, at: usize) {
        let now = self.now;
        let computer = &mut self.computers[at];
        let Some(engine) = &mut computer.engine else { computer.engine = Some(Engine::new(computer.config.clone(), computer.stored.clone())); return };
        // Without news from the disk, the caller asks for a pass every now and then.
        if !computer.config.notices && engine.is_idle() && !computer.disk.notices.is_empty() { computer.disk.notices.clear(); engine.handle(Event::NoticesLost, now); }
        if self.plan.brake && engine.status().asked.is_some() {
            // Somebody looks at the question, sooner or later.
            if self.chance.percent(10) { let answer = if self.chance.percent(50) { Answer::GoOn } else { Answer::PutBack }; if self.plan.talk { println!("{now:>7} {} is told {answer:?}", computer.name); } engine.handle(Event::Answered(answer), now); return; }
        }
        let Some(job) = engine.next(now) else { return };
        if let Command::Save(records) = job.command { for record in records { computer.stored.apply(record); } return; }
        if self.plan.talk { println!("{:>7} {} asks {:?}", now, computer.name, job.command); }
        computer.flying.push(Flying { job, walk: None, outcome: None, sent: None });
    }

    /// Something that is on its way gets a step further.
    pub(crate) fn advance(&mut self, at: usize, one: usize) -> Result<(), String> {
        let wild = self.plan.mode == Mode::Wild;
        let (lost, late, small) = (wild && self.chance.percent(4), wild && self.chance.percent(4), 1 + self.chance.below(8));
        let now = self.now;
        let computer = &mut self.computers[at];
        if computer.flying[one].outcome.is_some() {
            let flying = computer.flying.remove(one);
            let Some(engine) = &mut computer.engine else { return Ok(()) };
            engine.handle(Event::Done(flying.job.token, flying.outcome.expect("just looked")), now);
            return Ok(());
        }
        let trouble = self.plan.trouble && self.chance.percent(5);
        let (disk, server) = (&mut computer.disk, &mut self.server);
        let flying = &mut computer.flying[one];
        let on_server = matches!(flying.job.command, Command::Fetch { .. } | Command::ReadLog { .. } | Command::ReadAll | Command::ReadBelow { .. } | Command::WhatBecameOf { .. } | Command::CreateFolder { .. } | Command::Upload { .. } | Command::MoveThere { .. } | Command::Trash { .. });
        if on_server && (!computer.online || lost) { flying.outcome = Some(Outcome::Failed(Failure::Network)); return Ok(()); }
        let outcome = match &flying.job.command {
            Command::Save(_) => return Ok(()),
            Command::List { dir, spot } => disk.list(*dir, spot),
            Command::ListAside => disk.list_aside(),
            Command::Read { .. } | Command::Upload { .. } if trouble && flying.sent.is_none() => Outcome::Failed(Failure::Busy),
            Command::Put { .. } | Command::MakeFolder { .. } if trouble => Outcome::Failed(Failure::Full),
            Command::Remove { .. } | Command::Move { .. } if trouble => Outcome::Failed(Failure::Busy),
            Command::Read { id, spot, print } => disk.read(*id, spot, *print),
            Command::MakeFolder { dir, spot, name } => disk.make_folder(*dir, spot, name),
            Command::Move { id, from, dir, to, name } => disk.rename(*id, from, *dir, to, name),
            Command::PutAside { id, from } => disk.put_aside(*id, from),
            Command::Remove { id, kind, spot, print } => disk.remove(*id, *kind, spot, *print),
            Command::Put { stage, dir, spot, name, over } => disk.put(*stage, *dir, spot, name, *over),
            Command::Discard { stage } => { disk.discard(*stage); Outcome::Done }
            Command::Fetch { id, version, content, .. } => match server.fetch(id, *version, *content) { Ok(content) => disk.stage(content), Err(failure) => Outcome::Failed(failure) },
            Command::ReadLog { .. } if computer.view != server.view => Outcome::Log { changes: vec![], position: 0, more: false, whole: false },
            Command::ReadLog { after, wait } => { if *wait && *after == server.head() { return Ok(()); } server.read_log(*after, small) }
            Command::ReadAll | Command::ReadBelow { .. } => {
                if flying.walk.is_none() {
                    if matches!(flying.job.command, Command::ReadAll) { computer.view = server.view; }
                    match server.begin_walk(if let Command::ReadBelow { id } = &flying.job.command { Some(id) } else { None }) { Ok(walk) => flying.walk = Some(walk), Err(failure) => { flying.outcome = Some(Outcome::Failed(failure)); return Ok(()); } }
                }
                match server.go_on(flying.walk.as_mut().expect("just begun")) { Some(outcome) => outcome, None => return Ok(()) }
            }
            Command::WhatBecameOf { keys } => server.what_became_of(keys),
            Command::CreateFolder { key, parent, name } => server.create_folder(key, parent, name),
            Command::Upload { key, from, spot, print, content, goal } => match flying.sent {
                // First it is read, later it arrives.
                None => match disk.read(*from, spot, *print) {
                    Outcome::Content { content: read, .. } if read == *content => { flying.sent = Some(read); return Ok(()); }
                    Outcome::Content { .. } => Outcome::Failed(Failure::Changed),
                    failed => failed,
                },
                Some(content) => server.upload(key, goal, content),
            },
            Command::MoveThere { key, id, parent, name, change } => server.move_there(key, id, parent, name, *change),
            Command::Trash { key, id, as_of } => server.trash(key, id, *as_of),
        };
        if self.plan.talk { println!("{:>7} {} gets {:?}{}", now, computer.name, outcome, if on_server && late { ", but the answer is lost" } else { "" }); }
        for content in std::mem::take(&mut disk.taken) { if !server.ever.contains(&content.digest) { return Err(format!("{} took content {} from the disk, and the server does not have it", computer.name, content.digest[0])); } }
        flying.outcome = Some(if on_server && late { Outcome::Failed(Failure::Network) } else { outcome });
        Ok(())
    }

    pub(crate) fn crash(&mut self, at: usize) {
        let computer = &mut self.computers[at];
        computer.engine = None;
        computer.flying.clear();
        computer.disk.forget_stages();
        let name = computer.name.clone();
        self.say(|| format!("{name} CRASHES"));
    }

    /// Everybody is online and nobody touches anything until all is done.
    pub(crate) fn rest(&mut self) -> Result<(), String> {
        for computer in &mut self.computers { computer.online = true; }
        let wild = std::mem::replace(&mut self.plan.mode, Mode::Turns);
        let mut quiet = 0;
        for _ in 0..200_000 {
            let mut done = true;
            for at in 0..self.computers.len() {
                self.work(at)?;
                let head = self.server.head();
                let computer = &self.computers[at];
                done &= computer.view == self.server.view && computer.disk.notices.is_empty() && computer.engine.as_ref().is_some_and(|engine| engine.is_idle() && engine.state().remote.position == head)
                    && computer.flying.iter().all(|one| matches!(one.job.command, Command::ReadLog { .. }) && one.outcome.is_none());
            }
            quiet = if done { quiet + 1 } else { 0 };
            if quiet > 20 { self.plan.mode = wild; return Ok(()); }
        }
        let mut why = String::from("it does not come to rest");
        for computer in &self.computers {
            let Some(engine) = &computer.engine else { continue };
            let status = engine.status();
            why += &format!("\n  {}: {:?}, flying {:?}", computer.name, status, computer.flying.iter().map(|one| &one.job.command).collect::<Vec<_>>());
            for one in engine.explain() { why += &format!("\n    {one}"); }
        }
        Err(why + &self.pictures())
    }

    // ------------------------------------------------------------------------------------------------- the people

    fn new_content(&mut self) -> Content {
        self.next_content += 1;
        let content = Content { digest: digest(self.next_content), size: 1 + self.next_content % 3 };
        self.owed.insert(content.digest);
        content
    }
    fn name(&mut self) -> Name { (*self.chance.pick(&NAMES).expect("not empty")).into() }
    fn gone(&mut self, contents: Vec<Content>) { for one in contents { self.owed.remove(&one.digest); } }

    /// Somebody does something in the folder on their computer.
    fn person(&mut self, at: usize) {
        self.now += self.chance.below(30) as u64;
        let (now, reuse, name) = (self.now, self.reuse, self.name());
        self.computers[at].disk.now = now;
        let visible = self.computers[at].disk.visible();
        // The top belongs to the spaces. People work inside of them.
        let Some(space) = visible.iter().find(|(_, node)| &*node.name == "Files" && node.kind == Kind::Folder && node.parent == Disk::root().0).map(|(id, _)| *id) else { return };
        let inside: Vec<_> = visible.into_iter().filter(|(id, _)| *id != space).collect();
        let mut folders: Vec<u64> = inside.iter().filter(|(_, node)| node.kind == Kind::Folder).map(|(id, _)| *id).collect();
        folders.push(space);
        let files: Vec<u64> = inside.iter().filter(|(_, node)| node.kind == Kind::File).map(|(id, _)| *id).collect();
        let dir = *self.chance.pick(&folders).expect("the space is there");
        let who = self.computers[at].name.clone();
        let any = self.chance.pick(&inside).map(|(id, node)| (*id, node.clone()));
        let file = self.chance.pick(&files).copied();
        let talk = self.plan.talk;
        let tell = |text: String| if talk { println!("{now:>7} {who}: {text}") };
        match self.chance.below(100) {
            0..25 => if self.computers[at].disk.is_free(dir, &name) { let content = self.new_content(); tell(format!("writes {name} in {dir}, content {}", content.digest[0])); self.computers[at].disk.create(dir, name, Some(content), reuse); },
            25..37 => if self.computers[at].disk.is_free(dir, &name) { tell(format!("makes the folder {name} in {dir}")); self.computers[at].disk.create(dir, name, None, reuse); },
            37..52 => if let Some(id) = file {
                let old = self.computers[at].disk.content(id);
                let content = self.new_content();
                tell(format!("changes {id} to content {}", content.digest[0]));
                self.gone(old.into_iter().collect());
                self.computers[at].disk.write(id, content);
            },
            // Many programs write a new file and put it in the place of the old one.
            52..58 => if let Some(id) = file {
                let (parent, name) = { let all = self.computers[at].disk.visible(); let node = &all.iter().find(|(one, _)| *one == id).expect("just seen").1; (node.parent, node.name.clone()) };
                let content = self.new_content();
                tell(format!("saves {id} anew as content {}", content.digest[0]));
                let old = self.computers[at].disk.delete(id);
                self.gone(old);
                self.computers[at].disk.create(parent, name, Some(content), reuse);
            },
            58..78 => if let Some((id, node)) = any {
                let to = if self.chance.percent(50) { node.parent } else { dir };
                let name = if self.chance.percent(60) { name } else { node.name };
                if self.computers[at].disk.take_to(id, to, name.clone()) { tell(format!("moves {id} to {name} in {to}")); }
            },
            // One file over another.
            78..81 => if let (Some(id), Some((other, node))) = (file, any) {
                if other != id && node.kind == Kind::File { tell(format!("moves {id} over {other}")); let old = self.computers[at].disk.delete(other); self.gone(old); self.computers[at].disk.take_to(id, node.parent, node.name); }
            },
            81..84 => if inside.len() > 1 {
                let (a, b) = (self.chance.pick(&inside).expect("two").0, self.chance.pick(&inside).expect("two").0);
                let below = |x: u64, y: u64| { let mut at = x; loop { if at == y { return true; } match inside.iter().find(|(id, _)| *id == at) { Some((_, node)) => at = node.parent, None => return false } } };
                if !below(a, b) && !below(b, a) { tell(format!("swaps {a} and {b}")); self.computers[at].disk.swap(a, b); }
            },
            // The same content in two places.
            84..87 => if let Some(id) = file { if self.computers[at].disk.is_free(dir, &name) { let content = self.computers[at].disk.content(id).expect("a file"); tell(format!("copies {id} to {name} in {dir}")); self.computers[at].disk.create(dir, name, Some(content), reuse); } },
            _ => if let Some((id, _)) = any { tell(format!("deletes {id}")); let old = self.computers[at].disk.delete(id); self.gone(old); },
        }
    }

    /// Somebody decides which folders a computer should have.
    fn choose_folders(&mut self, at: usize) {
        let folders: Vec<RemoteId> = self.server.visible().into_iter().filter(|(_, node)| node.kind == Kind::Folder).map(|(id, _)| id).collect();
        let Some(id) = self.chance.pick(&folders).cloned() else { return };
        let skip = self.chance.percent(60);
        let computer = &mut self.computers[at];
        if self.plan.talk { println!("{:>7} {} should{} have {id:?}", self.now, computer.name, if skip { " not" } else { "" }); }
        if let Some(engine) = &mut computer.engine { engine.handle(Event::Skip(id, skip), self.now); }
    }

    /// Somebody changes who may do what, or a file is checked again.
    fn rights(&mut self) {
        let visible = self.server.visible();
        let Some((id, node)) = self.chance.pick(&visible).cloned() else { return };
        let on = self.chance.percent(50);
        if self.plan.talk { println!("{:>7} {id:?} is {}{}", self.now, if on { "" } else { "not " }, if node.kind == Kind::Folder { "locked" } else { "held back" }); }
        if node.kind == Kind::Folder { self.server.lock(&id, on); } else { self.server.hold(&id, on); }
    }

    /// Somebody does something in the web app.
    fn web(&mut self) {
        let name = self.name();
        let visible = self.server.visible();
        let mut folders: Vec<RemoteId> = visible.iter().filter(|(_, node)| node.kind == Kind::Folder).map(|(id, _)| id.clone()).collect();
        folders.push(SPACE.into());
        let dir = self.chance.pick(&folders).expect("the space").clone();
        let any = self.chance.pick(&visible).cloned();
        match self.chance.below(100) {
            0..25 => { let content = self.new_content(); if !self.server.web_create(&dir, &name, Some(content)) { self.owed.remove(&content.digest); } }
            25..35 => { self.server.web_create(&dir, &name, None); }
            35..50 => if let Some((id, node)) = any { if node.kind == Kind::File { let content = self.new_content(); self.gone(node.versions.last().copied().into_iter().collect()); self.server.web_write(&id, content); } },
            50..78 => if let Some((id, node)) = any { let name = if self.chance.percent(50) { name } else { node.name }; self.server.web_place(&id, &dir, &name); },
            78..92 => if let Some((id, _)) = any { let gone = self.server.web_trash(&id); self.gone(gone); },
            _ => { let trashed = self.server.trashed(); if let Some(id) = self.chance.pick(&trashed).cloned() { self.server.web_restore(&id); } }
        }
        if self.plan.talk { println!("{:>7} web: {:?}", self.now, match self.server.read_log(self.server.head().saturating_sub(1), 1) { Outcome::Log { changes, .. } => changes, _ => vec![] }); }
    }

    // --------------------------------------------------------------------------------------------------- the end

    pub(crate) fn pictures(&self) -> String {
        let show = |all: &BTreeMap<String, Option<Content>>| all.iter().map(|(path, content)| format!("\n    {path}{}", content.map_or(String::new(), |c| format!(" = {}", c.digest[0])))).collect::<String>();
        let mut text = format!("\n  server:{}", show(&self.server.picture(&BTreeSet::new())));
        for computer in &self.computers { text += &format!("\n  {}:{}", computer.name, show(&computer.disk.picture())); }
        text
    }

    fn check(&self, before: &BTreeMap<String, Option<Content>>) -> Result<(), String> {
        let there = self.server.picture(&BTreeSet::new());
        for computer in &self.computers {
            let skipped = computer.engine.as_ref().map(|engine| engine.state().skipped.clone()).unwrap_or_default();
            if computer.disk.picture() != self.server.picture(&skipped) { return Err(format!("{} and the server differ{}\n  {}", computer.name, self.pictures(), computer.engine.as_ref().map(|engine| engine.explain().join("\n  ")).unwrap_or_default())); }
            if !computer.disk.aside_is_empty() { return Err(format!("something is still put aside on {}", computer.name)); }
            let engine = computer.engine.as_ref().expect("at rest");
            if engine.state() != &computer.stored { return Err(format!("{} stored something else than it knows", computer.name)); }
            let mut again = State::new(Disk::root());
            for record in engine.state().records() { again.apply(record); }
            if &again != engine.state() { return Err(format!("{}: the state cannot be made again from its records", computer.name)); }
        }
        let live: BTreeSet<[u8; 32]> = there.values().flatten().map(|content| content.digest).collect();
        if let Some(lost) = self.owed.iter().find(|one| !live.contains(*one)) { return Err(format!("content {} is lost{}", lost[0], self.pictures())); }
        if self.plan.mode != Mode::Wild { if let Some(copy) = there.keys().find(|path| path.contains("conflict copy") ) { if self.computers.iter().all(|one| one.config.folds) { return Err(format!("a copy that nobody needed: {copy}{}", self.pictures())); } } }
        if self.plan.mode == Mode::Alone && self.computers[0].config.folds && *before != there { return Err(format!("the disk of the only person changed: {before:?}{}", self.pictures())); }
        Ok(())
    }
}
