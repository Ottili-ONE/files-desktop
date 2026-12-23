//! The only place that talks HTTP. It speaks to the Files service of Ottili (never to the Platform directly): that
//! service owns the rules, this module only turns its answers into plain Rust values and its refusals into `Error`s.
use crate::error::{Error, Result};
use crate::model::Remote;
use crate::model::Kind;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

/// A file up to this size goes in one request; larger files go in parts.
pub const SINGLE_REQUEST_BYTES: u64 = 1_048_576;
const GET_RETRIES: u32 = 3;
/// An id the device store can never hold: the capability probe renames nothing with it.
const CAPABILITY_PROBE_DEVICE: &str = "dev_capability_probe";

#[derive(Clone, Debug, PartialEq)]
pub struct Space { pub id: String, pub kind: String, pub name: String, pub role: String }

#[derive(Clone, Debug, PartialEq)]
pub struct RemoteFile { pub id: String, pub name: String, pub folder_id: Option<String>, pub version: i64, pub digest: String, pub size: u64, pub media_type: String }

#[derive(Clone, Debug, PartialEq)]
pub struct RemoteFolder { pub id: String, pub name: String, pub parent_id: Option<String> }

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Quota { pub used_bytes: u64, pub soft_limit_bytes: u64, pub hard_limit_bytes: u64, pub max_file_bytes: u64, pub state: String }

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listing { pub space_id: String, pub files: Vec<RemoteFile>, pub folders: Vec<RemoteFolder> }

#[derive(Clone, Debug)]
pub struct Overview { pub spaces: Vec<Space>, pub listing: Listing, pub quota: Option<Quota> }

#[derive(Clone, Debug, PartialEq)]
pub struct Device { pub id: String, pub name: String, pub os: String, pub last_seen_at: String, pub current: bool }

#[derive(Clone, Debug, PartialEq)]
pub struct SessionInfo { pub device_id: String, pub device_name: String, pub company_id: String, pub subject_id: String }

pub struct Api { base: String, token: String, http: reqwest::blocking::Client }

fn s(v: &Value, k: &str) -> String { v.get(k).and_then(Value::as_str).unwrap_or("").to_string() }
fn opt(v: &Value, k: &str) -> Option<String> { v.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string) }
fn n(v: &Value, k: &str) -> u64 { v.get(k).and_then(Value::as_u64).unwrap_or(0) }

