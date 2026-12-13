//! AFPM Hierarchical 64-ary Radix Bitmatrix
//! Tracks `any_free` and `all_free` bit trees across arbitrary frame counts.

use crate::common::{portable_ctz64, portable_popcnt64};

/// Multi-level 64-ary bitmatrix providing fast aligned contiguous-run searches.
#[derive(Debug, Clone)]
pub struct RadixBitmatrix {
    num_frames: usize,
    /// `any_free[0]` is the leaf bitset (1 bit per frame). Higher levels summarize 64 words.
    any_free: Vec<Vec<u64>>,
    /// `all_free[0]` mirrors `any_free[0]`; higher levels have bit `i == 1` iff child word `i == u64::MAX`.
    all_free: Vec<Vec<u64>>,
    free_frames: usize,
}

impl RadixBitmatrix {
    pub fn new(num_frames: usize) -> Self {
        let mut any_levels = Vec::new();
        let mut all_levels = Vec::new();

        let mut bits = num_frames.max(1);
        loop {
            let words = (bits + 63) / 64;
            any_levels.push(vec![0u64; words]);
            all_levels.push(vec![0u64; words]);
            if words <= 1 {
                break;
            }
            bits = words;
        }

        Self {
            num_frames,
            any_free: any_levels,
            all_free: all_levels,
            free_frames: 0,
        }
    }

    #[inline]
    pub fn num_frames(&self) -> usize {
        self.num_frames
    }

    #[inline]
    pub fn free_count(&self) -> usize {
        self.free_frames
    }

    #[inline]
    pub fn level_count(&self) -> usize {
        self.any_free.len()
    }

    pub fn metadata_bytes(&self) -> usize {
        let any_b: usize = self.any_free.iter().map(|v| v.len() * 8).sum();
        let all_b: usize = self.all_free.iter().map(|v| v.len() * 8).sum();
        any_b + all_b
    }

    #[inline]
    pub fn is_free(&self, idx: usize) -> bool {
        if idx >= self.num_frames {
            return false;
        }
        (self.any_free[0][idx >> 6] & (1u64 << (idx & 63))) != 0
    }

    #[inline]
    fn propagate_word_up(&mut self, mut word_idx: usize) {
        for lvl in 1..self.any_free.len() {
            let prev_word = self.any_free[lvl - 1][word_idx];
            let prev_all = self.all_free[lvl - 1][word_idx];
            let has_any = prev_word != 0;
            let has_all = prev_all == u64::MAX;

            let parent_word = word_idx >> 6;
            let bit_mask = 1u64 << (word_idx & 63);

            if has_any {
                self.any_free[lvl][parent_word] |= bit_mask;
            } else {
                self.any_free[lvl][parent_word] &= !bit_mask;
            }

            if has_all {
                self.all_free[lvl][parent_word] |= bit_mask;
            } else {
                self.all_free[lvl][parent_word] &= !bit_mask;
            }

            word_idx = parent_word;
        }
    }

    #[inline]
    pub fn set_bit(&mut self, idx: usize, free: bool) {
        if idx >= self.num_frames {
            return;
        }
        let word_idx = idx >> 6;
        let mask = 1u64 << (idx & 63);
        let was_free = (self.any_free[0][word_idx] & mask) != 0;
        if was_free == free {
            return;
        }
        if free {
            self.any_free[0][word_idx] |= mask;
            self.all_free[0][word_idx] |= mask;
            self.free_frames += 1;
        } else {
            self.any_free[0][word_idx] &= !mask;
            self.all_free[0][word_idx] &= !mask;
            self.free_frames -= 1;
        }
        self.propagate_word_up(word_idx);
    }

    /// Sets or clears a contiguous range `[start, start + len)` using word-level fills.
    pub fn set_range(&mut self, start: usize, len: usize, free: bool) {
        if len == 0 || start >= self.num_frames {
            return;
        }
        let end = start.saturating_add(len).min(self.num_frames);
        if start >= end {
            return;
        }
        if end - start == 1 {
            self.set_bit(start, free);
            return;
        }

        let mut cur = start;
        let first_word = start >> 6;
        let last_word = (end - 1) >> 6;

        while cur < end {
            let w_idx = cur >> 6;
            let bit_start = cur & 63;
            let bit_end = ((end - (w_idx << 6)).min(64)) as u32;
            let width = bit_end - (bit_start as u32);
            let mask = if width == 64 {
                u64::MAX
            } else {
                ((1u64 << width) - 1) << bit_start
            };

            let old = self.any_free[0][w_idx];
            let new = if free { old | mask } else { old & !mask };
            if old != new {
                let old_bits = portable_popcnt64(old) as usize;
                let new_bits = portable_popcnt64(new) as usize;
                if new_bits >= old_bits {
                    self.free_frames += new_bits - old_bits;
                } else {
                    self.free_frames -= old_bits - new_bits;
                }
                self.any_free[0][w_idx] = new;
                self.all_free[0][w_idx] = new;
            }
            cur = (w_idx + 1) << 6;
        }

        // Propagate modified range upwards cleanly level by level.
        let mut lo_w = first_word;
        let mut hi_w = last_word;
        for lvl in 1..self.any_free.len() {
            let next_lo = lo_w >> 6;
            let next_hi = hi_w >> 6;
            for w in lo_w..=hi_w {
                let has_any = self.any_free[lvl - 1][w] != 0;
                let has_all = self.all_free[lvl - 1][w] == u64::MAX;
                let pw = w >> 6;
                let bm = 1u64 << (w & 63);
                if has_any {
                    self.any_free[lvl][pw] |= bm;
                } else {
                    self.any_free[lvl][pw] &= !bm;
                }
                if has_all {
                    self.all_free[lvl][pw] |= bm;
                } else {
                    self.all_free[lvl][pw] &= !bm;
                }
            }
            lo_w = next_lo;
            hi_w = next_hi;
        }
    }

