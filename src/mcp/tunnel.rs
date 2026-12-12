//! Public access to the local MCP server, in one of two modes:
//!
//! * **Relay** (a relay URL is configured): the phone keeps an outbound
//!   WebSocket to a STUDIO MOBILE relay (`studio-mobile-mcp-server`, see
//!   `relay_link.rs`). No third party tunnel is involved.
//! * **Direct tunnel** (no relay URL): the old localtunnel bridge, which gives
//!   a temporary public URL straight to `127.0.0.1:<local_port>`. MCP's Bearer
//!   token authenticates every request. No permanent URL exists in this mode.

use std::io;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use super::relay_link::{Link, LinkConfig};
use super::settings::normalize_relay_url;


#[derive(Clone, Debug, Default)]
pub struct TunnelState {
    pub running: bool,
    pub connecting: bool,
    pub public_url: Option<String>,
    pub error: Option<String>,
    pub permanent_url: Option<String>,
    pub relay_registered: bool,
    pub relay_error: Option<String>,
}

#[derive(Clone, Debug)]
struct RelayConfig {
    relay_url: String,
    connect_code: String,
    bearer_token: String,
}

impl RelayConfig {
    /// The URL an AI client uses. The token rides in the path for clients that
    /// cannot send headers. Empty when no relay is configured.
    fn permanent_url(&self) -> String {
        let base = normalize_relay_url(&self.relay_url);
        if base.is_empty() || self.connect_code.is_empty() {
            return String::new();
        }
        format!("{}/mcp/{}/{}", base.trim_end_matches('/'), self.connect_code, self.bearer_token)
    }
}

pub struct PublicTunnel {
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<TunnelState>>,
    relay: Arc<Mutex<RelayConfig>>,
    local_port: u16,
    /// Present in relay mode.
    link: Option<Link>,
}

impl PublicTunnel {
    pub fn start(
        local_port: u16,
        relay_url: String,
        connect_code: String,
        bearer_token: String,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let cfg = RelayConfig {
            relay_url: normalize_relay_url(&relay_url),
            connect_code,
            bearer_token,
        };
        let relay_mode = !cfg.relay_url.is_empty();
        let state = Arc::new(Mutex::new(TunnelState {
            running: true,
            connecting: true,
            ..Default::default()
        }));
        let link = relay_mode.then(|| {
            Link::start(
                local_port,
                LinkConfig {
                    relay_url: cfg.relay_url.clone(),
                    key: cfg.connect_code.clone(),
                    token: cfg.bearer_token.clone(),
                },
            )
        });
        let relay = Arc::new(Mutex::new(cfg));
        if link.is_none() {
            let stop_bg = stop.clone();
            let state_bg = state.clone();
            thread::Builder::new()
                .name("mcp-public-tunnel".into())
                .spawn(move || run_tunnel(local_port, stop_bg, state_bg))
                .ok();
        }
        Self { stop, state, relay, local_port, link }
    }

    /// True when this tunnel goes through a STUDIO MOBILE relay.
    pub fn is_relay(&self) -> bool {
        self.link.is_some()
    }

