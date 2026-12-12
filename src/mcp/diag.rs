//! MCP diagnostics: every row is a real probe (a request that really goes out)
//! or a real counter. A component is "OK" only if its probe just passed. A
//! component that is off or not set up says so instead of looking healthy.
//! Tokens are used to authenticate probes but never written into any detail text.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::relay_link::LinkState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    Fail,
    /// Off or not configured: not a failure, but not working either.
    Idle,
}

#[derive(Clone, Debug)]
pub struct Check {
    pub name: &'static str,
    pub status: Status,
    pub detail: String,
    pub ms: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct Diag {
    pub checks: Vec<Check>,
    pub running: bool,
    pub finished_at: Option<Instant>,
    /// Number of tools the running server really lists.
    pub tools_listed: Option<usize>,
}

pub type Shared = Arc<Mutex<Diag>>;

#[derive(Clone)]
pub struct Input {
    pub port: Option<u16>,
    pub require_token: bool,
    pub token: String,
    pub relay_url: String,
    /// `<relay>/mcp/<key>/<token>` or empty.
    pub permanent_url: String,
    pub link: Option<LinkState>,
    pub direct_url: Option<String>,
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into()
}

/// One JSON-RPC POST. Returns (status, json body, session id, elapsed ms).
fn rpc(url: &str, bearer: Option<&str>, session: Option<&str>, body: &Value) -> Result<(u16, Value, Option<String>, u64), String> {
    let t0 = Instant::now();
    let mut req = ureq::http::Request::builder()
        .method("POST")
        .uri(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    if let Some(b) = bearer {
        req = req.header("Authorization", format!("Bearer {b}"));
    }
    if let Some(s) = session {
        req = req.header("Mcp-Session-Id", s);
    }
    let req = req.body(body.to_string()).map_err(|_| "bad request".to_string())?;
    let mut resp = agent().run(req).map_err(|e| no_secret(&e.to_string()))?;
    let status = resp.status().as_u16();
    let sid = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()).map(String::from);
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    let v = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok((status, v, sid, t0.elapsed().as_millis() as u64))
}

/// Error text that is safe to show: nothing after the host of a URL.
fn no_secret(s: &str) -> String {
    s.split_whitespace()
        .map(|w| {
            if let Some(i) = w.find("/mcp/") { format!("{}/mcp/…", &w[..i]) } else { w.to_string() }
        })
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect()
}

fn init_msg() -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"studio-mobile-diagnostics","version":"1"}}})
}

fn list_msg() -> Value {
    json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})
}

fn tools_in(v: &Value) -> Option<usize> {
    v["result"]["tools"].as_array().map(|a| a.len())
}

