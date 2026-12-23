//! The server, as the engine sees it. It is reached through the web app of Ottili Files, with the token of this
//! computer. Whatever can be done twice carries the key of the engine, so that doing it again does no harm.

use base64::Engine as _;
use ottili_files_sync::name::key as name_key;
use ottili_files_sync::{Change, Content, Digest, Failure, Goal, Kind, Outcome, RemoteId, RemoteNode, What};
use reqwest::blocking::{Body, Client, RequestBuilder};
use serde_json::{json, Map, Value};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Up to this size a file goes up in one call.
const INLINE: u64 = 4 * 1024 * 1024;
const WAIT_SECONDS: u64 = 25;

pub struct Server {
    http: Client,
    base: String,
    token: String,
    /// What this computer may see, as of the last time the whole tree was read.
    view: Mutex<String>,
    /// The session ended. Nothing works until somebody signs in again.
    pub signed_out: AtomicBool,
    /// Bytes per second, 0 for no limit.
    pub up_limit: AtomicU64,
    pub down_limit: AtomicU64,
    /// What spaces are called here, by id.
    pub space_names: BTreeMap<String, String>,
}

thread_local! { static REFUSAL: RefCell<Option<String>> = const { RefCell::new(None) }; }

/// Why the server said no to the last request of this thread, in its own word, to tell a person.
pub fn take_refusal() -> Option<String> { REFUSAL.with(|r| r.borrow_mut().take()) }
fn note_refusal(reason: &str) { if !reason.is_empty() { REFUSAL.with(|r| *r.borrow_mut() = Some(reason.to_string())); } }

/// Holds a stream to a number of bytes per second, and counts what went through.
struct Slow<T> { inner: T, limit: u64, began: Instant, moved: u64, count: Arc<AtomicU64> }
impl<T> Slow<T> {
    fn new(inner: T, limit: &AtomicU64, count: Arc<AtomicU64>) -> Self { Slow { inner, limit: limit.load(Ordering::Relaxed), began: Instant::now(), moved: 0, count } }
    fn pace(&mut self, n: usize) {
        self.moved += n as u64;
        self.count.fetch_add(n as u64, Ordering::Relaxed);
        if self.limit == 0 { return; }
        let due = Duration::from_secs_f64(self.moved as f64 / self.limit as f64);
        if let Some(wait) = due.checked_sub(self.began.elapsed()) { std::thread::sleep(wait); }
    }
}
impl<T: Read> Read for Slow<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = buf.len().min(64 * 1024);
        let n = self.inner.read(&mut buf[..most])?;
        self.pace(n);
        Ok(n)
    }
}

fn text(v: &Value, k: &str) -> Option<String> { v.get(k)?.as_str().map(str::to_string) }
fn number(v: &Value, k: &str) -> u64 { v.get(k).and_then(Value::as_u64).unwrap_or(0) }
pub fn digest_text(digest: &Digest) -> String { format!("sha256:{}", hex::encode(digest)) }
fn digest_of(v: &Value) -> Option<Content> {
    let digest: Digest = hex::decode(v.get("digest")?.as_str()?.strip_prefix("sha256:")?).ok()?.try_into().ok()?;
    Some(Content { digest, size: v.get("byte_size")?.as_u64()? })
}
fn may_write(role: Option<&str>) -> bool { matches!(role, Some("editor" | "manager")) }

/// Which failure a refusal of the server is for the engine.
fn refused(status: u16, reason: &str) -> Failure {
    match reason {
        "file_name_taken" | "folder_name_taken" => Failure::Taken,
        "entry_changed" | "version_conflict" | "file_not_writable" | "entry_in_trash" | "idempotency_mismatch" => Failure::Changed,
        "folder_not_found" | "file_not_found" | "entry_not_found" | "space_not_found" | "version_not_found" => Failure::Gone,
        "cursor_expired" => Failure::Expired,
        "files_busy" | "store_unavailable" => Failure::Network,
        _ if status >= 500 || status == 408 || status == 401 => Failure::Network,
        _ => Failure::Refused,
    }
}