    pub fn link(&self) -> Option<&Link> {
        self.link.as_ref()
    }

    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    pub fn snapshot(&self) -> TunnelState {
        if let Some(link) = &self.link {
            let l = link.snapshot();
            let url = self.relay.lock().map(|c| c.permanent_url()).unwrap_or_default();
            return TunnelState {
                running: !self.stop.load(Ordering::Relaxed),
                connecting: l.connecting,
                public_url: None,
                error: None,
                permanent_url: (!url.is_empty()).then_some(url),
                relay_registered: l.connected,
                relay_error: if l.connected { None } else { l.error },
            };
        }
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Applies a changed key, token or relay URL to a running relay link. The
    /// old key is released on the relay first, so a new token can claim it.
    pub fn update_relay(&self, relay_url: String, connect_code: String, bearer_token: String) {
        let new_cfg = RelayConfig {
            relay_url: normalize_relay_url(&relay_url),
            connect_code,
            bearer_token,
        };
        if let Ok(mut g) = self.relay.lock() {
            *g = new_cfg.clone();
        }
        if let Some(link) = &self.link {
            link.forget.store(true, Ordering::Relaxed);
            link.reconnect.store(true, Ordering::Relaxed);
            // The thread reads the new config on its next connect.
            if let Ok(mut c) = link.cfg.lock() {
                c.relay_url = new_cfg.relay_url;
                c.key = new_cfg.connect_code;
                c.token = new_cfg.bearer_token;
            }
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(link) = &self.link {
            link.stop();
        }
        if let Ok(mut g) = self.state.lock() {
            g.running = false;
            g.connecting = false;
        }
    }
}

impl Drop for PublicTunnel {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_tunnel(local_port: u16, stop: Arc<AtomicBool>, state: Arc<Mutex<TunnelState>>) {
    let reg = register_tunnel();
    let (host, remote_port, url, max_conn) = match reg {
        Ok(v) => v,
        Err(e) => {
            if let Ok(mut g) = state.lock() {
                g.running = false;
                g.connecting = false;
                g.error = Some(e);
            }
            return;
        }
    };
    let mcp_url = format!("{}/mcp", url.trim_end_matches('/'));
    if let Ok(mut g) = state.lock() {
        g.connecting = false;
        g.public_url = Some(mcp_url.clone());
        g.error = None;
    }

    let pool_size = max_conn.clamp(1, 6);
    let mut workers = Vec::with_capacity(pool_size);
    for _ in 0..pool_size {
        let stop_w = stop.clone();
        let host_w = host.clone();
        workers.push(thread::spawn(move || {
            while !stop_w.load(Ordering::Relaxed) {
                match TcpStream::connect((host_w.as_str(), remote_port)) {
                    Ok(remote) => {
                        let _ = remote.set_nodelay(true);
                        if bridge_once(remote, local_port, &stop_w).is_err() {
                            thread::sleep(Duration::from_millis(250));
                        }
                    }
                    Err(_) => {
                        thread::sleep(Duration::from_millis(600));
                    }
                }
            }
        }));
    }
    for w in workers {
        let _ = w.join();
    }
}

fn register_tunnel() -> Result<(String, u16, String, usize), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .into();
    let mut last_err = String::new();
    for (host, endpoint) in [
        ("localtunnel.me", "https://localtunnel.me/?new"),
        ("loca.lt", "https://loca.lt/?new"),
    ] {
        match agent.get(endpoint).call() {
            Ok(mut resp) => {
                let body: serde_json::Value = resp
                    .body_mut()
                    .read_json()
                    .map_err(|e| format!("Invalid tunnel response: {e}"))?;
                let url = body
                    .get("url")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Tunnel response missing url".to_string())?
                    .to_string();
                let port = body
                    .get("port")
                    .and_then(|v| v.as_u64())
                    .and_then(|p| u16::try_from(p).ok())
                    .ok_or_else(|| "Tunnel response missing port".to_string())?;
                let max_conn = body
                    .get("max_conn_count")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(4) as usize;
                return Ok((host.to_string(), port, url, max_conn));
            }
            Err(e) => {
                last_err = format!("{endpoint}: {e}");
            }
        }
    }
    Err(format!("Could not open public tunnel ({last_err})"))
}

fn bridge_once(mut remote: TcpStream, local_port: u16, stop: &AtomicBool) -> io::Result<()> {
    use std::io::{Read, Write};
    // Wait for the first bytes from the remote client before connecting to the local MCP server.
    // Connecting eagerly causes the local HTTP server to time out idle pool sockets and drop the tunnel (503).
    let _ = remote.set_read_timeout(Some(Duration::from_millis(500)));
    let mut first = [0u8; 4096];
    let first_n = loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        match remote.read(&mut first) {
            Ok(0) => return Ok(()),
            Ok(n) => break n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => continue,
            Err(e) => return Err(e),
        }
    };
    let _ = remote.set_read_timeout(None);
    let mut local = TcpStream::connect(("127.0.0.1", local_port))?;
    let _ = local.set_nodelay(true);
    local.write_all(&first[..first_n])?;
    let mut r_in = remote.try_clone()?;
    let mut l_out = local.try_clone()?;
    let mut l_in = local;
    let mut r_out = remote;
    let t = thread::spawn(move || {
        let _ = io::copy(&mut r_in, &mut l_out);
        let _ = l_out.shutdown(std::net::Shutdown::Write);
    });
    if !stop.load(Ordering::Relaxed) {
        let _ = io::copy(&mut l_in, &mut r_out);
        let _ = r_out.shutdown(std::net::Shutdown::Write);
    }
    let _ = t.join();
    Ok(())
}
