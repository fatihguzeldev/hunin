use crate::native::Image;
use serde_json::Value;

// An unload invalidates the overlapping snapshot mapping from that QPC
// tick onward. A subsequent load cannot inherit its identity.
struct Mapping {
    image: usize,
    low: u64,
    high: u64,
    until: u64,
}

pub(in crate::native) struct Snapshot {
    mappings: Vec<Mapping>,
    pub(in crate::native) process_end: u64,
    after: u64,
}

pub(in crate::native) fn range(properties: &Value) -> Option<(u64, u64)> {
    let low = properties["ImageBase"].as_u64()?;
    let size = properties["ImageSize"].as_u64()?;
    Some((low, low.checked_add(size.checked_sub(1)?)?))
}

// Only the first load can establish the suspended executable's identity.
// Never recover a missed launch by borrowing a later mapping of that path.
pub(in crate::native) fn launch(
    events: &[Value],
    provider: &str,
    name: &str,
    after: u64,
) -> Option<(usize, u64, u64, u64)> {
    let (i, event) = events
        .iter()
        .enumerate()
        .find(|(_, e)| e["provider"] == provider && e["id"] == 5)?;
    let time = event["timestamp"].as_u64()?;
    let properties = &event["properties"];
    if time <= after || properties["ImageName"] != name {
        return None;
    }
    let (base, end) = range(properties)?;
    Some((i, time, base, end))
}

impl Snapshot {
    pub(in crate::native) fn new(images: &[Image], after: u64) -> Self {
        let mut mappings: Vec<_> = images
            .iter()
            .enumerate()
            .filter_map(|(image, entry)| {
                let high = entry.end_address?;
                (entry.load_address <= high).then_some(Mapping {
                    image,
                    low: entry.load_address,
                    high,
                    until: u64::MAX,
                })
            })
            .collect();
        mappings.sort_unstable_by_key(|m| m.low);
        if mappings.windows(2).any(|pair| pair[0].high >= pair[1].low) {
            mappings.clear();
        }
        Self {
            mappings,
            process_end: u64::MAX,
            after,
        }
    }

    pub(in crate::native) fn change(&mut self, time: u64, range: Option<(u64, u64)>) {
        let (low, high) = range.unwrap_or((0, u64::MAX));
        let start = self.mappings.partition_point(|m| m.high < low);
        for mapping in self.mappings[start..]
            .iter_mut()
            .take_while(|m| m.low <= high)
        {
            mapping.until = mapping.until.min(time);
        }
    }

    pub(in crate::native) fn at(&self, address: u64, time: u64) -> Option<usize> {
        if time <= self.after || time >= self.process_end {
            return None;
        }
        let i = self.mappings.partition_point(|m| m.high < address);
        let m = self.mappings.get(i)?;
        (address >= m.low && time < m.until).then_some(m.image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn module(load_address: u64) -> Image {
        Image {
            load_address,
            end_address: Some(load_address + 99),
            architecture: "x86_64".into(),
            identity_kind: "test".into(),
            identity: String::new(),
            path: "test.exe".into(),
            file_offset: 0,
            mapped_virtual_address: None,
        }
    }

    #[test]
    fn launch_requires_the_first_live_image_to_match_the_suspended_executable() {
        let load = |name: &str| serde_json::json!({"provider":"kernel","id":5,"timestamp":12,"properties":{"ImageName":name,"ImageBase":100,"ImageSize":20}});
        let main = load("app");
        assert_eq!(
            launch(&[load("other"), main.clone()], "kernel", "app", 10),
            None
        );
        assert_eq!(
            launch(std::slice::from_ref(&main), "kernel", "app", 12),
            None
        );
        let mut unload = main.clone();
        unload["id"] = 6.into();
        assert_eq!(launch(&[unload], "kernel", "app", 10), None);
        assert_eq!(
            launch(&[main], "kernel", "app", 10),
            Some((0, 12, 100, 119))
        );
    }

    #[test]
    fn changes_close_only_overlapping_images_and_never_restore_old_identity() {
        let mut snapshot = Snapshot::new(&[module(300), module(100)], 5);
        snapshot.change(90, Some((100, 199)));
        snapshot.change(80, Some((199, 200)));
        snapshot.process_end = 100;
        assert_eq!(snapshot.at(100, 5), None);
        assert_eq!(snapshot.at(100, 6), Some(1));
        assert_eq!(snapshot.at(199, 79), Some(1));
        assert_eq!(snapshot.at(199, 80), None);
        assert_eq!(snapshot.at(100, 95), None);
        assert_eq!(snapshot.at(200, 79), None);
        assert_eq!(snapshot.at(300, 99), Some(0));
        assert_eq!(snapshot.at(300, 100), None);
    }

    #[test]
    fn invalid_range_fences_all_later_bindings() {
        let mut snapshot = Snapshot::new(&[module(100)], 0);
        for properties in [
            serde_json::json!({}),
            serde_json::json!({"ImageBase":u64::MAX,"ImageSize":2}),
            serde_json::json!({"ImageBase":100,"ImageSize":0}),
        ] {
            assert_eq!(range(&properties), None);
            snapshot.change(10, range(&properties));
        }
        assert_eq!(snapshot.at(100, 9), Some(0));
        assert_eq!(snapshot.at(100, 10), None);
        assert_eq!(
            Snapshot::new(&[module(100), module(150)], 0).at(100, 11),
            None
        );
    }
}