/// A content that a file of the server has. A folder has none; a file that is being checked has none yet.
fn content_of(v: &Value, kind: Kind) -> Option<Content> {
    if kind != Kind::File || v.get("state").and_then(Value::as_str).is_some_and(|s| s != "available") { return None; }
    digest_of(v)
}

/// The spaces and what is in them. What hangs in no space that is mirrored is left out.
fn reachable(nodes: Vec<(RemoteId, RemoteNode)>, from: &[RemoteId]) -> Vec<(RemoteId, RemoteNode)> {
    let mut children: BTreeMap<RemoteId, Vec<usize>> = BTreeMap::new();
    for (at, (_, node)) in nodes.iter().enumerate() { children.entry(node.parent.clone()).or_default().push(at); }
    let mut open: Vec<RemoteId> = from.to_vec();
    let mut seen = BTreeSet::new();
    while let Some(dir) = open.pop() {
        for &at in children.get(&dir).map(Vec::as_slice).unwrap_or_default() {
            if seen.insert(at) && nodes[at].1.kind == Kind::Folder { open.push(nodes[at].0.clone()); }
        }
    }
    let roots: BTreeSet<&RemoteId> = from.iter().collect();
    nodes.into_iter().enumerate().filter(|(at, (id, _))| seen.contains(at) || roots.contains(id)).map(|(_, one)| one).collect()
}

fn entry(v: &Value) -> Option<(RemoteId, RemoteNode)> {
    let kind = if v.get("kind")?.as_str()? == "folder" { Kind::Folder } else { Kind::File };
    let state = v.get("state").and_then(Value::as_str);
    if v.get("in_trash").and_then(Value::as_bool) == Some(true) || matches!(state, Some("draft" | "deleted" | "purged")) { return None; }
    let parent = text(v, "parent_id").or_else(|| text(v, "space_id"))?;
    Some((RemoteId(text(v, "id")?.into()), RemoteNode {
        kind, parent: RemoteId(parent.into()), name: text(v, "name")?.into(), change: number(v, "change"),
        version: number(v, "version"), content: content_of(v, kind), listed: true, fixed: false, writable: may_write(v.get("role").and_then(Value::as_str)),
    }))
}

/// One entry of the log. `None` for what says nothing yet: a file without content.
fn change(v: &Value) -> Option<Change> {
    let kind = if v.get("kind")?.as_str()? == "folder" { Kind::Folder } else { Kind::File };
    let op = v.get("op")?.as_str()?;
    let entered = v.get("entered").and_then(Value::as_bool) == Some(true);
    let after = v.get("after").filter(|a| !a.is_null() && a.get("trashed_at").is_none_or(Value::is_null));
    let after = if matches!(op, "trash" | "purge" | "discard") { None } else { after };
    if after.is_some_and(|a| a.get("state").and_then(Value::as_str) == Some("draft")) { return None; }
    let what = match op {
        "create" if !entered => What::Created,
        "rename" | "move" => What::Place,
        "content" => What::Content,
        _ => What::Other,
    };
    let after = match after {
        None => None,
        Some(a) => Some(RemoteNode {
            kind, parent: RemoteId(text(a, "parent_id").or_else(|| text(a, "space_id")).or_else(|| text(v, "space_id"))?.into()), name: text(a, "name")?.into(),
            change: number(v, "seq"), version: number(a, "version"), content: content_of(a, kind), listed: !entered, fixed: false,
            writable: may_write(a.get("role").and_then(Value::as_str)),
        }),
    };
    // The server names an operation `<who>:<key>`.
    let key = v.get("operation_id").and_then(Value::as_str).map(|id| id.split_once(':').map_or(id, |(_, key)| key).into());
    Some(Change { seq: number(v, "seq"), key, id: RemoteId(text(v, "id")?.into()), what, after })
}

