//! One read-only request per SSH invocation. Only typed IDs cross the wire.

use std::{
    io::{self, ErrorKind, Write},
    path::Path,
    process::{Command, Stdio},
};

use litze::{BlobId, TreeId};
use litze_mount::{Directory, Manifest, Source};

pub(super) fn source(origin: &str) -> io::Result<Option<Box<dyn Source>>> {
    if origin == "-" {
        return Ok(None);
    }
    if let Some(address) = origin.strip_prefix("ssh://") {
        let (host, path) = address.split_once('/').ok_or_else(|| {
            io::Error::new(ErrorKind::InvalidInput, "expected ssh://host/absolute/path")
        })?;
        // SSH passes the command through the other end's shell.
        if host.is_empty()
            || host.starts_with('-')
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@._-:[]".contains(&b))
            || path.is_empty()
            || !path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid SSH host or path",
            ));
        }
        return Ok(Some(Box::new(Remote {
            host: host.into(),
            path: format!("/{path}"),
        })));
    }
    Ok(Some(Box::new(Directory::open(Path::new(origin))?)))
}

struct Remote {
    host: String,
    path: String,
}

impl Remote {
    fn request(&self, kind: &str, id: &str) -> io::Result<Vec<u8>> {
        let out = Command::new("ssh")
            .args([
                "-T",
                "-oBatchMode=yes",
                "-oConnectTimeout=10",
                "--",
                &self.host,
                "litze-mount",
                "serve",
                &self.path,
                kind,
                id,
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()
            .map_err(|e| io::Error::new(ErrorKind::NotConnected, e))?;
        if out.status.code() == Some(65) {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "origin rejected corrupt data",
            ));
        }
        if !out.status.success() {
            return Err(io::Error::new(
                ErrorKind::NotConnected,
                "origin unavailable over SSH",
            ));
        }
        Ok(out.stdout)
    }
}

impl Source for Remote {
    fn manifest(&self, tree: TreeId) -> io::Result<Manifest> {
        let manifest: Manifest = serde_json::from_slice(&self.request("tree", &tree.to_string())?)
            .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
        manifest.validate()?;
        if manifest.tree != tree {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "origin returned the wrong tree",
            ));
        }
        Ok(manifest)
    }

    fn fetch(&self, blob: BlobId) -> io::Result<Vec<u8>> {
        let bytes = self.request("blob", &blob.to_string())?;
        if BlobId::of(&bytes) != blob {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "origin returned the wrong blob",
            ));
        }
        Ok(bytes)
    }
}

pub(super) fn serve(origin: &str, kind: &str, id: &str) -> super::Result<()> {
    let dir = Directory::open(Path::new(origin))?;
    let mut out = io::stdout().lock();
    match kind {
        "tree" => serde_json::to_writer(&mut out, &dir.manifest(id.parse()?)?)?,
        "blob" => out.write_all(&dir.fetch(id.parse()?)?)?,
        _ => return Err("expected tree or blob".into()),
    }
    out.flush()?;
    Ok(())
}
