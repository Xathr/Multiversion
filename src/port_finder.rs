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
pub use search::{apply, start, tick, Outcome};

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
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;
    use wasip2::io::streams::{InputStream, OutputStream};
    use wasip2::sockets::instance_network::instance_network;
    use wasip2::sockets::network::{ErrorCode, IpAddressFamily, IpSocketAddress, Ipv4SocketAddress, Network};
    use wasip2::sockets::tcp::TcpSocket;
    use wasip2::sockets::tcp_create_socket::create_tcp_socket;

    /// Connections started per server tick.
    const PER_TICK: usize = 512;
    /// How long a connection is kept open for Pumpkin to read the request, in server ticks.
    const KEEP_TICKS: u32 = 40;
    /// Ticks to wait for an answer once every port has been asked.
    const LAST_WAIT_TICKS: u32 = 60;

    /// Fields are dropped in order: the streams must go before the socket they belong to.
    struct Probe {
        /// Set once connected; kept so the connection stays open while Pumpkin reads it.
        streams: Option<(InputStream, OutputStream)>,
        socket: TcpSocket,
        port: u16,
        /// Whether the request went out.
        sent: bool,
        age: u32,
    }

    /// One search, a few hundred ports per server tick.
    struct Search {
        network: Network,
        ports: Vec<u16>,
        next: usize,
        probes: Vec<Probe>,
        waited: u32,
    }

    /// What a search ended with.
    pub enum Outcome {
        /// Pumpkin is on this port.
        Found(u16),
        /// No local port answered as this server.
        NotFound,
    }

    static SEARCH: Mutex<Option<Search>> = Mutex::new(None);

    /// Starts looking for Pumpkin's port, leaving out `skip`. Does nothing if a search is running.
    pub fn start(skip: &[u16]) {
        let mut search = SEARCH.lock().unwrap_or_else(|e| e.into_inner());
        if search.is_none() {
            FOUND.store(0, Ordering::Relaxed);
            *search = Some(Search { network: instance_network(), ports: order(skip), next: 0, probes: Vec::new(), waited: 0 });
        }
    }

    /// Moves the search along; called once per server tick. `Some` once it is over.
    pub fn tick() -> Option<Outcome> {
        let mut guard = SEARCH.lock().unwrap_or_else(|e| e.into_inner());
        let search = guard.as_mut()?;
        let found = FOUND.load(Ordering::Relaxed) as u16;
        if found != 0 {
            *guard = None;
            return Some(Outcome::Found(found));
        }
        // connections started earlier: send the request once connected, close them when old
        search.probes.retain_mut(|probe| {
            probe.age += 1;
            if probe.streams.is_none() {
                match probe.socket.finish_connect() {
                    Ok(streams) => probe.streams = Some(streams),
                    Err(ErrorCode::WouldBlock) => {}
                    // nothing on that port
                    Err(_) => return false,
                }
            }
            // the request is sent whole once the connection can take it (it nearly always can)
            if let Some((_, output)) = &probe.streams
                && !probe.sent
            {
                let bytes = request(probe.port);
                match output.check_write() {
                    Ok(room) if room >= bytes.len() as u64 => {
                        probe.sent = output.write(&bytes).is_ok();
                        let _ = output.flush();
                    }
                    Ok(_) => {}
                    Err(_) => return false,
                }
            }
            probe.age < KEEP_TICKS
        });
        // new ones
        let end = (search.next + PER_TICK).min(search.ports.len());
        for &port in &search.ports[search.next..end] {
            let Ok(socket) = create_tcp_socket(IpAddressFamily::Ipv4) else { continue };
            let addr = IpSocketAddress::Ipv4(Ipv4SocketAddress { port, address: (127, 0, 0, 1) });
            if socket.start_connect(&search.network, addr).is_ok() {
                search.probes.push(Probe { port, socket, streams: None, sent: false, age: 0 });
            }
        }
        search.next = end;
        if search.next == search.ports.len() {
            search.waited += 1;
            if search.waited > LAST_WAIT_TICKS {
                *guard = None;
                return Some(Outcome::NotFound);
            }
        }
        None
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
        let Ok(socket) = create_tcp_socket(IpAddressFamily::Ipv4) else { return false };
        let addr = IpSocketAddress::Ipv4(Ipv4SocketAddress { port, address: (127, 0, 0, 1) });
        if socket.start_bind(&instance_network(), addr).is_err() {
            return false;
        }
        loop {
            match socket.finish_bind() {
                Ok(()) => return true,
                Err(ErrorCode::WouldBlock) => socket.subscribe().block(),
                Err(_) => return false,
            }
        }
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
