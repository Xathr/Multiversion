//! Finds the port Pumpkin listens on, so the setup steps name the port players already use
//! instead of assuming 25565.
//!
//! A plugin may not read pumpkin.toml, so the plugin asks: it opens a connection to each local
//! port and asks for the server list, with the port written into the address it asks for. Any
//! Minecraft server on this machine answers, but only this plugin's own Pumpkin tells the plugin
//! about the request (the server-list event), and that names the port it came in on.

use std::sync::atomic::{AtomicU32, Ordering};

use crate::proto::buf::Writer;
use crate::proto::version::BACKEND;

#[cfg(target_arch = "wasm32")]
pub use search::{apply, find, Outcome};

/// Whether the plugin looks for Pumpkin's port at all. Off for now: setup steps assume Pumpkin is
/// on 25565 and the plugin takes it over from there.
pub const ENABLED: bool = false;

/// The start of the address the plugin's own requests ask for; the port follows it.
pub const MARKER: &str = "multiversion-port-check-";

/// The port the server-list event reported, 0 until then.
static FOUND: AtomicU32 = AtomicU32::new(0);

/// Notes a server-list request: when it is one of the plugin's own, the port it names is
/// Pumpkin's. Called from the server-list event.
pub fn note_ping(hostname: &str) {
    if let Some(port) = hostname.strip_prefix(MARKER).and_then(|p| p.parse::<u16>().ok()) {
        FOUND.store(u32::from(port), Ordering::Relaxed);
    }
}

/// The local ports to ask, in order: Minecraft's usual ports first, then every other one.
/// `skip` are ports known not to be this Pumpkin's (the plugin's own, the backend address).
fn order(skip: &[u16]) -> Vec<u16> {
    let first = 25565..=25665u16;
    let mut ports: Vec<u16> = first.clone().collect();
    ports.extend((1024..=u16::MAX).filter(|p| !first.contains(p)));
    ports.retain(|p| !skip.contains(p));
    ports
}

/// The server-list request for `port`: a handshake naming the marked address, then the request.
fn request(port: u16) -> Vec<u8> {
    let mut handshake = Writer::new();
    handshake.varint(0).varint(BACKEND.protocol).string(&format!("{MARKER}{port}")).u16(port).varint(1);
    let mut out = Writer::new();
    out.varint(handshake.buf.len() as i32).raw(&handshake.buf);
    out.varint(1).varint(0); // the status request
    out.into_inner()
}

#[cfg(target_arch = "wasm32")]
mod search {
    use super::{order, request, FOUND};
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::atomic::Ordering;
    use wasip3::sockets::types::{IpAddressFamily, IpSocketAddress, Ipv4SocketAddress, TcpSocket};
    use wasip3::wit_bindgen::spawn_local;

    /// Connections open at once. A closed port refuses at once on some systems and only after a
    /// while on others (Windows), so without a limit thousands could be waiting together.
    const IN_FLIGHT: usize = 128;
    /// How long a connection may take to open before the port is given up on.
    const CONNECT_MS: u64 = 1_000;
    /// How long a connection is kept open for Pumpkin to read the request.
    const KEEP_MS: u64 = 2_000;
    /// How long to wait for an answer once every port has been asked.
    const LAST_WAIT_MS: u64 = 3_000;
    /// The search ends after this long, found or not.
    const GIVE_UP_MS: u64 = 5 * 60 * 1_000;

    /// What a search ended with.
    pub enum Outcome {
        /// Pumpkin is on this port.
        Found(u16),
        /// No local port answered as this server.
        NotFound,
    }

    fn address(port: u16) -> IpSocketAddress {
        IpSocketAddress::Ipv4(Ipv4SocketAddress { port, address: (127, 0, 0, 1) })
    }

    /// Runs `future` for at most `ms`; `None` if it was not done by then.
    async fn within<T>(ms: u64, future: impl std::future::Future<Output = T>) -> Option<T> {
        let mut future = std::pin::pin!(future);
        let mut timer = std::pin::pin!(wasip3::clocks::monotonic_clock::wait_for(ms * 1_000_000));
        std::future::poll_fn(|cx| {
            if let std::task::Poll::Ready(value) = future.as_mut().poll(cx) {
                return std::task::Poll::Ready(Some(value));
            }
            if timer.as_mut().poll(cx).is_ready() {
                return std::task::Poll::Ready(None);
            }
            std::task::Poll::Pending
        })
        .await
    }

    /// Opens a connection to `port`, sends the server-list request and keeps the connection open
    /// for a moment so Pumpkin reads it.
    async fn probe(port: u16, in_flight: Rc<Cell<usize>>) {
        probe_inner(port).await;
        in_flight.set(in_flight.get() - 1);
    }

