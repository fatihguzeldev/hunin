//! Monitor a saved interval only until its first definite omission. A
//! possible omission at an uncertain edge can still be upgraded later.
//! Store neither unsaved events nor per-event history.
use super::*;
use std::collections::BTreeSet;

pub const MAX_PENDING: usize = 1024;

struct Saved {
    target: String,
    start: u64,
    end: u64,
}

// Cover [start,end) with at most two aligned blocks of size 2^shift
// at each level. Querying an observation's bounds then takes at most
// 64 range lookups, even for an old, out-of-order observation.
fn blocks(mut start: u64, end: u64, mut visit: impl FnMut(u32, u64)) {
    while start < end {
        let shift = start.trailing_zeros().min((end - start).ilog2());
        visit(shift, start >> shift);
        start += 1 << shift;
    }
}

#[derive(Default)]
struct Index {
    levels: BTreeMap<u32, BTreeSet<(u64, u64)>>,
    until: u64,
}
impl Index {
    fn insert(&mut self, key: u64, saved: &Saved) {
        self.until = self.until.max(saved.end);
        blocks(saved.start, saved.end, |shift, block| {
            self.levels.entry(shift).or_default().insert((block, key));
        });
    }
    fn remove(&mut self, key: u64, saved: &Saved) {
        blocks(saved.start, saved.end, |shift, block| {
            if let Some(level) = self.levels.get_mut(&shift) {
                level.remove(&(block, key));
            }
        });
    }
    fn overlaps(&self, low: u64, high: u64, keys: &mut BTreeSet<u64>) {
        if low >= self.until {
            return;
        }
        for (&shift, level) in &self.levels {
            let range = (low >> shift, 0)..=(high >> shift, u64::MAX);
            keys.extend(level.range(range).map(|&(_, key)| key));
        }
    }
}

#[derive(Default)]
pub struct Pending {
    next: u64,
    saved: BTreeMap<u64, Saved>,
    watch_bounds: Index,
    watch_stamp: Index,
}

impl Pending {
    pub fn len(&self) -> usize {
        self.saved.len()
    }
    pub fn track(&mut self, target: String, start: u64, end: u64) {
        let saved = Saved { target, start, end };
        self.next += 1;
        self.watch_bounds.insert(self.next, &saved);
        self.saved.insert(self.next, saved);
    }

