//! Only the directory sees room passwords. A successful challenge grants one
//! admission attempt on this connection, never a reusable credential.
use super::{Directory, Registry, Route};
use crate::{
    config,
    limit::Attempts,
    wire::{self, Error},
};
use anyhow::{Context, ensure};
use argon2::{
    Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version,
    password_hash::SaltString,
};
use quinn::{RecvStream, SendStream};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    net::IpAddr,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::{sync::Semaphore, task::spawn_blocking, time::timeout};
use zeroize::Zeroizing;

type Hashes = BTreeMap<String, String>;

pub(super) struct Store {
    path: PathBuf,
    hashes: Hashes,
    attempts: Attempts<16>,
    prompts: Arc<Semaphore>,
    workers: Arc<Semaphore>,
    writer: Arc<Semaphore>,
}

#[derive(Debug, PartialEq)]
pub enum ChangeError {
    Invalid,
    Conflict,
    Busy,
    Storage,
}

fn algorithm() -> Argon2<'static> {
    Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(19 * 1024, 2, 1, Some(32)).expect("fixed Argon2id parameters"),
    )
}

fn encode(password: &[u8]) -> anyhow::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("salt unavailable"))?;
    let salt = SaltString::encode_b64(&bytes).map_err(|_| anyhow::anyhow!("invalid salt"))?;
    algorithm()
        .hash_password(password, &salt)
        .map(|h| h.to_string())
        .map_err(|_| anyhow::anyhow!("hashing failed"))
}

// PasswordVerifier follows the PHC parameters. Check them before use so a
// damaged file cannot silently disable a room lock or exceed the Pi budget.
fn parse(encoded: &str) -> Option<PasswordHash<'_>> {
    let h = PasswordHash::new(encoded).ok()?;
    let mut salt = [0; 16];
    (h.algorithm.as_str() == "argon2id"
        && h.version == Some(19)
        && h.salt?.decode_b64(&mut salt).ok()?.len() == 16
        && h.hash.is_some()
        && Params::try_from(&h).ok()?.eq(algorithm().params()))
    .then_some(h)
}

fn valid(bytes: &[u8]) -> bool {
    (1..=wire::MAX_PASSWORD).contains(&bytes.len())
        && std::str::from_utf8(bytes).is_ok_and(|s| !s.chars().any(char::is_control))
}

// A slot's password follows its stable identity across restarts and reordered
// config entries. A generated invitation or a live lease is never its identity.
fn identity(room: &config::Room) -> String {
    if room.lease.is_none()
        && let Some(name) = &room.name
    {
        return format!("name:{name}");
    }
    format!("host:[{}]:{}", room.host, room.port)
}

impl Registry {
    pub fn enable_passwords(&mut self, folder: &Path) -> anyhow::Result<()> {
        let meta = fs::metadata(folder).context("reading password_dir")?;
        ensure!(
            meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
            "password_dir must be a private directory (chmod 700)"
        );
        let path = folder.join("room-passwords.json");
        // Require explicit initialization. Missing storage must never open all
        // protected rooms after a reboot or a failed mount.
        config::private_file(&path, "room-passwords.json")?;
        let hashes: Hashes = serde_json::from_slice(&fs::read(&path)?)
            .map_err(|_| anyhow::anyhow!("invalid room-passwords.json"))?;
        ensure!(
            hashes.values().all(|h| parse(h).is_some()),
            "invalid stored room password hash"
        );
        self.passwords = Some(Store {
            path,
            hashes,
            attempts: Attempts::default(),
            prompts: Arc::new(Semaphore::new(16)),
            workers: Arc::new(Semaphore::new(2)),
            writer: Arc::new(Semaphore::new(1)),
        });
        Ok(())
    }

    pub(super) fn protected(&self, index: usize) -> bool {
        if self.slots[index].guest {
            return false;
        }
        self.passwords
            .as_ref()
            .is_some_and(|s| s.hashes.contains_key(&identity(&self.slots[index].room)))
    }

