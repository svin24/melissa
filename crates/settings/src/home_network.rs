//! Open Melissa on the home network over HTTPS (phase 2 of
//! `docs/design/HTTPS-ACCESS-2026-11-28.md`; owner decisions 2026-11-28). Container install only.
//!
//! **Off by default.** The owner turns it on in Settings → Remote access with the password. The
//! server (user `melissa`) writes `home-network.toml` in its config directory and starts the
//! root oneshot `melissa-home-network.service` (polkit allows exactly that), which runs
//! `melissa-server home-network apply`:
//!
//! - **The local CA** ([`CA_DIR`], 0700 root): made once, the first time it is turned on. Its
//!   private key never leaves that directory, so neither the `melissa` user nor an agent can
//!   read it. A critical X.509 Name Constraints extension limits it to `<name>.local` and the
//!   names below it, and to the home network subnet the device was on when the CA was made
//!   (its own prefix, never wider than a /24; [`Subnet`]); no other name or address, and no
//!   IPv6 address, verifies under it. Without a LAN address then, it may name no address at
//!   all. A new LAN address inside that subnet gets a new leaf from the same CA; one outside
//!   it doesn't widen the CA: the leaf then names only `<name>.local`, and the owner may make
//!   a new CA ([`HomeNetworkControl::new_certificate`], with the password; every device
//!   installs it again).
//! - **The leaf certificate** ([`TLS_DIR`], 2750 root:melissa; the key 0640): for `<name>.local`,
//!   `*.<name>.local` (the apps, `crate`-external: `melissa_web::home_network`) and the host's
//!   current LAN address as an IP fallback. Issued by root and handed to the server; issued
//!   again when the name or the LAN address changes, a month before it expires (397 days), or
//!   when the CA was made again.
//! - **The port filter** (nftables table [`TABLE`]): the LAN ports 7380 (the certificate page,
//!   plain HTTP) and 7383 (HTTPS) reach the server only while the setting is on and the
//!   certificate is in place, only from the home network's private ranges (the same ranges as
//!   Settings → Apps' "Home network", `crate::app_access`), never from k3s's pods (`cni0`) or
//!   the tailnet interface. Fails closed: anything wrong, and the ports are shut.
//!
//! The name is the host's own (install.sh: `MELISSA_LAN_NAME`, what avahi on the host answers
//! for as `<name>.local`), never something the server's user chooses. The LAN address comes
//! from the host helper (`lan.json` in its read-only status directory), which the server asks
//! to look again (`lan-scan`) every few minutes while it is on.

use std::{
    io::Read,
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use melissa_agent::{AuditLog, AuditRecord, BoxFuture};
use serde::{Deserialize, Serialize};

use crate::{
    app_access::{Nft, NftCommand, HOME_V4, HOME_V6},
    SettingsError,
};

#[cfg(test)]
mod tests;

/// The setting, next to `app-access.toml` (`/etc/melissa` in the container).
pub const FILE_NAME: &str = "home-network.toml";
/// The root oneshot that issues the certificate and opens or shuts the ports.
pub const UNIT: &str = "melissa-home-network.service";
/// What root last did ([`Status`], JSON). Root-owned, readable by the server.
pub const STATUS_PATH: &str = "/run/melissa-home-network/status.json";
/// Root's CA: key, certificate, name. Root only.
pub const CA_DIR: &str = "/var/lib/melissa-container/home-network-ca";
/// What the server may read: the CA certificate (public), the leaf certificate and its key.
pub const TLS_DIR: &str = "/var/lib/melissa-container/home-network-tls";
/// The host's LAN address, written by the host helper (read-only inside).
pub const HOST_FILE: &str = "/run/melissa-update/lan.json";
/// The request that makes the host helper look at the LAN address again (an empty file in
/// `melissa_hoststatus::REQUEST_DIR`).
pub const SCAN_REQUEST: &str = "lan-scan";
/// The host's name (install.sh): `<name>.local`.
pub const NAME_ENV: &str = "MELISSA_LAN_NAME";
/// The host ports, for addresses (install.sh: `LAN_HTTP_PORT`, `LAN_HTTPS_PORT`).
pub const HTTP_PORT_ENV: &str = "MELISSA_LAN_HTTP_PORT";
pub const HTTPS_PORT_ENV: &str = "MELISSA_LAN_HTTPS_PORT";
/// The ports inside the container (and the host's by default).
pub const HTTP_PORT: u16 = 7380;
pub const HTTPS_PORT: u16 = 7383;
/// The nftables table (family `inet`).
pub const TABLE: &str = "melissa_home_network";
/// Path of the certificate page (plain HTTP and HTTPS).
pub const CERT_PAGE: &str = "/certificate";

/// Files in [`TLS_DIR`].
pub const CA_CERT_FILE: &str = "ca.der";
pub const CERT_FILE: &str = "cert.pem";
pub const KEY_FILE: &str = "key.pem";
pub const INFO_FILE: &str = "info.json";
/// Files in [`CA_DIR`].
const CA_KEY_FILE: &str = "ca.key";
const CA_META_FILE: &str = "ca.json";

/// How long a leaf certificate is valid (Apple's limit for TLS server certificates is 398).
const LEAF_DAYS: i64 = 397;
/// Issued again this long before it expires.
const RENEW_DAYS: i64 = 30;
/// How long the CA is valid.
const CA_DAYS: i64 = 3650;
/// The CA names a subnet no wider than this (a /24: the device's own network, not every
/// private address).
pub const CA_MIN_PREFIX: u8 = 24;
/// The private IPv4 ranges a LAN address must be in (RFC 1918).
const PRIVATE_V4: [([u8; 4], u8); 3] = [
    ([10, 0, 0, 0], 8),
    ([172, 16, 0, 0], 12),
    ([192, 168, 0, 0], 16),
];
const DROP: &str = "melissa:drop";
const OPEN: &str = "melissa:home_network";
const INSIDE: &str = "melissa:inside";
const MAX_SETTING_BYTES: u64 = 4096;
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// A host name usable as `<name>.local`: one DNS label, lower case, letters, digits and
/// dashes, not starting or ending with a dash. `None` otherwise (and for `localhost`).
pub fn valid_name(name: &str) -> Option<String> {
    let n = name.trim().trim_end_matches(".local").to_ascii_lowercase();
    let ok = !n.is_empty()
        && n.len() <= 63
        && n != "localhost"
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !n.starts_with('-')
        && !n.ends_with('-');
    ok.then_some(n)
}

/// An app's name as the first label of `<app>.<name>.local`: the same rule.
pub fn valid_label(label: &str) -> bool {
    valid_name(label).is_some_and(|l| l == label)
}

/// Is the unit part of this install? Only the container image ships it.
pub fn available() -> bool {
    Path::new("/usr/lib/systemd/system").join(UNIT).exists()
}

// --- the setting file --------------------------------------------------------------------

/// The setting file.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    /// The switch.
    #[serde(default)]
    pub enabled: bool,
    /// Bumped by "Make a new certificate": root makes a new CA when its own differs.
    #[serde(default)]
    pub ca_round: u32,
}

