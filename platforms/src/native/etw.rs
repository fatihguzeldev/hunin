use crate::process::{Error, ErrorKind, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileEvent {
    pub instruction_pointer: u64,
    pub thread_id: u32,
    pub count: u16,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackEvent {
    pub timestamp: u64,
    pub process_id: u32,
    pub thread_id: u32,
    pub addresses: Vec<u64>,
}
fn word(bytes: &[u8], offset: usize, width: usize) -> Result<u64> {
    let end = offset
        .checked_add(width)
        .ok_or_else(|| Error::invalid("etw field overflow"))?;
    let b = bytes
        .get(offset..end)
        .ok_or_else(|| Error::invalid("truncated etw field"))?;
    match width {
        4 => Ok(u32::from_le_bytes(b.try_into().unwrap()) as u64),
        8 => Ok(u64::from_le_bytes(b.try_into().unwrap())),
        _ => Err(Error::invalid("etw pointer width must be 4 or 8")),
    }
}
pub fn profile_event(bytes: &[u8], pointer_width: usize, version: u8) -> Result<ProfileEvent> {
    if version > 2 || bytes.len() != pointer_width + 8 {
        return Err(Error::new(
            ErrorKind::UnsupportedFormat,
            "unsupported sampled-profile event version or layout",
        ));
    }
    Ok(ProfileEvent {
        instruction_pointer: word(bytes, 0, pointer_width)?,
        thread_id: word(bytes, pointer_width, 4)? as u32,
        count: u16::from_le_bytes(
            bytes[pointer_width + 4..pointer_width + 6]
                .try_into()
                .unwrap(),
        ),
    })
}
pub fn stack_event(
    bytes: &[u8],
    pointer_width: usize,
    version: u8,
    maximum_frames: usize,
) -> Result<StackEvent> {
    if version != 2
        || ![4, 8].contains(&pointer_width)
        || bytes.len() < 16
        || !(bytes.len() - 16).is_multiple_of(pointer_width)
    {
        return Err(Error::new(
            ErrorKind::UnsupportedFormat,
            "unsupported stackwalk event version or layout",
        ));
    }
    let count = (bytes.len() - 16) / pointer_width;
    if count > maximum_frames {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "etw stack exceeds frame budget",
        ));
    }
    Ok(StackEvent {
        timestamp: word(bytes, 0, 8)?,
        process_id: word(bytes, 8, 4)? as u32,
        thread_id: word(bytes, 12, 4)? as u32,
        addresses: (0..count)
            .map(|i| word(bytes, 16 + i * pointer_width, pointer_width))
            .collect::<Result<_>>()?,
    })
}

const MAX_FRAMES: usize = 192;

pub fn target_stack_event(
    bytes: &[u8],
    pointer_width: usize,
    version: u8,
    process_id: u32,
) -> Result<Option<StackEvent>> {
    if version != 2 || bytes.len() < 16 {
        return Err(Error::new(
            ErrorKind::UnsupportedFormat,
            "unsupported stackwalk event version or layout",
        ));
    }
    if word(bytes, 8, 4)? != u64::from(process_id) {
        return Ok(None);
    }
    stack_event(bytes, pointer_width, version, MAX_FRAMES).map(Some)
}

// StackWalk may emit a kernel fragment and a user fragment for a single
// SampledProfile event. Only pair them on the original QPC and thread.
#[cfg(any(windows, test))]
pub(super) mod stacks {
    use super::{MAX_FRAMES, StackEvent};
    use std::collections::{BTreeMap, btree_map::Entry};

    enum Candidate {
        Single(StackEvent, usize),
        Pair(Vec<u64>, Vec<u64>),
        Ambiguous,
    }

    #[derive(Default)]
    pub(crate) struct Index {
        walks: BTreeMap<(u64, u32), Candidate>,
        pub(crate) ambiguous: usize,
        pub(crate) joined: usize,
    }

    pub(crate) fn kernel_only(addresses: &[u64]) -> bool {
        !addresses.is_empty() && addresses.iter().all(|&a| a >= 0xffff_8000_0000_0000)
    }

    // PerfView's TraceLog.StackWalkStack also distinguishes kernel fragments.
    // Require a matching leaf and reject mixed or noncanonical x64 fragments.
    fn split(mut first: Vec<u64>, mut second: Vec<u64>, ip: u64) -> Option<(Vec<u64>, usize)> {
        if first.is_empty() || second.is_empty() || first.len() + second.len() > MAX_FRAMES {
            return None;
        }
        if second[0] == ip {
            std::mem::swap(&mut first, &mut second);
        }
        if first[0] != ip
            || !kernel_only(&first)
            || !second
                .iter()
                .all(|&a| (0x10000..=0x7fff_ffff_ffff).contains(&a))
        {
            return None;
        }
        let boundary = first.len();
        first.append(&mut second);
        Some((first, boundary))
    }

    impl Index {
        pub(crate) fn insert(&mut self, event: StackEvent, width: usize) {
            use Candidate::*;
            match self.walks.entry((event.timestamp, event.thread_id)) {
                Entry::Vacant(v) => {
                    v.insert(Single(event, width));
                }
                Entry::Occupied(mut o) => {
                    if let Single(previous, previous_width) = o.insert(Ambiguous) {
                        self.ambiguous += 1;
                        if width == 8
                            && previous_width == 8
                            && previous.process_id == event.process_id
                        {
                            o.insert(Pair(previous.addresses, event.addresses));
                        }
                    }
                }
            }
        }

