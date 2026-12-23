//! The operator's policy only selects new invitations. Existing registrations
//! and reconnect holds keep their original codes.
use super::{Directory, Registry, Retired, storage};
use crate::wire::{Error, Result};
use std::time::{Duration, Instant};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

pub(crate) fn is_imn(name: &str) -> bool {
    matches!(name.as_bytes(), [b'I', b'M', b'N', b'0'..=b'9'])
}

impl Registry {
    fn available(&self, code: &str) -> bool {
        !self.rooms.values().any(|room| room.code == code)
            && (is_imn(code) || !self.retired.iter().any(|old| old.code == code))
    }

    // Reuse the lowest free number immediately. Fall back to random
    // issuance when all ten codes are in use.
    pub(super) fn next_code(&self) -> Option<String> {
        if self.random_codes {
            return None;
        }
        (0..10)
            .map(|n| format!("IMN{n}"))
            .find(|code| self.available(code))
    }

    pub(super) fn expire_invites(&mut self, now: Instant) {
        while self.retired.front().is_some_and(|old| old.until <= now) {
            self.retired.pop_front();
        }
    }

    pub(super) fn allocate(&self) -> Result<String> {
        // Always leave space to quarantine every current listing on shutdown.
        if self.retired.len() + self.rooms.len() >= 1024 {
            return Err(Error::Busy);
        }
        if let Some(code) = self.next_code() {
            return Ok(code);
        }
        for _ in 0..32 {
            let mut bytes = [0u8; 4];
            getrandom::fill(&mut bytes).map_err(|_| Error::Busy)?;
            // Use whole multiples of 26 so every code has the same probability.
            if bytes.iter().any(|&v| v >= 26 * 9) {
                continue;
            }
            let code: String = bytes.iter().map(|v| (b'A' + v % 26) as char).collect();
            if self.available(&code) {
                return Ok(code);
            }
        }
        Err(Error::Busy)
    }

    pub(super) fn quarantine(
        &mut self,
        code: String,
        revoked: Option<(zeroize::Zeroizing<[u8; 32]>, Error)>,
    ) {
        // IMN codes can be reissued immediately. A revoked host credential
        // still has its own cooldown, independent of the public code.
        if is_imn(&code) && revoked.is_none() {
            return;
        }
        self.retired.push_back(Retired {
            until: Instant::now() + Duration::from_secs(60),
            code,
            revoked,
        });
    }

    pub fn load_code_mode(&mut self, path: &Path) -> anyhow::Result<()> {
        self.random_codes = match fs::read_to_string(path) {
            Ok(mode) => match mode.trim() {
                "random" => true,
                "imn" => false,
                _ => anyhow::bail!("invalid code_mode_file, expected random or imn"),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(e) => return Err(e.into()),
        };
        self.code_mode_file = Some(path.to_owned());
        Ok(())
    }

    pub async fn set_code_mode(
        dir: &Directory,
        instance: &str,
        revision: u64,
        random: bool,
    ) -> io::Result<bool> {
        let path = {
            let reg = dir.borrow();
            if !reg.current(instance, revision) {
                return Ok(false);
            }
            reg.code_mode_file.clone()
        };
        let Some(path) = path else {
            dir.borrow_mut().codes_changed(random);
            return Ok(true);
        };
        let mode = if random { "random\n" } else { "imn\n" };
        let pending = tokio::task::spawn_blocking(move || {
            storage::Stage::write(&path, |f| f.write_all(mode.as_bytes()))
        })
        .await??;
        let parent = {
            let mut reg = dir.borrow_mut();
            if !reg.current(instance, revision) {
                return Ok(false);
            }
            let parent = pending.replace()?;
            reg.codes_changed(random);
            parent
        };
        storage::sync(parent).await;
        Ok(true)
    }
}

#[tokio::test]
async fn mode_changes_are_atomic_and_reject_stale_writes() {
    let dir = super::test_directory(8);
    dir.borrow_mut().enable_monitor().unwrap();
    let snapshot = dir.borrow().snapshot();
    let instance = snapshot["instance"].as_str().unwrap();
    let root = std::env::temp_dir().join(format!("code-mode-{instance}"));
    let file = root.join("mode");
    dir.borrow_mut().load_code_mode(&file).unwrap();
    let change = |rev, mode| Registry::set_code_mode(&dir, instance, rev, mode);
    assert!(change(0, false).await.is_err());
    assert!(dir.borrow().random_codes);
    fs::create_dir(&root).unwrap();
    assert!(change(0, false).await.unwrap());
    assert!(!change(0, true).await.unwrap());
    let restored = super::test_directory(8);
    restored.borrow_mut().load_code_mode(&file).unwrap();
    assert!(!restored.borrow().random_codes);
    assert!(change(1, true).await.unwrap());
    assert_eq!(fs::read_to_string(&file).unwrap(), "random\n");
    fs::write(&file, "???").unwrap();
    assert!(restored.borrow_mut().load_code_mode(&file).is_err());
    fs::remove_file(file).unwrap();
    fs::remove_dir(root).unwrap();
}