impl Server {
    pub fn new(base: &str, token: &str, view: &str) -> Result<Server, reqwest::Error> {
        let http = Client::builder().connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(600)).user_agent("ottili-files-sync").build()?;
        Ok(Server { http, base: base.trim_end_matches('/').to_string(), token: token.to_string(), view: Mutex::new(view.to_string()), signed_out: AtomicBool::new(false), up_limit: AtomicU64::new(0), down_limit: AtomicU64::new(0), space_names: BTreeMap::new() })
    }

    pub fn view(&self) -> String { self.view.lock().expect("no panic in here").clone() }

    fn authorised(&self, request: RequestBuilder) -> RequestBuilder {
        let request = request.header("x-requested-with", "ottili-files");
        if self.token.is_empty() { request } else { request.bearer_auth(&self.token) }
    }

    fn answer(&self, response: reqwest::Result<reqwest::blocking::Response>) -> Result<Value, Failure> {
        let response = response.map_err(|e| { log::debug!("no answer: {e}"); Failure::Network })?;
        let status = response.status().as_u16();
        let body: Value = response.json().unwrap_or(Value::Null);
        if status == 401 { self.signed_out.store(true, Ordering::Relaxed); }
        if (200..300).contains(&status) { self.signed_out.store(false, Ordering::Relaxed); return Ok(body); }
        let reason = body.get("reason").and_then(Value::as_str).or_else(|| body.get("error").and_then(Value::as_str)).unwrap_or("");
        log::debug!("refused {status} {reason}: {body}");
        note_refusal(reason);
        Err(refused(status, reason))
    }

    fn ask(&self, operation: &str, mut ask: Value) -> Result<Value, Failure> {
        // A new key for every request: a server that died in the middle of one keeps its key blocked for a day.
        // That a change happens once is what its `operation_id` or `upload_key` in the body is for.
        if ask.get("key").is_some() {
            ask["key"] = json!(format!("ofs.{:032x}", rand::random::<u128>()));
        }
        log::debug!("ask {operation}");
        let url = format!("{}/api/do/{operation}", self.base);
        self.answer(self.authorised(self.http.post(url)).json(&ask).send())
    }

    /// The spaces, as folders at the top that cannot be changed.
    fn spaces(&self) -> Result<Vec<(RemoteId, RemoteNode)>, Failure> {
        let answer = self.ask("files.space.list", json!({}))?;
        let mut taken = BTreeSet::new();
        let mut all = Vec::new();
        for space in answer.get("spaces").and_then(Value::as_array).into_iter().flatten() {
            let (Some(id), Some(name)) = (text(space, "space_id"), text(space, "name")) else { continue };
            let name = self.space_names.get(&id).cloned().unwrap_or(name);
            let base = name.replace(['/', '\0'], "-").trim().trim_matches('.').to_string();
            let base = if base.is_empty() { "Space".to_string() } else { base };
            let mut name = base.clone();
            let mut n = 1;
            while !taken.insert(name_key(&name)) { n += 1; name = format!("{base} ({n})"); }
            let role = space.get("role").and_then(Value::as_str);
            all.push((RemoteId(id.into()), RemoteNode { kind: Kind::Folder, parent: RemoteId::top(), name: name.into(), change: 0, version: 0, content: None, listed: true, fixed: true, writable: may_write(role) }));
        }
        Ok(all)
    }

    /// The pages of the tree, everything or what is in one folder. Answers the entries, the position of the first
    /// page, that of the last one, and what may be seen.
    #[allow(clippy::type_complexity)]
    fn pages(&self, below: Option<&RemoteId>) -> Result<(Vec<(RemoteId, RemoteNode)>, u64, u64, String), Failure> {
        let mut nodes = Vec::new();
        let (mut cursor, mut first): (Option<String>, Option<u64>) = (None, None);
        loop {
            let mut query = Map::from_iter([("limit".to_string(), json!("5000"))]);
            if let Some(below) = below { query.insert("below".into(), json!(&*below.0)); }
            if let Some(cursor) = &cursor { query.insert("cursor".into(), json!(cursor)); }
            let page = self.ask("files.tree.all", json!({ "query": query }))?;
            nodes.extend(page.get("entries").and_then(Value::as_array).into_iter().flatten().filter_map(entry));
            let last = number(&page, "position");
            first.get_or_insert(last);
            let view = text(&page, "view").unwrap_or_default();
            cursor = text(&page, "cursor");
            if cursor.is_none() { return Ok((nodes, first.unwrap_or(0), last, view)); }
        }
    }

    pub fn read_all(&self) -> Outcome {
        let done = || -> Result<Outcome, Failure> {
            let spaces = self.spaces()?;
            let roots: Vec<RemoteId> = spaces.iter().map(|(id, _)| id.clone()).collect();
            let (entries, position, until, view) = self.pages(None)?;
            let nodes = reachable(spaces.into_iter().chain(entries).collect(), &roots);
            *self.view.lock().expect("no panic in here") = view;
            Ok(Outcome::All { nodes, position, until })
        };
        done().unwrap_or_else(Outcome::Failed)
    }

    pub fn read_below(&self, id: &RemoteId) -> Outcome {
        match self.pages(Some(id)) {
            Ok((entries, _, until, _)) => Outcome::Below { nodes: reachable(entries, std::slice::from_ref(id)).into_iter().filter(|(one, _)| one != id).collect(), until },
            Err(failure) => Outcome::Failed(failure),
        }
    }

    pub fn read_log(&self, after: u64, wait: bool) -> Outcome {
        let view = self.view();
        let mut query = Map::from_iter([("after".to_string(), json!(after.to_string())), ("limit".into(), json!("500"))]);
        if wait { query.insert("wait".into(), json!(WAIT_SECONDS.to_string())); }
        if !view.is_empty() { query.insert("view".into(), json!(view)); }
        match self.ask("files.journal.read", json!({ "query": query })) {
            Ok(page) => {
                // What may be seen changed: the log does not say what came and went.
                if page.get("view").and_then(Value::as_str).is_some_and(|now| now != view) { return Outcome::Log { changes: vec![], position: after, more: false, whole: false }; }
                let changes = page.get("changes").and_then(Value::as_array).into_iter().flatten().filter_map(change).collect();
                Outcome::Log { changes, position: number(&page, "position"), more: page.get("more").and_then(Value::as_bool) == Some(true), whole: true }
            }
            Err(failure) => Outcome::Failed(failure),
        }
    }

    pub fn became(&self, keys: &[std::sync::Arc<str>]) -> Outcome {
        let ids: Vec<&str> = keys.iter().map(|k| &**k).collect();
        match self.ask("files.journal.find", json!({ "body": { "operation_ids": ids } })) {
            Ok(answer) => Outcome::Became(answer.get("changes").and_then(Value::as_array).into_iter().flatten().filter_map(change).collect()),
            Err(failure) => Outcome::Failed(failure),
        }
    }

    fn place(into: &mut Map<String, Value>, parent: &RemoteId) {
        let field = if parent.0.starts_with("spc_") { "space_id" } else { "parent_id" };
        into.insert(field.into(), json!(&*parent.0));
    }

    /// What a change of the tree was numbered in the log.
    fn accepted(answer: Result<Value, Failure>) -> Outcome {
        match answer {
            Ok(answer) => Outcome::Accepted { seq: answer.get("entries").and_then(|e| e.get(0)).map_or(0, |e| number(e, "change")) },
            Err(failure) => Outcome::Failed(failure),
        }
    }

    pub fn create_folder(&self, key: &str, parent: &RemoteId, name: &str) -> Outcome {
        let mut body = Map::from_iter([("name".to_string(), json!(name)), ("if_exists".into(), json!("fail")), ("operation_id".into(), json!(key))]);
        Self::place(&mut body, parent);
        Self::accepted(self.ask("files.tree.create_folder", json!({ "body": body, "key": key })))
    }

    pub fn move_there(&self, key: &str, id: &RemoteId, parent: &RemoteId, name: &str, seen: u64) -> Outcome {
        let mut body = Map::from_iter([("ids".to_string(), json!([&*id.0])), ("name".into(), json!(name)), ("expected_change".into(), json!(seen)), ("on_clash".into(), json!("fail")), ("operation_id".into(), json!(key))]);
        Self::place(&mut body, parent);
        Self::accepted(self.ask("files.tree.move", json!({ "body": body, "key": key })))
    }

    pub fn trash(&self, key: &str, id: &RemoteId, as_of: u64) -> Outcome {
        let body = json!({ "ids": [&*id.0], "as_of": as_of, "operation_id": key });
        Self::accepted(self.ask("files.tree.trash", json!({ "body": body, "key": key })))
    }

    fn finished(view: &Value) -> Outcome {
        match view.get("state").and_then(Value::as_str) {
            Some("committed") => Outcome::Accepted { seq: view.get("result").map_or(0, |r| number(r, "change")) },
            Some("refused") => {
                let reason = view.get("refusal").and_then(Value::as_str).unwrap_or("");
                note_refusal(reason);
                Outcome::Failed(refused(422, reason))
            }
            _ => Outcome::Failed(Failure::Network),
        }
    }

    /// Send what is in `file`, which has to be `content`.
    pub fn upload(&self, key: &str, goal: &Goal, content: Content, mut file: File, sent: &Arc<AtomicU64>) -> Outcome {
        let mut body = Map::from_iter([("upload_key".to_string(), json!(key)), ("digest".into(), json!(digest_text(&content.digest))), ("on_conflict".into(), json!("fail"))]);
        match goal {
            Goal::New { parent, name } => { Self::place(&mut body, parent); body.insert("name".into(), json!(&**name)); }
            Goal::Version { id, base } => { body.insert("file_id".into(), json!(&*id.0)); body.insert("base_version".into(), json!(base)); }
        }
        let mut send = || -> Result<Outcome, Failure> {
            if content.size <= INLINE {
                let mut all = Vec::with_capacity(content.size as usize);
                Read::by_ref(&mut file).take(content.size + 1).read_to_end(&mut all).map_err(|_| Failure::Busy)?;
                if all.len() as u64 != content.size || Sha256::digest(&all)[..] != content.digest { return Err(Failure::Changed); }
                body.insert("content".into(), json!(base64::engine::general_purpose::STANDARD.encode(&all)));
                return Ok(Self::finished(&self.ask("files.content.save", json!({ "body": body, "key": key }))?));
            }
            body.insert("byte_size".into(), json!(content.size));
            let begun = self.ask("files.content.upload", json!({ "body": body, "key": key }))?;
            let id = text(&begun, "upload_id").ok_or(Failure::Network)?;
            if begun.get("state").and_then(Value::as_str) == Some("open") {
                self.parts(&begun, &mut file, content, sent)?;
            }
            let done = self.ask("files.content.upload_complete", json!({ "params": { "upload_id": id }, "body": { "digest": digest_text(&content.digest), "operation_id": key } }))?;
            Ok(Self::finished(&done))
        };
        send().unwrap_or_else(Outcome::Failed)
    }

    /// The parts that have not arrived yet, so that an upload goes on where it stopped.
    fn parts(&self, begun: &Value, file: &mut File, content: Content, sent: &Arc<AtomicU64>) -> Result<(), Failure> {
        let (size, count) = (number(begun, "part_size").max(1), number(begun, "part_count"));
        let url = text(begun, "parts_url").ok_or(Failure::Network)?;
        let have: BTreeSet<u64> = begun.get("received_parts").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect();
        let mut done = 0;
        for number in 1..=count {
            if have.contains(&number) { done += size.min(content.size.saturating_sub((number - 1) * size)); sent.store(done, Ordering::Relaxed); continue; }
            let offset = (number - 1) * size;
            let mut part = vec![0; size.min(content.size - offset) as usize];
            file.seek(SeekFrom::Start(offset)).and_then(|_| file.read_exact(&mut part)).map_err(|_| Failure::Changed)?;
            let digest = format!("sha256:{}", hex::encode(Sha256::digest(&part)));
            let length = part.len() as u64;
            // A part that did not arrive is sent again. Only this part, not the whole file.
            let mut tries = 0;
            loop {
                sent.store(done, Ordering::Relaxed);
                let body = Body::sized(Slow::new(io::Cursor::new(part.clone()), &self.up_limit, sent.clone()), length);
                let request = self.authorised(self.http.put(format!("{}{url}/{number}", self.base))).header("x-ottili-digest", &digest).header("content-type", "application/octet-stream");
                match self.answer(request.body(body).send()) {
                    Ok(_) => break,
                    Err(Failure::Network) if tries < 5 => tries += 1,
                    Err(failure) => return Err(failure),
                }
            }
            done += length;
            sent.store(done, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Get a content into `into`. Nothing but exactly this content counts as fetched. What has arrived is kept
    /// beside `into`, so that a connection that breaks off does not mean starting again.
    pub fn fetch(&self, id: &RemoteId, version: u64, content: Content, into: &Path, got: &Arc<AtomicU64>) -> Result<(), Failure> {
        let part = into.with_file_name(format!("part-{}-{}", id.0.replace(['/', '.'], "_"), hex::encode(&content.digest[..16])));
        let have = || std::fs::metadata(&part).map_or(0, |m| m.len());
        if have() > content.size { let _ = std::fs::remove_file(&part); }
        let mut stalls = 0;
        loop {
            let before = have();
            got.store(before, Ordering::Relaxed);
            let result = self.fetch_rest(id, version, content.size, &part, before, got);
            if result.is_ok() && have() == content.size { break; }
            match result { Err(failure) if failure != Failure::Network => return Err(failure), _ => {} }
            // As long as something arrives it is worth going on.
            stalls = if have() > before { 0 } else { stalls + 1 };
            if stalls == 3 { return Err(Failure::Network); }
        }
        let mut file = File::options().read(true).write(true).open(&part).map_err(|e| crate::disk::failure(&e))?;
        let mut hash = Sha256::new();
        io::copy(&mut file, &mut hash).map_err(|e| crate::disk::failure(&e))?;
        if hash.finalize()[..] != content.digest { let _ = std::fs::remove_file(&part); return Err(Failure::Changed); }
        file.sync_all().and_then(|()| std::fs::rename(&part, into)).map_err(|e| crate::disk::failure(&e))
    }

    fn fetch_rest(&self, id: &RemoteId, version: u64, size: u64, part: &Path, have: u64, got: &Arc<AtomicU64>) -> Result<(), Failure> {
        let open = self.ask("files.content.open", json!({ "body": { "file_id": &*id.0, "version": version }, "key": format!("open-{}-{version}-{}", id.0, rand::random::<u64>()) }))?;
        let url = text(&open, "url").ok_or(Failure::Network)?;
        let mut request = self.authorised(self.http.get(format!("{}{url}", self.base)));
        if have > 0 { request = request.header("range", format!("bytes={have}-")); }
        let response = request.send().map_err(|e| { log::debug!("no answer: {e}"); Failure::Network })?;
        let status = response.status().as_u16();
        if !response.status().is_success() { log::debug!("content refused {status}: {url}"); return Err(refused(status, "")); }
        let resumed = status == 206;
        let mut file = File::options().create(true).write(true).append(resumed).truncate(!resumed).open(part).map_err(|e| crate::disk::failure(&e))?;
        let mut moved = if resumed { have } else { 0 };
        // A server that does not go on where asked starts from the beginning.
        if !resumed { got.store(0, Ordering::Relaxed); }
        let mut from = Slow::new(response, &self.down_limit, got.clone());
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let n = from.read(&mut buffer).map_err(|e| { log::debug!("content broke off after {moved} bytes: {e}"); Failure::Network })?;
            if n == 0 { return Ok(()); }
            moved += n as u64;
            if moved > size { return Err(Failure::Changed); }
            file.write_all(&buffer[..n]).map_err(|e| crate::disk::failure(&e))?;
        }
    }
}