pub fn client(timeout: Duration) -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .user_agent(concat!("ottili-files-desktop/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(timeout)
        .build()
        .expect("http client")
}

/// Parses one file record of the Files service (the Platform's file shape).
pub fn parse_file(v: &Value) -> Option<RemoteFile> {
    if v.get("state").and_then(Value::as_str).map(|x| x != "available").unwrap_or(false) { return None; }
    let version = v.get("current_version").and_then(Value::as_i64)?;
    let ver = v.get("versions")?.as_array()?.iter().find(|x| x.get("version").and_then(Value::as_i64) == Some(version))?;
    Some(RemoteFile { id: s(v, "file_id"), name: s(v, "name"), folder_id: opt(v, "folder_id"), version, digest: s(ver, "digest"), size: n(ver, "byte_size"), media_type: s(ver, "media_type") })
}

pub fn parse_overview(v: &Value) -> Overview {
    let spaces = v["spaces"].as_array().map(|a| a.iter().map(|x| Space { id: s(x, "space_id"), kind: s(x, "kind"), name: s(x, "name"), role: s(x, "role") }).collect()).unwrap_or_default();
    let files = v["files"].as_array().map(|a| a.iter().filter_map(parse_file).collect()).unwrap_or_default();
    let folders = v["folders"].as_array().map(|a| a.iter().map(|x| RemoteFolder { id: s(x, "folder_id"), name: s(x, "name"), parent_id: opt(x, "parent_folder_id") }).collect()).unwrap_or_default();
    let quota = v.get("quota").filter(|q| q.is_object()).map(|q| Quota { used_bytes: n(q, "used_bytes"), soft_limit_bytes: n(q, "soft_limit_bytes"), hard_limit_bytes: n(q, "hard_limit_bytes"), max_file_bytes: n(q, "max_file_bytes"), state: s(q, "state") });
    Overview { spaces, listing: Listing { space_id: s(v, "space_id"), files, folders }, quota }
}

impl Api {
    pub fn new(base: &str, token: &str) -> Api { Api { base: base.trim_end_matches('/').to_string(), token: token.to_string(), http: client(Duration::from_secs(120)) } }
    pub fn base(&self) -> &str { &self.base }

    fn url(&self, path: &str) -> String { format!("{}{}", self.base, path) }

    fn map_status(&self, resp: reqwest::blocking::Response) -> Result<reqwest::blocking::Response> {
        let status = resp.status();
        if status.is_success() { return Ok(resp); }
        let code = status.as_u16();
        let body = resp.text().unwrap_or_default();
        let j: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let (ecode, mut message) = (s(&j, "error"), s(&j, "message"));
        // The Platform names the offending fields; keep them, a bare "validation_failed" cannot be diagnosed.
        if let Some(fe) = j.get("field_errors").and_then(Value::as_array) {
            let list: Vec<String> = fe.iter().map(|f| format!("{} {}", s(f, "path"), s(f, "code"))).collect();
            if !list.is_empty() { message = format!("{message} [{}]", list.join(", ")); }
        }
        Err(match code {
            401 => Error::SessionEnded,
            409 if ecode == "conflict" || message.contains("version_conflict") || ecode == "version_conflict" => Error::VersionConflict,
            408 | 429 | 500..=599 => Error::Offline(format!("HTTP {code} {message}")),
            _ => Error::Api { status: code, code: ecode, message },
        })
    }

    fn send(&self, rb: reqwest::blocking::RequestBuilder) -> Result<reqwest::blocking::Response> {
        // The header the server asks of this app's own writes (as the mirror sends it).
        match rb.header("x-requested-with", "ottili-files").bearer_auth(&self.token).send() {
            Ok(r) => self.map_status(r),
            Err(e) => Err(Error::Offline(e.without_url().to_string())),
        }
    }

    /// GET with a few retries for network hiccups (writes are never retried blindly).
    fn get(&self, path: &str) -> Result<Value> {
        let mut last = Error::Offline("no attempt".into());
        for attempt in 0..GET_RETRIES {
            match self.send(self.http.get(self.url(path))).and_then(|r| r.json::<Value>().map_err(|e| Error::Other(format!("unexpected answer: {e}")))) {
                Ok(v) => return Ok(v),
                Err(e) if e.is_transient() => { last = e; std::thread::sleep(Duration::from_millis(400 * 2u64.pow(attempt))); }
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }
    fn post_json(&self, path: &str, body: &Value) -> Result<Value> {
        let r = self.send(self.http.post(self.url(path)).json(body))?;
        r.json::<Value>().map_err(|e| Error::Other(format!("unexpected answer: {e}")))
    }
    fn write_json(&self, method: reqwest::Method, path: &str, body: Option<&Value>) -> Result<Value> {
        let mut rb = self.http.request(method, self.url(path));
        if let Some(b) = body { rb = rb.json(b); }
        let r = self.send(rb)?;
        Ok(r.json::<Value>().unwrap_or(Value::Null))
    }

    // ---- account
    pub fn session(&self) -> Result<SessionInfo> {
        let v = self.get("/api/desktop/session")?;
        Ok(SessionInfo { device_id: s(&v["device"], "device_id"), device_name: s(&v["device"], "name"), company_id: s(&v, "company_id"), subject_id: s(&v, "subject_id") })
    }
    pub fn devices(&self) -> Result<Vec<Device>> {
        let v = self.get("/api/desktop/devices")?;
        let cur = s(&v, "current");
        Ok(v["devices"].as_array().map(|a| a.iter().map(|d| Device { id: s(d, "device_id"), name: s(d, "name"), os: s(d, "os"), last_seen_at: s(d, "last_seen_at"), current: s(d, "device_id") == cur }).collect()).unwrap_or_default())
    }
    pub fn revoke_device(&self, id: &str) -> Result<()> { self.write_json(reqwest::Method::DELETE, &format!("/api/desktop/devices/{id}"), None).map(|_| ()) }
    /// Give a computer of this person a new name. The name grammar lives on the server (the one
    /// `clean` the pairing door uses), so the client sends what the person typed; the answer is
    /// the name the server kept. An empty name after the grammar is `device_name_invalid` (422),
    /// a computer that is not the caller's is `device_not_found` (404).
    pub fn rename_device(&self, id: &str, name: &str) -> Result<String> {
        let v = self.write_json(reqwest::Method::PATCH, &format!("/api/desktop/devices/{id}"), Some(&json!({ "name": name })))?;
        Ok(s(&v["device"], "name"))
    }
    /// Whether the server's door knows how to rename computers. Older doors do not have the route:
    /// they answer any `PATCH` with a plain 404 and no error code, while the door that knows it
    /// answers `404 device_not_found` for an id that cannot exist. The probe names a device that is
    /// never a real one, so it changes nothing anywhere; anything else (offline, 405, …) is an
    /// error and the caller keeps the feature hidden until the door can be asked again.
    pub fn device_rename_supported(&self) -> Result<bool> {
        match self.rename_device(CAPABILITY_PROBE_DEVICE, "capability probe") {
            Err(Error::Api { status: 404, code, .. }) => Ok(code == "device_not_found"),
            Err(Error::Api { status: 405, .. }) => Ok(false),
            Ok(_) => Ok(true), // cannot happen with a probe id; a door that accepts it has the route
            Err(e) => Err(e),
        }
    }
    pub fn sign_out(&self) -> Result<()> { self.post_json("/api/desktop/signout", &json!({})).map(|_| ()) }

    // ---- listing
    pub fn overview(&self, space_id: Option<&str>) -> Result<Overview> {
        let path = match space_id { Some(id) => format!("/api/overview?space={}", urlencoding(id)), None => "/api/overview".to_string() };
        Ok(parse_overview(&self.get(&path)?))
    }
    /// The newest change number of the company: a cheap "did anything happen" signal for the poller.
    ///
    /// Pages from `since` — the last cursor this client stored — so an idle poll normally costs
    /// one request instead of walking the whole company history from the beginning.
    pub fn change_head(&self, since: u64) -> Result<u64> {
        let mut after = since;
        for _ in 0..200 {
            let v = self.get(&format!("/api/sync/changes?after={after}&limit=500"))?;
            let next = v.get("next_cursor").and_then(|c| c.as_u64().or_else(|| c.as_str().and_then(|x| x.parse().ok()))).unwrap_or(after);
            let more = v.get("has_more").and_then(Value::as_bool).unwrap_or(false);
            if next <= after { break; } // a server that repeats itself must not spin
            after = next;
            if !more { break; }
        }
        Ok(after)
    }

    // ---- folders and files
    pub fn mkdir(&self, space_id: &str, parent: Option<&str>, name: &str) -> Result<RemoteFolder> {
        let mut b = json!({ "name": name, "space_id": space_id });
        if let Some(p) = parent { b["parent_folder_id"] = json!(p); }
        let v = self.post_json("/api/folders", &b)?;
        Ok(RemoteFolder { id: s(&v, "folder_id"), name: s(&v, "name"), parent_id: parent.map(str::to_string) })
    }
    pub fn delete_folder(&self, id: &str) -> Result<()> { self.write_json(reqwest::Method::DELETE, &format!("/api/folders/{id}"), None).map(|_| ()) }
    pub fn delete_file(&self, id: &str) -> Result<()> { self.write_json(reqwest::Method::DELETE, &format!("/api/files/{id}"), None).map(|_| ()) }
    pub fn rename_file(&self, id: &str, name: &str) -> Result<()> { self.post_json(&format!("/api/files/{id}/rename"), &json!({ "name": name })).map(|_| ()) }
    pub fn move_file(&self, id: &str, folder: Option<&str>) -> Result<()> { self.post_json(&format!("/api/files/{id}/move"), &json!({ "folder_id": folder })).map(|_| ()) }

    // ---- bytes
    /// Sends a local file. `existing`: a new version of that file, guarded by the version the client last saw.
    #[allow(clippy::too_many_arguments)] // the same upload address travels through all three senders below
    pub fn upload(&self, local: &Path, name: &str, media_type: &str, space_id: &str, folder: Option<&str>, existing: Option<(&str, i64)>, on_bytes: &mut dyn FnMut(u64)) -> Result<RemoteFile> {
        let size = std::fs::metadata(local)?.len();
        if size == 0 { return Err(Error::Api { status: 422, code: "empty_file".into(), message: "an empty file cannot be stored".into() }); }
        if size <= SINGLE_REQUEST_BYTES { return self.upload_small(local, name, media_type, space_id, folder, existing, on_bytes); }
        self.upload_parts(local, size, name, media_type, space_id, folder, existing, on_bytes)
    }

    #[allow(clippy::too_many_arguments)]
    fn upload_small(&self, local: &Path, name: &str, media_type: &str, space_id: &str, folder: Option<&str>, existing: Option<(&str, i64)>, on_bytes: &mut dyn FnMut(u64)) -> Result<RemoteFile> {
        let bytes = std::fs::read(local)?;
        let mut q: Vec<(&str, String)> = vec![("name", name.to_string()), ("type", media_type.to_string()), ("space_id", space_id.to_string())];
        if let Some(f) = folder { q.push(("folder_id", f.to_string())); }
        if let Some((id, v)) = existing { q.push(("file_id", id.to_string())); q.push(("base_version", v.to_string())); }
        let len = bytes.len() as u64;
        let r = self.send(self.http.post(self.url("/api/upload")).query(&q).header("content-type", "application/octet-stream").body(bytes))?;
        on_bytes(len);
        let v: Value = r.json().map_err(|e| Error::Other(format!("unexpected answer: {e}")))?;
        parse_file(&v).ok_or_else(|| Error::other("the server did not describe the uploaded file"))
    }

    #[allow(clippy::too_many_arguments)]
    fn upload_parts(&self, local: &Path, size: u64, name: &str, media_type: &str, space_id: &str, folder: Option<&str>, existing: Option<(&str, i64)>, on_bytes: &mut dyn FnMut(u64)) -> Result<RemoteFile> {
        let mut b = json!({ "name": name, "type": media_type, "size": size, "space_id": space_id });
        if let Some(f) = folder { b["folder_id"] = json!(f); }
        if let Some((id, v)) = existing { b["file_id"] = json!(id); b["base_version"] = json!(v); }
        let begin = self.post_json("/api/uploads", &b)?;
        let session = s(&begin, "session_id");
        let part_size = begin.get("part_size").and_then(Value::as_u64).unwrap_or(8 * 1024 * 1024).max(1);
        let part_count = begin.get("part_count").and_then(Value::as_u64).unwrap_or(1);
        let mut run = || -> Result<RemoteFile> {
            let mut f = std::fs::File::open(local)?;
            for part in 1..=part_count {
                let mut buf = vec![0u8; part_size.min(size - (part - 1) * part_size) as usize];
                f.read_exact(&mut buf)?;
                let len = buf.len() as u64;
                // A part can be repeated only while the server still expects it; parts are in order, one at a time.
                let mut tries = 0;
                loop {
                    let res = self.send(self.http.put(self.url(&format!("/api/uploads/{session}/parts/{part}"))).header("content-type", "application/octet-stream").body(buf.clone()));
                    match res { Ok(_) => break, Err(e) if e.is_transient() && tries < 2 => { tries += 1; std::thread::sleep(Duration::from_secs(2)); } Err(e) => return Err(e) }
                }
                on_bytes(len);
            }
            let r = self.send(self.http.post(self.url(&format!("/api/uploads/{session}/complete"))).json(&json!({})))?;
            let v: Value = r.json().map_err(|e| Error::Other(format!("unexpected answer: {e}")))?;
            parse_file(&v).ok_or_else(|| Error::other("the server did not describe the uploaded file"))
        };
        match run() {
            Ok(f) => Ok(f),
            Err(e) => { let _ = self.write_json(reqwest::Method::DELETE, &format!("/api/uploads/{session}"), None); Err(e) }
        }
    }

    /// Streams a file into `dest` (a temporary path), checks its digest and returns the digest. The caller moves it into place.
    pub fn download(&self, id: &str, dest: &Path, expected_digest: &str, on_bytes: &mut dyn FnMut(u64)) -> Result<String> {
        let mut resp = self.send(self.http.get(self.url(&format!("/api/files/{id}/download"))))?;
        let mut out = std::fs::File::create(dest)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let k = match resp.read(&mut buf) { Ok(0) => break, Ok(k) => k, Err(e) => { drop(out); let _ = std::fs::remove_file(dest); return Err(Error::Offline(e.to_string())); } };
            hasher.update(&buf[..k]);
            out.write_all(&buf[..k])?;
            on_bytes(k as u64);
        }
        out.sync_all()?;
        let digest = format!("sha256:{}", hex::encode(hasher.finalize()));
        if !expected_digest.is_empty() && digest != expected_digest { let _ = std::fs::remove_file(dest); return Err(Error::DigestMismatch); }
        Ok(digest)
    }

    /// The pairing handshake: one-time code + PKCE verifier for a device token. No sign-in needed.
    pub fn redeem_pairing(base: &str, code: &str, verifier: &str) -> Result<RedeemedDevice> {
        let http = client(Duration::from_secs(30));
        let r = http.post(format!("{}/api/desktop/token", base.trim_end_matches('/'))).json(&json!({ "code": code, "code_verifier": verifier })).send().map_err(|e| Error::Offline(e.without_url().to_string()))?;
        let status = r.status();
        let v: Value = r.json().unwrap_or(Value::Null);
        if !status.is_success() { return Err(Error::Api { status: status.as_u16(), code: s(&v, "error"), message: s(&v, "message") }); }
        Ok(RedeemedDevice { token: s(&v, "access_token"), device_id: s(&v["device"], "device_id") })
    }
}

pub struct RedeemedDevice { pub token: String, pub device_id: String }

pub fn to_remote(f: &RemoteFile) -> Remote { Remote { kind: Kind::File, id: f.id.clone(), version: f.version, digest: f.digest.clone(), size: f.size } }

fn urlencoding(s: &str) -> String { url::form_urlencoded::byte_serialize(s.as_bytes()).collect() }

/// Best guess of a media type from a file name; the server scans by declared type, so an honest one matters.
pub fn media_type_for(name: &str) -> &'static str {
    match name.rsplit('.').next().map(str::to_ascii_lowercase).as_deref() {
        Some("txt") | Some("log") | Some("md") => "text/plain", Some("csv") => "text/csv", Some("json") => "application/json",
        Some("pdf") => "application/pdf", Some("png") => "image/png", Some("jpg") | Some("jpeg") => "image/jpeg", Some("gif") => "image/gif",
        Some("webp") => "image/webp", Some("svg") => "image/svg+xml", Some("heic") => "image/heic", Some("mp4") => "video/mp4", Some("mov") => "video/quicktime",
        Some("mp3") => "audio/mpeg", Some("wav") => "audio/wav", Some("zip") => "application/zip", Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("html") | Some("htm") => "text/html", _ => "application/octet-stream",
    }
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Unused {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_record_is_read_from_its_current_version() {
        let v = json!({"file_id":"f1","state":"available","name":"a.txt","folder_id":null,"space_id":"s","current_version":2,"versions":[
            {"version":1,"digest":"sha256:aa","byte_size":1,"media_type":"text/plain"},{"version":2,"digest":"sha256:bb","byte_size":7,"media_type":"text/plain"}]});
        let f = parse_file(&v).unwrap();
        assert_eq!((f.id.as_str(), f.version, f.digest.as_str(), f.size, f.folder_id), ("f1", 2, "sha256:bb", 7, None));
    }
    #[test]
    fn drafts_and_trashed_files_are_not_listed() {
        assert!(parse_file(&json!({"file_id":"f","state":"draft","current_version":1,"versions":[]})).is_none());
        assert!(parse_file(&json!({"file_id":"f","state":"available","current_version":null,"versions":[]})).is_none());
    }
    #[test]
    fn the_overview_is_read_with_spaces_folders_and_quota() {
        let v = json!({"spaces":[{"space_id":"spc_1","kind":"private","name":"Private","role":"manager"}],"space_id":"spc_1","files":[],"folders":[{"folder_id":"fo1","name":"Docs","parent_folder_id":null}],
            "quota":{"used_bytes":5,"soft_limit_bytes":10,"hard_limit_bytes":12,"max_file_bytes":9,"state":"ok"}});
        let o = parse_overview(&v);
        assert_eq!(o.spaces[0].kind, "private");
        assert_eq!(o.listing.folders[0].name, "Docs");
        assert_eq!(o.quota.unwrap().soft_limit_bytes, 10);
    }
    #[test]
    fn media_types_follow_the_extension() {
        assert_eq!(media_type_for("a.PDF"), "application/pdf");
        assert_eq!(media_type_for("noext"), "application/octet-stream");
    }
}