/// Read the setting. A missing file is off. Errors never quote the file (root reads a file the
/// server's user writes): not a regular file (a symlink is refused), too big, or not valid.
pub fn read_setting_file(path: &Path) -> Result<Setting, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let shown = path.display();
    let file = std::fs::OpenOptions::new()
        .read(true)
        // No symlink; a FIFO (or device) left here can't block root's open: it's refused by
        // the type check on the open handle below. O_NONBLOCK changes nothing for a file.
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path);
    let file = match file {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Setting::default()),
        // ELOOP: the last component is a symlink.
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
            return Err(format!("{shown} is not a regular file"))
        }
        Err(e) => return Err(format!("cannot read {shown}: {}", e.kind())),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot read {shown}: {}", e.kind()))?;
    if !meta.is_file() {
        return Err(format!("{shown} is not a regular file"));
    }
    let mut text = String::new();
    file.take(MAX_SETTING_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("cannot read {shown}: {}", e.kind()))?;
    if text.len() as u64 > MAX_SETTING_BYTES {
        return Err(format!("{shown} is too big"));
    }
    crate::parse_versioned(path, &crate::formats::HOME_NETWORK, &text, |t| {
        toml::from_str::<Setting>(t)
            .map_err(|_| SettingsError::Invalid(format!("{shown} is not a valid setting")))
    })
    .map_err(|e| e.to_string())
}

/// The switch alone ([`read_setting_file`]).
pub fn read_setting(path: &Path) -> Result<bool, String> {
    read_setting_file(path).map(|s| s.enabled)
}

fn write_setting(path: &Path, setting: Setting) -> Result<(), SettingsError> {
    crate::save_versioned(
        path,
        &crate::formats::HOME_NETWORK,
        "# Open Melissa on the home network over HTTPS (Settings → Remote access), written by Melissa.\n",
        &setting,
    )
}

// --- the host's LAN address ----------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct HostFile {
    #[serde(default)]
    ipv4: Option<String>,
    #[serde(default)]
    prefix: Option<u8>,
}

/// The host's LAN address and its network's prefix length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lan {
    pub ip: Ipv4Addr,
    pub prefix: u8,
}

/// The host's LAN address from the host helper's `lan.json`
/// (`{"ipv4": "192.168.1.20", "prefix": 24}`): only a private IPv4 address counts. Without a
/// prefix (or a bad one) it is taken as a /24.
pub fn read_host_lan(path: &Path) -> Option<Lan> {
    let text = read_small(path).ok()?;
    let f: HostFile = serde_json::from_str(&text).ok()?;
    let ip: Ipv4Addr = f.ipv4?.trim().parse().ok()?;
    let prefix = f
        .prefix
        .filter(|p| (1..=32).contains(p))
        .unwrap_or(CA_MIN_PREFIX);
    is_private(ip).then_some(Lan { ip, prefix })
}

/// The host's LAN address ([`read_host_lan`]).
pub fn read_host_ip(path: &Path) -> Option<Ipv4Addr> {
    read_host_lan(path).map(|l| l.ip)
}

fn mask(prefix: u8) -> u32 {
    match prefix {
        0 => 0,
        p => u32::MAX << (32 - u32::from(p.min(32))),
    }
}

