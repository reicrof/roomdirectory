//! Only the operator can bind a name to a server destination and a registration key.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::HashSet,
    fs,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

pub const DEFAULT_IDLE_S: u32 = 600;
pub const IDLE_RANGE: std::ops::RangeInclusive<u32> = 5..=86400;
pub const MAX_ROOMS: usize = 16;
pub const KEY_LEN: usize = 64;
pub type Key = [u8; KEY_LEN];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    listen: SocketAddr,
    relay_port: Option<u16>,
    relay_kib_s: Option<u32>,
    guest_idle_s: Option<u32>,
    certificate: PathBuf,
    private_key: PathBuf,
    #[serde(default)]
    guest_rooms: usize,
    #[serde(default)]
    rooms: Vec<Entry>,
    admin: Option<AdminEntry>,
    password_dir: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: Option<String>,
    alias: Option<String>,
    host: String,
    port: u16,
    key_file: PathBuf,
    #[serde(default)]
    on_demand: bool,
    lease_file: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdminEntry {
    listen: SocketAddr,
    token_file: PathBuf,
}

pub struct Admin {
    pub listen: SocketAddr,
    pub token: Key,
}

pub struct Config {
    pub admin: Option<Admin>,
    pub relay_port: Option<u16>,
    pub relay_kib_s: u32,
    pub guest_idle_s: u32,
    pub password_dir: Option<PathBuf>,
    pub listen: SocketAddr,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    pub guest_rooms: usize,
    pub rooms: Vec<Room>,
}

pub struct Room {
    pub name: Option<String>,
    pub alias: Option<String>,
    pub host: String,
    pub port: u16,
    pub key: Key,
    pub lease: Option<PathBuf>,
}

pub fn canonical(bytes: &[u8]) -> Option<String> {
    if !(3..=24).contains(&bytes.len()) || !bytes.iter().all(u8::is_ascii_alphanumeric) {
        return None;
    }
    Some(std::str::from_utf8(bytes).ok()?.to_ascii_uppercase())
}

// Applied to canonical names. Only an explicit 'name' may use this namespace,
// even if a future code generator starts emitting mixed letters and digits.
pub fn reserved(name: &str) -> bool {
    matches!(name.as_bytes(), [b'I', b'M', b'N', b'0'..=b'9'])
}

fn legacy(alias: &str) -> bool {
    alias.len() == 4
        && (alias.bytes().all(|c| c.is_ascii_uppercase())
            || alias.bytes().all(|c| c.is_ascii_digit()))
}

