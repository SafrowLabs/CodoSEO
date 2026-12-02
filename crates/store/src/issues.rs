//! A page's failing checks ([`IssueBits`]) across the SQL boundary. `pages` stores the set as one
//! `BIGINT` column per 64-bit word, each named after its first bit: `issues` (bits 0 to 63, the
//! original column), `issues_64`, `issues_128` and `issues_192` (migration 0029). Like the
//! hashes, each word crosses as the same bits reinterpreted as signed ([`crate::hash`]).
//!
//! Every query that lists, reads, writes or tests these columns builds its SQL here, so which
//! column holds a bit is decided in one place.

use codoseo_core::check::{CheckId, IssueBits};
use sqlx::FromRow;

use crate::hash;

/// The `pages` columns, word 0 first.
pub const COLUMNS: [&str; IssueBits::WORDS] = ["issues", "issues_64", "issues_128", "issues_192"];

/// The words as stored, word 0 first.
pub fn to_db(bits: IssueBits) -> [i64; IssueBits::WORDS] {
    bits.words().map(hash::to_db)
}

/// The set from its stored words, word 0 first.
pub fn from_db(words: [i64; IssueBits::WORDS]) -> IssueBits {
    IssueBits::from_words(words.map(hash::from_db))
}

/// The columns as a list for a `SELECT`, `INSERT` or `COPY`, each prefixed with `prefix`
/// (`"p."` for a table alias, `""` for none): `p.issues, p.issues_64, ...`.
pub fn columns(prefix: &str) -> String {
    COLUMNS.map(|c| format!("{prefix}{c}")).join(", ")
}

/// The column that holds bit `bit`, and the bit's place in that column's word.
pub fn column_of(bit: u8) -> (&'static str, u8) {
    (COLUMNS[usize::from(bit / 64)], bit % 64)
}

/// A predicate over `pages` (columns prefixed with `prefix`) that holds when the page fails
/// `id`. Only constants are interpolated.
pub fn has_check(prefix: &str, id: CheckId) -> String {
    has_bit(prefix, id.bit())
}

/// [`has_check`] for a bit by number, whether or not this version has a check for it.
pub fn has_bit(prefix: &str, bit: u8) -> String {
    let (column, shift) = column_of(bit);
    format!("({prefix}{column} & (1::bigint << {shift})) <> 0")
}

/// A predicate that holds when the bit numbered by the SQL integer expression `bit` (from 0 to
/// 255) is set, for a bit only known when the query runs, such as one from `unnest`.
pub fn has_bit_sql(prefix: &str, bit: &str) -> String {
    let words: String = COLUMNS
        .iter()
        .enumerate()
        .map(|(i, c)| format!(" WHEN {i} THEN {prefix}{c}"))
        .collect();
    format!("((CASE ({bit}) / 64{words} END) & (1::bigint << (({bit}) % 64))) <> 0")
}

/// A predicate that holds when the page fails any check.
pub fn any(prefix: &str) -> String {
    let words: Vec<String> = COLUMNS.map(|c| format!("{prefix}{c} <> 0")).to_vec();
    format!("({})", words.join(" OR "))
}

/// The columns of a `pages` row, for `#[sqlx(flatten)]` in a row struct (select them with
/// [`columns`]).
#[derive(Debug, Clone, Copy, FromRow)]
pub struct IssueWords {
    issues: i64,
    issues_64: i64,
    issues_128: i64,
    issues_192: i64,
}

impl From<IssueWords> for IssueBits {
    fn from(w: IssueWords) -> IssueBits {
        from_db([w.issues, w.issues_64, w.issues_128, w.issues_192])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_round_trip_with_every_bit_set() {
        let mut b = IssueBits::EMPTY;
        for bit in [0, 63, 64, 127, 128, 200, 255] {
            b.insert_bit(bit);
        }
        assert_eq!(from_db(to_db(b)), b);
        let mut all = IssueBits::EMPTY;
        for bit in 0..=u8::MAX {
            all.insert_bit(bit);
        }
        assert_eq!(to_db(all), [-1; IssueBits::WORDS]);
        assert_eq!(from_db(to_db(all)), all);
    }

    #[test]
    fn each_bit_tests_the_column_of_its_word() {
        assert_eq!(column_of(0), ("issues", 0));
        assert_eq!(column_of(63), ("issues", 63));
        assert_eq!(column_of(64), ("issues_64", 0));
        assert_eq!(column_of(130), ("issues_128", 2));
        assert_eq!(column_of(255), ("issues_192", 63));
        assert_eq!(
            has_check("p.", CheckId::TitleMissing),
            "(p.issues & (1::bigint << 12)) <> 0"
        );
        assert_eq!(has_bit("", 200), "(issues_192 & (1::bigint << 8)) <> 0");
        assert_eq!(
            has_bit_sql("c.", "b.bit"),
            "((CASE (b.bit) / 64 WHEN 0 THEN c.issues WHEN 1 THEN c.issues_64 \
             WHEN 2 THEN c.issues_128 WHEN 3 THEN c.issues_192 END) \
             & (1::bigint << ((b.bit) % 64))) <> 0"
        );
        assert_eq!(
            any("p."),
            "(p.issues <> 0 OR p.issues_64 <> 0 OR p.issues_128 <> 0 OR p.issues_192 <> 0)"
        );
        assert_eq!(columns(""), "issues, issues_64, issues_128, issues_192");
    }
}
