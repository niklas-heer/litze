//! Compare two agents' visible files with full independent copies after
//! every operation. Only the real implementation uses overlays and a cache.

use litze::{Snapshot, View, compose};
use litze_mount::{Cache, Directory, Workspace};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;

type Files = BTreeMap<String, Vec<u8>>;

fn compare(
    view: &Workspace,
    model: &Files,
    base: &Snapshot,
    cached: &BTreeSet<String>,
    seed: u64,
    step: usize,
) -> io::Result<()> {
    let keys = model.keys().cloned().collect::<Vec<_>>();
    assert_eq!(view.manifest().tree, base.tree_id());
    assert_eq!(view.paths(), keys, "seed {seed}, step {step}");
    let revision = view.checkpoint(base, "draft")?;
    let result = compose(base, &[revision]).map_err(io::Error::other)?;
    assert_eq!(result.paths(), keys, "seed {seed}, step {step}");
    for (path, bytes) in model {
        let msg = format!("seed {seed}, step {step}, {path}");
        assert_eq!(result.read(path), Some(bytes.as_slice()), "{msg}");
        assert_eq!(view.size(path)?, bytes.len() as u64, "{msg}");
        // Check the view offline so inspection cannot warm the cache.
        if base.read(path) == Some(bytes.as_slice()) && !cached.contains(path) {
            assert_eq!(
                view.read(path).err().map(|e| e.kind()),
                Some(ErrorKind::NotConnected),
                "{msg}"
            );
        } else {
            assert_eq!(view.read(path)?, *bytes, "{msg}");
        }
    }
    Ok(())
}

fn replay(root: &Path, seed: u64) -> io::Result<()> {
    let mut random = seed;
    let initial: Files = (0..4)
        .map(|i| (format!("p/{i}"), format!("base{i}").into_bytes()))
        .collect();
    let base = Snapshot::new(&initial);
    let origin = Directory::open(root)?;
    let pin = origin.publish(&base)?;
    let shared = root.join("cache");
    fs::create_dir(&shared)?;
    let cache = Cache::open(&shared)?;
    let mut models = BTreeMap::new();
    for agent in ["left", "right"] {
        let state = root.join(agent);
        fs::create_dir(&state)?;
        Workspace::create(&state, pin.clone(), cache.clone(), None)?;
        models.insert(agent, initial.clone());
    }
    let mut cached = BTreeSet::new();
    for step in 0..32 {
        random = random
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let agent = if random >> 63 == 0 { "left" } else { "right" };
        let path = format!("p/{}", (random >> 32) % 6);
        let model = models
            .get_mut(agent)
            .ok_or_else(|| io::Error::other("agent"))?;
        let mut view = Workspace::open(
            &root.join(agent),
            cache.clone(),
            Some(Box::new(Directory::open(root)?)),
        )?;
        match (random >> 48) % 6 {
            0 | 1 => {
                let bytes = random.to_le_bytes().to_vec();
                view.write(&path, &bytes)?;
                model.insert(path, bytes);
            }
            2 if model.contains_key(&path) => {
                view.delete(&path)?;
                model.remove(&path);
            }
            3 if base.blob_id(&path).is_some() => {
                if let Some(id) = base.blob_id(&path) {
                    cache.evict(id)?;
                }
                cached.remove(&path);
            }
            4 => {
                origin.publish(&Snapshot::new([(path, "new snapshot")]))?;
            }
            _ => {
                if let Some(bytes) = model.get(&path) {
                    assert_eq!(view.read(&path)?, *bytes);
                    if initial.get(&path) == Some(bytes) {
                        cached.insert(path);
                    }
                } else {
                    assert_eq!(
                        view.read(&path).err().map(|e| e.kind()),
                        Some(ErrorKind::NotFound)
                    );
                }
            }
        }
        drop(view);
        for (name, expected) in &models {
            let reopened = Workspace::open(&root.join(name), cache.clone(), None)?;
            compare(&reopened, expected, &base, &cached, seed, step)?;
        }
    }
    Ok(())
}

#[test]
fn offline_views_match_two_independent_copies() -> io::Result<()> {
    let count = std::env::var("LITZE_MOUNT_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4_u64);
    for seed in 1..=count {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("model-{}-{seed}", std::process::id()));
        fs::create_dir(&root)?;
        replay(&root, seed).map_err(|e| io::Error::other(format!("seed {seed}: {e}")))?;
        fs::remove_dir_all(root)?;
    }
    Ok(())
}
