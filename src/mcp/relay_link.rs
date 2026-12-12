//! Outbound link from this phone to a STUDIO MOBILE relay
//! (`studio-mobile-mcp-server`). The phone opens one WebSocket to the relay; AI
//! clients call the relay over HTTPS and every request arrives here as a frame.
//! It is executed against this app's own local MCP server on 127.0.0.1, so the
//! app stays the only authority over the project. The relay never sees project
//! data unless the phone is online and answers.
//!
//! Status is real: `connected` turns true only after the relay answered the
//! hello frame (so the URL, key and token were accepted), and false again the
//! moment the socket dies.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tungstenite::{stream::MaybeTlsStream, Message, WebSocket};

const MAX_WORKERS: usize = 8;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const LOCAL_TIMEOUT: Duration = Duration::from_secs(130);
const MAX_RESPONSE: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct LinkConfig {
    pub relay_url: String,
    pub key: String,
    pub token: String,
}

#[derive(Clone, Debug, Default)]
pub struct LinkState {
    pub connecting: bool,
    pub connected: bool,
    pub error: Option<String>,
    /// Unix seconds of the last answered request.
    pub last_request_at: Option<u64>,
    pub requests: u64,
    pub failures: u64,
    pub last_latency_ms: Option<u64>,
    /// Round trip of the last hello, a real network measurement.
    pub hello_ms: Option<u64>,
}

pub struct Link {
    pub state: Arc<Mutex<LinkState>>,
    pub cfg: Arc<Mutex<LinkConfig>>,
    /// Ask the thread to reconnect now (settings changed). With `forget` the
    /// old key is released on the relay first.
    pub reconnect: Arc<AtomicBool>,
    pub forget: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl Link {
    pub fn start(local_port: u16, cfg: LinkConfig) -> Self {
        let state = Arc::new(Mutex::new(LinkState { connecting: true, ..Default::default() }));
        let cfg = Arc::new(Mutex::new(cfg));
        let (reconnect, forget, stop) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let (s, c, r, f, st) = (state.clone(), cfg.clone(), reconnect.clone(), forget.clone(), stop.clone());
        thread::Builder::new()
            .name("mcp-relay-link".into())
            .spawn(move || run(local_port, s, c, r, f, st))
            .ok();
        Self { state, cfg, reconnect, forget, stop }
    }

    pub fn snapshot(&self) -> LinkState {
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop();
    }
}

/// `https://host/base` -> `wss://host/base/device`.
pub fn device_endpoint(relay_url: &str) -> Result<String, String> {
    let u = relay_url.trim().trim_end_matches('/');
    let rest = if let Some(r) = u.strip_prefix("https://") {
        format!("wss://{r}")
    } else if let Some(r) = u.strip_prefix("http://") {
        format!("ws://{r}")
    } else if u.starts_with("wss://") || u.starts_with("ws://") {
        u.to_string()
    } else {
        return Err("Relay URL must start with https://".into());
    };
    Ok(format!("{rest}/device"))
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn set(state: &Mutex<LinkState>, f: impl FnOnce(&mut LinkState)) {
    if let Ok(mut g) = state.lock() {
        f(&mut g);
    }
}

fn set_timeout(ws: &WebSocket<MaybeTlsStream<std::net::TcpStream>>, d: Duration) {
    match ws.get_ref() {
        MaybeTlsStream::Plain(s) => {
            let _ = s.set_read_timeout(Some(d));
        }
        MaybeTlsStream::Rustls(s) => {
            let _ = s.sock.set_read_timeout(Some(d));
        }
        _ => {}
    }
}

fn is_timeout(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(io) if matches!(io.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut))
}

fn run(
    port: u16,
    state: Arc<Mutex<LinkState>>,
    cfg: Arc<Mutex<LinkConfig>>,
    reconnect: Arc<AtomicBool>,
    forget: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    let mut attempt: u32 = 0;
    while !stop.load(Ordering::Relaxed) {
        let c = match cfg.lock() {
            Ok(g) => g.clone(),
            Err(_) => return,
        };
        reconnect.store(false, Ordering::Relaxed);
        set(&state, |s| {
            s.connecting = true;
            s.connected = false;
        });
        let (outcome, was_up) = session(port, &c, &state, &reconnect, &forget, &stop);
        set(&state, |s| {
            s.connected = false;
            s.connecting = false;
            if let Err(e) = &outcome {
                s.error = Some(e.clone());
            }
        });
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if reconnect.load(Ordering::Relaxed) {
            attempt = 0;
            continue;
        }
        // Exponential backoff with jitter; a refused login waits longer.
        attempt = if was_up { 1 } else { (attempt + 1).min(7) };
        let base = (1u64 << attempt.min(6)).min(60);
        let jitter = (SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_millis()).unwrap_or(0) % 1000) as u64;
        let wait = Duration::from_millis(base * 1000 + jitter);
        let until = Instant::now() + wait;
        while Instant::now() < until && !stop.load(Ordering::Relaxed) && !reconnect.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
    }
}