pub fn run_checks(input: &Input) -> (Vec<Check>, Option<usize>) {
    let mut out = Vec::new();
    let mut tools = None;
    let bearer = input.require_token.then_some(input.token.as_str());

    // Local server.
    match input.port {
        None => {
            for n in ["Local server", "Authentication", "Tools discovery"] {
                out.push(Check { name: n, status: Status::Idle, detail: "The MCP server is off.".into(), ms: None });
            }
        }
        Some(port) => {
            let url = format!("http://127.0.0.1:{port}/mcp");
            match rpc(&url, bearer, None, &init_msg()) {
                Ok((200, v, sid, ms)) if v["result"].is_object() => {
                    let proto = v["result"]["protocolVersion"].as_str().unwrap_or("?").to_string();
                    out.push(Check { name: "Local server", status: Status::Ok, detail: format!("Answers initialize (protocol {proto})."), ms: Some(ms) });
                    match rpc(&url, bearer, sid.as_deref(), &list_msg()) {
                        Ok((200, v, _, ms)) if tools_in(&v).is_some() => {
                            let n = tools_in(&v).unwrap_or(0);
                            tools = Some(n);
                            out.push(Check { name: "Tools discovery", status: if n > 0 { Status::Ok } else { Status::Fail }, detail: format!("{n} tools listed."), ms: Some(ms) });
                        }
                        Ok((s, ..)) => out.push(Check { name: "Tools discovery", status: Status::Fail, detail: format!("tools/list returned HTTP {s}."), ms: None }),
                        Err(e) => out.push(Check { name: "Tools discovery", status: Status::Fail, detail: e, ms: None }),
                    }
                }
                Ok((s, ..)) => {
                    out.push(Check { name: "Local server", status: Status::Fail, detail: format!("initialize returned HTTP {s}."), ms: None });
                    out.push(Check { name: "Tools discovery", status: Status::Idle, detail: "Skipped: the local server did not answer.".into(), ms: None });
                }
                Err(e) => {
                    out.push(Check { name: "Local server", status: Status::Fail, detail: e, ms: None });
                    out.push(Check { name: "Tools discovery", status: Status::Idle, detail: "Skipped: the local server did not answer.".into(), ms: None });
                }
            }
            if input.require_token {
                match rpc(&url, None, None, &init_msg()) {
                    Ok((s, ..)) if s == 401 || s == 403 => out.push(Check { name: "Authentication", status: Status::Ok, detail: format!("A request without the token is refused (HTTP {s})."), ms: None }),
                    Ok((s, ..)) => out.push(Check { name: "Authentication", status: Status::Fail, detail: format!("A request without a token got HTTP {s}: the server is not protected."), ms: None }),
                    Err(e) => out.push(Check { name: "Authentication", status: Status::Fail, detail: e, ms: None }),
                }
            } else {
                out.push(Check { name: "Authentication", status: Status::Fail, detail: "The token requirement is off: any program on this device can call the tools.".into(), ms: None });
            }
        }
    }

    // Relay server and link.
    if input.relay_url.is_empty() {
        for n in ["Relay server", "Phone to relay link", "AI client path"] {
            out.push(Check { name: n, status: Status::Idle, detail: "No relay URL is set.".into(), ms: None });
        }
    } else {
        let t0 = Instant::now();
        match agent().get(&format!("{}/health", input.relay_url.trim_end_matches('/'))).call() {
            Ok(mut r) if r.status().as_u16() == 200 => {
                let v: Value = r.body_mut().read_to_string().ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
                let online = v["devicesOnline"].as_u64().map(|n| format!(" {n} phone(s) connected.")).unwrap_or_default();
                out.push(Check { name: "Relay server", status: Status::Ok, detail: format!("Health check passed.{online}"), ms: Some(t0.elapsed().as_millis() as u64) });
            }
            Ok(r) => out.push(Check { name: "Relay server", status: Status::Fail, detail: format!("Health check returned HTTP {}.", r.status().as_u16()), ms: None }),
            Err(e) => out.push(Check { name: "Relay server", status: Status::Fail, detail: no_secret(&e.to_string()), ms: None }),
        }
        match &input.link {
            Some(l) if l.connected => {
                let last = l.last_request_at.map(|t| {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(t);
                    format!(", last request {}s ago", now.saturating_sub(t))
                });
                out.push(Check {
                    name: "Phone to relay link",
                    status: Status::Ok,
                    detail: format!("Connected. {} request(s) answered, {} failed{}.", l.requests, l.failures, last.unwrap_or_default()),
                    ms: l.hello_ms,
                });
            }
            Some(l) if l.connecting => out.push(Check { name: "Phone to relay link", status: Status::Idle, detail: "Connecting…".into(), ms: None }),
            Some(l) => out.push(Check { name: "Phone to relay link", status: Status::Fail, detail: l.error.clone().unwrap_or_else(|| "Not connected.".into()), ms: None }),
            None => out.push(Check { name: "Phone to relay link", status: Status::Idle, detail: "Public access is off. Turn it on in Connect.".into(), ms: None }),
        }
        // The whole path an AI app takes: relay -> phone -> local server.
        if input.link.as_ref().is_some_and(|l| l.connected) && !input.permanent_url.is_empty() {
            match rpc(&input.permanent_url, None, None, &list_msg()) {
                Ok((200, v, _, ms)) if tools_in(&v).is_some() => out.push(Check { name: "AI client path", status: Status::Ok, detail: format!("Through the relay: {} tools listed.", tools_in(&v).unwrap_or(0)), ms: Some(ms) }),
                Ok((s, ..)) => out.push(Check { name: "AI client path", status: Status::Fail, detail: format!("Through the relay: HTTP {s}."), ms: None }),
                Err(e) => out.push(Check { name: "AI client path", status: Status::Fail, detail: e, ms: None }),
            }
        } else {
            out.push(Check { name: "AI client path", status: Status::Idle, detail: "Skipped: the phone is not connected to the relay.".into(), ms: None });
        }
    }

    // Direct tunnel (only when no relay is used).
    if let Some(url) = &input.direct_url {
        let target = if url.ends_with("/mcp") { url.clone() } else { format!("{}/mcp", url.trim_end_matches('/')) };
        match rpc(&target, bearer, None, &init_msg()) {
            Ok((200, v, _, ms)) if v["result"].is_object() => out.push(Check { name: "Direct tunnel", status: Status::Ok, detail: "The public tunnel reaches this app.".into(), ms: Some(ms) }),
            Ok((s, ..)) => out.push(Check { name: "Direct tunnel", status: Status::Fail, detail: format!("HTTP {s} through the tunnel."), ms: None }),
            Err(e) => out.push(Check { name: "Direct tunnel", status: Status::Fail, detail: e, ms: None }),
        }
    }
    (out, tools)
}

/// Starts the checks on a background thread; the UI keeps drawing.
pub fn start(shared: &Shared, input: Input) {
    {
        let Ok(mut g) = shared.lock() else { return };
        if g.running {
            return;
        }
        g.running = true;
    }
    let shared = shared.clone();
    thread::Builder::new()
        .name("mcp-diagnostics".into())
        .spawn(move || {
            let (checks, tools) = run_checks(&input);
            if let Ok(mut g) = shared.lock() {
                g.checks = checks;
                g.tools_listed = tools;
                g.running = false;
                g.finished_at = Some(Instant::now());
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Input {
        Input { port: None, require_token: true, token: "secret-token-value".into(), relay_url: String::new(), permanent_url: String::new(), link: None, direct_url: None }
    }

    #[test]
    fn nothing_is_ok_when_everything_is_off() {
        let (checks, tools) = run_checks(&base());
        assert!(tools.is_none());
        assert!(checks.iter().all(|c| c.status == Status::Idle), "{checks:?}");
    }

    #[test]
    fn a_dead_port_is_a_failure_not_a_pass() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let mut i = base();
        i.port = Some(port);
        let (checks, _) = run_checks(&i);
        let local = checks.iter().find(|c| c.name == "Local server").unwrap();
        assert_eq!(local.status, Status::Fail);
        assert!(!checks.iter().any(|c| c.detail.contains("secret-token-value")));
    }

    #[test]
    fn error_text_never_carries_a_url_secret() {
        let s = no_secret("failed to connect https://relay.example.com/mcp/KEY123/TOKEN456 refused");
        assert!(!s.contains("KEY123") && !s.contains("TOKEN456"));
    }
}
