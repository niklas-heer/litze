//! A simulated directory that separates written bytes from durable bytes.
//!
//! Every file is an inode with its bytes and a flag that records whether
//! the bytes were synchronised. The directory keeps two maps from name to
//! inode: what processes currently see and what survives a crash. A
//! [`Sim`] handle implements [`Backend`] on top of a shared [`World`], so
//! several handles act like several writers on one machine.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::rc::Rc;

use litze_store::Backend;

/// Names starting with this prefix are private stages.
pub const STAGE_PREFIX: &str = ".litze-tmp-";

/// A deterministic `SplitMix64` generator.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    /// A generator for `seed`.
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next 64 random bits.
    pub const fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A value in `0..n`, or 0 when `n` is 0.
    pub const fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

/// What happens at an armed operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The machine stops before the operation takes effect.
    CrashBefore,
    /// The operation takes effect, then the machine stops: the reply is lost.
    CrashAfter,
    /// The operation fails without effect; the process keeps running.
    FailBefore,
    /// The operation takes effect but reports a failure.
    FailAfter,
    /// Another writer installs equal bytes under the same name first.
    RaceEqual,
}

impl Fault {
    /// Every fault.
    pub const ALL: [Self; 5] = [
        Self::CrashBefore,
        Self::CrashAfter,
        Self::FailBefore,
        Self::FailAfter,
        Self::RaceEqual,
    ];
}

/// Which unsynchronised state survives a crash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reboot {
    /// Only synchronised entries survive; unsynchronised bytes are empty.
    Lose,
    /// Every visible entry survives; unsynchronised bytes are cut in half.
    Keep,
    /// Each entry and each cut is chosen from the seed.
    Mixed(u64),
}

#[derive(Clone, Debug)]
struct Inode {
    bytes: Vec<u8>,
    synced: bool,
}

/// The shared machine state.
#[derive(Clone, Debug, Default)]
pub struct World {
    inodes: Vec<Inode>,
    visible: BTreeMap<String, usize>,
    durable: BTreeMap<String, usize>,
    /// The operation name of every backend call, indexed by call number.
    pub calls: Vec<String>,
    armed: Option<(usize, Fault)>,
    fired: Option<Fault>,
    down: bool,
    handles: u32,
    log: Vec<String>,
}

/// A world shared by several handles.
pub type Shared = Rc<RefCell<World>>;

impl World {
    /// An empty, running machine.
    pub fn shared() -> Shared {
        Rc::new(RefCell::new(Self::default()))
    }

    /// Number of backend calls so far.
    pub fn ops(&self) -> usize {
        self.calls.len()
    }

    /// Arm `fault` for the call `offset` calls from now.
    pub fn arm(&mut self, offset: usize, fault: Fault) {
        self.armed = Some((self.ops() + offset, fault));
        self.fired = None;
    }

    /// Disarm and report the fault that fired since [`Self::arm`].
    pub const fn take_fired(&mut self) -> Option<Fault> {
        self.armed = None;
        self.fired.take()
    }

    /// Whether the machine has crashed and awaits [`Self::reboot`].
    pub const fn is_down(&self) -> bool {
        self.down
    }

    /// Take the operation log written since the last call.
    pub fn drain_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    /// Every visible name, including private stages.
    pub fn names(&self) -> Vec<String> {
        self.visible.keys().cloned().collect()
    }

    /// Visible names other than private stages.
    pub fn records(&self) -> Vec<String> {
        self.visible
            .keys()
            .filter(|name| !name.starts_with(STAGE_PREFIX))
            .cloned()
            .collect()
    }

    /// Whether `name` is visible.
    pub fn is_visible(&self, name: &str) -> bool {
        self.visible.contains_key(name)
    }

    /// Whether `name` and its bytes would survive any crash.
    pub fn is_durable(&self, name: &str) -> bool {
        match (self.visible.get(name), self.durable.get(name)) {
            (Some(seen), Some(kept)) => {
                seen == kept && self.inodes.get(*kept).is_some_and(|inode| inode.synced)
            }
            _ => false,
        }
    }

    /// Crash and restart: keep what `mode` lets survive, then treat the
    /// result as the new durable state.
    pub fn reboot(&mut self, mode: Reboot) {
        let mut rng = Rng::new(match mode {
            Reboot::Mixed(seed) => seed,
            Reboot::Lose | Reboot::Keep => 0,
        });
        let names: BTreeSet<String> = self
            .visible
            .keys()
            .chain(self.durable.keys())
            .cloned()
            .collect();
        let mut next = BTreeMap::new();
        for name in names {
            let pending = match mode {
                Reboot::Lose => false,
                Reboot::Keep => true,
                Reboot::Mixed(_) => rng.below(2) == 0,
            };
            let source = if pending {
                &self.visible
            } else {
                &self.durable
            };
            if let Some(&inode) = source.get(&name) {
                next.insert(name, inode);
            }
        }
        let referenced: BTreeSet<usize> = next.values().copied().collect();
        for index in referenced {
            if let Some(inode) = self.inodes.get_mut(index) {
                if !inode.synced {
                    let len = inode.bytes.len();
                    let keep = match mode {
                        Reboot::Lose => 0,
                        Reboot::Keep => len / 2,
                        Reboot::Mixed(_) => rng.below(len + 1),
                    };
                    inode.bytes.truncate(keep);
                    inode.synced = true;
                }
            }
        }
        self.log
            .push(format!("reboot {mode:?}: {} names survive", next.len()));
        self.visible = next.clone();
        self.durable = next;
        self.down = false;
        self.armed = None;
    }

