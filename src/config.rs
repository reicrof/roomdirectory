//! Directory configuration contains limits and service credentials only.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    fs,
    net::SocketAddr,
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
    room_limit: usize,
    idle_s: Option<u32>,
    certificate: PathBuf,
    private_key: PathBuf,
    admin: Option<AdminEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdminEntry {
    listen: SocketAddr,
    token_file: PathBuf,
    code_mode_file: Option<PathBuf>,
}

pub struct Admin {
    pub listen: SocketAddr,
    pub token: Key,
    pub code_mode_file: Option<PathBuf>,
}

pub struct Config {
    pub admin: Option<Admin>,
    pub relay_port: u16,
    pub relay_kib_s: u32,
    pub idle_s: u32,
    pub listen: SocketAddr,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    pub room_limit: usize,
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

impl AdminEntry {
    fn resolve(self, base: &Path) -> Result<Admin> {
        ensure!(
            self.listen.ip().is_loopback() && self.listen.port() != 0,
            "admin listener requires a loopback address and a nonzero port"
        );
        let token =
            read_key(&base.join(self.token_file), "admin token").context("reading admin token")?;
        Ok(Admin {
            listen: self.listen,
            token,
            code_mode_file: self.code_mode_file.map(|p| base.join(p)),
        })
    }
}

// The terminal client needs no access to the directory TLS key.
pub fn admin_client(path: &Path) -> Result<Admin> {
    #[derive(Deserialize)]
    struct Endpoint {
        admin: Option<AdminEntry>,
    }
    let file: Endpoint = parse_file(path)?;
    file.admin
        .context("admin panel is disabled, configure [admin] first")?
        .resolve(path.parent().unwrap_or(Path::new(".")))
}

fn parse_file<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let source = fs::read_to_string(path).context("cannot read configuration")?;
    toml::from_str(&source).map_err(|e| {
        let line = e.span().map_or(1, |s| {
            1 + source.as_bytes()[..s.start]
                .iter()
                .filter(|&&c| c == b'\n')
                .count()
        });
        anyhow::anyhow!("invalid directory TOML near line {line}, check the example configuration")
    })
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let file: File = parse_file(path)?;
        let relay_port = file.relay_port.unwrap_or(file.listen.port());
        ensure!(
            file.listen.is_ipv4() && file.listen.port() != 0 && relay_port >= 1024,
            "use an IPv4 listen address, nonzero port and a relay UDP port of at least 1024"
        );
        ensure!(
            (1..=MAX_ROOMS).contains(&file.room_limit),
            "room_limit must be 1 to {MAX_ROOMS}"
        );
        let idle_s = file.idle_s.unwrap_or(DEFAULT_IDLE_S);
        ensure!(
            IDLE_RANGE.contains(&idle_s),
            "idle_s must be 5 to 86400 seconds"
        );
        let relay_kib_s = file
            .relay_kib_s
            .unwrap_or(crate::relay::DEFAULT_RELAY_KIB_S);
        ensure!(
            (crate::relay::MIN_RELAY_KIB_S..=crate::relay::DEFAULT_RELAY_KIB_S)
                .contains(&relay_kib_s),
            "relay_kib_s must be 16 to 32768 KiB/s"
        );
        let base = path.parent().unwrap_or(Path::new("."));
        let admin = file.admin.map(|a| a.resolve(base)).transpose()?;
        let private_key = base.join(file.private_key);
        private_file(&private_key, "TLS private key")?;
        Ok(Self {
            listen: file.listen,
            relay_port,
            relay_kib_s,
            idle_s,
            room_limit: file.room_limit,
            admin,
            certificate: base.join(file.certificate),
            private_key,
        })
    }
}
