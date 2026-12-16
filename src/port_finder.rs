//! Fits the plugin's ports to the port Pumpkin is on, which Pumpkin tells a plugin, so setup
//! names the port players already use instead of assuming 25565.

use crate::config::{self, Config};

/// What Pumpkin's port means for the plugin.
#[derive(Debug, PartialEq, Eq)]
pub enum Standing {
    /// Pumpkin is on the plugin's backend address: nothing to change.
    Ready,
    /// Pumpkin still holds the port players use. The plugin's addresses are set for taking it
    /// over (`changed` says whether they had to be); pumpkin.toml is still to be edited.
    SetupNeeded { changed: bool },
    /// Pumpkin was moved to a local port other than the one in config.toml: the plugin follows.
    Followed,
}

/// The config for Pumpkin on `pumpkin_port`. `first_start` is whether config.toml was only just
/// written; `free` says whether a local port is free.
pub fn settle(cfg: &Config, pumpkin_port: u16, first_start: bool, free: impl Fn(u16) -> bool) -> (Config, Standing) {
    let listen = config::port_of(&cfg.listen.address);
    let backend = config::port_of(&cfg.backend.address);
    if !first_start && backend == Some(pumpkin_port) {
        return (cfg.clone(), Standing::Ready);
    }
    if first_start || listen == Some(pumpkin_port) {
        // not set up: players are on Pumpkin's port, which the plugin is to take over
        return match config::take_over_port(cfg, pumpkin_port, free) {
            Some(new) => (new, Standing::SetupNeeded { changed: true }),
            None => (cfg.clone(), Standing::SetupNeeded { changed: false }),
        };
    }
    let mut new = cfg.clone();
    new.backend.address = config::with_port(&cfg.backend.address, pumpkin_port);
    (new, Standing::Followed)
}

/// Writes the addresses of `cfg` into config.toml and renews pumpkin-settings.txt.
pub fn save(cfg: &Config) {
    let folder = config::folder();
    let path = format!("{folder}/config.toml");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let _ = std::fs::write(&path, config::with_addresses(&text, cfg));
    }
    let _ = std::fs::write(format!("{folder}/pumpkin-settings.txt"), config::pumpkin_snippet(cfg));
}

/// Whether nothing on this machine holds local `port` (a bind to it succeeds).
#[cfg(target_arch = "wasm32")]
pub fn port_is_free(port: u16) -> bool {
    use wasip3::sockets::types::{IpAddressFamily, IpSocketAddress, Ipv4SocketAddress, TcpSocket};
    let address = IpSocketAddress::Ipv4(Ipv4SocketAddress { port, address: (127, 0, 0, 1) });
    TcpSocket::create(IpAddressFamily::Ipv4).is_ok_and(|socket| socket.bind(address).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(listen: u16, backend: u16) -> Config {
        let mut cfg = Config::default();
        cfg.listen.address = format!("0.0.0.0:{listen}");
        cfg.backend.address = format!("127.0.0.1:{backend}");
        cfg
    }
    fn ports(cfg: &Config) -> (u16, u16) {
        (config::port_of(&cfg.listen.address).unwrap(), config::port_of(&cfg.backend.address).unwrap())
    }

    #[test]
    fn a_first_start_takes_over_whatever_port_pumpkin_is_on() {
        // the usual case: nothing to rewrite
        let (new, standing) = settle(&cfg(25565, 25566), 25565, true, |_| true);
        assert_eq!((ports(&new), standing), ((25565, 25566), Standing::SetupNeeded { changed: false }));
        // Pumpkin on another port: players keep it
        let (new, standing) = settle(&cfg(25565, 25566), 25570, true, |_| true);
        assert_eq!((ports(&new), standing), ((25570, 25566), Standing::SetupNeeded { changed: true }));
        // Pumpkin on the port the plugin meant for it: it moves to the next free one
        let (new, standing) = settle(&cfg(25565, 25566), 25566, false, |p| p != 25567);
        assert_eq!((ports(&new), standing), ((25565, 25566), Standing::Ready));
        let (new, _) = settle(&cfg(25566, 25566), 25566, true, |p| p != 25567);
        assert_eq!(ports(&new), (25566, 25568));
    }

    #[test]
    fn after_setup_the_plugin_follows_pumpkin() {
        assert_eq!(settle(&cfg(25565, 25566), 25566, false, |_| true).1, Standing::Ready);
        // pumpkin.toml not edited yet
        assert_eq!(settle(&cfg(25565, 25566), 25565, false, |_| true).1, Standing::SetupNeeded { changed: false });
        // Pumpkin was given another local port than config.toml names
        let (new, standing) = settle(&cfg(25565, 25566), 30000, false, |_| true);
        assert_eq!((ports(&new), standing), ((25565, 30000), Standing::Followed));
    }
}
