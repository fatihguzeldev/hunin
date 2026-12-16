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
    stack_event(bytes, pointer_width, version, 192).map(Some)
}

// A stackwalk carries the original sample timestamp. Neither stream guarantees
// a unique (timestamp, thread) pair. Once ambiguous, a key stays ambiguous.
#[cfg(any(windows, test))]
pub(super) mod stacks {
    use super::StackEvent;
    use std::collections::BTreeMap;

    #[derive(Default)]
    pub(crate) struct Index {
        walks: BTreeMap<(u64, u32), Option<StackEvent>>,
        pub(crate) ambiguous: usize,
    }

    impl Index {
        pub(crate) fn insert(&mut self, event: StackEvent) {
            self.walks
                .entry((event.timestamp, event.thread_id))
                .and_modify(|slot| {
                    if slot.take().is_some() {
                        self.ambiguous += 1;
                    }
                })
                .or_insert(Some(event));
        }

        pub(crate) fn take(&mut self, key: (u64, u32)) -> Option<Vec<u64>> {
            self.walks
                .remove(&key)
                .flatten()
                .map(|walk| walk.addresses)
                .filter(|frames| !frames.is_empty())
        }

        pub(crate) fn unmatched(&self) -> usize {
            self.walks.values().flatten().count()
        }
    }

    #[test]
    fn a_third_stack_cannot_reclaim_an_ambiguous_key() {
        let mut index = Index::default();
        for thread_id in [7, 8, 7, 7, 9] {
            index.insert(StackEvent {
                timestamp: 12,
                process_id: 1,
                thread_id,
                addresses: vec![224],
            });
        }
        assert_eq!(index.ambiguous, 1);
        assert_eq!(index.take((12, 7)), None);
        assert_eq!(index.take((12, 8)), Some(vec![224]));
        assert_eq!(index.unmatched(), 1);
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
