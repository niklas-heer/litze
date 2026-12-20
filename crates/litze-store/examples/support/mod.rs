use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use litze_store::{Disk, Store};

/// Each run owns a new directory. Never clean up an existing store.
pub struct ExampleDir(PathBuf);

impl ExampleDir {
    pub fn create(parent: &Path) -> io::Result<Self> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let path = parent.join(format!("litze-example-{}-{now}", std::process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    pub fn open(&self) -> io::Result<Store<Disk>> {
        Ok(Store::new(Disk::open(&self.0)?))
    }
}

impl Drop for ExampleDir {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.0) {
            eprintln!("Could not remove {} ({err})", self.0.display());
        }
    }
}
