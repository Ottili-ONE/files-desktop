//! Signing in: the person approves this computer in their browser, the browser calls back to a port on this
//! computer only (RFC 8252, loopback + PKCE), and the one-time code is traded for a device token.
use crate::api::Api;
use crate::error::{Error, Result};
use crate::ignore::Os;
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

pub struct Pairing { server: tiny_http::Server, port: u16, verifier: String, challenge: String, state: String, base: String, device_name: String }

fn b64(bytes: &[u8]) -> String { base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes) }
fn random(n: usize) -> String { let mut b = vec![0u8; n]; rand::thread_rng().fill_bytes(&mut b); b64(&b) }

impl Pairing {
    /// Opens the listener on a free port of the loopback interface. Nothing is sent anywhere yet.
    pub fn start(base: &str, device_name: &str) -> Result<Pairing> {
        let server = tiny_http::Server::http("127.0.0.1:0").map_err(|e| Error::other(format!("cannot listen on this computer: {e}")))?;
        let port = server.server_addr().to_ip().map(|a| a.port()).ok_or_else(|| Error::other("no port"))?;
        let verifier = random(48);
        let challenge = b64(&Sha256::digest(verifier.as_bytes()));
        Ok(Pairing { server, port, verifier, challenge, state: random(24), base: base.trim_end_matches('/').to_string(), device_name: device_name.to_string() })
    }

    /// The page the person opens (the app opens it in their browser).
    pub fn authorize_url(&self) -> String {
        let q: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("port", &self.port.to_string()).append_pair("state", &self.state).append_pair("code_challenge", &self.challenge)
            .append_pair("device_name", &self.device_name).append_pair("os", Os::current().api_name()).finish();
        format!("{}/desktop/authorize?{}", self.base, q)
    }

    /// Waits for the browser to come back and trades the code for a token. `cancelled` is polled about twice a second.
    pub fn wait(self, timeout: Duration, cancelled: &dyn Fn() -> bool, page: &dyn Fn(bool) -> String) -> Result<(String, String)> {
        let end = Instant::now() + timeout;
        loop {
            if cancelled() { return Err(Error::other("cancelled")); }
            if Instant::now() > end { return Err(Error::other("timeout")); }
            let Some(req) = self.server.recv_timeout(Duration::from_millis(500)).map_err(Error::Io)? else { continue };
            let url = format!("http://127.0.0.1{}", req.url());
            let parsed = match url::Url::parse(&url) { Ok(u) => u, Err(_) => { let _ = req.respond(tiny_http::Response::empty(400)); continue } };
            if parsed.path() != "/callback" { let _ = req.respond(tiny_http::Response::empty(404)); continue; }
            let get = |k: &str| parsed.query_pairs().find(|(a, _)| a == k).map(|(_, v)| v.into_owned());
            if get("state").as_deref() != Some(self.state.as_str()) { let _ = req.respond(tiny_http::Response::empty(400)); continue; }
            let reply = |ok: bool, req: tiny_http::Request| {
                let h = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap();
                let _ = req.respond(tiny_http::Response::from_string(page(ok)).with_header(h));
            };
            if get("error").is_some() { reply(false, req); return Err(Error::other("denied")); }
            let Some(code) = get("code") else { let _ = req.respond(tiny_http::Response::empty(400)); continue };
            return match Api::redeem_pairing(&self.base, &code, &self.verifier) {
                Ok(d) if !d.token.is_empty() => { reply(true, req); Ok((d.token, d.device_id)) }
                Ok(_) => { reply(false, req); Err(Error::other("the server sent no token")) }
                Err(e) => { reply(false, req); Err(e) }
            };
        }
    }
}

/// The page the browser shows after coming back to this computer.
pub fn result_page(lang: &crate::i18n::Lang, ok: bool) -> String {
    let (title, body) = if ok { (lang.t("browser_ok_title"), lang.t("browser_ok_body")) } else { (lang.t("browser_fail_title"), lang.t("browser_fail_body")) };
    let mark = if ok { "#1f9d55" } else { "#c0392b" };
    format!(
        "<!doctype html><html lang=\"{}\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{title}</title>\
         <body style=\"margin:0;min-height:100vh;display:grid;place-items:center;font:16px system-ui,sans-serif;background:#f6f7f9;color:#1b1f24\">\
         <main style=\"max-width:26rem;padding:2rem;text-align:center\"><div style=\"width:3rem;height:3rem;border-radius:50%;background:{mark};margin:0 auto 1rem\"></div>\
         <h1 style=\"font-size:1.3rem;margin:0 0 .5rem\">{title}</h1><p style=\"margin:0;color:#4a5560\">{body}</p></main></body></html>",
        lang.code()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_authorize_url_carries_a_pkce_challenge_and_the_loopback_port_only() {
        let p = Pairing::start("https://files.staging.ottili.one/", "My Laptop").unwrap();
        let u = url::Url::parse(&p.authorize_url()).unwrap();
        assert_eq!(u.path(), "/desktop/authorize");
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        assert_eq!(q["device_name"], "My Laptop");
        assert_eq!(q["code_challenge"].len(), 43);
        assert!(q["state"].len() >= 16);
        assert_eq!(q["port"].parse::<u16>().unwrap(), p.port);
        assert!(!q.contains_key("code_verifier"));
    }
    #[test]
    fn a_callback_with_the_wrong_state_is_ignored_and_the_right_one_with_an_error_ends_the_wait() {
        let p = Pairing::start("http://127.0.0.1:9", "x").unwrap();
        let (port, state) = (p.port, p.state.clone());
        let t = std::thread::spawn(move || p.wait(Duration::from_secs(5), &|| false, &|ok| format!("ok={ok}")));
        let c = crate::api::client(Duration::from_secs(5));
        assert_eq!(c.get(format!("http://127.0.0.1:{port}/callback?code=x&state=nope")).send().unwrap().status(), 400);
        let r = c.get(format!("http://127.0.0.1:{port}/callback?error=access_denied&state={state}")).send().unwrap();
        assert_eq!(r.text().unwrap(), "ok=false");
        assert!(t.join().unwrap().is_err());
    }
}