/// A private IPv4 address (RFC 1918).
pub fn is_private(ip: Ipv4Addr) -> bool {
    PRIVATE_V4
        .iter()
        .any(|(net, prefix)| u32::from(ip) & mask(*prefix) == u32::from(Ipv4Addr::from(*net)))
}

/// The addresses the CA may name: the device's home network subnet when the CA was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subnet {
    pub net: Ipv4Addr,
    pub prefix: u8,
}

impl Subnet {
    /// `lan`'s own network, but no wider than a /24 ([`CA_MIN_PREFIX`]); `None` for an
    /// address that isn't private.
    pub fn of(lan: Lan) -> Option<Self> {
        if !is_private(lan.ip) {
            return None;
        }
        let prefix = lan.prefix.clamp(CA_MIN_PREFIX, 32);
        Some(Self {
            net: Ipv4Addr::from(u32::from(lan.ip) & mask(prefix)),
            prefix,
        })
    }

    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & mask(self.prefix) == u32::from(self.net)
    }
}

impl std::fmt::Display for Subnet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.net, self.prefix)
    }
}

fn read_small(path: &Path) -> std::io::Result<String> {
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(MAX_FILE_BYTES)
        .read_to_string(&mut text)?;
    Ok(text)
}

// --- the CA and the leaf (root) -------------------------------------------------------------

/// What the leaf certificate in [`TLS_DIR`] is for (root writes it with the certificate).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertInfo {
    /// `<name>` (the certificate is for `<name>.local` and `*.<name>.local`).
    pub name: String,
    /// The IP fallback in the certificate, if any.
    pub ip: Option<Ipv4Addr>,
    /// SHA-256 of the CA certificate (DER), as `AB:CD:...`: what devices compare.
    pub ca_fingerprint: String,
    /// When the leaf expires (seconds since the epoch).
    pub not_after: u64,
    /// The addresses the CA may name (`None`: none, only names).
    #[serde(default)]
    pub ca_subnet: Option<Subnet>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CaMeta {
    name: String,
    fingerprint: String,
    not_after: u64,
    /// The CA is limited to `subnet` (false: an older CA for every private range, made again).
    #[serde(default)]
    scoped: bool,
    #[serde(default)]
    subnet: Option<Subnet>,
    /// The setting's `ca_round` it was made for.
    #[serde(default)]
    round: u32,
}

/// SHA-256 of `der` as upper-case hex pairs joined by colons.
pub fn fingerprint(der: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(der)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Days since the epoch → (year, month, day) in the proleptic Gregorian calendar
/// (H. Hinnant's `civil_from_days`); always a valid date.
fn civil(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        i32::try_from(y).unwrap_or(9999),
        u8::try_from(m).unwrap_or(1),
        u8::try_from(d).unwrap_or(1),
    )
}

/// Midnight UTC on the day `$days` days after the epoch, as rcgen's date type.
macro_rules! date {
    ($days:expr) => {{
        let (y, m, d) = civil($days);
        rcgen::date_time_ymd(y, m, d)
    }};
}

fn days_of(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs() / 86_400).unwrap_or(0))
        .unwrap_or(0)
}

fn secs_of_day(days: i64) -> u64 {
    u64::try_from(days.max(0)).unwrap_or(0) * 86_400
}

fn ca_params(name: &str, subnet: Option<Subnet>, today: i64) -> rcgen::CertificateParams {
    use rcgen::{
        BasicConstraints, CidrSubnet, DistinguishedName, DnType, GeneralSubtree, IsCa,
        KeyUsagePurpose, NameConstraints,
    };
    let mut p = rcgen::CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, format!("Melissa {name}"));
    dn.push(DnType::OrganizationName, "Melissa");
    p.distinguished_name = dn;
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let mut permitted = vec![GeneralSubtree::DnsName(format!("{name}.local"))];
    // An address type with no permitted subtree would be unconstrained (RFC 5280 4.2.1.10):
    // without a subnet every address is excluded instead.
    let excluded = match subnet {
        Some(s) => {
            permitted.push(GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix(
                s.net.octets(),
                s.prefix,
            )));
            Vec::new()
        }
        None => vec![
            GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix([0; 4], 0)),
            GeneralSubtree::IpAddress(CidrSubnet::from_v6_prefix([0; 16], 0)),
        ],
    };
    p.name_constraints = Some(NameConstraints {
        permitted_subtrees: permitted,
        excluded_subtrees: excluded,
    });
    p.not_before = date!(today - 1);
    p.not_after = date!(today + CA_DAYS);
    p
}

fn leaf_params(
    name: &str,
    ip: Option<Ipv4Addr>,
    today: i64,
) -> Result<rcgen::CertificateParams, String> {
    use rcgen::{DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyUsagePurpose, SanType};
    let dns = |s: String| {
        rcgen::string::Ia5String::try_from(s)
            .map(SanType::DnsName)
            .map_err(|e| format!("not a DNS name: {e}"))
    };
    let mut p = rcgen::CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, format!("{name}.local"));
    p.distinguished_name = dn;
    p.subject_alt_names = vec![
        dns(format!("{name}.local"))?,
        dns(format!("*.{name}.local"))?,
    ];
    if let Some(ip) = ip {
        p.subject_alt_names.push(SanType::IpAddress(IpAddr::V4(ip)));
    }
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    p.use_authority_key_identifier_extension = true;
    p.not_before = date!(today - 1);
    p.not_after = date!(today + LEAF_DAYS);
    Ok(p)
}