    fn stage_inode(&self, stage: &str) -> io::Result<usize> {
        self.visible
            .get(stage)
            .copied()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
}

/// One writer's handle on the shared world.
#[derive(Debug)]
pub struct Sim {
    world: Shared,
    name: String,
    stage: String,
}

impl Sim {
    /// Open a new handle with its own private stage name.
    pub fn open(world: &Shared) -> Self {
        let mut shared = world.borrow_mut();
        shared.handles += 1;
        let name = format!("h{}", shared.handles);
        Self {
            world: Rc::clone(world),
            stage: format!("{STAGE_PREFIX}{name}"),
            name,
        }
    }

    fn op<T>(
        &self,
        what: String,
        apply: impl FnOnce(&mut World, &str, bool) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut guard = self.world.borrow_mut();
        let world = &mut *guard;
        let number = world.ops();
        let label = format!("op {number} {} {what}", self.name);
        let installing = what.starts_with("install(");
        world.calls.push(what);
        if world.down {
            world.log.push(format!("{label}: machine is down"));
            return Err(io::Error::other("simulated machine is down"));
        }
        let fault = match world.armed {
            Some((at, fault)) if at == number && (fault != Fault::RaceEqual || installing) => {
                world.armed = None;
                world.fired = Some(fault);
                Some(fault)
            }
            _ => None,
        };
        match fault {
            Some(Fault::CrashBefore) => {
                world.down = true;
                world.log.push(format!("{label}: crash before"));
                return Err(io::Error::other("simulated crash"));
            }
            Some(Fault::FailBefore) => {
                world.log.push(format!("{label}: fails without effect"));
                return Err(io::Error::other("simulated I/O failure"));
            }
            _ => {}
        }
        let result = apply(world, &self.stage, fault == Some(Fault::RaceEqual));
        let outcome = match &result {
            Ok(_) => "ok".to_owned(),
            Err(error) => format!("{:?}", error.kind()),
        };
        match fault {
            Some(Fault::CrashAfter) => {
                world.down = true;
                world
                    .log
                    .push(format!("{label}: {outcome}, then crash (reply lost)"));
                Err(io::Error::other("simulated crash"))
            }
            Some(Fault::FailAfter) => {
                world
                    .log
                    .push(format!("{label}: {outcome}, then reports failure"));
                Err(io::Error::other("simulated I/O failure"))
            }
            Some(Fault::RaceEqual) => {
                world.log.push(format!("{label}: {outcome} (raced)"));
                result
            }
            _ => {
                world.log.push(format!("{label}: {outcome}"));
                result
            }
        }
    }
}

impl Backend for Sim {
    fn read(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        self.op(format!("read({key})"), |world, _, _| {
            Ok(world
                .visible
                .get(key)
                .and_then(|&inode| world.inodes.get(inode))
                .map(|inode| inode.bytes.clone()))
        })
    }

    fn keys(&self) -> io::Result<Vec<String>> {
        self.op("keys".to_owned(), |world, _, _| Ok(world.records()))
    }

    fn stage(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.op(
            format!("stage({} bytes)", bytes.len()),
            |world, stage, _| {
                world.inodes.push(Inode {
                    bytes: bytes.to_vec(),
                    synced: false,
                });
                let inode = world.inodes.len() - 1;
                world.visible.insert(stage.to_owned(), inode);
                Ok(())
            },
        )
    }

    fn sync_staged(&mut self) -> io::Result<()> {
        self.op("sync_staged".to_owned(), |world, stage, _| {
            let inode = world.stage_inode(stage)?;
            if let Some(inode) = world.inodes.get_mut(inode) {
                inode.synced = true;
            }
            Ok(())
        })
    }

    fn install(&mut self, key: &str) -> io::Result<()> {
        self.op(format!("install({key})"), |world, stage, race| {
            if race && !world.visible.contains_key(key) {
                if let Some(bytes) = world
                    .stage_inode(stage)
                    .ok()
                    .and_then(|inode| world.inodes.get(inode))
                    .map(|inode| inode.bytes.clone())
                {
                    world.inodes.push(Inode {
                        bytes,
                        synced: true,
                    });
                    let inode = world.inodes.len() - 1;
                    // The peer synced the file and linked it, then died
                    // before syncing the directory. Only the name is volatile.
                    world.visible.insert(key.to_owned(), inode);
                }
            }
            if world.visible.contains_key(key) {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            let inode = world.stage_inode(stage)?;
            world.visible.insert(key.to_owned(), inode);
            Ok(())
        })
    }

    fn clear_stage(&mut self) -> io::Result<()> {
        self.op("clear_stage".to_owned(), |world, stage, _| {
            world.visible.remove(stage);
            Ok(())
        })
    }

    fn sync_dir(&mut self) -> io::Result<()> {
        self.op("sync_dir".to_owned(), |world, _, _| {
            world.durable = world.visible.clone();
            Ok(())
        })
    }
}
