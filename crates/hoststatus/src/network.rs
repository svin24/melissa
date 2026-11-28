//! `network.json`: what decides whether other devices reach Melissa, as only root on the host can
//! read it (Settings → Help, "Can't open Melissa from another device"). The helper writes it at
//! every container start and when asked ([`REQUEST`]); it only reads, never changes the firewall.
//! Format 1; a newer format, a missing file or one that doesn't parse all read as "unknown"
//! (`None`): the page then says it couldn't tell rather than guessing.

use std::{io::Read, path::Path};

use serde::Deserialize;

/// The file.
pub const FILE: &str = "/run/melissa-update/network.json";
/// The request's file name in [`crate::REQUEST_DIR`].
pub const REQUEST: &str = "network-check";
/// The format this reader knows.
pub const FORMAT: u32 = 1;
/// A larger file is not the helper's.
const MAX_BYTES: u64 = 64 * 1024;

/// What firewalld does with Melissa's published ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Firewalld {
    /// Not running.
    Off,
    /// Running with `StrictForwardPorts=no`: podman's published ports go through.
    On,
    /// Running with `StrictForwardPorts=yes`: it drops them.
    Strict,
    /// The helper couldn't tell (or a value a newer helper knows).
    #[serde(other)]
    Unknown,
}

/// ufw on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ufw {
    Off,
    On,
    #[serde(other)]
    Unknown,
}

/// `network.json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Network {
    pub format: u32,
    /// When the helper wrote it (Unix seconds).
    pub updated: u64,
    /// install.sh's `UI_BIND`: where the web UI's port is published on the host.
    #[serde(default)]
    pub ui_bind: String,
    /// install.sh's `UI_PORT` (`None` when it isn't a port: a bad value never makes the whole
    /// file unreadable).
    #[serde(default, deserialize_with = "port")]
    pub ui_port: Option<u16>,
    pub firewalld: Firewalld,
    pub ufw: Ufw,
}

impl Network {
    /// The web UI is published on loopback only (install.sh's default): other devices reach it
    /// through Tailscale, not the home network.
    pub fn loopback_only(&self) -> bool {
        let b = self.ui_bind.trim();
        b.starts_with("127.") || matches!(b, "::1" | "[::1]" | "localhost")
    }
}

/// A TCP port (1–65535); any other value (too large, negative, a string) is `None`.
fn port<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u16>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|p| *p != 0))
}

/// Parse `network.json`; `None` for anything this Melissa can't read as format 1.
pub fn parse(text: &str) -> Option<Network> {
    let n: Network = serde_json::from_str(text).ok()?;
    (n.format >= 1 && n.format <= FORMAT).then_some(n)
}

/// Read `network.json` at `path`; `None` when it is missing, too large or not readable.
pub fn read(path: &Path) -> Option<Network> {
    let file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_BYTES + 1).read_to_string(&mut text).ok()?;
    if text.len() as u64 > MAX_BYTES {
        return None;
    }
    parse(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helpers_output_parses() {
        let n = parse(
            r#"{"format":1,"updated":1764400000,"ui_bind":"127.0.0.1","ui_port":8080,"firewalld":"on","ufw":"off"}"#,
        )
        .unwrap();
        assert_eq!(n.firewalld, Firewalld::On);
        assert_eq!(n.ufw, Ufw::Off);
        assert_eq!(n.ui_port, Some(8080));
        assert!(n.loopback_only());
        let n = parse(
            r#"{"format":1,"updated":1,"ui_bind":"0.0.0.0","ui_port":null,"firewalld":"strict","ufw":"later"}"#,
        )
        .unwrap();
        assert_eq!(n.firewalld, Firewalld::Strict);
        assert_eq!(n.ufw, Ufw::Unknown);
        assert!(!n.loopback_only());
        assert_eq!(n.ui_port, None);
    }

    #[test]
    fn a_bad_port_is_no_port() {
        for port in [
            "65536",
            "99999999999999999999999",
            "-1",
            "0",
            "\"80\"",
            "8.5",
        ] {
            let n = parse(&format!(
                r#"{{"format":1,"updated":1,"ui_bind":"0.0.0.0","ui_port":{port},"firewalld":"on","ufw":"off"}}"#
            ))
            .unwrap_or_else(|| panic!("{port} made the file unreadable"));
            assert_eq!(n.ui_port, None, "{port}");
            assert_eq!(n.firewalld, Firewalld::On);
        }
    }

    #[test]
    fn anything_else_is_unknown() {
        assert!(parse("").is_none());
        assert!(parse("{}").is_none());
        assert!(parse(r#"{"format":2,"updated":1,"firewalld":"on","ufw":"on"}"#).is_none());
        let dir = std::env::temp_dir().join(format!("melissa-net-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(read(&dir.join("missing.json")).is_none());
        let big = dir.join("big.json");
        std::fs::write(&big, " ".repeat(70 * 1024)).unwrap();
        assert!(read(&big).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
