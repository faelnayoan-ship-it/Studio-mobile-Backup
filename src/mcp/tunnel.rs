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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::relay_link::{Link, LinkConfig};
use super::settings::normalize_relay_url;


/// Bumped by the Android shell whenever the network changes (Wi-Fi to mobile,
/// a lost or regained connection): the tunnel and the relay link reconnect at
/// once instead of waiting for a dead socket to time out.
static NETWORK_EPOCH: AtomicU64 = AtomicU64::new(0);

pub fn network_changed() {
    NETWORK_EPOCH.fetch_add(1, Ordering::Relaxed);
}

pub fn network_epoch() -> u64 {
    NETWORK_EPOCH.load(Ordering::Relaxed)
}

#[derive(Clone, Debug, Default)]
pub struct TunnelState {
    pub running: bool,
    pub connecting: bool,
    pub public_url: Option<String>,
    pub error: Option<String>,
    pub permanent_url: Option<String>,
    pub relay_registered: bool,
    pub relay_error: Option<String>,
    /// Direct mode: the last probe through the public address reached this
    /// phone's own server (so the whole path works, not just the bridge).
    pub verified: bool,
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
                verified: l.connected,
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

    /// The phone's network changed: reconnect the relay link now (the direct
    /// tunnel watches `network_epoch` itself).
    pub fn on_network_change(&self) {
        if let Some(link) = &self.link {
            link.reconnect.store(true, Ordering::Relaxed);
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

/// Seconds between probes of the public address, and how many failed probes
/// in a row mean the tunnel is dead (a lost registration, a changed network).
const PROBE_EVERY: Duration = Duration::from_secs(20);
const PROBE_FAILS: u32 = 2;

/// Keeps a localtunnel alive: registers, bridges, and probes the public
/// address through the internet. When the registration is lost, the probe
/// fails twice, the network changes or registering fails, it registers again,
/// asking for the same address as before so the AI client's connector keeps
/// working whenever the server still has it free.
fn run_tunnel(local_port: u16, stop: Arc<AtomicBool>, state: Arc<Mutex<TunnelState>>) {
    let mut name = load_name();
    let mut failures: u32 = 0;
    while !stop.load(Ordering::Relaxed) {
        let epoch = network_epoch();
        let (host, remote_port, url, max_conn) = match register_tunnel(name.as_deref()) {
            Ok(v) => v,
            Err(e) => {
                failures = (failures + 1).min(8);
                let wait = retry_wait(failures);
                if let Ok(mut g) = state.lock() {
                    g.running = true;
                    g.connecting = true;
                    g.verified = false;
                    g.public_url = None;
                    g.error = Some(format!("{e}. Trying again in {} s.", wait.as_secs()));
                }
                sleep_until_change(wait, &stop, epoch);
                continue;
            }
        };
        failures = 0;
        if let Some(n) = subdomain_of(&url) {
            if name.as_deref() != Some(n.as_str()) {
                save_name(&n);
                name = Some(n);
            }
        }
        let mcp_url = format!("{}/mcp", url.trim_end_matches('/'));
        if let Ok(mut g) = state.lock() {
            g.running = true;
            g.connecting = false;
            g.verified = false;
            g.public_url = Some(mcp_url.clone());
            g.error = None;
        }
        bridge_session(&host, remote_port, max_conn.clamp(1, 6), local_port, &mcp_url, &stop, &state, epoch);
    }
}

fn retry_wait(failures: u32) -> Duration {
    Duration::from_secs((2u64 << failures.min(5)).min(60))
}

fn sleep_until_change(total: Duration, stop: &AtomicBool, epoch: u64) {
    let until = Instant::now() + total;
    while Instant::now() < until && !stop.load(Ordering::Relaxed) && network_epoch() == epoch {
        thread::sleep(Duration::from_millis(250));
    }
}

/// One registration's life: the bridge workers plus the watchdog. Returns
/// when the tunnel should be registered again (or on stop).
#[allow(clippy::too_many_arguments)]
fn bridge_session(host: &str, remote_port: u16, pool: usize, local_port: u16, mcp_url: &str, stop: &AtomicBool, state: &Arc<Mutex<TunnelState>>, epoch: u64) {
    let dead = Arc::new(AtomicBool::new(false));
    for _ in 0..pool {
        let dead_w = dead.clone();
        let host_w = host.to_string();
        thread::Builder::new()
            .name("mcp-tunnel-worker".into())
            .spawn(move || {
                while !dead_w.load(Ordering::Relaxed) {
                    match connect_remote(&host_w, remote_port) {
                        Ok(remote) => {
                            let _ = remote.set_nodelay(true);
                            if bridge_once(remote, local_port, &dead_w).is_err() {
                                thread::sleep(Duration::from_millis(250));
                            }
                        }
                        Err(_) => thread::sleep(Duration::from_millis(600)),
                    }
                }
            })
            .ok();
    }
    let started = Instant::now();
    let mut next_probe = started + Duration::from_secs(3);
    let mut bad: u32 = 0;
    let why = loop {
        if stop.load(Ordering::Relaxed) {
            break None;
        }
        if network_epoch() != epoch {
            break Some("The network changed".to_string());
        }
        if Instant::now() >= next_probe {
            let ok = probe_public(mcp_url);
            next_probe = Instant::now() + if ok { PROBE_EVERY } else { Duration::from_secs(5) };
            if ok {
                bad = 0;
                if let Ok(mut g) = state.lock() {
                    g.verified = true;
                    g.error = None;
                }
            } else {
                bad += 1;
                if let Ok(mut g) = state.lock() {
                    g.verified = false;
                    g.error = Some("The public address is not answering".into());
                }
                if bad >= PROBE_FAILS {
                    break Some("The public address stopped answering".to_string());
                }
            }
        }
        thread::sleep(Duration::from_millis(250));
    };
    dead.store(true, Ordering::Relaxed);
    if let Some(why) = why {
        if let Ok(mut g) = state.lock() {
            g.verified = false;
            g.connecting = true;
            g.error = Some(format!("{why}; connecting again"));
        }
        // A moment for the server to drop the old registration.
        thread::sleep(Duration::from_millis(800));
    }
}

fn connect_remote(host: &str, port: u16) -> io::Result<TcpStream> {
    use std::net::ToSocketAddrs;
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(8)) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Whether a request to the public address gets an answer from this phone's
/// own MCP server (a 401 without the token is the healthy answer; a tunnel
/// that lost its registration answers 404/502/503 or not at all).
fn probe_public(mcp_url: &str) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into();
    match agent.get(mcp_url).header("bypass-tunnel-reminder", "1").call() {
        Ok(resp) => healthy_status(resp.status().as_u16()),
        Err(_) => false,
    }
}

fn healthy_status(code: u16) -> bool {
    matches!(code, 200..=299 | 400 | 401 | 403 | 405 | 406 | 415)
}

/// `https://name.loca.lt` gives `name` (4-63 of a-z, 0-9, `-`).
fn subdomain_of(url: &str) -> Option<String> {
    let host = url.split("://").nth(1)?.split('/').next()?;
    let name = host.split('.').next()?;
    valid_name(name).then(|| name.to_string())
}

fn valid_name(n: &str) -> bool {
    (4..=63).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn name_file() -> Option<std::path::PathBuf> {
    Some(rustudio_core::paths::data().join("mcp-tunnel-name.txt"))
}

fn load_name() -> Option<String> {
    let t = std::fs::read_to_string(name_file()?).ok()?;
    let t = t.trim();
    valid_name(t).then(|| t.to_string())
}

fn save_name(n: &str) {
    if let Some(f) = name_file() {
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(f, n);
    }
}

fn register_tunnel(want: Option<&str>) -> Result<(String, u16, String, usize), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .into();
    let mut last_err = String::new();
    for host in ["localtunnel.me", "loca.lt"] {
        // Asking for the old name gets it back when the server has let go of
        // it; otherwise the server hands out a new random one.
        let endpoint = match want {
            Some(n) => format!("https://{host}/{n}"),
            None => format!("https://{host}/?new"),
        };
        match agent.get(&endpoint).call() {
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
                last_err = format!("{host}: {e}");
            }
        }
    }
    Err(format!("Could not open the public tunnel ({last_err})"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subdomain_is_read_from_the_public_url() {
        assert_eq!(subdomain_of("https://cyan-hats-own.loca.lt").as_deref(), Some("cyan-hats-own"));
        assert_eq!(subdomain_of("https://cyan-hats-own.loca.lt/").as_deref(), Some("cyan-hats-own"));
        assert_eq!(subdomain_of("https://ab.loca.lt"), None);
        assert_eq!(subdomain_of("https://UPPER.loca.lt"), None);
        assert_eq!(subdomain_of("nonsense"), None);
    }

    #[test]
    fn only_a_live_server_counts_as_healthy() {
        for ok in [200, 401, 405] {
            assert!(healthy_status(ok), "{ok}");
        }
        for bad in [404, 502, 503, 511, 0, 500] {
            assert!(!healthy_status(bad), "{bad}");
        }
    }

    #[test]
    fn retries_back_off_and_stop_growing() {
        assert!(retry_wait(1) < retry_wait(3));
        assert_eq!(retry_wait(8), Duration::from_secs(60));
    }

    #[test]
    fn a_network_change_is_seen() {
        let e = network_epoch();
        network_changed();
        assert!(network_epoch() > e);
    }
}
