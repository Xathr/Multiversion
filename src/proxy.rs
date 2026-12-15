//! The proxy loop: owns the reactor, maps sockets to connections, runs session checks.

use std::collections::HashMap;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::auth;
use crate::config::Config;
use crate::conn::{Action, Connection, Phase, Shared};
use crate::crypto::ServerKeys;
use crate::log;
use crate::net::reactor::{Event, Handler, Reactor, Token};
use crate::platform::now_millis;

static STOP: AtomicBool = AtomicBool::new(false);

pub fn request_stop() {
    STOP.store(true, Ordering::Relaxed);
    if let Some(handle) = STOP_HANDLE.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        handle.0.stop();
    }
}

fn resolve(addr: &str) -> Result<SocketAddr, String> {
    addr.to_socket_addrs()
        .map_err(|e| format!("cannot resolve {addr}: {e}"))?
        .next()
        .ok_or_else(|| format!("no address for {addr}"))
}

struct ProxyHandler {
    config: Config,
    keys: ServerKeys,
    backend_addr: SocketAddr,
    conns: HashMap<Token, Connection>,
    /// backend token -> client token
    backend_of: HashMap<Token, Token>,
    /// session check id -> client token
    auths: HashMap<u32, Token>,
    /// Pumpkin's last server-list reply and when it arrived (ms).
    status_cache: Option<(u64, String)>,
    /// How many players are in the game and a sum over who they are, as of the last time the
    /// list for `/multiversion status` was made.
    roster: (u64, u64),
    /// The update check or download in progress, as the id the reactor reports it under.
    update: Option<u32>,
    /// Setup steps waiting for the search for Pumpkin's port to end, and that search's id.
    setup_waiting: Option<Vec<crate::config::Need>>,
    port_search: Option<u32>,
    /// The check of Pumpkin's settings that runs once after start.
    setup: crate::setup_check::Check,
    /// New connections per address, for limits.max_connections_per_ip_per_10s.
    rate: crate::ratelimit::ConnectionRate,
}

/// How long a server-list reply from Pumpkin is reused.
const STATUS_CACHE_MS: u64 = 1000;

fn fresh_status(cache: &Option<(u64, String)>) -> Option<&str> {
    cache.as_ref().filter(|(at, _)| now_millis().saturating_sub(*at) < STATUS_CACHE_MS).map(|(_, json)| json.as_str())
}