    /// Finds the next word index `>= start_word` having at least one free bit using top-down radix descent.
    fn next_nonempty_leaf_word(&self, start_word: usize) -> Option<usize> {
        let total_words = self.any_free[0].len();
        if start_word >= total_words || self.free_frames == 0 {
            return None;
        }
        // Quick direct hit when searching near hint.
        if self.any_free[0][start_word] != 0 {
            return Some(start_word);
        }

        let top = self.any_free.len() - 1;
        if top == 0 {
            let mut w = start_word + 1;
            while w < total_words {
                if self.any_free[0][w] != 0 {
                    return Some(w);
                }
                w += 1;
            }
            return None;
        }

        // Iterative radix cursor search starting from leaf word `start_word + 1`.
        let mut word = start_word + 1;
        while word < total_words {
            // Ascend until a level word has a non-zero bit at or above our branch.
            let mut cur = word;
            let mut skipped = false;
            for lvl in 1..=top {
                let p_word = cur >> 6;
                let bit = cur & 63;
                let masked = self.any_free[lvl][p_word] & (!0u64 << bit);
                if masked != 0 {
                    let next_bit = portable_ctz64(masked) as usize;
                    let mut target = (p_word << 6) | next_bit;
                    // Descend from lvl - 1 down to level 0 choosing the earliest non-zero child.
                    for down in (1..lvl).rev() {
                        let c = self.any_free[down][target];
                        let tz = portable_ctz64(c) as usize;
                        target = (target << 6) | tz;
                    }
                    if target < total_words && self.any_free[0][target] != 0 {
                        return Some(target);
                    }
                    word = target + 1;
                    skipped = true;
                    break;
                }
                // Move to next parent word on upward climb.
                cur = p_word + 1;
                if (cur << (6 * lvl)) >= total_words {
                    return None;
                }
            }
            if !skipped {
                return None;
            }
        }
        None
    }

    /// Finds a contiguous run of `count` frames aligned to `align_frames` (relative to frame index 0).
    /// Note: Pass `align_offset` so physical alignment matches `((base_pfn + idx) % align_frames) == 0`.
    pub fn find_contiguous_run(
        &self,
        count: usize,
        align_frames: usize,
        align_offset: usize,
        hint_idx: Option<usize>,
    ) -> Option<usize> {
        if count == 0 || count > self.free_frames || self.num_frames == 0 {
            return None;
        }
        let align = align_frames.max(1);
        if !align.is_power_of_two() {
            return None;
        }

        let start_hint = hint_idx.unwrap_or(0).min(self.num_frames.saturating_sub(1));

        // Fast O(height) single-frame unaligned path.
        if count == 1 && align == 1 {
            if let Some(found) = self.find_single_from(start_hint) {
                return Some(found);
            }
            if start_hint > 0 {
                return self.find_single_up_to(start_hint);
            }
            return None;
        }

        // General contiguous aligned search from `start_hint..num_frames`, then wrap `0..start_hint + count`.
        if let Some(found) = self.scan_contiguous(count, align, align_offset, start_hint, self.num_frames) {
            return Some(found);
        }
        if start_hint > 0 {
            let wrap_limit = (start_hint + count).min(self.num_frames);
            return self.scan_contiguous(count, align, align_offset, 0, wrap_limit);
        }
        None
    }

    fn find_single_from(&self, start_idx: usize) -> Option<usize> {
        let first_word = start_idx >> 6;
        let bit_mask = !0u64 << (start_idx & 63);
        let first_bits = self.any_free[0][first_word] & bit_mask;
        if first_bits != 0 {
            let idx = (first_word << 6) | (portable_ctz64(first_bits) as usize);
            if idx < self.num_frames {
                return Some(idx);
            }
        }
        let next_w = self.next_nonempty_leaf_word(first_word)?;
        let idx = (next_w << 6) | (portable_ctz64(self.any_free[0][next_w]) as usize);
        if idx < self.num_frames {
            Some(idx)
        } else {
            None
        }
    }

    fn find_single_up_to(&self, limit_idx: usize) -> Option<usize> {
        let w = 0usize;
        let max_w = (limit_idx + 63) / 64;
        while w < max_w {
            if let Some(nw) = if self.any_free[0][w] != 0 {
                Some(w)
            } else {
                self.next_nonempty_leaf_word(w)
            } {
                if nw >= max_w {
                    return None;
                }
                let idx = (nw << 6) | (portable_ctz64(self.any_free[0][nw]) as usize);
                return if idx < limit_idx { Some(idx) } else { None };
            } else {
                return None;
            }
        }
        None
    }

