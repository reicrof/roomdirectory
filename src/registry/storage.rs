//! Write and sync a complete private file before making its contents visible.
use std::{
    fs, io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

/// A fully written, private file in the destination directory. Dropping
/// an unpublished change cancels it, including when a request times out.
pub(super) struct Stage {
    tmp: Temporary,
    path: PathBuf,
    parent: fs::File,
}

struct Temporary(PathBuf);

impl Stage {
    pub(super) fn write(
        path: &Path,
        write: impl FnOnce(&mut fs::File) -> io::Result<()>,
    ) -> io::Result<Self> {
        let parent = fs::File::open(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?;
        let suffix = getrandom::u64().map_err(|_| io::Error::other("cannot stage private file"))?;
        let tmp = path.with_file_name(format!(".room-directory-{suffix:x}.tmp"));
        let mut file = fs::OpenOptions::new()
            .mode(0o600)
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        let stage = Self {
            tmp: Temporary(tmp),
            path: path.into(),
            parent,
        };
        write(&mut file)?;
        file.sync_all()?;
        Ok(stage)
    }

    // Publication and the matching registry mutation must not yield.
    pub(super) fn create(self) -> io::Result<fs::File> {
        fs::hard_link(&self.tmp.0, &self.path)?;
        Ok(self.parent)
    }

    pub(super) fn replace(self) -> io::Result<fs::File> {
        fs::rename(&self.tmp.0, &self.path)?;
        Ok(self.parent)
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

// The file is already visible. Keep the registry consistent even if the
// filesystem cannot confirm durability. No registry borrow crosses this await.
pub(super) async fn sync(parent: fs::File) {
    if !matches!(
        tokio::task::spawn_blocking(move || parent.sync_all()).await,
        Ok(Ok(()))
    ) {
        eprintln!("Could not sync the directory after publishing a room change");
    }
}

#[test]
fn failed_write_leaves_no_partial_assignment_or_staging_file() {
    use std::io::Write;
    let folder = std::env::temp_dir().join(format!("staging-{:x}", getrandom::u64().unwrap()));
    fs::create_dir(&folder).unwrap();
    let path = folder.join("game.lease");
    let failed = Stage::write(&path, |file| {
        file.write_all(b"BI")?;
        assert!(!path.exists());
        Err(io::ErrorKind::StorageFull.into())
    });
    assert_eq!(failed.err().unwrap().kind(), io::ErrorKind::StorageFull);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
    drop(Stage::write(&path, |file| file.write_all(b"LOST")).unwrap());
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
    let pending = Stage::write(&path, |file| file.write_all(b"BIRD")).unwrap();
    assert!(!path.exists());
    pending.create().unwrap().sync_all().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"BIRD");
    fs::remove_file(path).unwrap();
    fs::remove_dir(folder).unwrap();
}