fn valid_host(host: &str) -> bool {
    if let Ok(addr) = host.parse::<IpAddr>() {
        return !addr.is_unspecified() && !addr.is_multicast() && addr != IpAddr::from([255; 4]);
    }
    host.len() <= 253
        && host.split('.').all(|part| {
            (1..=63).contains(&part.len())
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

pub fn private_file(path: &Path, kind: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let info = fs::metadata(path).with_context(|| format!("reading {kind}"))?;
    ensure!(info.is_file(), "{kind} must be a regular file");
    ensure!(
        info.permissions().mode() & 0o077 == 0,
        "{kind} must be private (chmod 600)"
    );
    Ok(())
}

fn read_key(path: &Path, kind: &str) -> Result<Key> {
    private_file(path, kind)?;
    let bytes = fs::read(path)?;
    let bytes = bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(&bytes);
    ensure!(
        bytes.len() == KEY_LEN && bytes.iter().all(u8::is_ascii_hexdigit),
        "expected 64 hexadecimal characters from 'openssl rand -hex 32'"
    );
    // Fieldwork transmits the ASCII key verbatim, including letter case.
    Ok(bytes.try_into()?)
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let source = fs::read_to_string(path).context("cannot read configuration")?;
        let file: File = toml::from_str(&source).map_err(|e| {
            let line = e.span().map_or(1, |s| {
                1 + source.as_bytes()[..s.start]
                    .iter()
                    .filter(|&&c| c == b'\n')
                    .count()
            });
            anyhow::anyhow!(
                "invalid directory TOML near line {line}, check the example configuration"
            )
        })?;
        ensure!(
            file.listen.port() != 0,
            "listen must include a nonzero UDP port"
        );
        if let Some(port) = file.relay_port {
            ensure!(
                file.listen.is_ipv4() && port >= 1024,
                "relay_port requires an IPv4 listener and a UDP port of at least 1024"
            );
        }
        ensure!(
            file.rooms.len() <= MAX_ROOMS
                && file.guest_rooms <= MAX_ROOMS
                && (!file.rooms.is_empty() || file.guest_rooms != 0),
            "configure at least one room, up to {MAX_ROOMS} dedicated and {MAX_ROOMS} guest_rooms"
        );
        ensure!(
            file.guest_rooms == 0 || file.relay_port.is_some(),
            "guest_rooms requires relay_port for peer discovery and fallback"
        );
        let relay_kib_s = file
            .relay_kib_s
            .unwrap_or(crate::relay::DEFAULT_RELAY_KIB_S);
        ensure!(
            (file.relay_kib_s.is_none() || file.relay_port.is_some())
                && (crate::relay::MIN_RELAY_KIB_S..=crate::relay::DEFAULT_RELAY_KIB_S)
                    .contains(&relay_kib_s),
            "relay_kib_s requires relay_port and a limit of 16 to 32768 KiB/s"
        );
        let guest_idle_s = file.guest_idle_s.unwrap_or(DEFAULT_IDLE_S);
        ensure!(
            (file.guest_idle_s.is_none() || file.guest_rooms != 0)
                && IDLE_RANGE.contains(&guest_idle_s),
            "guest_idle_s requires guest_rooms and a timeout of 5 to 86400 seconds"
        );
        let base = path.parent().unwrap_or(Path::new("."));
        let mut names = HashSet::new();
        let mut leases = HashSet::new();
        let mut endpoints = HashSet::new();
        let mut rooms = Vec::new();
        for (i, entry) in file.rooms.into_iter().enumerate() {
            let n = i + 1;
            let normalize = |s: String| {
                canonical(s.as_bytes())
                    .with_context(|| format!("room {n} expects 3 to 24 ASCII letters or digits"))
            };
            let mut name = entry.name.map(normalize).transpose()?;
            let alias = entry.alias.map(normalize).transpose()?;
            ensure!(
                !entry.on_demand || name.is_none(),
                "room {n} cannot be both named and on demand"
            );
            if let Some(a) = &alias {
                ensure!(
                    name.is_some() && !reserved(a) && legacy(a),
                    "room {n} alias requires a name and four letters or four digits"
                );
            }
            ensure!(
                entry.on_demand || entry.lease_file.is_none(),
                "room {n} lease_file requires on_demand"
            );
            let lease = if entry.on_demand {
                let path = base.join(
                    entry
                        .lease_file
                        .unwrap_or_else(|| entry.key_file.with_added_extension("lease")),
                );
                ensure!(leases.insert(path.clone()), "duplicate lease file");
                match fs::read_to_string(&path) {
                    Ok(code) => {
                        ensure!(
                            code.len() == 4 && code.bytes().all(|c| c.is_ascii_uppercase()),
                            "invalid lease for room {n}, check the original assignment"
                        );
                        name = Some(code);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e).context("cannot read lease"),
                }
                Some(path)
            } else {
                None
            };
            for label in name.iter().chain(&alias) {
                ensure!(
                    names.insert(label.clone()),
                    "duplicate name or alias {label}"
                );
            }
            ensure!(
                entry.port != 0 && valid_host(&entry.host),
                "room {n} has an invalid destination"
            );
            let host = entry
                .host
                .parse::<IpAddr>()
                .map_or_else(|_| entry.host.to_ascii_lowercase(), |ip| ip.to_string());
            ensure!(
                endpoints.insert((host.clone(), entry.port)),
                "duplicate destination for room {n}"
            );
            let key = read_key(&base.join(entry.key_file), "registration key")
                .with_context(|| format!("room {n} registration key"))?;
            ensure!(
                !rooms.iter().any(|r: &Room| r.key == key),
                "room {n} needs a unique registration key"
            );
            rooms.push(Room {
                name,
                alias,
                host,
                port: entry.port,
                key,
                lease,
            });
        }
        let admin = if let Some(a) = file.admin {
            ensure!(
                a.listen.ip().is_loopback() && a.listen.port() != 0,
                "admin listener requires a loopback address and a nonzero port"
            );
            let token =
                read_key(&base.join(a.token_file), "admin token").context("reading admin token")?;
            ensure!(
                !rooms.iter().any(|r| r.key == token),
                "use a separate admin token, never a room key"
            );
            Some(Admin {
                listen: a.listen,
                token,
            })
        } else {
            None
        };
        let private_key = base.join(file.private_key);
        private_file(&private_key, "TLS private key")?;
        Ok(Self {
            listen: file.listen,
            relay_port: file.relay_port,
            relay_kib_s,
            guest_idle_s,
            guest_rooms: file.guest_rooms,
            admin,
            password_dir: file.password_dir.map(|p| base.join(p)),
            certificate: base.join(file.certificate),
            private_key,
            rooms,
        })
    }
}