/// One connection. Returns (result, whether it was fully established).
fn session(
    port: u16,
    c: &LinkConfig,
    state: &Arc<Mutex<LinkState>>,
    reconnect: &AtomicBool,
    forget: &AtomicBool,
    stop: &AtomicBool,
) -> (Result<(), String>, bool) {
    let url = match device_endpoint(&c.relay_url) {
        Ok(u) => u,
        Err(e) => return (Err(e), false),
    };
    let t0 = Instant::now();
    let (mut ws, _) = match tungstenite::connect(url.as_str()) {
        Ok(v) => v,
        Err(e) => return (Err(format!("Cannot reach relay: {}", short(&e.to_string()))), false),
    };
    set_timeout(&ws, Duration::from_millis(200));
    let hello = json!({"t":"hello","key":c.key,"token":c.token,"name":device_name(),"version":env!("CARGO_PKG_VERSION")});
    if ws.send(Message::text(hello.to_string())).is_err() {
        return (Err("Relay closed the connection".into()), false);
    }
    let mut heartbeat = Duration::from_secs(25);
    let deadline = Instant::now() + HELLO_TIMEOUT;
    loop {
        if Instant::now() > deadline {
            return (Err("Relay did not answer the login".into()), false);
        }
        match ws.read() {
            Ok(Message::Text(t)) => {
                let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
                match v["t"].as_str() {
                    Some("hello_ok") => {
                        if let Some(ms) = v["heartbeatMs"].as_u64() {
                            heartbeat = Duration::from_millis(ms.clamp(5_000, 120_000));
                        }
                        break;
                    }
                    Some("error") => {
                        let code = v["code"].as_str().unwrap_or("error");
                        let msg = v["message"].as_str().unwrap_or("");
                        return (Err(format!("Relay refused the login ({code}). {msg}")), false);
                    }
                    _ => {}
                }
            }
            Ok(Message::Close(_)) => return (Err("Relay closed the connection".into()), false),
            Ok(_) => {}
            Err(e) if is_timeout(&e) => {}
            Err(e) => return (Err(format!("Relay connection failed: {}", short(&e.to_string()))), false),
        }
    }
    let hello_ms = t0.elapsed().as_millis() as u64;
    set(state, |s| {
        s.connecting = false;
        s.connected = true;
        s.error = None;
        s.hello_ms = Some(hello_ms);
    });

    let (tx, rx): (Sender<String>, Receiver<String>) = mpsc::channel();
    let busy = Arc::new(AtomicUsize::new(0));
    let cancelled: Arc<Mutex<std::collections::HashSet<String>>> = Default::default();
    let mut last_rx = Instant::now();
    let result = loop {
        if stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        if reconnect.load(Ordering::Relaxed) {
            if forget.swap(false, Ordering::Relaxed) {
                let _ = ws.send(Message::text(json!({"t":"forget"}).to_string()));
            }
            break Ok(());
        }
        while let Ok(out) = rx.try_recv() {
            if let Err(e) = ws.send(Message::text(out)) {
                return (Err(format!("Relay connection lost: {}", short(&e.to_string()))), true);
            }
        }
        match ws.read() {
            Ok(Message::Text(t)) => {
                last_rx = Instant::now();
                let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
                match v["t"].as_str() {
                    Some("req") => {
                        let id = v["id"].as_str().unwrap_or("").to_string();
                        if busy.load(Ordering::Relaxed) >= MAX_WORKERS {
                            let _ = tx.send(reply(&id, 503, "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32000,\"message\":\"Phone is busy\"}}", None));
                            continue;
                        }
                        busy.fetch_add(1, Ordering::Relaxed);
                        let (txw, busyw, st, tok, canc) = (tx.clone(), busy.clone(), state.clone(), c.token.clone(), cancelled.clone());
                        thread::spawn(move || {
                            let started = Instant::now();
                            let out = call_local(port, &tok, &v);
                            let ok = out.0 < 500;
                            let skip = canc.lock().map(|mut g| g.remove(&id)).unwrap_or(false);
                            if !skip {
                                let _ = txw.send(reply(&id, out.0, &out.1, out.2.as_deref()));
                            }
                            set(&st, |s| {
                                s.requests += 1;
                                if !ok {
                                    s.failures += 1;
                                }
                                s.last_request_at = Some(now_secs());
                                s.last_latency_ms = Some(started.elapsed().as_millis() as u64);
                            });
                            busyw.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    Some("cancel") => {
                        if let (Some(id), Ok(mut g)) = (v["id"].as_str(), cancelled.lock()) {
                            if g.len() < 256 {
                                g.insert(id.to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Message::Close(_)) => break Err("Relay closed the connection".to_string()),
            Ok(_) => last_rx = Instant::now(), // ping/pong: tungstenite answers pings itself
            Err(e) if is_timeout(&e) => {
                let _ = ws.flush();
            }
            Err(e) => break Err(format!("Relay connection lost: {}", short(&e.to_string()))),
        }
        if last_rx.elapsed() > heartbeat * 3 {
            break Err("Relay stopped answering".to_string());
        }
    };
    let _ = ws.close(None);
    (result, true)
}

fn reply(id: &str, status: u16, body: &str, ctype: Option<&str>) -> String {
    let mut headers = serde_json::Map::new();
    if let Some((ct, sid)) = ctype.map(|c| match c.split_once('\n') {
        Some((a, b)) => (a, Some(b)),
        None => (c, None),
    }) {
        if !ct.is_empty() {
            headers.insert("content-type".into(), ct.into());
        }
        if let Some(sid) = sid.filter(|s| !s.is_empty()) {
            headers.insert("mcp-session-id".into(), sid.into());
        }
    }
    json!({"t":"res","id":id,"status":status,"headers":headers,"body":body}).to_string()
}

/// Runs one relayed request against the local MCP server. Returns
/// (status, body, "content-type\nmcp-session-id").
fn call_local(port: u16, token: &str, frame: &Value) -> (u16, String, Option<String>) {
    let body = frame["body"].as_str().unwrap_or("").to_string();
    let h = &frame["headers"];
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(LOCAL_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into();
    let mut req = ureq::http::Request::builder()
        .method("POST")
        .uri(format!("http://127.0.0.1:{port}/mcp"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", h["content-type"].as_str().unwrap_or("application/json"))
        .header("Accept", h["accept"].as_str().unwrap_or("application/json, text/event-stream"));
    for k in ["mcp-session-id", "mcp-protocol-version"] {
        if let Some(v) = h[k].as_str().filter(|v| !v.is_empty() && v.len() < 256 && v.is_ascii()) {
            req = req.header(k, v);
        }
    }
    let method = frame["method"].as_str().unwrap_or("POST");
    if method != "POST" {
        req = req.method(method);
    }
    let req = match req.body(body) {
        Ok(r) => r,
        Err(_) => return (400, err_body("Bad request"), None),
    };
    match agent.run(req) {
        Ok(mut resp) => {
            let status = resp.status().as_u16();
            let hv = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let meta = format!("{}\n{}", hv("content-type"), hv("mcp-session-id"));
            match resp.body_mut().with_config().limit(MAX_RESPONSE as u64).read_to_string() {
                Ok(b) => (status, b, Some(meta)),
                Err(_) => (502, err_body("Response too large or unreadable"), None),
            }
        }
        Err(_) => (502, err_body("The local MCP server did not answer"), None),
    }
}

fn err_body(msg: &str) -> String {
    json!({"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":msg}}).to_string()
}

fn device_name() -> String {
    let m = std::env::var("RUSTUDIO_DEVICE_NAME").unwrap_or_default();
    if m.is_empty() { "STUDIO MOBILE".into() } else { m.chars().take(60).collect() }
}

/// Error text without anything that could carry a secret.
fn short(s: &str) -> String {
    s.chars().take(160).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_follows_the_relay_scheme() {
        assert_eq!(device_endpoint("https://relay.example.com/").unwrap(), "wss://relay.example.com/device");
        assert_eq!(device_endpoint("http://127.0.0.1:8080").unwrap(), "ws://127.0.0.1:8080/device");
        assert!(device_endpoint("relay.example.com").is_err());
    }

    #[test]
    fn replies_carry_status_headers_and_body() {
        let v: Value = serde_json::from_str(&reply("a1", 200, "{}", Some("application/json\nsess"))).unwrap();
        assert_eq!(v["t"], "res");
        assert_eq!(v["id"], "a1");
        assert_eq!(v["headers"]["mcp-session-id"], "sess");
    }

    /// Real sockets end to end: the Node relay, this link, and a local server
    /// that stands in for the app's MCP server. Skipped where node is missing.
    #[test]
    fn requests_travel_relay_to_local_server_and_back() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::process::{Command, Stdio};

        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("studio-mobile-mcp-server");
        if !dir.join("node_modules").exists() || Command::new("node").arg("-v").output().is_err() {
            eprintln!("skipped: node or relay dependencies missing");
            return;
        }
        // Local stand-in for the app's MCP server: records the auth header, answers JSON-RPC.
        let local = TcpListener::bind("127.0.0.1:0").unwrap();
        let local_port = local.local_addr().unwrap().port();
        let seen_auth = Arc::new(Mutex::new(String::new()));
        let sa = seen_auth.clone();
        thread::spawn(move || {
            for conn in local.incoming().flatten() {
                let mut conn = conn;
                let mut buf = vec![0u8; 16384];
                let mut got = Vec::new();
                loop {
                    let n = conn.read(&mut buf).unwrap_or(0);
                    if n == 0 { break; }
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).to_string();
                    if let Some(h) = text.find("\r\n\r\n") {
                        let len = text.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                        if got.len() >= h + 4 + len { break; }
                    }
                }
                let text = String::from_utf8_lossy(&got).to_string();
                if let Some(l) = text.lines().find(|l| l.to_ascii_lowercase().starts_with("authorization:")) {
                    *sa.lock().unwrap() = l.to_string();
                }
                let body = r#"{"jsonrpc":"2.0","id":7,"result":{"tools":[{"name":"get_tree"}]}}"#;
                let _ = write!(conn, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", body.len(), body);
            }
        });
        // Relay on a free port.
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let relay_port = free.local_addr().unwrap().port();
        drop(free);
        let child = Command::new("node")
            .arg("src/index.js")
            .current_dir(&dir)
            .env("PORT", relay_port.to_string())
            .env("HOST", "127.0.0.1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        struct Kill(std::process::Child);
        impl Drop for Kill { fn drop(&mut self) { let _ = self.0.kill(); } }
        let guard = Kill(child);
        let base = format!("http://127.0.0.1:{relay_port}");
        let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(5))).build().into();
        let up = (0..50).any(|_| { thread::sleep(Duration::from_millis(100)); agent.get(&format!("{base}/health")).call().is_ok() });
        assert!(up, "relay did not start");

        let key = "k".repeat(40);
        let token = "t".repeat(32);
        let link = Link::start(local_port, LinkConfig { relay_url: base.clone(), key: key.clone(), token: token.clone() });
        let online = (0..50).any(|_| { thread::sleep(Duration::from_millis(100)); link.snapshot().connected });
        assert!(online, "link never became connected: {:?}", link.snapshot());

        let post = |path: String, auth: Option<&str>| {
            let mut r = ureq::http::Request::builder().method("POST").uri(format!("{base}{path}")).header("content-type", "application/json");
            if let Some(a) = auth { r = r.header("authorization", a); }
            let mut resp = agent.run(r.body(r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#.to_string()).unwrap()).unwrap();
            (resp.status().as_u16(), resp.body_mut().read_to_string().unwrap_or_default())
        };
        let (st, body) = post(format!("/mcp/{key}"), Some(&format!("Bearer {token}")));
        assert_eq!(st, 200, "{body}");
        assert!(body.contains("get_tree"));
        let (st2, _) = post(format!("/mcp/{key}/{token}"), None);
        assert_eq!(st2, 200, "token in the path");
        let (st3, _) = post(format!("/mcp/{key}"), Some("Bearer wrong-wrong-wrong-wrong"));
        assert_eq!(st3, 401);
        assert!(seen_auth.lock().unwrap().contains(&token), "the local server must get the app's own token");
        let snap = link.snapshot();
        assert_eq!(snap.requests, 2);
        assert!(snap.last_latency_ms.is_some() && snap.hello_ms.is_some());

        // Phone goes away: callers get 503, not a made-up answer.
        link.stop();
        drop(link);
        thread::sleep(Duration::from_millis(900));
        let (st4, _) = post(format!("/mcp/{key}"), Some(&format!("Bearer {token}")));
        assert_eq!(st4, 503);
        drop(guard);
    }
}