    pub async fn set_password(
        dir: &Directory,
        instance: &str,
        revision: u64,
        room: usize,
        password: Option<String>,
    ) -> Result<(), ChangeError> {
        let password = password.map(Zeroizing::new);
        if password
            .as_ref()
            .is_some_and(|p| p.len() < 8 || !valid(p.as_bytes()))
        {
            return Err(ChangeError::Invalid);
        }
        let index = room.checked_sub(1).ok_or(ChangeError::Invalid)?;
        let (id, path, mut hashes, permit) = {
            let reg = dir.borrow();
            let slot = reg.slots.get(index).ok_or(ChangeError::Invalid)?;
            if slot.guest {
                return Err(ChangeError::Invalid);
            }
            let store = reg.passwords.as_ref().ok_or(ChangeError::Conflict)?;
            if password.as_ref().is_some_and(|p| {
                reg.slots
                    .iter()
                    .any(|s| bool::from(p.as_bytes().ct_eq(&s.room.key)))
            }) {
                return Err(ChangeError::Invalid);
            }
            if !reg.current(instance, revision) {
                return Err(ChangeError::Conflict);
            }
            let permit = store
                .writer
                .clone()
                .try_acquire_owned()
                .map_err(|_| ChangeError::Busy)?;
            (
                identity(&slot.room),
                store.path.clone(),
                store.hashes.clone(),
                permit,
            )
        };
        let protected = password.is_some();
        // Stage both hashing and the SD-card write off the QUIC loop. Keep the
        // permit with the worker even if the browser closes its connection.
        let (stage, hashes, _permit) = spawn_blocking(move || -> anyhow::Result<_> {
            if let Some(p) = password {
                hashes.insert(id, encode(p.as_bytes())?);
            } else {
                hashes.remove(&id);
            }
            Ok((Stage::write(&path, &hashes)?, hashes, permit))
        })
        .await
        .map_err(|_| ChangeError::Storage)?
        .map_err(|_| ChangeError::Storage)?;
        {
            let mut reg = dir.borrow_mut();
            if !reg.current(instance, revision) {
                return Err(ChangeError::Conflict);
            }
            let store = reg.passwords.as_mut().ok_or(ChangeError::Conflict)?;
            fs::rename(&stage.0, &store.path).map_err(|_| ChangeError::Storage)?;
            store.hashes = hashes;
            reg.password_changed(index, protected);
        }
        // After rename, the live policy must match the published file even if
        // the filesystem cannot confirm durability of the directory entry.
        if !matches!(
            spawn_blocking(move || fs::File::open(stage.0.parent().unwrap())?.sync_all()).await,
            Ok(Ok(()))
        ) {
            eprintln!("Could not sync password_dir after publishing password change");
        }
        Ok(())
    }
}