    #[inline]
    fn align_up_with_offset(idx: usize, align: usize, align_offset: usize) -> usize {
        let rem = (idx + align_offset) & (align - 1);
        if rem == 0 {
            idx
        } else {
            idx + (align - rem)
        }
    }

    fn scan_contiguous(
        &self,
        count: usize,
        align: usize,
        align_offset: usize,
        start_idx: usize,
        end_idx: usize,
    ) -> Option<usize> {
        let mut cur_run_start: Option<usize> = None;
        let mut cur_run_len: usize = 0;

        let mut word_idx = start_idx >> 6;
        let max_word = (end_idx + 63) / 64;

        while word_idx < max_word {
            // Fast skip using `all_free` level 1 when we already have an active run and word is all free!
            let mut word = self.any_free[0][word_idx];
            if word == 0 {
                cur_run_start = None;
                cur_run_len = 0;
                match self.next_nonempty_leaf_word(word_idx) {
                    Some(nw) if nw < max_word => {
                        word_idx = nw;
                        continue;
                    }
                    _ => return None,
                }
            }

            let word_base = word_idx << 6;
            if word_idx == (start_idx >> 6) {
                word &= !0u64 << (start_idx & 63);
            }
            if word_base + 64 > end_idx {
                let valid_bits = end_idx - word_base;
                if valid_bits < 64 {
                    word &= (1u64 << valid_bits) - 1;
                }
            }

            if word == u64::MAX && word_base >= start_idx && word_base + 64 <= end_idx {
                if cur_run_start.is_none() {
                    let aligned = Self::align_up_with_offset(word_base, align, align_offset);
                    if aligned < word_base + 64 {
                        cur_run_start = Some(aligned);
                        cur_run_len = (word_base + 64) - aligned;
                    }
                } else {
                    cur_run_len += 64;
                }
                if cur_run_len >= count {
                    return cur_run_start;
                }
                word_idx += 1;
                continue;
            }

            // Examine runs inside a partially occupied word bit-by-bit using ctz/cto.
            let mut bit = if word_idx == (start_idx >> 6) {
                start_idx & 63
            } else {
                0
            };
            while bit < 64 {
                let global_idx = word_base + bit;
                if global_idx >= end_idx {
                    return None;
                }
                let shifted = word >> bit;
                if shifted == 0 {
                    cur_run_start = None;
                    cur_run_len = 0;
                    break;
                }
                if (shifted & 1) == 0 {
                    // Gap breaks any in-flight contiguous run.
                    cur_run_start = None;
                    cur_run_len = 0;
                    let zeros = portable_ctz64(shifted) as usize;
                    bit += zeros;
                    continue;
                }

                // `shifted` starts with contiguous 1-bits.
                let ones = (shifted.trailing_ones() as usize).min(64 - bit);
                if cur_run_start.is_none() {
                    let aligned = Self::align_up_with_offset(global_idx, align, align_offset);
                    let run_end = global_idx + ones;
                    if aligned < run_end {
                        cur_run_start = Some(aligned);
                        cur_run_len = run_end - aligned;
                    }
                } else {
                    cur_run_len += ones;
                }

                if cur_run_len >= count {
                    return cur_run_start;
                }

                bit += ones;
                if bit < 64 {
                    cur_run_start = None;
                    cur_run_len = 0;
                }
            }

            word_idx += 1;
        }
        None
    }

    /// Recomputes true free leaf count using `portable_popcnt64` for integrity auditing.
    pub fn recompute_free_count_for_audit(&self) -> usize {
        self.any_free[0]
            .iter()
            .map(|&w| portable_popcnt64(w) as usize)
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_radix_cross_word_lsb_to_msb_boundary() {
        let mut bm = RadixBitmatrix::new(256);
        // Free bits 61..67 (61, 62, 63 in word 0; 64, 65, 66 in word 1).
        bm.set_range(61, 6, true);
        assert_eq!(bm.free_count(), 6);
        assert_eq!(bm.find_contiguous_run(6, 1, 0, None), Some(61));
        assert_eq!(bm.find_contiguous_run(7, 1, 0, None), None);

        // Aligned at 4 frames -> boundary is 64, leaving {64, 65, 66} = 3 frames free.
        assert_eq!(bm.find_contiguous_run(3, 4, 0, None), Some(64));
        assert_eq!(bm.find_contiguous_run(4, 4, 0, None), None);
    }

    #[test]
    fn test_radix_100k_sparse_descend() {
        let mut bm = RadixBitmatrix::new(100_000);
        bm.set_bit(99_123, true);
        assert_eq!(bm.find_contiguous_run(1, 1, 0, Some(0)), Some(99_123));
        bm.set_range(80_000, 512, true);
        assert_eq!(bm.find_contiguous_run(256, 256, 0, Some(0)), Some(80_128));
    }
}