/// Write `data` to `dir/name` atomically with `mode` (root's files; the directory's group
/// carries over through its setgid bit).
fn write_file(dir: &Path, name: &str, data: &[u8], mode: u32) -> Result<(), String> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let path = dir.join(name);
    let tmp = dir.join(format!(".{name}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let res = (|| {
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)
    })();
    res.map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The CA in place (or just made).
struct Ca {
    key: rcgen::KeyPair,
    params: rcgen::CertificateParams,
    der: Vec<u8>,
    fingerprint: String,
    subnet: Option<Subnet>,
    new: bool,
}

/// The CA for `name`: the one in `ca_dir`, or a new one (the first time, after the host was
/// renamed, or when the owner asked for one with `round`: devices then install it again). A
/// new CA names `lan`'s subnet; one in place keeps the subnet it was made with.
fn ensure_ca(
    ca_dir: &Path,
    name: &str,
    lan: Option<Lan>,
    round: u32,
    today: i64,
) -> Result<Ca, String> {
    std::fs::create_dir_all(ca_dir)
        .map_err(|e| format!("cannot create {}: {e}", ca_dir.display()))?;
    let meta: Option<CaMeta> = read_small(&ca_dir.join(CA_META_FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok());
    let key = read_small(&ca_dir.join(CA_KEY_FILE))
        .ok()
        .and_then(|pem| rcgen::KeyPair::from_pem(&pem).ok());
    let der = std::fs::read(ca_dir.join(CA_CERT_FILE)).ok();
    if let (Some(meta), Some(key), Some(der)) = (meta, key, der) {
        let still = meta.name == name
            && meta.scoped
            && meta.round == round
            && meta.fingerprint == fingerprint(&der)
            && meta.not_after > secs_of_day(today + LEAF_DAYS);
        if still {
            // The same subject and key (so the same key identifier) as when it was made:
            // leaves issued now chain to the certificate devices installed.
            let params = ca_params(name, meta.subnet, today);
            return Ok(Ca {
                key,
                params,
                der,
                fingerprint: meta.fingerprint,
                subnet: meta.subnet,
                new: false,
            });
        }
    }
    let subnet = lan.and_then(Subnet::of);
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|e| format!("cannot make the CA key: {e}"))?;
    let params = ca_params(name, subnet, today);
    let cert = params
        .self_signed(&key)
        .map_err(|e| format!("cannot make the CA certificate: {e}"))?;
    let der = cert.der().to_vec();
    let print = fingerprint(&der);
    write_file(ca_dir, CA_KEY_FILE, key.serialize_pem().as_bytes(), 0o600)?;
    write_file(ca_dir, CA_CERT_FILE, &der, 0o600)?;
    let meta = CaMeta {
        name: name.to_string(),
        fingerprint: print.clone(),
        not_after: secs_of_day(today + CA_DAYS),
        scoped: true,
        subnet,
        round,
    };
    let meta = serde_json::to_vec_pretty(&meta).map_err(|e| e.to_string())?;
    write_file(ca_dir, CA_META_FILE, &meta, 0o600)?;
    Ok(Ca {
        key,
        params,
        der,
        fingerprint: print,
        subnet,
        new: true,
    })
}

