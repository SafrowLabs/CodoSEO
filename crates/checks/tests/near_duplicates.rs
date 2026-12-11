//! `near_duplicate`: the threshold, measured on texts, and the pairs the check leaves out.

mod common;

use std::collections::HashSet;
use std::time::Instant;

use codoseo_checks::{NEAR_DUPLICATE_BITS, run_checks};
use codoseo_core::check::CheckId;
use codoseo_core::page::{Indexability, PageRecord};
use codoseo_core::simhash::{distance, of_text};
use common::{home, out, pg, u};

/// A small deterministic random source, so the measured texts are the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Plain English words to draw text from: a small vocabulary repeats three-word runs far more
/// than real writing does, which makes unrelated texts look more alike, not less.
const VOCAB: &str = "the a of and to in is you that it for on with as are this be at your by \
    from or have an they which one can all their there more when will each about how up out \
    them then she many some so these would other into has her two like him see time could no \
    make than first been its who now people my made over did down only way find use may water \
    long little very after words called just where most know get through back much before go \
    good new write our used me man too any day same right look think also around another came \
    come work three word must because does part even place well such here take why things help \
    put years different away again off went old number great tell men say small every found \
    still between name should home big give air line set own under read last never us left end \
    along while might next sound below saw something thought both few those always looked show \
    large often together asked house world going want school important until form food keep \
    children feet land side without boy once animals life enough took sometimes four head above \
    kind began almost live page got earth need far hand high year mother light parts country \
    father let night following picture being study second eyes soon times story boys since white \
    days ever paper hard near sentence better best across during today others however sure means \
    knew its try told young miles sun ways thing whole hear example heard several change answer \
    room sea against top turned learn point city play toward five using himself usually tent \
    stove boots trail river camp pack rain winter summer pump pipe leak boiler tap drain repair";

fn vocab() -> Vec<&'static str> {
    VOCAB.split_whitespace().collect()
}

fn prose(rng: &mut Rng, n: usize) -> Vec<String> {
    let v = vocab();
    (0..n).map(|_| v[rng.below(v.len())].to_string()).collect()
}

fn shingles(words: &[String]) -> HashSet<String> {
    words.windows(3).map(|w| w.join(" ")).collect()
}

fn jaccard(a: &[String], b: &[String]) -> f64 {
    let (a, b) = (shingles(a), shingles(b));
    a.intersection(&b).count() as f64 / a.union(&b).count() as f64
}

fn fingerprint(words: &[String]) -> u64 {
    of_text(&words.join(" ")).expect("long enough")
}

/// Pairs of 400-word texts where `per_mille` of the words are replaced: how many of 200 pairs
/// land within the threshold, and their mean share of three-word runs.
fn within_threshold(rng: &mut Rng, per_mille: usize) -> (usize, f64) {
    let mut within = 0;
    let mut shared = 0.0;
    for _ in 0..200 {
        let base = prose(rng, 400);
        let mut other = base.clone();
        for w in &mut other {
            if rng.below(1000) < per_mille {
                *w = format!("changed{}", rng.next());
            }
        }
        shared += jaccard(&base, &other);
        if distance(fingerprint(&base), fingerprint(&other)) <= NEAR_DUPLICATE_BITS {
            within += 1;
        }
    }
    (within, shared / 200.0)
}

/// The threshold sits at about nine in ten three-word runs shared: most pairs that share more
/// are caught, about half at nine in ten, few below that, next to none once a tenth of the
/// words differ (under 60% of the runs shared) and none when half do.
#[test]
fn the_threshold_is_about_ninety_percent_alike() {
    let mut rng = Rng(7);
    let (one, s1) = within_threshold(&mut rng, 10);
    let (two, s2) = within_threshold(&mut rng, 20);
    let (five, s5) = within_threshold(&mut rng, 50);
    let (ten, s10) = within_threshold(&mut rng, 100);
    let (half, _) = within_threshold(&mut rng, 500);
    assert!(s1 > 0.92 && (0.86..0.92).contains(&s2), "{s1} {s2}");
    assert!(s5 < 0.8 && s10 < 0.62, "{s5} {s10}");
    assert!(one >= 130, "1% of words changed: {one} of 200 caught");
    assert!(
        (70..=130).contains(&two),
        "2% of words changed: {two} of 200 caught"
    );
    assert!(five <= 30, "5% of words changed: {five} of 200 caught");
    assert!(ten <= 2, "10% of words changed: {ten} of 200 caught");
    assert_eq!(half, 0, "half the words changed");
}

