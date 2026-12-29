//! Only the directory sees room passwords. A successful challenge grants one
//! admission attempt on this connection, never a reusable credential.
use super::{Directory, Registry, Route};
use crate::{
    limit::Attempts,
    wire::{self, Error},
};
use argon2::{
    Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version,
    password_hash::SaltString,
};
use quinn::{RecvStream, SendStream};
use std::{
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::Semaphore, task::spawn_blocking, time::timeout};
use zeroize::Zeroizing;

// Hashes belong to one match. Release drops the hash along with the room,
// so a future host of the same public code cannot inherit a lock.
pub(super) struct Checks {
    attempts: Attempts<16>,
    prompts: Arc<Semaphore>,
    workers: Arc<Semaphore>,
}

impl Default for Checks {
    fn default() -> Self {
        Self {
            attempts: Attempts::default(),
            // A full party can wait at the prompt. Answer rate and concurrent
            // password checks have their own, independent limits.
            prompts: Arc::new(Semaphore::new(usize::from(wire::MAX_REPORTED_PLAYERS))),
            workers: Arc::new(Semaphore::new(2)),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum ChangeError {
    Invalid,
    Conflict,
    Busy,
    Hash,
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

fn valid(bytes: &[u8]) -> bool {
    (1..=wire::MAX_PASSWORD).contains(&bytes.len())
        && std::str::from_utf8(bytes).is_ok_and(|s| !s.chars().any(char::is_control))
}

impl Registry {
    pub async fn set_password(
        dir: &Directory,
        instance: &str,
        revision: u64,
        id: usize,
        password: Option<String>,
    ) -> Result<(), ChangeError> {
        let password = password.map(Zeroizing::new);
        let workers = {
            let reg = dir.borrow();
            if !reg.current(instance, revision) || !reg.rooms.contains_key(&id) {
                return Err(ChangeError::Conflict);
            }
            reg.passwords.workers.clone()
        };
        let hash = if let Some(password) = password {
            if password.len() < 8 || !valid(password.as_bytes()) {
                return Err(ChangeError::Invalid);
            }
            let permit = workers.try_acquire_owned().map_err(|_| ChangeError::Busy)?;
            Some(
                spawn_blocking(move || {
                    let _permit = permit;
                    encode(password.as_bytes())
                })
                .await
                .map_err(|_| ChangeError::Hash)?
                .map_err(|_| ChangeError::Hash)?,
            )
        } else {
            None
        };
        let mut reg = dir.borrow_mut();
        if !reg.current(instance, revision) {
            return Err(ChangeError::Conflict);
        }
        let room = reg.rooms.get_mut(&id).ok_or(ChangeError::Conflict)?;
        let protected = hash.is_some();
        room.password = hash;
        room.password_revision += 1;
        reg.password_changed(id, protected);
        Ok(())
    }
}

impl Route {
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
            let hash = self
                .check_current(&reg)?
                .password
                .clone()
                .ok_or(Error::Denied)?;
            if !reg.passwords.attempts.allow(ip, Instant::now()) {
                reg.throttled();
                return Err(Error::Busy);
            }
            (reg.passwords.workers.clone(), hash)
        };
        let permit = workers.acquire_owned().await.map_err(|_| Error::Busy)?;
        let verified = spawn_blocking(move || {
            let _permit = permit;
            PasswordHash::new(&hash)
                .is_ok_and(|h| algorithm().verify_password(&packet[1..], &h).is_ok())
        })
        .await
        .map_err(|_| Error::Busy)?;
        self.check_current(&self.dir.borrow())?;
        if !verified {
            return Err(Error::BadPassword);
        }
        self.authorized = true;
        Ok(())
    }
}
