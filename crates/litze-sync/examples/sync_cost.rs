//! Measure a trusted TCP loopback exchange. Build separately in release mode.

mod support;

use std::path::Path;
use std::time::Duration;

use litze::Snapshot;
use litze_sync::Stats;
use support::{Directory, Result, exchange};

#[derive(Default)]
struct Samples {
    times: Vec<Duration>,
    sizes: Option<(u64, u64)>,
}

impl Samples {
    fn record(
        &mut self,
        (stats, duration, wire): (Stats, Duration, u64),
        sent: u64,
        received: u64,
    ) -> Result<()> {
        let payload = stats.sent_bytes + stats.received_bytes;
        if (stats.sent, stats.received) != (sent, received)
            || wire < payload
            || self.sizes.is_some_and(|s| s != (payload, wire))
        {
            return Err(format!("unexpected transfer {stats:?} over {wire} bytes").into());
        }
        self.sizes = Some((payload, wire));
        self.times.push(duration);
        Ok(())
    }

    fn print(&mut self, label: &str) -> Result<()> {
        self.times.sort_unstable();
        let ms = |p: usize| {
            let rank = (self.times.len() * p).div_ceil(100);
            self.times
                .get(rank.saturating_sub(1))
                .map(|d| d.as_secs_f64() * 1000.0)
                .ok_or("no timings")
        };
        let (payload, wire) = self.sizes.ok_or("no sizes")?;
        println!(
            "{label:<17} {:>3} {payload:>10} {wire:>10} {:>10.3} {:>10.3} {:>10.3}",
            self.times.len(),
            ms(50)?,
            ms(95)?,
            ms(100)?
        );
        Ok(())
    }
}

fn measure(parent: &Path, runs: usize, report: bool) -> Result<()> {
    let base = Snapshot::new((0..128).map(|i| (format!("file-{i}"), "x".repeat(1024))));
    let mut full = Samples::default();
    let mut both = Samples::default();
    let mut equal = Samples::default();
    for _ in 0..runs {
        let source = Directory::new(parent)?;
        let peer = Directory::new(parent)?;
        let mut original = source.open()?;
        original.put_snapshot(&base)?;
        for i in 0..8 {
            let mut work = base.fork(format!("writer-{i}"));
            work.write(format!("file-{i}"), format!("{i:0>1024}"));
            original.put_revision(&work.change())?;
        }
        full.record(exchange(&peer, &source)?, 0, 9)?;
        let mut copy = peer.open()?;
        if copy.inventory()? != original.inventory()? {
            return Err("initial replication failed".into());
        }
        let mut local = base.fork("local");
        local.write("file-8", "a".repeat(1024));
        let a = original.put_revision(&local.change())?;
        let mut remote = base.fork("other");
        remote.write("file-9", "b".repeat(1024));
        let b = copy.put_revision(&remote.change())?;
        both.record(exchange(&peer, &source)?, 1, 1)?;
        if copy.revision(a)? != local.change() || original.revision(b)? != remote.change() {
            return Err("incremental exchange failed".into());
        }
        equal.record(exchange(&peer, &source)?, 0, 0)?;
        if copy.inventory()? != original.inventory()? || copy.rebuild()?.revisions.len() != 10 {
            return Err("stores diverged".into());
        }
    }
    if report {
        println!("TCP loopback, warm page cache. Bytes in both directions. Times in ms.");
        println!("Session             n    payload   protocol        p50        p95        max");
        full.print("Empty peer")?;
        both.print("One edit each")?;
        equal.print("Already equal")?;
    }
    Ok(())
}

fn main() -> Result<()> {
    if cfg!(debug_assertions) {
        return Err("run this measurement with --release".into());
    }
    let root = std::env::args_os()
        .nth(1)
        .unwrap_or_else(|| "scratch".into());
    let parent = Path::new(&root);
    std::fs::create_dir_all(parent)?;
    measure(parent, 3, false)?;
    measure(parent, 30, true)
}
