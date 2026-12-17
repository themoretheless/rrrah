//! Indexed candidate retrieval for the complete 256-bit perceptual recipe.
//! A pigeonhole union over four 64-bit metric indexes cannot omit an accepted
//! candidate: sum(distance) <= R implies at least one channel <= floor(R / 4).

use crate::{
    HammingIndex, IndexError,
    pixels::{Comparison, Fingerprint},
};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VisualError {
    #[error("duplicate application id")]
    DuplicateId,
    #[error("index exceeds supplied entry budget")]
    Budget,
    #[error("operation cancelled")]
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisualCandidate {
    pub id: u64,
    pub evidence: Comparison,
}

/// Immutable index; rebuild when fingerprints change. Every application id has
/// exactly one recipe. Internal slots avoid arithmetic on application ids.
#[derive(Debug)]
pub struct VisualIndex {
    entries: Vec<(u64, Fingerprint, bool)>,
    slots: Vec<usize>,
    channels: [HammingIndex; 4],
}

impl VisualIndex {
    /// Index distinct complete transform variants under a finite entry budget.
    /// Repeated variants share retrieval work; final comparison retains all eight.
    ///
    /// # Errors
    /// Rejects duplicate ids, entry excess, internal slot overflow or cancellation.
    pub fn new(
        entries: impl IntoIterator<Item = (u64, Fingerprint)>,
        max_entries: usize,
        cancel: impl Fn() -> bool,
    ) -> Result<Self, VisualError> {
        let mut index = Self {
            entries: Vec::new(),
            slots: Vec::new(),
            channels: std::array::from_fn(|_| HammingIndex::new()),
        };
        let mut seen_ids = HashSet::new();
        for (id, fingerprint) in entries {
            if cancel() {
                return Err(VisualError::Cancelled);
            }
            if !seen_ids.insert(id) {
                return Err(VisualError::DuplicateId);
            }
            if index.entries.len() >= max_entries {
                return Err(VisualError::Budget);
            }
            let entry_idx = index.entries.len();
            crate::local::reserve_slot(&mut index.entries, max_entries).map_err(|_| VisualError::Budget)?;
            for (variant_index, variant) in fingerprint.variants.iter().copied().enumerate() {
                if cancel() {
                    return Err(VisualError::Cancelled);
                }
                // Repeated complete variants cannot add a new metric candidate.
                // Keep the original fingerprint for the final exact comparison.
                if fingerprint.variants[..variant_index].contains(&variant) {
                    continue;
                }
                let slot = u64::try_from(index.slots.len()).map_err(|_| VisualError::Budget)?;
                crate::local::reserve_slot(&mut index.slots, max_entries.saturating_mul(8))
                    .map_err(|_| VisualError::Budget)?;
                index.slots.push(entry_idx);
                for (channel, hash) in index.channels.iter_mut().zip(variant) {
                    channel
                        .try_insert_with_cancel(slot, hash, max_entries.saturating_mul(8), &cancel)
                        .map_err(|error| match error {
                            IndexError::Budget => VisualError::Budget,
                            IndexError::Cancelled => VisualError::Cancelled,
                        })?;
                }
            }
            let informative = fingerprint.is_informative();
            index.entries.push((id, fingerprint, informative));
        }
        if cancel() {
            return Err(VisualError::Cancelled);
        }
        Ok(index)
    }

    /// Retrieve candidates with exact complete-recipe distance, deterministic
    /// (distance,id) order and explicit low-information evidence. No identity or
    /// transitive grouping is implied. Radius >=256 includes every entry.
    /// Cancellation is checked during metric traversal, collision buckets and
    /// candidate comparison; no partial list is returned.
    ///
    /// # Errors
    /// Returns cancellation or allocation failure without a partial candidate list.
    pub fn search(
        &self,
        query: &Fingerprint,
        radius: u32,
        allow_transforms: bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<VisualCandidate>, VisualError> {
        let radius = radius.min(256);
        if radius == 256 || (radius / 4 >= 12 && self.entries.len() <= 2_048) {
            return self.search_all(query, radius, allow_transforms, cancel);
        }
        // Bound total tree visits, child checks and collision-bucket emissions.
        // Exhaustion switches to complete comparison; allocation errors do not.
        let mut remaining = self.entries.len().saturating_mul(4);
        let word_count = self.entries.len().div_ceil(64);
        let mut seen_words = Vec::new();
        seen_words
            .try_reserve_exact(word_count)
            .map_err(|_| VisualError::Budget)?;
        seen_words.resize(word_count, 0_u64);
        let mut ordered = Vec::new();
        for (channel, hash) in self.channels.iter().zip(query.variants[0]) {
            if cancel() {
                return Err(VisualError::Cancelled);
            }
            let hits = channel
                .try_search_with_work_budget(hash, radius / 4, self.slots.len(), &mut remaining, &cancel)
                .map_err(|error| match error {
                    IndexError::Budget => VisualError::Budget,
                    IndexError::Cancelled => VisualError::Cancelled,
                })?;
            let Some(hits) = hits else {
                return self.search_all(query, radius, allow_transforms, &cancel);
            };
            for hit in hits {
                if cancel() {
                    return Err(VisualError::Cancelled);
                }
                if let Ok(slot) = usize::try_from(hit.id)
                    && let Some(&entry_idx) = self.slots.get(slot)
                {
                    let word_idx = entry_idx >> 6;
                    let mask = 1_u64 << (entry_idx & 63);
                    if (seen_words[word_idx] & mask) == 0 {
                        seen_words[word_idx] |= mask;
                        crate::local::reserve_slot(&mut ordered, self.entries.len())
                            .map_err(|_| VisualError::Budget)?;
                        ordered.push(entry_idx);
                    }
                }
            }
        }
        ordered.sort_unstable_by_key(|&idx| self.entries[idx].0);
        let q_inf = query.is_informative();
        let mut matches = Vec::new();
        for entry_idx in ordered {
            if cancel() {
                return Err(VisualError::Cancelled);
            }
            let (id, ref other, other_inf) = self.entries[entry_idx];
            let evidence = query.compare_with_informative(q_inf, other, other_inf, allow_transforms);
            if evidence.distance <= radius {
                crate::local::reserve_slot(&mut matches, self.entries.len())
                    .map_err(|_| VisualError::Budget)?;
                matches.push(VisualCandidate { id, evidence });
            }
        }
        matches.sort_unstable_by_key(|candidate| (candidate.evidence.distance, candidate.id));
        if cancel() {
            return Err(VisualError::Cancelled);
        }
        Ok(matches)
    }
    fn search_all(
        &self,
        query: &Fingerprint,
        radius: u32,
        allow_transforms: bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<VisualCandidate>, VisualError> {
        let q_inf = query.is_informative();
        let mut matches = Vec::new();
        for (id, other, other_inf) in &self.entries {
            if cancel() {
                return Err(VisualError::Cancelled);
            }
            let evidence = query.compare_with_informative(q_inf, other, *other_inf, allow_transforms);
            if evidence.distance <= radius {
                crate::local::reserve_slot(&mut matches, self.entries.len())
                    .map_err(|_| VisualError::Budget)?;
                matches.push(VisualCandidate { id: *id, evidence });
            }
        }
        matches.sort_unstable_by_key(|candidate| (candidate.evidence.distance, candidate.id));
        if cancel() {
            return Err(VisualError::Cancelled);
        }
        Ok(matches)
    }
}

#[cfg(test)]
mod distinct_variant_tests {
    use super::*;
    #[test]
    fn repeated_complete_variants_preserve_all_ids_and_exact_metric() {
        let a = [0_u64; 4];
        let b = [u64::MAX, 0, 17, 34];
        let fingerprint = Fingerprint {
            variants: [a, b, a, b, a, b, a, b],
            mean_linear_rgb: [0.; 3],
            luminance_stddev: 0.5,
        };
        let entries = vec![(1, fingerprint.clone()), (u64::MAX, fingerprint.clone())];
        let index = VisualIndex::new(entries.clone(), 2, || false).unwrap();
        assert_eq!(index.slots.len(), 4); // Two distinct variants for each opaque ID.
        for allow in [false, true] {
            for radius in [0, 1, 4, 64, 128, 255, 256, u32::MAX] {
                let mut expected = entries
                    .iter()
                    .filter_map(|(id, other)| {
                        let evidence = fingerprint.compare(other, allow);
                        (evidence.distance <= radius).then_some(VisualCandidate { id: *id, evidence })
                    })
                    .collect::<Vec<_>>();
                expected.sort_unstable_by_key(|e| (e.evidence.distance, e.id));
                assert_eq!(
                    index.search(&fingerprint, radius, allow, || false).unwrap(),
                    expected
                );
            }
        }
        let calls = std::cell::Cell::new(0usize);
        drop(
            VisualIndex::new(entries.clone(), 2, || {
                calls.set(calls.get() + 1);
                false
            })
            .unwrap(),
        );
        let total = calls.get();
        for stop in [1, total / 2, total] {
            calls.set(0);
            assert!(matches!(
                VisualIndex::new(entries.clone(), 2, || {
                    calls.set(calls.get() + 1);
                    calls.get() == stop
                }),
                Err(VisualError::Cancelled)
            ));
        }
    }
}