/// Read what the leaf in `tls_dir` is for (the server reads it too).
pub fn read_info(tls_dir: &Path) -> Option<CertInfo> {
    let text = read_small(&tls_dir.join(INFO_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Make sure a CA exists (for `ca_round`) and the leaf in `tls_dir` is for `name` and `lan`'s
/// address when the CA may name it, chains to the CA and has a month left; issue it again
/// otherwise. Returns what is in place and whether it changed.
pub fn ensure_certificate(
    ca_dir: &Path,
    tls_dir: &Path,
    name: &str,
    lan: Option<Lan>,
    ca_round: u32,
    now: SystemTime,
) -> Result<(CertInfo, bool), String> {
    let name = valid_name(name)
        .ok_or_else(|| "the host's name can't be used as <name>.local".to_string())?;
    let lan = lan.filter(|l| is_private(l.ip));
    let today = days_of(now);
    let Ca {
        key: ca_key,
        params: ca_params,
        der: ca_der,
        fingerprint: ca_print,
        subnet,
        new: new_ca,
    } = ensure_ca(ca_dir, &name, lan, ca_round, today)?;
    // Outside the CA's subnet (the device moved): names only, until a new CA.
    let ip = lan
        .map(|l| l.ip)
        .filter(|ip| subnet.is_some_and(|s| s.contains(*ip)));
    std::fs::create_dir_all(tls_dir)
        .map_err(|e| format!("cannot create {}: {e}", tls_dir.display()))?;
    let have = read_info(tls_dir);
    let fresh = have.as_ref().is_some_and(|i| {
        !new_ca
            && i.name == name
            && i.ip == ip
            && i.ca_fingerprint == ca_print
            && i.ca_subnet == subnet
            && i.not_after > secs_of_day(today + RENEW_DAYS)
            && tls_dir.join(CERT_FILE).is_file()
            && tls_dir.join(KEY_FILE).is_file()
            && tls_dir.join(CA_CERT_FILE).is_file()
    });
    if let (true, Some(info)) = (fresh, have) {
        return Ok((info, false));
    }
    let issuer = rcgen::Issuer::new(ca_params, ca_key);
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|e| format!("cannot make the key: {e}"))?;
    let leaf = leaf_params(&name, ip, today)?
        .signed_by(&key, &issuer)
        .map_err(|e| format!("cannot issue the certificate: {e}"))?;
    let info = CertInfo {
        name,
        ip,
        ca_fingerprint: ca_print,
        not_after: secs_of_day(today + LEAF_DAYS),
        ca_subnet: subnet,
    };
    // The key first and the info last: a server reading in between sees the old info and
    // retries; it never pairs a new certificate with an old key for long.
    write_file(tls_dir, CA_CERT_FILE, &ca_der, 0o644)?;
    write_file(tls_dir, KEY_FILE, key.serialize_pem().as_bytes(), 0o640)?;
    write_file(tls_dir, CERT_FILE, leaf.pem().as_bytes(), 0o644)?;
    let json = serde_json::to_vec_pretty(&info).map_err(|e| e.to_string())?;
    write_file(tls_dir, INFO_FILE, &json, 0o644)?;
    Ok((info, true))
}

// --- the port filter (root) ----------------------------------------------------------------

/// The nftables script: the LAN ports open to the home network (`open`), or shut.
pub fn ruleset(open: bool) -> String {
    let ports = format!("{HTTP_PORT}, {HTTPS_PORT}");
    let mut rules = vec![format!("iifname \"lo\" accept comment \"{INSIDE}\"")];
    if open {
        let not_from = format!(
            "iifname != {{ \"cni0\", \"{}\" }}",
            crate::tailscale::INTERFACE
        );
        rules.push(format!(
            "{not_from} ip saddr {{ {} }} accept comment \"{OPEN}\"",
            HOME_V4.join(", ")
        ));
        rules.push(format!(
            "{not_from} ip6 saddr {{ {} }} accept comment \"{OPEN}\"",
            HOME_V6.join(", ")
        ));
    }
    rules.push(format!("counter drop comment \"{DROP}\""));
    let rules: String = rules.iter().map(|r| format!("\t\t{r}\n")).collect();
    format!(
        "# Melissa: the home network's HTTPS ports ({}). Generated; see `melissa-server home-network`.\n\
         table inet {TABLE}\n\
         delete table inet {TABLE}\n\
         table inet {TABLE} {{\n\
         \tchain prerouting {{\n\
         \t\ttype filter hook prerouting priority -150; policy accept;\n\
         \t\ttcp dport {{ {ports} }} jump lan_ports\n\
         \t}}\n\
         \tchain lan_ports {{\n\
         {rules}\
         \t}}\n\
         }}\n",
        if open { "open" } else { "shut" }
    )
}

/// Check `listing` (`nft list table inet melissa_home_network`) against [`ruleset`]`(open)`.
pub fn verify(listing: &str, open: bool) -> Result<(), String> {
    let mut missing = Vec::new();
    for want in [
        format!("table inet {TABLE}"),
        "hook prerouting".to_string(),
        format!("tcp dport {{ {HTTP_PORT}, {HTTPS_PORT} }} jump lan_ports"),
        format!("drop comment \"{DROP}\""),
    ] {
        if !listing.contains(&want) {
            missing.push(want);
        }
    }
    let tag = format!("comment \"{OPEN}\"");
    match (open, listing.matches(&tag).count()) {
        (true, 2) | (false, 0) => {}
        (true, _) => missing.push(tag),
        (false, _) => return Err("the filter also lets in the home network".into()),
    }
    if open && !listing.contains("iifname != { \"cni0\", \"tailscale0\" }") {
        missing.push("not from cni0 or tailscale0".into());
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("the filter in place lacks: {}", missing.join("; ")))
    }
}

/// `nft` for this table.
#[derive(Default)]
pub struct HomeNft(pub NftCommand);

impl Nft for HomeNft {
    fn load(&self, script: &str) -> Result<(), String> {
        self.0.run(&["-f", "-"], Some(script)).map(|_| ())
    }

    fn list(&self) -> Result<String, String> {
        self.0.run(&["list", "table", "inet", TABLE], None)
    }
}

/// What root did, for the server ([`STATUS_PATH`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The setting it read (off when it couldn't read it).
    pub wanted: bool,
    /// The ports are open (verified).
    pub open: bool,
    /// A table [`ruleset`] made is in place and checked.
    pub verified: bool,
    /// The certificate in place, if any.
    pub certificate: Option<CertInfo>,
    /// What went wrong, in order (empty: all good).
    pub errors: Vec<String>,
    /// When (seconds since the epoch).
    pub at: u64,
}

impl Status {
    pub fn ok(&self) -> bool {
        self.verified && self.open == self.wanted && self.errors.is_empty()
    }
}

/// What root acts on: the setting (as read), the host's name and LAN address, the
/// directories and the clock.
pub struct Inputs<'a> {
    pub setting: Result<Setting, String>,
    pub name: Option<String>,
    pub host: Option<Lan>,
    pub ca_dir: &'a Path,
    pub tls_dir: &'a Path,
    pub now: SystemTime,
}

