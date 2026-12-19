use super::{MAX_FRAMES, StackEvent};
use std::collections::{BTreeMap, btree_map::Entry};

enum Candidate {
    Single(StackEvent, usize),
    Pair(Vec<u64>, Vec<u64>),
    Ambiguous,
}

#[derive(Default)]
pub(in crate::native) struct Index {
    walks: BTreeMap<(u64, u32), Candidate>,
    pub(in crate::native) ambiguous: usize,
    pub(in crate::native) joined: usize,
}

pub(in crate::native) fn kernel_only(addresses: &[u64]) -> bool {
    !addresses.is_empty() && addresses.iter().all(|&a| a >= 0xffff_8000_0000_0000)
}

// perfview's TraceLog.StackWalkStack also distinguishes kernel fragments.
// require a matching leaf and reject mixed or noncanonical x64 fragments.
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
    pub(in crate::native) fn insert(&mut self, event: StackEvent, width: usize) {
        use Candidate::*;
        match self.walks.entry((event.timestamp, event.thread_id)) {
            Entry::Vacant(v) => {
                v.insert(Single(event, width));
            }
            Entry::Occupied(mut o) => {
                if let Single(previous, previous_width) = o.insert(Ambiguous) {
                    self.ambiguous += 1;
                    if width == 8 && previous_width == 8 && previous.process_id == event.process_id
                    {
                        o.insert(Pair(previous.addresses, event.addresses));
                    }
                }
            }
        }
    }

    pub(in crate::native) fn take(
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

    #[cfg(test)]
    pub(in crate::native) fn unmatched(&self) -> usize {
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