/// A service page copied per town, as location pages usually are: the town in the heading and
/// a few sentences, its areas in one list, the rest word for word the same.
fn town_page(town: &str, areas: [&str; 3], phone: &str) -> String {
    let [a, b, c] = areas;
    format!(
        "Emergency plumber in {town}. Need a plumber today? Our local team covers {a}, {b}, \
         {c} and the towns around them, around the clock. Call {phone} and a qualified \
         engineer will be with you within the hour. We fix burst pipes, leaking taps, blocked \
         drains, broken boilers and anything else that goes wrong with the water in your home. \
         Every job starts with a fixed price, agreed before we lift a tool, so there are no \
         surprises on the bill. Our engineers carry the common parts in their vans, which means \
         most repairs are finished on the first visit. Why choose us in {town}? We have worked \
         in the area for over fifteen years and know its older houses and newer estates well. \
         All our engineers are fully trained, insured and checked, and every repair comes with \
         a twelve month guarantee on parts and labour. We clean up after ourselves and leave \
         your home as we found it. Boiler servicing and repairs. A yearly service keeps your \
         boiler safe and running well, and spots small faults before they turn into costly \
         breakdowns in the middle of winter. We service and repair all the major makes, and we \
         can fit a new boiler within a day if yours is beyond repair. Blocked drains. Slow \
         sinks, gurgling plugholes and bad smells are signs of a blocked drain. We clear \
         blockages with high pressure jetting and can survey your drains with a camera to find \
         the cause, so it does not come back. Leaks and burst pipes. Turn off the water at the \
         stopcock, then call us. Our nearest engineer will be with you fast, stop the leak, \
         and repair the damaged pipe the same day. Book a plumber in {town} now, or send us a \
         message and we will call you back within ten minutes."
    )
}

const TOWNS: [(&str, [&str; 3], &str); 8] = [
    (
        "Leeds",
        ["Headingley", "Chapel Allerton", "Roundhay"],
        "0113 496 0001",
    ),
    ("York", ["Acomb", "Fulford", "Heworth"], "01904 496 002"),
    ("Bradford", ["Shipley", "Bingley", "Idle"], "01274 496 003"),
    (
        "Wakefield",
        ["Ossett", "Horbury", "Outwood"],
        "01924 496 004",
    ),
    (
        "Harrogate",
        ["Knaresborough", "Pannal", "Starbeck"],
        "01423 496 005",
    ),
    (
        "Halifax",
        ["Sowerby Bridge", "Elland", "Illingworth"],
        "01422 496 006",
    ),
    (
        "Huddersfield",
        ["Lindley", "Marsh", "Almondbury"],
        "01484 496 007",
    ),
    (
        "Doncaster",
        ["Bessacarr", "Bentley", "Armthorpe"],
        "01302 496 008",
    ),
];

#[test]
fn town_pages_from_one_template_are_near_duplicates() {
    let prints: Vec<u64> = TOWNS
        .iter()
        .map(|(t, a, p)| of_text(&town_page(t, *a, p)).expect("about 330 words"))
        .collect();
    let mut distances = Vec::new();
    for (i, a) in prints.iter().enumerate() {
        for b in &prints[i + 1..] {
            distances.push(distance(*a, *b));
        }
    }
    distances.sort_unstable();
    let within = distances
        .iter()
        .filter(|d| **d <= NEAR_DUPLICATE_BITS)
        .count();
    // About 3% of the words differ (the town, its areas, the phone number), so about 85% of
    // the three-word runs are shared: just under the threshold's nine in ten, so a fair share
    // of pairs land inside it and most of the rest just outside.
    assert!(
        within * 3 >= distances.len(),
        "{within} of {} pairs within the threshold",
        distances.len()
    );
    assert!(distances[distances.len() / 2] <= NEAR_DUPLICATE_BITS + 2);
    // What the check reports is pages: most of these have another copy within the threshold.
    // A set of copies is found as a set, even when a few of its pages are not flagged.
    let mut pages = vec![home()];
    for (n, print) in prints.into_iter().enumerate() {
        pages.push(with_print(&format!("/plumber/{n}"), print));
    }
    let flags = flagged(pages);
    let copies_flagged = flags[1..].iter().filter(|f| **f).count();
    assert!(!flags[0] && copies_flagged > TOWNS.len() / 2, "{flags:?}");
}

/// Product pages on one template: the same delivery and returns text (about a fifth of the
/// page), each with its own description. Alike in layout, different in what they say.
#[test]
fn pages_that_share_a_template_block_are_not() {
    let mut rng = Rng(11);
    let shared = prose(&mut rng, 80);
    let pages: Vec<Vec<String>> = (0..30)
        .map(|_| {
            let mut words = prose(&mut rng, 250);
            words.extend(shared.iter().cloned());
            words
        })
        .collect();
    let mut closest = 64;
    for (i, a) in pages.iter().enumerate() {
        for b in &pages[i + 1..] {
            closest = closest.min(distance(fingerprint(a), fingerprint(b)));
        }
    }
    assert!(
        closest > NEAR_DUPLICATE_BITS + 2,
        "closest pair is {closest} bits apart"
    );
}