/// Root: the certificate (only when on), then the ports, failing closed.
pub fn apply(nft: &dyn Nft, inputs: Inputs<'_>) -> Status {
    let (setting, mut errors) = match inputs.setting {
        Ok(s) => (s, Vec::new()),
        Err(e) => (Setting::default(), vec![e]),
    };
    let wanted = setting.enabled;
    let mut certificate = read_info(inputs.tls_dir);
    let mut open = wanted;
    if wanted {
        match inputs.name.as_deref() {
            None => {
                errors.push(format!("{NAME_ENV} is not set: no name for <name>.local"));
                open = false;
            }
            Some(name) => match ensure_certificate(
                inputs.ca_dir,
                inputs.tls_dir,
                name,
                inputs.host,
                setting.ca_round,
                inputs.now,
            ) {
                Ok((info, _)) => certificate = Some(info),
                Err(e) => {
                    errors.push(e);
                    open = false;
                }
            },
        }
    }
    let load = |open: bool| -> Result<(), String> {
        nft.load(&ruleset(open))?;
        verify(&nft.list()?, open)
    };
    let (open, verified) = match load(open) {
        Ok(()) => (open, true),
        Err(e) => {
            errors.push(e);
            match (open, load(false)) {
                (true, Ok(())) => (false, true),
                (_, Ok(())) => (false, true),
                (_, Err(e)) => {
                    errors.push(e);
                    (false, false)
                }
            }
        }
    };
    Status {
        wanted,
        open,
        verified,
        certificate,
        errors,
        at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    }
}

/// Write the status for the server (root; the unit's runtime directory).
pub fn write_status(path: &Path, status: &Status) -> std::io::Result<()> {
    crate::app_access::write_json(path, status)
}

fn read_status(path: &Path) -> Option<Status> {
    serde_json::from_str(&read_small(path).ok()?).ok()
}

// --- the server's side -------------------------------------------------------------------

/// Starts root's unit and waits for it.
pub trait Applier: Send + Sync {
    fn apply(&self) -> BoxFuture<'_, Result<(), String>>;
}

/// `systemctl start melissa-home-network.service` (a oneshot: returns when it is done).
pub struct SystemdApplier {
    pub timeout: Duration,
}

impl Applier for SystemdApplier {
    fn apply(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let mut cmd = tokio::process::Command::new("systemctl");
            cmd.args(["start", UNIT])
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            match tokio::time::timeout(self.timeout, cmd.output()).await {
                Err(_) => Err("the certificate helper did not answer in time".into()),
                Ok(Err(e)) => Err(format!("cannot run systemctl: {e}")),
                Ok(Ok(out)) if out.status.success() => Ok(()),
                Ok(Ok(_)) => Err(format!("{UNIT} failed")),
            }
        })
    }
}

/// The setting and what is in force, as the UI sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// The switch.
    pub on: bool,
    /// `<name>`.
    pub name: String,
    /// `https://<name>.local:7383`.
    pub address: String,
    /// `https://<LAN address>:7383`, when the certificate has it.
    pub fallback: Option<String>,
    /// `http://<name>.local:7380/certificate`.
    pub cert_page: String,
    /// The same at the LAN address (what the QR code holds: no name lookup needed).
    pub cert_page_ip: Option<String>,
    /// The CA's fingerprint, once there is one.
    pub fingerprint: Option<String>,
    /// The ports are open and the certificate is in place.
    pub serving: bool,
    /// The device's LAN address when the CA can't name it (the device moved to another
    /// network): the address works by name only until a new certificate is made.
    pub moved_to: Option<Ipv4Addr>,
    /// Why it isn't what the switch says, in words for the owner.
    pub problem: Option<String>,
}

/// Errors from [`HomeNetworkControl::set`].
#[derive(Debug, thiserror::Error)]
pub enum HomeNetworkError {
    #[error(transparent)]
    Save(#[from] SettingsError),
    #[error("saved, but not applied: {0}")]
    Apply(String),
}

/// Where things are (tests point them elsewhere).
pub struct Parts {
    pub setting: PathBuf,
    pub status: PathBuf,
    pub tls_dir: PathBuf,
    pub host_file: PathBuf,
    /// The host helper's request directory (`None`: not asked).
    pub request_dir: Option<PathBuf>,
    pub name: String,
    pub http_port: u16,
    pub https_port: u16,
    pub applier: Arc<dyn Applier>,
    pub audit: Option<AuditLog>,
}

/// The setting, root's unit and what the server serves. Cheap to clone.
#[derive(Clone)]
pub struct HomeNetworkControl {
    inner: Arc<Inner>,
}

struct Inner {
    parts: Parts,
    lock: tokio::sync::Mutex<()>,
    /// Bumped after every run of root's unit: the listeners look again.
    changed: tokio::sync::watch::Sender<u64>,
}

fn env_port(name: &str, default: u16) -> u16 {
    std::env::var(name)
        .ok()
        .and_then(|p| p.trim().parse::<u16>().ok())
        .filter(|p| *p != 0)
        .unwrap_or(default)
}

impl HomeNetworkControl {
    pub fn new(parts: Parts) -> Self {
        let (changed, _) = tokio::sync::watch::channel(0);
        Self {
            inner: Arc::new(Inner {
                parts,
                lock: tokio::sync::Mutex::new(()),
                changed,
            }),
        }
    }

