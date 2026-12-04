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

/// The spec's per-page memory estimate for a typical page (what [`fits`] reserves). It is only
/// the pre-check: what a crawl really keeps (structured data summaries, item references and the
/// crawl's item reports included) is counted as it runs and bounded by [`crawl_allowance`].
const RESERVATION_PER_PAGE: u64 = 1536;

/// The most a crawl capped at `max_pages` may keep in memory within `budget`: its page cap at
/// `codoseo_core::crawl::BYTES_PER_PAGE` (at least `MIN_CRAWL_BYTES`), and never more than a
/// quarter of the budget (see the module docs), less what the live views keep beside the crawl
/// ([`live_rows_bytes`]), which the crawler can't count itself.
pub fn crawl_allowance(max_pages: u32, budget: u64) -> u64 {
    let wanted = (u64::from(max_pages) * codoseo_core::crawl::BYTES_PER_PAGE)
        .max(codoseo_core::crawl::MIN_CRAWL_BYTES);
    wanted
        .min(budget / 4)
        .saturating_sub(live_rows_bytes(max_pages))
}

/// What the live views' rows of a crawl capped at `max_pages` take: one row per page
/// (`crate::worker::live::ROW_BYTES`, about 150 bytes plus the URL), kept for the whole crawl.
pub fn live_rows_bytes(max_pages: u32) -> u64 {
    u64::from(max_pages) * crate::worker::live::ROW_BYTES
}

/// What the machine says about its memory, read once: its cgroup's limit (v2, else v1) and its
/// total memory (`MemTotal`). Each is `None` when it can't be read or is unlimited (`max`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostMemory {
    pub cgroup_v2: Option<u64>,
    pub cgroup_v1: Option<u64>,
    pub mem_total: Option<u64>,
}

impl HostMemory {
    /// Nothing known: [`HostMemory::budget`] is then 70% of its default, whatever the machine.
    pub const UNKNOWN: HostMemory = HostMemory {
        cgroup_v2: None,
        cgroup_v1: None,
        mem_total: None,
    };

    /// Reads this machine: `/sys/fs/cgroup/memory.max`, `/sys/fs/cgroup/memory/
    /// memory.limit_in_bytes` and `MemTotal` in `/proc/meminfo`.
    pub fn read() -> HostMemory {
        HostMemory {
            cgroup_v2: read_number("/sys/fs/cgroup/memory.max"),
            cgroup_v1: read_number("/sys/fs/cgroup/memory/memory.limit_in_bytes"),
            mem_total: read_meminfo(),
        }
    }

    /// The worker's budget: 70% of the cgroup v2 limit, else the v1 limit, else the machine's
    /// memory, else `default`.
    pub fn budget(&self, default: u64) -> u64 {
        let limit = self
            .cgroup_v2
            .or(self.cgroup_v1)
            .or(self.mem_total)
            .unwrap_or(default);
        limit * 7 / 10
    }
}

/// The budget of this machine ([`HostMemory::read`], then [`HostMemory::budget`]).
pub fn memory_budget_bytes(default: u64) -> u64 {
    HostMemory::read().budget(default)
}

/// `MemTotal` from `/proc/meminfo`, in bytes.
fn read_meminfo() -> Option<u64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    parse_meminfo(&text)
}

fn parse_meminfo(text: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// A number in a file; `None` for a missing file and for `max` (no limit).
fn read_number(path: &str) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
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
    fn the_budget_reads_the_cgroup_first_then_the_machine_then_the_default() {
        let gb = 1_000_000_000;
        let host = |v2, v1, total| HostMemory {
            cgroup_v2: v2,
            cgroup_v1: v1,
            mem_total: total,
        };
        assert_eq!(
            host(Some(2 * gb), Some(3 * gb), Some(16 * gb)).budget(gb),
            2 * gb * 7 / 10
        );
        assert_eq!(
            host(None, Some(3 * gb), Some(16 * gb)).budget(gb),
            3 * gb * 7 / 10
        );
        assert_eq!(host(None, None, Some(16 * gb)).budget(gb), 16 * gb * 7 / 10);
        assert_eq!(host(None, None, None).budget(gb), gb * 7 / 10);
        assert_eq!(HostMemory::UNKNOWN.budget(1), 0);
    }

    #[test]
    fn meminfo_and_limit_files_read_as_expected() {
        let text = "MemTotal:       16384000 kB\nMemFree:        1000 kB\n";
        assert_eq!(parse_meminfo(text), Some(16_384_000 * 1024));
        assert_eq!(parse_meminfo("MemFree: 1 kB\n"), None);
        // An unlimited cgroup writes `max`, which reads as no limit; a missing file too.
        let dir = tempfile::tempdir().unwrap();
        let file = |body: &str| {
            let path = dir.path().join(format!("f{}", body.len()));
            std::fs::write(&path, body).unwrap();
            path.to_string_lossy().into_owned()
        };
        assert_eq!(read_number(&file("max\n")), None);
        assert_eq!(read_number(&file("2147483648\n")), Some(2_147_483_648));
        assert_eq!(read_number("/nonexistent/memory.max"), None);
    }

    #[test]
    fn the_crawl_allowance_is_64_kb_a_page_within_a_quarter_of_the_budget() {
        let gb = 1024 * 1024 * 1024;
        // A 4 GB server: 70% is the budget, a quarter of that the most a crawl keeps.
        let budget = 4 * gb * 7 / 10;
        // Less the live views' rows, which live beside the crawl.
        let live = |pages: u64| pages * crate::worker::live::ROW_BYTES;
        assert_eq!(crawl_allowance(500, budget), 500 * 64 * 1024 - live(500));
        assert_eq!(
            crawl_allowance(10_000, budget),
            10_000 * 64 * 1024 - live(10_000)
        );
        assert_eq!(crawl_allowance(100_000, budget), budget / 4 - live(100_000));
        // A few MB at the Pro cap, next to a few hundred.
        assert!(live(10_000) < 3 * 1024 * 1024);
        // On a 2 GB server a Pro crawl gets 358 MiB: still nearly twice the 183 MiB a large
        // realistic site counts at the Pro cap (crates/crawler/tests/crawl_budget.rs).
        let small = 2 * gb * 7 / 10;
        let realistic_pro = 183 * 1024 * 1024;
        assert!(crawl_allowance(10_000, small) * 10 > realistic_pro * 19);
        // A tiny crawl gets the floor, less its few live rows (the crawl's own limit floors it
        // at `MIN_CRAWL_BYTES` again).
        assert_eq!(crawl_allowance(10, budget), 16 * 1024 * 1024 - live(10));
    }
}
