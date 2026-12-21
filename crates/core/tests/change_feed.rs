//! The poller's "did anything happen" signal has to stay cheap: `change_head` pages from the
//! cursor the client stored, never from the beginning of the company's history. These tests run
//! a throwaway HTTP server on the loopback interface, like the pairing flow does.
use ottili_files_core::api::Api;
use std::sync::mpsc;
use std::thread;

/// Serves canned `next_cursor`/`has_more` pages, one per request, and reports the `after`
/// cursor of every request it answered.
fn feed_server(pages: Vec<(u64, bool)>) -> (String, mpsc::Receiver<u64>) {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("loopback server");
    let base = format!("http://{}", server.server_addr());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for (i, (next, more)) in pages.into_iter().enumerate() {
            let request = match server.incoming_requests().next() { Some(r) => r, None => break };
            let url = request.url().to_string();
            let after = url.split("after=").nth(1).and_then(|x| x.split('&').next()).and_then(|x| x.parse::<u64>().ok()).unwrap_or(u64::MAX);
            let _ = tx.send(after);
            let body = format!(r#"{{"next_cursor":{next},"has_more":{more}}}"#);
            let _ = request.respond(
                tiny_http::Response::from_string(body).with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).expect("header"),
                ),
            );
            let _ = i;
        }
    });
    (base, rx)
}

fn api_for(base: &str) -> Api {
    Api::new(base, "otf_test_token")
}

#[test]
fn change_head_starts_from_the_stored_cursor() {
    let (base, rx) = feed_server(vec![(42, false)]);
    let api = api_for(&base);
    assert_eq!(api.change_head(40).unwrap(), 42);
    assert_eq!(rx.recv().unwrap(), 40, "must page from the stored cursor, not from 0");
}

#[test]
fn change_head_pages_until_the_feed_is_done() {
    let (base, rx) = feed_server(vec![(105, true), (110, false)]);
    let api = api_for(&base);
    assert_eq!(api.change_head(100).unwrap(), 110);
    let first = rx.recv().unwrap();
    let second = rx.recv().unwrap();
    assert_eq!((first, second), (100, 105));
}

#[test]
fn change_head_stops_when_a_server_repeats_itself() {
    // A cursor that does not move must not spin: one request, the stored cursor back.
    let (base, rx) = feed_server(vec![(50, true), (50, true), (50, true)]);
    let api = api_for(&base);
    assert_eq!(api.change_head(100).unwrap(), 100);
    assert_eq!(rx.recv().unwrap(), 100);
    assert!(rx.try_recv().is_err(), "must not ask again after a repeated cursor");
}

#[test]
fn change_head_accepts_a_string_cursor() {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("loopback server");
    let base = format!("http://{}", server.server_addr());
    thread::spawn(move || {
        if let Some(request) = server.incoming_requests().next() {
            let _ = request.respond(
                tiny_http::Response::from_string(r#"{"next_cursor":"77","has_more":false}"#).with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).expect("header"),
                ),
            );
        }
    });
    assert_eq!(api_for(&base).change_head(0).unwrap(), 77);
}

#[test]
fn change_head_reports_an_unreachable_server_as_transient() {
    // Bind a port, then close the listener again: connections are refused.
    let server = tiny_http::Server::http("127.0.0.1:0").expect("loopback server");
    let base = format!("http://{}", server.server_addr());
    drop(server);
    let api = api_for(&base);
    let err = api.change_head(0).unwrap_err();
    assert!(err.is_transient(), "{err:?} must count as offline, the daemon backs off and retries");
}