impl ProxyHandler {
    fn apply(&mut self, reactor: &mut Reactor, client: Token, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::SendClient(bytes) => reactor.send(client, &bytes),
                Action::SendBackend(bytes) => {
                    if let Some(b) = self.conns.get(&client).and_then(|c| c.backend) {
                        reactor.send(b, &bytes);
                    }
                }
                Action::ConnectBackend => match reactor.connect(self.backend_addr) {
                    Ok(token) => {
                        if let Some(c) = self.conns.get_mut(&client) {
                            c.backend = Some(token);
                        }
                        self.backend_of.insert(token, client);
                    }
                    Err(e) => {
                        let mut more = Vec::new();
                        if let Some(c) = self.conns.get_mut(&client) {
                            let shared = Shared { config: &self.config, keys: &self.keys, backend_addr: self.backend_addr, cached_status: fresh_status(&self.status_cache) };
                            c.on_backend_connect_failed(&e, &shared, &mut more);
                        }
                        self.apply(reactor, client, more);
                    }
                },
                Action::StartAuth { username, server_hash, ip } => {
                    let session_server = self.config.auth.session_server.clone();
                    let id = reactor.spawn_external(async move { auth::check(&session_server, &username, &server_hash, ip.as_deref()).await });
                    self.auths.insert(id, client);
                }
                Action::Close(reason) => {
                    self.close(reactor, client, &reason, false);
                }
                Action::CacheStatus(json) => {
                    self.status_cache = Some((now_millis(), json));
                }
                Action::CloseBackend => {
                    if let Some(tok) = self.conns.get_mut(&client).and_then(|c| c.backend.take()) {
                        reactor.close_gracefully(tok);
                        self.backend_of.remove(&tok);
                    }
                }
                Action::Log(msg) => log::info(&msg),
            }
        }
    }

    /// The setup check has its answer: hang up and tell the console.
    fn finish_setup_check(&mut self, reactor: &mut Reactor, verdict: crate::setup_check::Verdict) {
        use crate::setup_check::Verdict;
        if let Some(token) = self.setup.token.take() {
            reactor.close_now(token);
        }
        self.setup.done = true;
        match verdict {
            Verdict::Ready => log::info(&format!(
                "{} {}",
                crate::color::good(&crate::i18n::console("console.setup_passed", &[])),
                crate::color::dim(&crate::i18n::console("console.setup_passed_detail", &[("address", &self.backend_addr.to_string())]))
            )),
            // Pumpkin is not on the backend address yet: find the port it is on first, so the
            // steps name the one players use (see `tick`).
            Verdict::Needs(needs) if needs.contains(&crate::config::Need::Address) => {
                // With Pumpkin out of reach its other settings cannot be checked; on a first
                // setup they all still need changing, so all are listed, for one restart.
                let _ = needs;
                if crate::port_finder::ENABLED {
                    let skip: Vec<u16> = [&self.config.listen.address, &self.config.backend.address].iter().filter_map(|a| crate::config::port_of(a)).collect();
                    self.port_search = Some(reactor.spawn_external(async move { crate::port_finder::find(&skip).await }));
                    self.setup_waiting = Some(crate::config::ALL_NEEDS.to_vec());
                } else {
                    print_setup_steps(&self.config, &crate::config::ALL_NEEDS);
                }
            }
            Verdict::Needs(needs) => print_setup_steps(&self.config, &needs),
            Verdict::Unclear(why) => log::info(&crate::color::dim(&crate::i18n::console("console.setup_unclear", &[("reason", &why)]))),
        }
    }

    /// The setup check's connection to Pumpkin failed or closed early: try again shortly, and
    /// after enough tries conclude Pumpkin is not listening where the plugin expects it.
    fn retry_setup_check(&mut self, reactor: &mut Reactor) {
        self.setup.reset_connection();
        if self.setup.attempts >= crate::setup_check::MAX_ATTEMPTS {
            self.finish_setup_check(reactor, crate::setup_check::Verdict::Needs(vec![crate::config::Need::Address]));
        } else {
            self.setup.next_try_ms = now_millis() + crate::setup_check::RETRY_MS;
        }
    }

    /// Events on the setup check's own connection. True if `token` was that connection.
    fn setup_check_event(&mut self, reactor: &mut Reactor, event: &Event) -> bool {
        let Some(own) = self.setup.token else { return false };
        match event {
            Event::Connected { token, result } if *token == own => match result {
                Ok(()) => {
                    let hello = self.setup.hello(self.backend_addr);
                    reactor.send(own, &hello);
                }
                Err(_) => self.retry_setup_check(reactor),
            },
            Event::Data { token, data } if *token == own => {
                let (reply, verdict) = self.setup.on_data(data, &self.config.backend.forwarding_secret);
                reactor.send(own, &reply);
                if let Some(verdict) = verdict {
                    self.finish_setup_check(reactor, verdict);
                }
            }
            Event::Closed { token, .. } if *token == own => self.retry_setup_check(reactor),
            _ => return false,
        }
        true
    }

    fn close(&mut self, reactor: &mut Reactor, client: Token, reason: &str, abrupt: bool) {
        if let Some(c) = self.conns.remove(&client) {
            if crate::config::get().logging.leaves && c.phase != Phase::Status && c.phase != Phase::StatusBackendHandshake && c.phase != Phase::StatusBackendWait && !reason.starts_with("status") {
                let msg = format!("{} {} {reason}", c.describe(), crate::color::warn(&crate::i18n::console("console.disconnected", &[])));
                if c.phase == Phase::Handshake && c.username.is_empty() {
                    // Never sent a handshake: a port scanner or a client's connection probe.
                    log::debug(&msg);
                } else {
                    log::info(&msg);
                }
            }
            if abrupt {
                reactor.close_now(client);
            } else {
                reactor.close_gracefully(client);
            }
            if let Some(b) = c.backend {
                self.backend_of.remove(&b);
                reactor.close_gracefully(b);
            }
        }
    }
}