    /// The container install: `None` without the unit or without a usable host name.
    pub fn system(config_dir: &Path, audit: Option<AuditLog>) -> Option<Self> {
        if !available() {
            return None;
        }
        let name = std::env::var(NAME_ENV).ok().and_then(|n| valid_name(&n))?;
        Some(Self::new(Parts {
            setting: config_dir.join(FILE_NAME),
            status: PathBuf::from(STATUS_PATH),
            tls_dir: PathBuf::from(TLS_DIR),
            host_file: PathBuf::from(HOST_FILE),
            request_dir: Some(PathBuf::from("/run/melissa-update-request")),
            name,
            http_port: env_port(HTTP_PORT_ENV, HTTP_PORT),
            https_port: env_port(HTTPS_PORT_ENV, HTTPS_PORT),
            applier: Arc::new(SystemdApplier {
                timeout: Duration::from_secs(60),
            }),
            audit,
        }))
    }

    pub fn name(&self) -> &str {
        &self.inner.parts.name
    }

    /// `<name>.local`.
    pub fn host(&self) -> String {
        format!("{}.local", self.inner.parts.name)
    }

    pub fn https_port(&self) -> u16 {
        self.inner.parts.https_port
    }

    pub fn http_port(&self) -> u16 {
        self.inner.parts.http_port
    }

    /// `https://<host>:<port>`, with the port left out when it is 443.
    pub fn https_url(&self, host: &str) -> String {
        match self.https_port() {
            443 => format!("https://{host}"),
            p => format!("https://{host}:{p}"),
        }
    }

    /// `http://<host>:<port>/certificate`.
    pub fn cert_page_url(&self, host: &str) -> String {
        match self.http_port() {
            80 => format!("http://{host}{CERT_PAGE}"),
            p => format!("http://{host}:{p}{CERT_PAGE}"),
        }
    }

    /// The switch (off when it can't be read).
    pub fn setting(&self) -> bool {
        read_setting(&self.inner.parts.setting).unwrap_or_else(|e| {
            tracing::warn!("{e}; the home network address is treated as off");
            false
        })
    }

    pub fn status(&self) -> Option<Status> {
        read_status(&self.inner.parts.status)
    }

    /// The leaf in place, if it is for this name.
    pub fn certificate(&self) -> Option<CertInfo> {
        read_info(&self.inner.parts.tls_dir).filter(|i| i.name == self.inner.parts.name)
    }

    /// The leaf certificate and key files.
    pub fn leaf_files(&self) -> (PathBuf, PathBuf) {
        let d = &self.inner.parts.tls_dir;
        (d.join(CERT_FILE), d.join(KEY_FILE))
    }

    /// The CA certificate (DER), public: what devices install.
    pub fn ca_der(&self) -> Option<Vec<u8>> {
        let path = self.inner.parts.tls_dir.join(CA_CERT_FILE);
        let data = std::fs::read(path).ok()?;
        (!data.is_empty() && data.len() < 16 * 1024).then_some(data)
    }

    /// The certificate page and the HTTPS listener serve: the switch is on and root opened
    /// the ports with a certificate in place.
    pub fn serving(&self) -> bool {
        self.setting()
            && self
                .status()
                .is_some_and(|s| s.verified && s.open && s.wanted)
            && self.certificate().is_some()
    }

    /// The host's LAN address as the host helper last saw it.
    pub fn host_ip(&self) -> Option<Ipv4Addr> {
        read_host_ip(&self.inner.parts.host_file)
    }

    pub fn view(&self) -> View {
        let on = self.setting();
        let status = self.status();
        let cert = self.certificate();
        let serving = self.serving();
        let host = self.host();
        let ip = cert.as_ref().and_then(|c| c.ip);
        let problem = match &status {
            _ if !on => None,
            None => Some("Not applied yet.".to_string()),
            Some(s) if !s.wanted => Some("Not applied yet.".to_string()),
            Some(_) if serving => None,
            Some(s) if !s.verified => {
                Some("The port filter isn't working, so the ports stay shut.".into())
            }
            Some(_) if cert.is_none() => Some("Melissa couldn't make her certificate.".into()),
            Some(_) => Some("Couldn't open the ports.".into()),
        };
        let moved_to = cert.as_ref().and_then(|c| {
            self.host_ip()
                .filter(|ip| !c.ca_subnet.is_some_and(|s| s.contains(*ip)))
        });
        View {
            on,
            moved_to,
            name: self.inner.parts.name.clone(),
            address: self.https_url(&host),
            fallback: ip.map(|ip| self.https_url(&ip.to_string())),
            cert_page: self.cert_page_url(&host),
            cert_page_ip: ip.map(|ip| self.cert_page_url(&ip.to_string())),
            fingerprint: cert.map(|c| c.ca_fingerprint),
            serving,
            problem,
        }
    }

    /// The listeners wait on this: it changes after every run of root's unit.
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.changed.subscribe()
    }