    pub(super) fn observe(
        &mut self,
        entry: &Entry,
        db: &mut Project,
        owner: &str,
        secret: &str,
    ) -> Result<()> {
        let mut hits = BTreeSet::new();
        let clamp = |n: i128| n.clamp(0, u64::MAX.into()) as u64;
        self.watch_bounds
            .overlaps(clamp(entry.bounds.0), clamp(entry.bounds.1), &mut hits);
        self.watch_stamp.overlaps(entry.time, entry.time, &mut hits);
        if hits.is_empty() {
            return Ok(());
        }
        // This is a coverage correction, not a new data publication. Keep it
        // possible at the data quota. Never recreate a removed recording.
        db.finalize(|c| {
            c.authorized(owner, secret)?;
            for key in &hits {
                let saved = &self.saved[key];
                let Some(mut item) = c.find(&saved.target)? else { continue };
                ensure!(item["session"] == owner && item["origin"] == "rolling", "rolling session changed");
                let summary = &mut item["summary"];
                let membership = if (saved.start..saved.end).contains(&entry.time) {
                    "inside"
                } else {
                    "uncertain"
                };
                summary["coverage"] = json!("partial");
                summary["late_omission"] = json!({
                    "source":entry.source,
                    "membership":membership,
                    "boundary_uncertainty":entry.bounds.0 < saved.start.into() || entry.bounds.1 >= saved.end.into()
                });
                let source = &mut summary["selected_sources"][&entry.source];
                source["coverage"] = json!("partial");
                source["late_omission"] = json!(membership);
                c.put(item)?;
            }
            Ok(())
        })?;
        for key in hits {
            let saved = &self.saved[&key];
            self.watch_bounds.remove(key, saved);
            if (saved.start..saved.end).contains(&entry.time) {
                self.watch_stamp.remove(key, saved);
                self.saved.remove(&key);
            } else {
                self.watch_stamp.insert(key, saved);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edge_ambiguity_can_be_upgraded_but_not_rewrite_members_or_revive_removed_data() -> Result<()>
    {
        let root = tempfile::tempdir()?;
        let mut db = Project::init(root.path(), None)?;
        let mut buffer = Buffer::new(&json!({}))?;
        buffer.push("cpu", json!({"time_ns":7}))?;
        let cmd = json!({"id":"freeze","start_ns":5,"end_ns":10});
        db.change(|c| {
            c.reserve("r", "key")?;
            c.claim("r", "key")?;
            c.put(json!({"id":"r","kind":"recording","status":"active"}))?;
            c.enqueue("r", cmd.clone())
        })?;
        buffer.save(&mut db, "r", "key", &cmd)?;
        let id = db.read(None, |v| {
            Ok(v.get("freeze")?["outcome"]["recording"]
                .as_str()
                .unwrap()
                .to_owned())
        })?;
        assert_eq!(
            db.read(None, |v| v.get(&id))?["summary"]["coverage"],
            "unknown"
        );

        buffer.push("cpu", json!({"time_ns":10,"time_bounds":[8,10]}))?;
        assert!(buffer.check_coverage(&mut db, "r", "stale").is_err());
        buffer.check_coverage(&mut db, "r", "key")?;
        let uncertain = db.read(None, |v| v.get(&id))?;
        assert_eq!(
            uncertain["summary"]["late_omission"]["membership"],
            "uncertain"
        );
        assert_eq!(uncertain["summary"]["coverage"], "partial");
        assert_eq!(buffer.pending.len(), 1);
        // A removed second save must be skipped without discarding other hits.
        let cmd = json!({"id":"other","start_ns":5,"end_ns":10});
        db.change(|c| c.enqueue("r", cmd.clone()))?;
        buffer.save(&mut db, "r", "key", &cmd)?;
        let other = db.change(|c| {
            let item = c.get("other")?;
            let other = text(&item["outcome"], "recording")?;
            c.remove(other, &c.removal_impact(other, None)?)?;
            Ok(other.to_owned())
        })?;
        buffer.push("cpu", json!({"time_ns":6}))?;
        buffer.check_coverage(&mut db, "r", "key")?;
        let confirmed = db.read(None, |v| {
            assert_eq!(v.find(&other)?, None);
            v.get(&id)
        })?;
        assert_eq!(
            confirmed["summary"]["late_omission"]["membership"],
            "inside"
        );
        assert_eq!(confirmed["summary"]["rows"], 1);
        assert_eq!(buffer.pending.len(), 0);
        Ok(())
    }

    #[test]
    fn overlapping_windows_and_bounds_match_half_open_membership() {
        let mut index = Index::default();
        let intervals = [
            (0, 1),
            (1, 10),
            (4, 12),
            (10, 11),
            (9, 13),
            (9, 13),
            (0, u64::MAX),
            (u64::MAX - 4, u64::MAX),
        ];
        for (key, &(start, end)) in intervals.iter().enumerate() {
            index.insert(
                key as u64,
                &Saved {
                    target: String::new(),
                    start,
                    end,
                },
            );
        }
        let points: Vec<_> = (0..=16).chain(u64::MAX - 6..=u64::MAX).collect();
        for &low in &points {
            for &high in points.iter().filter(|&&high| high >= low) {
                let mut hits = BTreeSet::new();
                index.overlaps(low, high, &mut hits);
                let expected = intervals
                    .iter()
                    .enumerate()
                    .filter(|&(_, &(s, e))| low < e && high >= s)
                    .map(|(k, _)| k as u64)
                    .collect();
                assert_eq!(hits, expected);
            }
        }
        for (key, &(start, end)) in intervals.iter().enumerate() {
            index.remove(
                key as u64,
                &Saved {
                    target: String::new(),
                    start,
                    end,
                },
            );
        }
        assert!(index.levels.values().all(BTreeSet::is_empty));
    }
}