        pub(crate) fn take(
            &mut self,
            key: (u64, u32),
            ip: u64,
            allow_split: bool,
        ) -> Option<(Vec<u64>, usize)> {
            match self.walks.remove(&key)? {
                Candidate::Single(event, _) if !event.addresses.is_empty() => {
                    Some((event.addresses, 0))
                }
                Candidate::Pair(first, second) if allow_split => {
                    let joined = split(first, second, ip)?;
                    self.ambiguous -= 1;
                    self.joined += 1;
                    Some(joined)
                }
                _ => None,
            }
        }

        pub(crate) fn unmatched(&self) -> usize {
            self.walks
                .values()
                .filter(|walk| matches!(walk, Candidate::Single(..)))
                .count()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const K: u64 = 0xffff_f801_0000_f123;
        const U: u64 = 0x7ff8_1234_5678;

        fn walk(addresses: Vec<u64>) -> StackEvent {
            StackEvent {
                timestamp: 12,
                thread_id: 7,
                process_id: 1,
                addresses,
            }
        }

        #[test]
        fn split_stacks_keep_the_leaf_and_fragment_boundary_in_either_arrival_order() {
            for reverse in [false, true] {
                let mut index = Index::default();
                let mut pair = [walk(vec![K, K + 1]), walk(vec![U, U + 1])];
                if reverse {
                    pair.reverse()
                }
                for event in pair {
                    index.insert(event, 8)
                }
                assert_eq!(
                    index.take((12, 7), K, true),
                    Some((vec![K, K + 1, U, U + 1], 2))
                );
                assert_eq!(index.joined, 1);
                assert_eq!(index.ambiguous, 0);
            }
        }

        #[test]
        fn a_lone_kernel_fragment_cannot_borrow_another_samples_user_stack() {
            let mut index = Index::default();
            index.insert(walk(vec![K, K + 1]), 8);
            index.insert(
                StackEvent {
                    timestamp: 13,
                    ..walk(vec![U])
                },
                8,
            );
            let (frames, boundary) = index.take((12, 7), K, true).unwrap();
            assert_eq!(frames, [K, K + 1]);
            assert_eq!(boundary, 0);
            assert!(kernel_only(&frames));
            assert!(!kernel_only(&[K, U]));
            assert_eq!(index.unmatched(), 1);
        }

        #[test]
        fn a_third_stack_cannot_reclaim_an_ambiguous_key() {
            let mut index = Index::default();
            for (thread_id, ip) in [(7, K), (8, U), (7, U), (7, U), (9, U)] {
                index.insert(
                    StackEvent {
                        thread_id,
                        ..walk(vec![ip])
                    },
                    8,
                );
            }
            assert_eq!(index.ambiguous, 1);
            assert_eq!(index.take((12, 7), K, true), None);
            assert_eq!(index.take((12, 8), U, true), Some((vec![U], 0)));
            assert_eq!(index.unmatched(), 1);
        }

        #[test]
        fn joins_reject_conflicting_incomplete_or_excessive_fragments() {
            for (first, second, width, ip, allowed) in [
                (walk(vec![K]), walk(vec![K]), 8, K, true),
                (walk(vec![U]), walk(vec![U]), 8, U, true),
                (walk(vec![K]), walk(vec![U]), 8, K + 1, true),
                (walk(vec![K]), walk(vec![U]), 8, K, false),
                (walk(vec![K]), walk(vec![U]), 4, K, true),
                (walk(vec![K]), walk(vec![U, K]), 8, K, true),
                (walk(vec![K]), walk(vec![0]), 8, K, true),
                (walk(vec![K]), walk(vec![]), 8, K, true),
                (walk(vec![K]), walk(vec![U; 192]), 8, K, true),
                (
                    walk(vec![K]),
                    StackEvent {
                        process_id: 2,
                        ..walk(vec![U])
                    },
                    8,
                    K,
                    true,
                ),
            ] {
                let mut index = Index::default();
                index.insert(first, 8);
                index.insert(second, width);
                assert_eq!(index.take((12, 7), ip, allowed), None);
                assert_eq!(index.ambiguous, 1);
                assert_eq!(index.joined, 0);
            }
        }
    }
}

#[cfg(any(windows, test))]
pub(super) mod images {
    use super::super::Image;
    use serde_json::Value;

    // An unload invalidates the overlapping snapshot mapping from that QPC
    // tick onward. A subsequent load cannot inherit its identity.
    struct Mapping {
        image: usize,
        low: u64,
        high: u64,
        until: u64,
    }

    pub(crate) struct Snapshot {
        mappings: Vec<Mapping>,
        pub(crate) process_end: u64,
        after: u64,
    }

    pub(crate) fn range(properties: &Value) -> Option<(u64, u64)> {
        let low = properties["ImageBase"].as_u64()?;
        let size = properties["ImageSize"].as_u64()?;
        Some((low, low.checked_add(size.checked_sub(1)?)?))
    }

    // Only the first load can establish the suspended executable's identity.
    // Never recover a missed launch by borrowing a later mapping of that path.
    pub(crate) fn launch(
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
        pub(crate) fn new(images: &[Image], after: u64) -> Self {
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

        pub(crate) fn change(&mut self, time: u64, range: Option<(u64, u64)>) {
            let (low, high) = range.unwrap_or((0, u64::MAX));
            let start = self.mappings.partition_point(|m| m.high < low);
            for mapping in self.mappings[start..]
                .iter_mut()
                .take_while(|m| m.low <= high)
            {
                mapping.until = mapping.until.min(time);
            }
        }

        pub(crate) fn at(&self, address: u64, time: u64) -> Option<usize> {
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
}