    async fn probe_inner(port: u16) {
        let Ok(socket) = TcpSocket::create(IpAddressFamily::Ipv4) else { return };
        // nothing on that port (or nothing that answers soon)
        if !matches!(within(CONNECT_MS, socket.connect(address(port))).await, Some(Ok(()))) {
            return;
        }
        let (mut tx, rx) = wasip3::wit_stream::new::<u8>();
        let sent = socket.send(rx);
        let left = tx.write_all(request(port)).await;
        if left.is_empty() {
            wasip3::clocks::monotonic_clock::wait_for(KEEP_MS * 1_000_000).await;
        }
        drop(tx);
        drop(sent);
    }

    /// Looks for Pumpkin's port, leaving out `skip`: a bounded number of local ports at a time,
    /// until one of the requests is reported by Pumpkin's server-list event.
    pub async fn find(skip: &[u16]) -> Outcome {
        FOUND.store(0, Ordering::Relaxed);
        let ports = order(skip);
        let in_flight = Rc::new(Cell::new(0usize));
        let started = crate::platform::now_millis();
        let mut next = 0;
        while next < ports.len() {
            if FOUND.load(Ordering::Relaxed) != 0 || crate::platform::now_millis().saturating_sub(started) > GIVE_UP_MS {
                break;
            }
            while in_flight.get() < IN_FLIGHT && next < ports.len() {
                in_flight.set(in_flight.get() + 1);
                drop(spawn_local(probe(ports[next], in_flight.clone())));
                next += 1;
            }
            wasip3::clocks::monotonic_clock::wait_for(10 * 1_000_000).await;
        }
        if FOUND.load(Ordering::Relaxed) == 0 {
            wasip3::clocks::monotonic_clock::wait_for(LAST_WAIT_MS * 1_000_000).await;
        }
        match FOUND.load(Ordering::Relaxed) as u16 {
            0 => Outcome::NotFound,
            found => Outcome::Found(found),
        }
    }

    /// The config to give setup steps for, once a search is over: when Pumpkin was found on
    /// another port than the plugin's, the plugin takes that port over (config.toml and
    /// pumpkin-settings.txt are written again), so players keep the port they use.
    pub fn apply(outcome: Outcome, cfg: &crate::config::Config) -> crate::config::Config {
        let Outcome::Found(port) = outcome else { return cfg.clone() };
        let Some(new) = crate::config::take_over_port(cfg, port, port_is_free) else { return cfg.clone() };
        let folder = crate::config::folder();
        let path = format!("{folder}/config.toml");
        if let Ok(text) = std::fs::read_to_string(&path) {
            let _ = std::fs::write(&path, crate::config::with_addresses(&text, &new));
        }
        let _ = std::fs::write(format!("{folder}/pumpkin-settings.txt"), crate::config::pumpkin_snippet(&new));
        crate::log::info(&crate::i18n::painted("console.pumpkin_port_found", crate::color::good, &[("port", &crate::color::version(&port.to_string()))]));
        new
    }

    /// Whether nothing on this machine holds local `port` (a bind to it succeeds).
    fn port_is_free(port: u16) -> bool {
        TcpSocket::create(IpAddressFamily::Ipv4).is_ok_and(|socket| socket.bind(address(port)).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::buf::Reader;

    #[test]
    fn minecraft_ports_are_asked_first_and_known_ones_not_at_all() {
        let ports = order(&[25566, 25565]);
        assert_eq!(&ports[..3], &[25567, 25568, 25569]);
        assert!(!ports.contains(&25565) && !ports.contains(&25566) && !ports.contains(&80));
        assert_eq!(ports.len(), (1024..=u16::MAX).count() - 2);
        assert_eq!(ports.iter().filter(|p| **p == 25600).count(), 1);
    }

    #[test]
    fn the_request_names_its_port_and_only_a_marked_one_counts() {
        let bytes = request(25570);
        let mut r = Reader::new(&bytes);
        let len = r.varint().unwrap() as usize;
        let mut hs = Reader::new(r.bytes(len).unwrap());
        assert_eq!((hs.varint().unwrap(), hs.varint().unwrap()), (0, BACKEND.protocol));
        assert_eq!((hs.string().unwrap(), hs.u16().unwrap(), hs.varint().unwrap()), ("multiversion-port-check-25570", 25570, 1));
        assert_eq!(r.remaining(), [1, 0]);
        note_ping("play.example.net");
        note_ping("multiversion-port-check-x");
        assert_eq!(FOUND.load(Ordering::Relaxed), 0);
        note_ping("multiversion-port-check-25570");
        assert_eq!(FOUND.swap(0, Ordering::Relaxed), 25570);
    }
}
