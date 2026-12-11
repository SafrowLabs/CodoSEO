//! A 64-bit SimHash of a page's text, for finding pages that are nearly the same.
//!
//! The text is read as words (runs of letters and digits, lower-cased; punctuation inside a word
//! is dropped and anything else ends it), and every run of [`SHINGLE`] words in a row is hashed.
//! Each shingle votes on all 64 bits; a bit of the fingerprint is set when more shingles had it
//! set than not. Pages that share most of their shingles get fingerprints that differ in few
//! bits, so the number of differing bits ([`distance`]) stands in for how much text two pages
//! share. It streams: only the last few word hashes and 64 counters are kept, never the text.

use xxhash_rust::xxh3::Xxh3;

/// Words per shingle.
pub const SHINGLE: usize = 3;

/// The fewest words a fingerprint is taken from. Shorter texts give too few shingles for the
/// bit votes to mean much, and pages that short are reported as thin content anyway.
pub const MIN_WORDS: u32 = 100;

/// Builds a fingerprint from text fed in pieces, as it streams in.
#[derive(Clone)]
pub struct SimHasher {
    counts: [i32; 64],
    /// The hashes of the words before the current one, oldest first.
    prev: [u64; SHINGLE - 1],
    words: u32,
    in_word: bool,
    word: Xxh3,
}

impl Default for SimHasher {
    fn default() -> Self {
        SimHasher {
            counts: [0; 64],
            prev: [0; SHINGLE - 1],
            words: 0,
            in_word: false,
            word: Xxh3::new(),
        }
    }
}

impl SimHasher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds a piece of text. A word may run on into the next piece; call
    /// [`SimHasher::break_word`] where the markup separates words.
    pub fn feed(&mut self, text: &str) {
        let mut buf = [0u8; 4];
        for ch in text.chars() {
            if ch.is_alphanumeric() {
                self.in_word = true;
                for lower in ch.to_lowercase() {
                    self.word.update(lower.encode_utf8(&mut buf).as_bytes());
                }
            } else if ch.is_whitespace() {
                self.break_word();
            }
            // Punctuation neither starts nor ends a word: "don't" reads as "dont", "end." as
            // "end", and a lone dash or bar is not a word at all.
        }
    }

    /// Ends the word being read, if any.
    pub fn break_word(&mut self) {
        if !self.in_word {
            return;
        }
        self.in_word = false;
        let h = self.word.digest();
        self.word.reset();
        self.words = self.words.saturating_add(1);
        if self.words as usize >= SHINGLE {
            let mut shingle = h;
            for (i, p) in self.prev.iter().enumerate() {
                shingle ^= p.rotate_left(21 * (SHINGLE - 1 - i) as u32);
            }
            let shingle = mix(shingle);
            for (bit, c) in self.counts.iter_mut().enumerate() {
                if shingle >> bit & 1 == 1 {
                    *c = c.saturating_add(1);
                } else {
                    *c = c.saturating_sub(1);
                }
            }
        }
        self.prev.rotate_left(1);
        self.prev[SHINGLE - 2] = h;
    }

    /// Words read so far.
    pub fn words(&self) -> u32 {
        self.words
    }

    /// The fingerprint, or `None` for a text under [`MIN_WORDS`] words.
    pub fn finish(mut self) -> Option<u64> {
        self.break_word();
        if self.words < MIN_WORDS {
            return None;
        }
        Some(
            self.counts
                .iter()
                .enumerate()
                .filter(|(_, c)| **c > 0)
                .fold(0u64, |acc, (bit, _)| acc | 1 << bit),
        )
    }
}

/// The fingerprint of a whole text at once.
pub fn of_text(text: &str) -> Option<u64> {
    let mut h = SimHasher::new();
    h.feed(text);
    h.finish()
}

/// How many bits two fingerprints differ in: 0 for the same text, about 32 for unrelated ones.
pub fn distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// The SplitMix64 finaliser: spreads the combined word hashes over all 64 bits.
fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(n: usize, seed: &str) -> String {
        (0..n)
            .map(|i| format!("{seed}{}", i * 7 % 13 + i))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn short_texts_have_no_fingerprint() {
        assert_eq!(of_text(&text(99, "w")), None);
        assert!(of_text(&text(100, "w")).is_some());
    }

    #[test]
    fn case_punctuation_and_spacing_do_not_matter() {
        let a = text(150, "Word");
        let b = format!("  {}.", a.to_lowercase().replace(' ', ",\n "));
        assert_eq!(of_text(&a), of_text(&b));
    }

    #[test]
    fn feeding_in_pieces_is_the_same_as_at_once() {
        let a = text(200, "w");
        let mut h = SimHasher::new();
        for chunk in a.as_bytes().chunks(7) {
            h.feed(std::str::from_utf8(chunk).unwrap());
        }
        assert_eq!(h.words(), 199, "the last word is still open");
        assert_eq!(h.finish(), of_text(&a));
    }

    #[test]
    fn a_break_ends_a_word() {
        let mut h = SimHasher::new();
        h.feed("ab");
        h.break_word();
        h.feed("cd");
        h.break_word();
        assert_eq!(h.words(), 2);
    }

    #[test]
    fn distance_counts_differing_bits() {
        assert_eq!(distance(0, 0), 0);
        assert_eq!(distance(0b1011, 0b0001), 2);
        assert_eq!(distance(0, u64::MAX), 64);
        let a = of_text(&text(300, "a")).unwrap();
        let b = of_text(&text(300, "b")).unwrap();
        assert!(distance(a, b) > 16, "unrelated texts: {}", distance(a, b));
    }
}
