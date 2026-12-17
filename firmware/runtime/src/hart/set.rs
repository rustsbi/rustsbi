//! Bitmap set of validated RISC-V harts in Runtime's published topology.

use alloc::{boxed::Box, vec};

use super::{
    HartId,
    topology::{self, HartEntry},
};

const BITS_PER_WORD: usize = usize::BITS as usize;

/// Inline bitmap words covering up to 256 harts on RV64 (128 on RV32) without heap allocation.
const INLINE_WORDS: usize = 4;

/// A mutable set of enabled [`HartId`]s backed by a compact-index bitmap.
pub struct HartSet {
    inline: [usize; INLINE_WORDS],
    extra: Box<[usize]>,
    word_count: usize,
}

impl HartSet {
    /// Creates an empty hart set sized for Runtime's published topology.
    ///
    /// Panics if called before Runtime publishes the boot topology.
    pub fn new() -> Self {
        assert!(
            topology::is_published(),
            "HartSet::new called before topology publication"
        );
        let word_count = HartId::count().div_ceil(BITS_PER_WORD);
        let extra_words = word_count.saturating_sub(INLINE_WORDS);
        let extra = if extra_words == 0 {
            Box::default()
        } else {
            vec![0; extra_words].into_boxed_slice()
        };
        Self {
            inline: [0; INLINE_WORDS],
            extra,
            word_count,
        }
    }

    #[inline]
    fn word(&self, word_idx: usize) -> usize {
        debug_assert!(word_idx < self.word_count);
        if word_idx < INLINE_WORDS {
            self.inline[word_idx]
        } else {
            self.extra[word_idx - INLINE_WORDS]
        }
    }

    #[inline]
    fn word_mut(&mut self, word_idx: usize) -> &mut usize {
        debug_assert!(word_idx < self.word_count);
        if word_idx < INLINE_WORDS {
            &mut self.inline[word_idx]
        } else {
            &mut self.extra[word_idx - INLINE_WORDS]
        }
    }

    /// Removes all harts from the set.
    #[inline]
    pub fn clear(&mut self) {
        let inline_len = self.word_count.min(INLINE_WORDS);
        self.inline[..inline_len].fill(0);
        self.extra.fill(0);
    }

    /// Inserts `hart` into the set, returning `true` if it was not already present.
    #[inline]
    pub fn insert(&mut self, hart: HartId) -> bool {
        let idx = hart.index();
        let mask = 1usize << (idx % BITS_PER_WORD);
        let word = self.word_mut(idx / BITS_PER_WORD);
        let inserted = *word & mask == 0;
        *word |= mask;
        inserted
    }

    /// Removes `hart` from the set, returning `true` if it was present.
    #[inline]
    pub fn remove(&mut self, hart: HartId) -> bool {
        let idx = hart.index();
        let mask = 1usize << (idx % BITS_PER_WORD);
        let word = self.word_mut(idx / BITS_PER_WORD);
        let removed = *word & mask != 0;
        *word &= !mask;
        removed
    }

    /// Returns `true` if `hart` is in the set.
    #[inline]
    pub fn contains(&self, hart: HartId) -> bool {
        let idx = hart.index();
        let mask = 1usize << (idx % BITS_PER_WORD);
        self.word(idx / BITS_PER_WORD) & mask != 0
    }

    /// Returns `true` if the set contains no harts.
    #[inline]
    pub fn is_empty(&self) -> bool {
        let inline_len = self.word_count.min(INLINE_WORDS);
        self.inline[..inline_len].iter().all(|&w| w == 0) && self.extra.iter().all(|&w| w == 0)
    }

    /// Iterates over harts in the set in ascending hardware-ID order.
    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = HartId> + '_ {
        let entries = topology::published_entries();
        HartSetRangeIter::new(self, entries, 0, entries.len())
    }

    /// Iterates over harts in the set starting after `after` and wrapping around,
    /// yielding `after` last if present.
    #[inline]
    pub fn iter_after(&self, after: HartId) -> impl Iterator<Item = HartId> + '_ {
        let entries = topology::published_entries();
        let pivot = after.index() + 1;
        HartSetRangeIter::new(self, entries, pivot, entries.len())
            .chain(HartSetRangeIter::new(self, entries, 0, pivot))
    }
}

impl Default for HartSet {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Extend<HartId> for HartSet {
    #[inline]
    fn extend<T: IntoIterator<Item = HartId>>(&mut self, iter: T) {
        for hart in iter {
            self.insert(hart);
        }
    }
}

struct HartSetRangeIter<'a> {
    set: &'a HartSet,
    entries: &'static [HartEntry],
    word_idx: usize,
    end_word: usize,
    end_bit: usize,
    bits: usize,
}

impl<'a> HartSetRangeIter<'a> {
    #[inline]
    fn new(
        set: &'a HartSet,
        entries: &'static [HartEntry],
        start_index: usize,
        end_index: usize,
    ) -> Self {
        if start_index >= end_index {
            return Self {
                set,
                entries,
                word_idx: 1,
                end_word: 0,
                end_bit: 0,
                bits: 0,
            };
        }
        let start_word = start_index / BITS_PER_WORD;
        let start_bit = start_index % BITS_PER_WORD;
        let last_index = end_index - 1;
        let end_word = last_index / BITS_PER_WORD;
        let end_bit = last_index % BITS_PER_WORD;
        let lo_mask = usize::MAX << start_bit;
        let hi_mask = if start_word == end_word {
            usize::MAX >> (BITS_PER_WORD - 1 - end_bit)
        } else {
            usize::MAX
        };
        let bits = set.word(start_word) & lo_mask & hi_mask;
        Self {
            set,
            entries,
            word_idx: start_word,
            end_word,
            end_bit,
            bits,
        }
    }
}

impl Iterator for HartSetRangeIter<'_> {
    type Item = HartId;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        while self.bits == 0 {
            if self.word_idx >= self.end_word {
                return None;
            }
            self.word_idx += 1;
            let hi_mask = if self.word_idx == self.end_word {
                usize::MAX >> (BITS_PER_WORD - 1 - self.end_bit)
            } else {
                usize::MAX
            };
            self.bits = self.set.word(self.word_idx) & hi_mask;
        }
        let bit = self.bits.trailing_zeros() as usize;
        self.bits &= self.bits - 1;
        let index = self.word_idx * BITS_PER_WORD + bit;
        Some(HartId::from_parts(self.entries[index].raw_id, index))
    }
}