impl Handler for ProxyHandler {
    fn handle(&mut self, reactor: &mut Reactor, event: Event) {
        let started = std::time::Instant::now();
        self.handle_event(reactor, event);
        crate::report::add(started.elapsed().as_micros() as u64);
    }
}

impl ProxyHandler {
    fn handle_event(&mut self, reactor: &mut Reactor, event: Event) {
        if STOP.load(Ordering::Relaxed) {
            reactor.stop();
            return;
        }
        if self.setup_check_event(reactor, &event) {
            return;
        }
        match event {
            Event::Accepted { token, peer } => {
                if self.conns.len() >= self.config.limits.max_connections {
                    if self.config.logging.debug {
                        log::info(&format!("{} {peer} refused: limits.max_connections ({}) reached", crate::color::dim("debug:"), self.config.limits.max_connections));
                    }
                    reactor.close_now(token);
                    return;
                }
                if !self.rate.allow(peer.ip(), now_millis(), self.config.limits.max_connections_per_ip_per_10s) {
                    if self.config.logging.debug {
                        log::info(&format!("{} {peer} refused: limits.max_connections_per_ip_per_10s ({}) reached", crate::color::dim("debug:"), self.config.limits.max_connections_per_ip_per_10s));
                    }
                    reactor.close_now(token);
                    return;
                }
                let logging_in = self.conns.values().filter(|c| c.peer.ip() == peer.ip() && c.is_logging_in()).count();
                if !self.config.limits.allows_login_from(logging_in) {
                    if self.config.logging.debug {
                        log::info(&format!("{} {peer} refused: limits.max_logins_per_ip ({}) reached", crate::color::dim("debug:"), self.config.limits.max_logins_per_ip));
                    }
                    reactor.close_now(token);
                    return;
                }
                if self.config.logging.debug {
                    log::info(&format!("{} {peer} connected", crate::color::dim("debug:")));
                }
                self.conns.insert(token, Connection::new(token, peer));
            }
            Event::Data { token, data } => {
                let mut actions = Vec::new();
                if let Some(client) = self.backend_of.get(&token).copied() {
                    if let Some(c) = self.conns.get_mut(&client) {
                        let shared = Shared { config: &self.config, keys: &self.keys, backend_addr: self.backend_addr, cached_status: fresh_status(&self.status_cache) };
                        c.on_backend_data(&data, &shared, &mut actions);
                    }
                    self.apply(reactor, client, actions);
                } else if let Some(c) = self.conns.get_mut(&token) {
                    let shared = Shared { config: &self.config, keys: &self.keys, backend_addr: self.backend_addr, cached_status: fresh_status(&self.status_cache) };
                    c.on_client_data(&data, &shared, &mut actions);
                    self.apply(reactor, token, actions);
                }
            }
            Event::Connected { token, result } => {
                let Some(client) = self.backend_of.get(&token).copied() else { return };
                let mut actions = Vec::new();
                if let Some(c) = self.conns.get_mut(&client) {
                    let shared = Shared { config: &self.config, keys: &self.keys, backend_addr: self.backend_addr, cached_status: fresh_status(&self.status_cache) };
                    match result {
                        Ok(()) => c.on_backend_connected(&shared, &mut actions),
                        Err(e) => c.on_backend_connect_failed(&e, &shared, &mut actions),
                    }
                }
                self.apply(reactor, client, actions);
            }
            Event::Closed { token, reason } => {
                if token == 0 {
                    log::warn(&crate::i18n::console("console.listener", &[("reason", &reason.to_string())]));
                    return;
                }
                if let Some(client) = self.backend_of.remove(&token) {
                    let mut actions = Vec::new();
                    if let Some(c) = self.conns.get_mut(&client) {
                        c.backend = None;
                        let shared = Shared { config: &self.config, keys: &self.keys, backend_addr: self.backend_addr, cached_status: fresh_status(&self.status_cache) };
                        c.on_backend_closed(&reason, &shared, &mut actions);
                    }
                    self.apply(reactor, client, actions);
                } else if self.conns.contains_key(&token) {
                    self.close(reactor, token, &reason, true);
                }
            }
            Event::External { id } => {
                if self.update == Some(id) {
                    self.update = None;
                    for line in reactor.take_external::<Vec<String>>(id).unwrap_or_default() {
                        log::info(&line);
                    }
                    return;
                }
                if self.port_search == Some(id) {
                    self.port_search = None;
                    if let (Some(outcome), Some(needs)) = (reactor.take_external::<crate::port_finder::Outcome>(id), self.setup_waiting.take()) {
                        let config = crate::port_finder::apply(outcome, &self.config);
                        print_setup_steps(&config, &needs);
                    }
                    return;
                }
                if let Some(client) = self.auths.remove(&id) {
                    let Some(outcome) = reactor.take_external::<auth::AuthOutcome>(id) else { return };
                    let mut actions = Vec::new();
                    if let Some(c) = self.conns.get_mut(&client) {
                        let shared = Shared { config: &self.config, keys: &self.keys, backend_addr: self.backend_addr, cached_status: fresh_status(&self.status_cache) };
                        c.on_auth(outcome, &shared, &mut actions);
                    }
                    self.apply(reactor, client, actions);
                }
            }
            Event::Tick => {
                // Drop connections stuck before play for too long.
                // The check of Pumpkin's settings, once after start.
                if !self.setup.done && self.setup.token.is_none() && now_millis() >= self.setup.next_try_ms {
                    self.setup.attempts += 1;
                    match reactor.connect(self.backend_addr) {
                        Ok(token) => self.setup.token = Some(token),
                        Err(_) => self.retry_setup_check(reactor),
                    }
                }
                // An update check or download asked for with /multiversion update.
                if self.update.is_none()
                    && let Some(job) = crate::updater::take_request()
                {
                    self.update = Some(reactor.spawn_external(crate::updater::run(job)));
                }
                let now = now_millis();
                self.rate.prune(now);
                let timeout = self.config.limits.login_timeout_secs * 1000;
                let stale: Vec<Token> = self
                    .conns
                    .iter()
                    .filter(|(_, c)| c.phase != Phase::Play && c.phase != Phase::Configuration && now.saturating_sub(c.created_ms) > timeout)
                    .map(|(t, _)| *t)
                    .collect();
                for t in stale {
                    self.close(reactor, t, "login timeout", true);
                }
                self.publish();
            }
        }
    }
}