struct Stage(PathBuf);
impl Stage {
    fn write(path: &Path, hashes: &Hashes) -> anyhow::Result<Self> {
        let suffix =
            getrandom::u64().map_err(|_| anyhow::anyhow!("cannot stage password store"))?;
        let tmp = path.with_extension(format!("{suffix:x}.tmp"));
        let mut f = fs::OpenOptions::new()
            .mode(0o600)
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        let stage = Self(tmp);
        f.write_all(&serde_json::to_vec(hashes)?)?;
        f.sync_all()?;
        Ok(stage)
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Route {
    pub(super) fn check_current(&self, reg: &Registry) -> wire::Result<()> {
        let slot = &reg.slots[self.index];
        if reg.paused || slot.paused || slot.password_revision != self.password_revision {
            return Err(Error::Locked);
        }
        if !slot
            .live
            .as_ref()
            .is_some_and(|live| live.channel.same_channel(&self.channel))
        {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    pub async fn authenticate(
        &mut self,
        tx: &mut SendStream,
        rx: &mut RecvStream,
        ip: IpAddr,
    ) -> wire::Result<()> {
        if self.authorized {
            return Ok(());
        }
        let _prompt = self
            .dir
            .borrow()
            .passwords
            .as_ref()
            .ok_or(Error::Denied)?
            .prompts
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        let packet = timeout(Duration::from_secs(60), async {
            wire::send(tx, wire::CHALLENGE).await?;
            wire::receive(rx).await
        })
        .await
        .map_err(|_| Error::PromptExpired)??;
        timeout(
            crate::REQUEST_TIMEOUT,
            self.answer(ip, Zeroizing::new(packet)),
        )
        .await
        .unwrap_or(Err(Error::Busy))
    }

    async fn answer(&mut self, ip: IpAddr, packet: Zeroizing<Vec<u8>>) -> wire::Result<()> {
        if !matches!(packet.as_slice(), [21, password @ ..] if valid(password)) {
            return Err(Error::Malformed);
        }
        let (workers, hash) = {
            let mut reg = self.dir.borrow_mut();
            self.check_current(&reg)?;
            let id = identity(&reg.slots[self.index].room);
            let store = reg.passwords.as_mut().ok_or(Error::Denied)?;
            if !store.attempts.allow(ip, Instant::now()) {
                reg.throttled();
                return Err(Error::Busy);
            }
            (
                store.workers.clone(),
                store.hashes.get(&id).ok_or(Error::Denied)?.clone(),
            )
        };
        let permit = workers.acquire_owned().await.map_err(|_| Error::Busy)?;
        let verified = spawn_blocking(move || {
            let _permit = permit;
            parse(&hash).is_some_and(|h| algorithm().verify_password(&packet[1..], &h).is_ok())
        })
        .await
        .map_err(|_| Error::Busy)?;
        let mut reg = self.dir.borrow_mut();
        self.check_current(&reg)?;
        if !verified {
            return Err(Error::BadPassword);
        }
        if self.creating {
            reg.reserve(self.index)?;
        }
        self.authorized = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Command, Registration};
    use std::net::Ipv4Addr;
    const SECRET: &str = "ferry boat";
    const IP: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    fn room() -> config::Room {
        config::Room {
            name: Some("IMN0".into()),
            alias: Some("PINE".into()),
            host: "game.test".into(),
            port: 42000,
            key: [1; 64],
            lease: None,
        }
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            use std::os::unix::fs::DirBuilderExt;
            let path = std::env::temp_dir().join(format!("pw-{:x}", getrandom::u64().unwrap()));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            let f = Self(path);
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(f.file())
                .unwrap();
            file.write_all(b"{}").unwrap();
            f
        }
        fn file(&self) -> PathBuf {
            self.0.join("room-passwords.json")
        }
        fn start(&self, r: config::Room) -> (Directory, Registration) {
            let dir = Registry::new(vec![r]);
            dir.borrow_mut().enable_monitor().unwrap();
            dir.borrow_mut().enable_passwords(&self.0).unwrap();
            let server = Registry::register(&dir, 77, &[1; 64]).unwrap();
            (dir, server)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    async fn change(dir: &Directory, value: Option<&str>) -> Result<(), ChangeError> {
        let state = dir.borrow().snapshot();
        Registry::set_password(
            dir,
            state["instance"].as_str().unwrap(),
            state["revision"].as_u64().unwrap(),
            1,
            value.map(str::to_owned),
        )
        .await
    }

    fn response() -> Zeroizing<Vec<u8>> {
        Zeroizing::new([&[21][..], SECRET.as_bytes()].concat())
    }

    #[test]
    fn private_storage_required_and_hash_cost_checked() {
        let f = Fixture::new();
        let dir = Registry::new(vec![room()]);
        let mut reg = dir.borrow_mut();
        let h = encode(SECRET.as_bytes()).unwrap();
        assert_ne!(h, encode(SECRET.as_bytes()).unwrap());
        assert!(parse(&h).is_some());
        assert!(parse(&h.replace("m=19456", "m=99999999")).is_none());
        fs::write(f.file(), r#"{"name:IMN0":"bad"}"#).unwrap();
        assert!(reg.enable_passwords(&f.0).is_err());
        fs::write(f.file(), "{}").unwrap();
        fs::set_permissions(f.file(), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(reg.enable_passwords(&f.0).is_err());
        fs::remove_file(f.file()).unwrap();
        assert!(reg.enable_passwords(&f.0).is_err());
    }

    #[tokio::test]
    async fn rotation_cancels_an_open_prompt_and_a_pending_offer() {
        let f = Fixture::new();
        let (dir, mut server) = f.start(room());
        let public = Registry::route(&dir, 77, Some("IMN0")).unwrap();
        let (result, ()) = tokio::join!(public.admit(), async {
            let Some(Command::Offer(_, ack)) = server.commands.recv().await else {
                panic!()
            };
            change(&dir, Some(SECRET)).await.unwrap();
            ack.send(Ok(())).unwrap();
        });
        assert_eq!(result, Err(Error::Locked));
        let mut stale = Registry::route(&dir, 77, Some("PINE")).unwrap();
        assert_eq!(
            Registry::route(&dir, 77, Some("IMN0"))
                .unwrap()
                .admit()
                .await,
            Err(Error::Denied)
        );
        change(&dir, None).await.unwrap();
        assert_eq!(stale.answer(IP, response()).await, Err(Error::Locked));
        assert!(server.commands.try_recv().is_err());
    }

    #[tokio::test]
    async fn failed_save_keeps_lock_and_old_file() {
        let f = Fixture::new();
        let (dir, _server) = f.start(room());
        change(&dir, Some(SECRET)).await.unwrap();
        let state = dir.borrow().snapshot();
        let before = fs::read(f.file()).unwrap();
        dir.borrow_mut().passwords.as_mut().unwrap().path = f.0.join("missing/store");
        assert_eq!(change(&dir, None).await, Err(ChangeError::Storage));
        assert!(dir.borrow().protected(0));
        assert_eq!(dir.borrow().snapshot()["revision"], state["revision"]);
        assert_eq!(fs::read(f.file()).unwrap(), before);
    }

    #[tokio::test]
    async fn waiting_for_password_never_claims_or_releases_someone_elses_slot() {
        let f = Fixture::new();
        let mut r = room();
        r.lease = Some(f.0.join("game.lease"));
        r.name = None;
        r.alias = None;
        let (dir, _server) = f.start(r);
        change(&dir, Some(SECRET)).await.unwrap();
        let mut first = Registry::route(&dir, 77, None).unwrap();
        let mut other = Registry::route(&dir, 77, None).unwrap();
        first.answer(IP, response()).await.unwrap();
        assert_eq!(other.answer(IP, response()).await, Err(Error::Busy));
        drop(other);
        assert!(matches!(Registry::route(&dir, 77, None), Err(Error::Busy)));
        drop(first);
        assert!(Registry::route(&dir, 77, None).is_ok());
    }

    #[tokio::test]
    async fn reject_malformed_and_rate_limited_replies_before_hashing() {
        let f = Fixture::new();
        let (dir, _server) = f.start(room());
        change(&dir, Some(SECRET)).await.unwrap();
        let mut route = Registry::route(&dir, 77, Some("IMN0")).unwrap();
        for packet in [
            vec![20],
            vec![21],
            vec![21, 0],
            vec![21, 0xff],
            vec![21, 0xc2, 0x81],
            vec![21; 130],
        ] {
            assert_eq!(
                route.answer(IP, Zeroizing::new(packet)).await,
                Err(Error::Malformed)
            );
        }
        for _ in 0..16 {
            assert!(
                dir.borrow_mut()
                    .passwords
                    .as_mut()
                    .unwrap()
                    .attempts
                    .allow(IP, Instant::now())
            );
        }
        assert_eq!(route.answer(IP, response()).await, Err(Error::Busy));
        assert_eq!(dir.borrow().snapshot()["totals"]["throttled"], 1);
    }
}
