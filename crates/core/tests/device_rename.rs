//! The device door's rename route and its capability probe. The doors of the wild answer in two
//! dialects — the one that knows the route (`404 device_not_found` for an id that cannot exist)
//! and the older one that does not (a plain 404, no error code) — so the probe must tell them
//! apart, and a rename must send exactly the grammar the door publishes. Like the change-feed
//! tests, these run a throwaway HTTP server on the loopback interface.
use ottili_files_core::api::Api;
use ottili_files_core::error::Error;
use std::sync::mpsc;
use std::thread;

/// What one request looked like when it arrived.
#[derive(Debug)]
struct Hit { method: String, path: String, authorization: String, body: String }

/// A door that answers every request with the same canned response and reports the requests.
fn door(status: u16, response: &'static str, n: usize) -> (String, mpsc::Receiver<Hit>) {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("loopback server");
    let base = format!("http://{}", server.server_addr());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for _ in 0..n {
            let Some(mut request) = server.incoming_requests().next() else { break };
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let authorization = request.headers().iter()
                .find(|h| h.field.equiv("authorization"))
                .map(|h| h.value.as_str().to_string())
                .unwrap_or_default();
            let hit = Hit {
                method: request.method().as_str().to_string(),
                path: request.url().to_string(),
                authorization,
                body,
            };
            let _ = tx.send(hit);
            let _ = request.respond(
                tiny_http::Response::from_string(response)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).expect("header"))
                    .with_status_code(status),
            );
        }
    });
    (base, rx)
}

fn api_for(base: &str) -> Api { Api::new(base, "otf_test_token") }

fn is_api(status: u16, code: &str) -> impl Fn(&Error) -> bool + '_ {
    move |e| matches!(e, Error::Api { status: s, code: c, .. } if *s == status && c == code)
}

#[test]
fn a_rename_sends_a_patch_with_the_name_and_returns_what_the_server_kept() {
    let (base, rx) = door(200, r#"{"device":{"device_id":"dev_1","name":"Laptop","os":"linux","last_seen_at":"2026-12-21T00:00:00Z"}}"#, 1);
    let api = api_for(&base);
    assert_eq!(api.rename_device("dev_1", "Laptop").unwrap(), "Laptop");
    let hit = rx.recv().unwrap();
    assert_eq!(hit.method, "PATCH");
    assert_eq!(hit.path, "/api/desktop/devices/dev_1");
    assert_eq!(hit.authorization, "Bearer otf_test_token");
    assert!(hit.body.contains(r#""name":"Laptop""#), "the body carries the name: {}", hit.body);
}

#[test]
fn a_refused_name_is_the_door_grammar_error() {
    // The door refuses an empty name after its grammar with 422 device_name_invalid.
    let (base, _rx) = door(422, r#"{"error":"device_name_invalid","message":"a name of at least one character"}"#, 1);
    let err = api_for(&base).rename_device("dev_1", "").unwrap_err();
    assert!(is_api(422, "device_name_invalid")(&err), "{err:?}");
}

#[test]
fn a_computer_that_is_not_the_callers_is_a_404_api_error() {
    let (base, _rx) = door(404, r#"{"error":"device_not_found","message":"no such computer"}"#, 1);
    let err = api_for(&base).rename_device("dev_x", "x").unwrap_err();
    assert!(is_api(404, "device_not_found")(&err), "{err:?}");
}

#[test]
fn the_probe_reads_a_door_that_knows_the_route_as_supported() {
    // A knowing door answers the probe with 404 device_not_found — the id it is given cannot exist.
    let (base, rx) = door(404, r#"{"error":"device_not_found","message":"no such computer"}"#, 1);
    assert!(api_for(&base).device_rename_supported().unwrap());
    let hit = rx.recv().unwrap();
    assert_eq!(hit.method, "PATCH");
    assert!(hit.path.starts_with("/api/desktop/devices/"), "{}", hit.path);
    assert!(hit.path != "/api/desktop/devices/", "the probe must name a device, even a fake one");
}

#[test]
fn an_older_door_without_the_route_is_not_supported() {
    // The door of the pairing wave answers an unknown PATCH with a plain 404 and no error code.
    let (base, _rx) = door(404, "not found", 1);
    assert!(!api_for(&base).device_rename_supported().unwrap());
}

#[test]
fn a_door_that_refuses_the_method_is_not_supported() {
    let (base, _rx) = door(405, "", 1);
    assert!(!api_for(&base).device_rename_supported().unwrap());
}

#[test]
fn a_door_that_cannot_be_reached_leaves_the_question_open() {
    // Offline is not "unsupported": the caller keeps the feature hidden and asks again later.
    let server = tiny_http::Server::http("127.0.0.1:0").expect("loopback server");
    let base = format!("http://{}", server.server_addr());
    drop(server);
    let err = api_for(&base).device_rename_supported().unwrap_err();
    assert!(matches!(err, Error::Offline(_)), "{err:?}");
}