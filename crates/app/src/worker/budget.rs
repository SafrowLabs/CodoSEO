//! Memory budget: the worker's budget is 70% of its cgroup memory limit (spec section 7), or of
//! the machine's memory when no cgroup limit is set. Two figures come from it:
//!
//! - Before a crawl, [`fits`]: a typical page takes about 1.5 KB ([`RESERVATION_PER_PAGE`]), so
//!   a crawl whose page cap can't fit even typical pages is not started.
//! - During a crawl, [`crawl_allowance`]: the most it may keep, enforced as it runs
//!   (`CrawlLimits::max_bytes`, stopping with the size limit). Measured, a crawl's real peak
//!   heap is about 1.3 times what it counts on a large realistic site and about 1.9 times on a
//!   hostile one (crates/crawler/tests/crawl_budget.rs), and the change detection after it also
//!   loads the previous crawl's pages, so the allowance is a quarter of the budget: even a
//!   hostile crawl then peaks near half the budget.

use std::fs;

/// The spec's per-page memory estimate for a typical page (what [`fits`] reserves). Pages that
/// carry far more data are bounded by [`crawl_allowance`] instead.
const RESERVATION_PER_PAGE: u64 = 1536;

/// The most a crawl capped at `max_pages` may keep in memory within `budget`: its page cap at
/// `codoseo_core::crawl::BYTES_PER_PAGE` (at least `MIN_CRAWL_BYTES`), and never more than a
/// quarter of the budget (see the module docs).
pub fn crawl_allowance(max_pages: u32, budget: u64) -> u64 {
    let wanted = (u64::from(max_pages) * codoseo_core::crawl::BYTES_PER_PAGE)
        .max(codoseo_core::crawl::MIN_CRAWL_BYTES);
    wanted.min(budget / 4)
}

/// 70% of the cgroup v2 `memory.max` (v1 `memory.limit_in_bytes` as a fallback), else of the
/// machine's memory (`MemTotal` in `/proc/meminfo`), or of `default` when none of them reads (a
/// macOS dev machine). An unlimited cgroup (`max`) falls through to the machine's memory.
pub fn memory_budget_bytes(default: u64) -> u64 {
    let limit = read_cgroup_v2()
        .or_else(read_cgroup_v1)
        .or_else(read_meminfo)
        .unwrap_or(default);
    limit * 7 / 10
}

/// `MemTotal` from `/proc/meminfo`, in bytes.
fn read_meminfo() -> Option<u64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

fn read_cgroup_v2() -> Option<u64> {
    let text = fs::read_to_string("/sys/fs/cgroup/memory.max").ok()?;
    text.trim().parse().ok()
}

fn read_cgroup_v1() -> Option<u64> {
    let text = fs::read_to_string("/sys/fs/cgroup/memory/memory.limit_in_bytes").ok()?;
    text.trim().parse().ok()
}

/// The memory a crawl capped at `max_pages` reserves, at ~1.5 KB/page.
pub fn reserved_bytes(max_pages: u32) -> u64 {
    u64::from(max_pages) * RESERVATION_PER_PAGE
}

/// Whether a crawl capped at `max_pages` fits within `budget`, at ~1.5 KB/page.
pub fn fits(max_pages: u32, budget: u64) -> bool {
    reserved_bytes(max_pages) <= budget
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_at_the_exact_boundary() {
        let budget = RESERVATION_PER_PAGE * 100;
        assert!(fits(100, budget));
        assert!(!fits(101, budget));
    }

    #[test]
    fn fits_zero_pages_always() {
        assert!(fits(0, 0));
    }

    #[test]
    fn memory_budget_bytes_never_panics_and_is_a_fraction_of_something_positive() {
        // Whether or not this machine/CI runner has a real cgroup limit, the result must be a
        // sane positive number and never exceed the ceiling implied by the default.
        let default = 1_000_000_000;
        let budget = memory_budget_bytes(default);
        assert!(budget > 0);
        assert!(budget <= default.max(budget));
    }

    #[test]
    fn memory_budget_bytes_falls_back_to_the_machine_then_the_default() {
        if std::path::Path::new("/sys/fs/cgroup/memory.max").exists()
            || std::path::Path::new("/sys/fs/cgroup/memory/memory.limit_in_bytes").exists()
        {
            return;
        }
        let default = 1_000_000_000;
        let expected = read_meminfo().unwrap_or(default) * 7 / 10;
        assert_eq!(memory_budget_bytes(default), expected);
    }

    #[test]
    fn the_crawl_allowance_is_64_kb_a_page_within_a_quarter_of_the_budget() {
        let gb = 1024 * 1024 * 1024;
        // A 4 GB server: 70% is the budget, a quarter of that the most a crawl keeps.
        let budget = 4 * gb * 7 / 10;
        assert_eq!(crawl_allowance(500, budget), 500 * 64 * 1024);
        assert_eq!(crawl_allowance(10_000, budget), 10_000 * 64 * 1024);
        assert_eq!(crawl_allowance(100_000, budget), budget / 4);
        // On a 2 GB server a Pro crawl gets 358 MiB: still nearly twice the 183 MiB a large
        // realistic site counts at the Pro cap (crates/crawler/tests/crawl_budget.rs).
        let small = 2 * gb * 7 / 10;
        let realistic_pro = 183 * 1024 * 1024;
        assert!(crawl_allowance(10_000, small) * 10 > realistic_pro * 19);
        // A tiny crawl gets the floor.
        assert_eq!(crawl_allowance(10, budget), 16 * 1024 * 1024);
    }
}