fn with_print(path: &str, print: u64) -> PageRecord {
    let mut p = pg(path);
    p.fields.content_simhash = Some(print);
    p
}

fn flagged(pages: Vec<PageRecord>) -> Vec<bool> {
    let edges: Vec<(u32, u32)> = (1..pages.len() as u32).map(|i| (0, i)).collect();
    let mut o = out(pages, &edges);
    run_checks(&mut o);
    o.pages
        .iter()
        .map(|p| p.issues.contains(CheckId::NearDuplicate))
        .collect()
}

#[test]
fn pages_within_the_threshold_are_flagged_both_ways() {
    let a = 0x0123_4567_89ab_cdef;
    let near = a ^ 0x3f; // 6 bits from a
    let far = a ^ 0x7f00; // 7 bits from a, 13 from near
    assert_eq!(
        flagged(vec![
            home(),
            with_print("/a", a),
            with_print("/b", near),
            with_print("/c", far),
        ]),
        [false, true, true, false]
    );
}

#[test]
fn exact_copies_are_left_to_content_duplicate() {
    let a = with_print("/a", 42);
    let mut b = with_print("/b", 42);
    b.fields.content_hash = a.fields.content_hash;
    let mut o = out(vec![home(), a, b], &[(0, 1), (0, 2)]);
    run_checks(&mut o);
    for p in &o.pages[1..] {
        assert!(p.issues.contains(CheckId::ContentDuplicate));
        assert!(!p.issues.contains(CheckId::NearDuplicate));
    }
}

#[test]
fn an_exact_copy_still_counts_as_near_a_third_page() {
    let a = with_print("/a", 42);
    let mut b = with_print("/b", 42);
    b.fields.content_hash = a.fields.content_hash;
    let c = with_print("/c", 42 ^ 0b101);
    assert_eq!(flagged(vec![home(), a, b, c]), [false, true, true, true]);
}

#[test]
fn pages_meant_to_be_alike_are_left_out() {
    // One names the other as its canonical (it is canonicalised, so not indexable either).
    let a = with_print("/a", 42);
    let mut b = with_print("/b", 43);
    b.fields.canonical = Some(u("https://e.com/a"));
    b.indexability = Indexability::Canonicalised;
    assert_eq!(flagged(vec![home(), a, b]), [false, false, false]);

    // A self-canonical page whose copy points at it while still served as indexable.
    let a = with_print("/a", 42);
    let mut b = with_print("/b", 43);
    b.fields.canonical = Some(u("https://e.com/a"));
    assert_eq!(flagged(vec![home(), a, b]), [false, false, false]);

    // Language versions that list each other.
    let mut a = with_print("/en/a", 42);
    let mut b = with_print("/en-gb/a", 43);
    a.fields.hreflang.push(("en-gb".into(), b.url.clone()));
    b.fields.hreflang.push(("en".into(), a.url.clone()));
    assert_eq!(flagged(vec![home(), a, b]), [false, false, false]);
}

#[test]
fn only_live_indexable_pages_with_enough_words_count() {
    let mut short = with_print("/short", 43);
    short.fields.word_count = 99;
    let mut noindex = with_print("/noindex", 43);
    noindex.indexability = Indexability::Noindex;
    let mut gone = with_print("/gone", 43);
    gone.status = 404;
    gone.indexability = Indexability::ClientError;
    let mut unprinted = pg("/old");
    unprinted.fields.content_simhash = None;
    assert_eq!(
        flagged(vec![
            home(),
            with_print("/a", 42),
            short,
            noindex,
            gone,
            unprinted
        ]),
        [false; 6]
    );
}

/// 10,000 pages is every pair compared: about 50 million. Far under a second in a release
/// build; the bound is loose for unoptimised test builds on a slow machine.
#[test]
fn ten_thousand_pages_compare_quickly() {
    let mut rng = Rng(3);
    let mut pages = vec![home()];
    for i in 0..10_000 {
        let print = rng.next() << 33 ^ rng.next() << 2 ^ rng.next();
        pages.push(with_print(&format!("/p{i}"), print));
    }
    let started = Instant::now();
    let flags = flagged(pages);
    let took = started.elapsed();
    assert!(took.as_secs() < 30, "took {took:?}");
    assert!(
        flags.iter().filter(|f| **f).count() <= 2,
        "random fingerprints are about 32 bits apart"
    );
}