struct Proxy {
    reactor: Reactor,
    handler: ProxyHandler,
}

/// What the plugin's tasks share. The plugin is single-threaded WebAssembly, and a thread-local
/// would be a different one for each task, so these are plain statics.
struct Unsend<T>(T);
unsafe impl<T> Send for Unsend<T> {}

/// The proxy between `start` and `run`.
static PROXY: std::sync::Mutex<Option<Unsend<Proxy>>> = std::sync::Mutex::new(None);
static STOP_HANDLE: std::sync::Mutex<Option<Unsend<crate::net::reactor::StopHandle>>> = std::sync::Mutex::new(None);

/// Open client connections, for the report to perfmon (which may be asked for while the loop
/// above is in the middle of a turn, and so cannot look at the proxy itself).
pub static CONNECTIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl ProxyHandler {
    /// What other parts of the plugin read about the proxy: the number of connections, and the
    /// list for `/multiversion status`, which is only made again when who is in the game changed:
    /// a count and a sum over the connections tell, without building anything.
    fn publish(&mut self) {
        CONNECTIONS.store(self.conns.len(), std::sync::atomic::Ordering::Relaxed);
        let in_game = |c: &&Connection| matches!(c.phase, Phase::Configuration | Phase::Play) && !c.username.is_empty();
        let roster = self.conns.iter().filter(|(_, c)| in_game(c)).fold((0u64, 0u64), |(n, sum), (token, c)| (n + 1, sum.wrapping_add((*token as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ c.client_version.protocol as u64)));
        if roster != self.roster {
            self.roster = roster;
            crate::status::set(self.conns.values().filter(in_game).map(|c| crate::status::Online { name: c.username.clone(), protocol: c.client_version.protocol, version: c.client_version.name() }).collect());
        }
    }
}

/// How long one slice of the proxy runs. Pumpkin runs a plugin's calls one at a time, so this is
/// about how long anything else the plugin is asked to do (an event, a command) may have to wait.
pub const SLICE_MS: u64 = 40;

/// Runs the proxy for one slice. Called by a repeating task every server tick.
pub async fn tick() {
    // Taken out while it runs: a slice that starts before the last one is over finds nothing to do.
    let taken = PROXY.lock().unwrap_or_else(|p| p.into_inner()).take();
    let Some(Unsend(Proxy { mut reactor, mut handler })) = taken else { return };
    let started = std::time::Instant::now();
    reactor.run_slice(&mut handler, SLICE_MS).await;
    handler.publish();
    let stopped = reactor.stopped() || STOP.load(Ordering::Relaxed);
    if stopped {
        CONNECTIONS.store(0, std::sync::atomic::Ordering::Relaxed);
        log::info(&crate::color::warn(&crate::i18n::console("console.proxy_stopped", &[])));
    } else {
        *PROXY.lock().unwrap_or_else(|p| p.into_inner()) = Some(Unsend(Proxy { reactor, handler }));
    }
    let _ = started;
}

/// The setup steps still to do, and that players cannot join until then.
fn print_setup_steps(config: &Config, needs: &[crate::config::Need]) {
    for line in crate::config::setup_message(config, needs) {
        log::warn(&line);
    }
    log::warn(&crate::i18n::console("console.setup_blocked", &[]));
}

/// Sets the proxy up (keys for online mode, listener). After this, `run` drives it. `Ok(false)` if the public
/// port is taken, which on a first start means Pumpkin itself still has it.
pub fn start(config: Config) -> Result<bool, String> {
    let listen = resolve(&config.listen.address)?;
    let backend_addr = resolve(&config.backend.address)?;
    if !backend_addr.ip().is_loopback() {
        log::warn(&crate::i18n::console("console.backend_not_local", &[("address", &backend_addr.to_string())]));
    }
    // Only online-mode logins are encrypted. Made now for those, so the first player doesn't
    // wait for it; an offline-mode server skips it (and would still make one on demand).
    let keys = if config.auth.online_mode { ServerKeys::generate()? } else { ServerKeys::deferred() };
    let mut reactor = Reactor::new();
    if let Err(e) = reactor.listen(listen, 128) {
        if e.contains("address-in-use") || e.contains("AddressInUse") {
            return Ok(false);
        }
        return Err(e);
    }
    log::info(&crate::i18n::painted("console.accepting", crate::color::good, &[("address", &crate::color::version(&listen.to_string()))]));
    let handler = ProxyHandler {
        config,
        keys,
        backend_addr,
        conns: HashMap::new(),
        backend_of: HashMap::new(),
        auths: HashMap::new(),
        status_cache: None,
        roster: (0, 0),
        rate: crate::ratelimit::ConnectionRate::default(),
        update: None,
        setup_waiting: None,
        port_search: None,
        setup: crate::setup_check::Check::default(),
    };
    *STOP_HANDLE.lock().unwrap_or_else(|p| p.into_inner()) = Some(Unsend(reactor.stop_handle()));
    *PROXY.lock().unwrap_or_else(|p| p.into_inner()) = Some(Unsend(Proxy { reactor, handler }));
    Ok(true)
}