    async fn run_root(&self) -> Result<(), String> {
        let ran = self.inner.parts.applier.apply().await;
        self.inner.changed.send_modify(|n| *n += 1);
        ran
    }

    /// Turn it on or off (audited `settings.home_network`, by `actor`). `Err(Apply)`: saved
    /// but not in force; [`Self::view`] says what is.
    pub async fn set(&self, on: bool, actor: &str) -> Result<View, HomeNetworkError> {
        let _one_at_a_time = self.inner.lock.lock().await;
        let before = self.setting();
        let round = self.setting_file().ca_round;
        write_setting(
            &self.inner.parts.setting,
            Setting {
                enabled: on,
                ca_round: round,
            },
        )?;
        if on {
            self.ask_host_scan();
        }
        let ran = self.run_root().await;
        let view = self.view();
        let applied = ran.is_ok() && view.problem.is_none() && view.on == on;
        let outcome = match (&ran, applied) {
            (_, true) => "applied".to_string(),
            (Err(e), false) => format!("not applied: {e}"),
            (Ok(()), false) => format!(
                "not applied: {}",
                self.status()
                    .and_then(|s| s.errors.first().cloned())
                    .unwrap_or_else(|| "root's helper did not take it".into())
            ),
        };
        self.audit(
            actor,
            &format!(
                "home network HTTPS: {} (was {}); {outcome}",
                if on { "on" } else { "off" },
                if before { "on" } else { "off" }
            ),
        );
        if applied {
            Ok(view)
        } else {
            Err(HomeNetworkError::Apply(
                view.problem
                    .unwrap_or_else(|| "root's helper did not take it".into()),
            ))
        }
    }

    /// "Make a new certificate" (while on; the caller checked the password): root makes a new
    /// CA for the current LAN subnet and a leaf from it. Every device installs it again.
    /// Audited `settings.home_network`.
    pub async fn new_certificate(&self, actor: &str) -> Result<View, HomeNetworkError> {
        let _one_at_a_time = self.inner.lock.lock().await;
        let mut setting = read_setting_file(&self.inner.parts.setting)
            .map_err(|e| HomeNetworkError::Apply(e.to_string()))?;
        if !setting.enabled {
            return Err(HomeNetworkError::Apply("It is off.".into()));
        }
        let old = self.certificate().map(|c| c.ca_fingerprint);
        setting.ca_round = setting.ca_round.wrapping_add(1);
        write_setting(&self.inner.parts.setting, setting)?;
        self.ask_host_scan();
        let ran = self.run_root().await;
        let view = self.view();
        let made = ran.is_ok()
            && view.problem.is_none()
            && view.fingerprint.is_some()
            && view.fingerprint != old;
        let outcome = match (&ran, made) {
            (_, true) => format!("new CA {}", view.fingerprint.as_deref().unwrap_or_default()),
            (Err(e), false) => format!("not made: {e}"),
            (Ok(()), false) => "not made".to_string(),
        };
        self.audit(
            actor,
            &format!("home network HTTPS: new certificate; {outcome}"),
        );
        if made {
            Ok(view)
        } else {
            Err(HomeNetworkError::Apply(
                view.problem
                    .unwrap_or_else(|| "root's helper did not make it".into()),
            ))
        }
    }

    fn setting_file(&self) -> Setting {
        read_setting_file(&self.inner.parts.setting).unwrap_or_default()
    }

    /// Ask the host helper to look at the LAN address again (an empty request file).
    fn ask_host_scan(&self) {
        if let Some(dir) = &self.inner.parts.request_dir {
            if dir.is_dir() {
                if let Err(e) = std::fs::write(dir.join(SCAN_REQUEST), b"") {
                    tracing::debug!("cannot ask the host helper for the LAN address: {e}");
                }
            }
        }
    }

    /// While on: ask the host for its LAN address, and let root issue the certificate again
    /// when that address changed or it expires within a month. Returns whether root ran.
    pub async fn refresh(&self) -> bool {
        if !self.setting() {
            return false;
        }
        self.ask_host_scan();
        // The host helper answers within a second or two (a path unit).
        tokio::time::sleep(Duration::from_secs(5)).await;
        let _one_at_a_time = self.inner.lock.lock().await;
        if !self.setting() {
            return false;
        }
        let now = days_of(SystemTime::now());
        let due = match (self.certificate(), self.status()) {
            (Some(c), Some(s)) => {
                // The address the leaf should name: the host's, while the CA may name it.
                let want = self
                    .host_ip()
                    .filter(|ip| c.ca_subnet.is_some_and(|n| n.contains(*ip)));
                c.ip != want || c.not_after <= secs_of_day(now + RENEW_DAYS) || !s.open
            }
            _ => true,
        };
        if !due {
            return false;
        }
        if let Err(e) = self.run_root().await {
            tracing::warn!("home network certificate: {e}");
        }
        true
    }

    fn audit(&self, actor: &str, detail: &str) {
        let Some(log) = &self.inner.parts.audit else {
            return;
        };
        let record = AuditRecord::now("settings.home_network", 0, "", detail).by(actor);
        if let Err(e) = log.append(&record) {
            tracing::error!(path = %log.path().display(), "audit log write failed: {e}");
        }
    }
}
