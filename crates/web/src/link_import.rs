//! Reading a file of links to a site: Google Search Console's external links export ("Latest
//! links", up to 100,000 rows, as a .csv or a .zip holding one) or any table with one linking page
//! a row. Then choosing which of its pages to open ([`pick`]).
//!
//! The file is read as it arrives and never kept: only the addresses are, up to [`KEEP`] and one
//! more for each new site, so a file of any size costs little memory. A heading in any language is
//! just a row without an address.

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};

use axum::extract::multipart::{Field, MultipartError};
use axum::http::StatusCode;
use codoseo_core::url::{MAX_URL_LEN, normalize, url_hash};
use codoseo_crawler::backlinks::site_scope;
use codoseo_crawler::scope::SiteScope;
use tokio::sync::Semaphore;
use url::Url;

use crate::config::Mode;
use crate::routes::sites::check_public_target;

/// The largest file read, and the most text taken out of a .zip.
pub const MAX_FILE_BYTES: usize = 20 * 1024 * 1024;
/// The largest .zip, which has to be held whole.
const MAX_ZIP_BYTES: usize = 5 * 1024 * 1024;
/// Zip files held at once by this process.
static ZIPS: Semaphore = Semaphore::const_new(4);
/// Rows read; the rest are left (Search Console exports at most 100,000).
const MAX_ROWS: usize = 200_000;
/// Addresses kept; past it only the first of each new site.
const KEEP: usize = 20_000;
/// A longer line is no row of links.
const MAX_LINE: usize = 16 * 1024;

const NOT_A_TABLE: &str = "That file isn't a .csv file. In Search Console choose Download CSV. In \
     Google Sheets or Excel, download or save it as comma-separated values (.csv).";

fn too_big() -> String {
    format!("The file is over {} MB.", MAX_FILE_BYTES / 1024 / 1024)
}

/// Why an upload stopped: it is over the limit, or the connection broke off.
pub fn upload_error(e: &MultipartError) -> String {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        too_big()
    } else {
        "The upload didn't arrive whole. Please try again.".to_owned()
    }
}

/// The addresses in a file.
#[derive(Debug, Default)]
pub struct Links {
    /// In the file's order, each once.
    pub urls: Vec<Url>,
    /// Different addresses in the file, the ones not kept included.
    pub listed: usize,
    /// Rows that name a site and no page (`example.com`).
    pub bare: usize,
}

/// Collects addresses line by line.
struct Table {
    /// The site itself, when known: in a row that names both, the other page is the linking one.
    own: Option<SiteScope>,
    links: Links,
    seen: HashSet<u64>,
    hosts: HashSet<String>,
    rows: usize,
    /// What separates the cells, told by the first row.
    comma: Option<char>,
    partial: Vec<u8>,
    /// The line being read is past [`MAX_LINE`]: skipped to its end.
    skipping: bool,
}

impl Table {
    fn new(site: Option<&Url>) -> Table {
        Table {
            own: site.map(site_scope),
            links: Links::default(),
            seen: HashSet::new(),
            hosts: HashSet::new(),
            rows: 0,
            comma: None,
            partial: Vec::new(),
            skipping: false,
        }
    }

    /// Takes the next bytes of the file. An error when they are not text.
    fn push(&mut self, chunk: &[u8]) -> Result<(), String> {
        if chunk.contains(&0) {
            return Err(NOT_A_TABLE.to_owned());
        }
        for piece in chunk.split_inclusive(|b| matches!(b, b'\n' | b'\r')) {
            let ends = matches!(piece.last(), Some(b'\n' | b'\r'));
            if !self.skipping {
                if self.partial.len() + piece.len() > MAX_LINE {
                    self.partial.clear();
                    self.skipping = true;
                } else {
                    self.partial.extend_from_slice(piece);
                }
            }
            if ends {
                self.end_line();
            }
        }
        Ok(())
    }

    fn end_line(&mut self) {
        let line = std::mem::take(&mut self.partial);
        if !std::mem::take(&mut self.skipping)
            && let Ok(text) = std::str::from_utf8(&line)
        {
            self.row(text.trim_start_matches('\u{feff}').trim());
        }
        // Reuse the buffer.
        self.partial = line;
        self.partial.clear();
    }

    fn row(&mut self, line: &str) {
        if line.is_empty() || self.rows >= MAX_ROWS {
            return;
        }
        self.rows += 1;
        let comma = *self.comma.get_or_insert_with(|| {
            ['\t', ',', ';']
                .into_iter()
                .find(|c| line.contains(*c))
                .unwrap_or(',')
        });
        let cells = cells(line, comma);
        let is_own = |u: &Url| self.own.as_ref().is_some_and(|s| s.is_internal(u));
        let mut pages: Vec<Url> = cells.iter().filter_map(|c| page_address(c)).collect();
        if !pages.is_empty() {
            let i = pages.iter().position(|u| !is_own(u)).unwrap_or(0);
            self.keep(pages.swap_remove(i));
        } else if cells.first().is_some_and(|c| looks_like_host(c)) {
            self.links.bare += 1;
        }
    }

    fn keep(&mut self, url: Url) {
        if !self.seen.insert(url_hash(&url)) {
            return;
        }
        self.links.listed += 1;
        let new_site = self.hosts.insert(site_key(&url));
        if new_site || self.links.urls.len() < KEEP {
            self.links.urls.push(url);
        }
    }

    fn finish(mut self) -> Links {
        self.end_line();
        self.links
    }
}

/// A row's cells, unquoted as CSV quotes them.
fn cells(line: &str, comma: char) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        let cell = out.last_mut().expect("there is always a cell");
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            c if c == comma && !quoted => out.push(String::new()),
            c => cell.push(c),
        }
    }
    out
}

/// `example.com`: letters, digits, dots and dashes, ending in a name.
fn looks_like_host(cell: &str) -> bool {
    let cell = cell.trim();
    cell.rsplit_once('.').is_some_and(|(name, tld)| {
        !name.is_empty() && tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic())
    }) && cell
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-'))
}

/// A cell that is a page's address: with its scheme, or a host and a path.
fn page_address(cell: &str) -> Option<Url> {
    let cell = cell.trim();
    let lower = cell.get(..8).unwrap_or(cell).to_ascii_lowercase();
    let full = if lower.starts_with("http://") || lower.starts_with("https://") {
        cell.to_owned()
    } else {
        let (host, _) = cell.split_once('/')?;
        looks_like_host(host).then(|| format!("https://{cell}"))?
    };
    let url = Url::parse(&full).ok().and_then(|u| normalize(&u, &full))?;
    (url.as_str().len() <= MAX_URL_LEN && url.username().is_empty() && url.password().is_none())
        .then_some(url)
}

/// `www.example.com` and `example.com` are one site.
fn site_key(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

/// Reads an uploaded file of links to `site`. The error is a sentence for the person who sent it.
pub async fn read(field: &mut Field<'_>, site: Option<&Url>) -> Result<Links, String> {
    let mut table = Table::new(site);
    let mut zip: Option<Vec<u8>> = None;
    let mut slot = None;
    let mut total = 0;
    while let Some(chunk) = field.chunk().await.map_err(|e| upload_error(&e))? {
        if total == 0 && chunk.starts_with(b"PK\x03\x04") {
            slot = Some(ZIPS.acquire().await.map_err(|_| too_big())?);
            zip = Some(Vec::new());
        }
        total += chunk.len();
        if total > MAX_FILE_BYTES {
            return Err(too_big());
        }
        match &mut zip {
            Some(held) if held.len() + chunk.len() > MAX_ZIP_BYTES => {
                return Err(
                    "The .zip file is too large. Unzip it and upload the .csv file \
                            inside."
                        .to_owned(),
                );
            }
            Some(held) => held.extend_from_slice(&chunk),
            None => table.push(&chunk)?,
        }
    }
    let Some(held) = zip else {
        return Ok(table.finish());
    };
    let links = tokio::task::spawn_blocking(move || read_zip(held, table))
        .await
        .map_err(|_| "The .zip file could not be read.".to_owned())?;
    drop(slot);
    links
}

/// The rows of every .csv in a .zip.
fn read_zip(bytes: Vec<u8>, mut table: Table) -> Result<Links, String> {
    let unreadable = |_| "The .zip file could not be read. Unzip it and upload the .csv file.";
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(unreadable)?;
    let mut left = MAX_FILE_BYTES;
    let mut any = false;
    for i in 0..zip.len().min(50) {
        let mut entry = zip.by_index(i).map_err(unreadable)?;
        let name = entry
            .name()
            .map(|n| n.to_ascii_lowercase())
            .unwrap_or_default();
        if !(name.ends_with(".csv") || name.ends_with(".txt")) {
            continue;
        }
        any = true;
        // A new file starts with its own heading, and may be separated another way.
        table.comma = None;
        let mut buf = vec![0; 64 * 1024];
        loop {
            let n = entry
                .read(&mut buf)
                .map_err(|_| "The .zip file could not be read.".to_owned())?;
            if n == 0 {
                break;
            }
            left = left.checked_sub(n).ok_or_else(too_big)?;
            table.push(&buf[..n])?;
        }
        table.end_line();
    }
    if any {
        Ok(table.finish())
    } else {
        // An Excel workbook is a .zip too.
        Err(NOT_A_TABLE.to_owned())
    }
}

/// The pages chosen from a file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pick {
    pub urls: Vec<Url>,
    /// Different sites among `urls`.
    pub sites: usize,
    /// Pages of the file that could have been chosen: not the site's own, private or known.
    pub usable: usize,
}

/// Chooses up to `room` pages: one from each site first, in the file's order (Search Console lists
/// the newest links first), sites with no page in `known` before the others, then a second from
/// each, and so on. The site's own pages, `known` ones and, in the cloud, private addresses are
/// passed over.
pub fn pick(links: &Links, site: &Url, known: &[Url], room: usize, mode: Mode) -> Pick {
    let scope = site_scope(site);
    let have: HashSet<u64> = known.iter().map(url_hash).collect();
    let watched: HashSet<String> = known.iter().map(site_key).collect();
    let mut order: Vec<(String, Vec<&Url>)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut usable = 0;
    for url in &links.urls {
        if scope.is_internal(url)
            || have.contains(&url_hash(url))
            || mode == Mode::Cloud && check_public_target(url).is_err()
        {
            continue;
        }
        usable += 1;
        let key = site_key(url);
        let i = *at.entry(key.clone()).or_insert_with(|| {
            order.push((key, Vec::new()));
            order.len() - 1
        });
        order[i].1.push(url);
    }
    // Stable: the file's order stays within each half.
    order.sort_by_key(|(key, _)| watched.contains(key));
    let deepest = order.iter().map(|(_, u)| u.len()).max().unwrap_or(0);
    let urls: Vec<Url> = (0..deepest)
        .flat_map(|round| order.iter().filter_map(move |(_, u)| u.get(round).copied()))
        .take(room)
        .cloned()
        .collect();
    let sites = urls.iter().map(site_key).collect::<HashSet<_>>().len();
    Pick {
        urls,
        sites,
        usable,
    }
}

/// Why nothing could be chosen from a file, in the words of what was probably exported.
pub fn nothing_usable(links: &Links, site: &Url) -> String {
    let scope = site_scope(site);
    if links.urls.is_empty() && links.bare > 0 {
        "That file names sites, not pages, like Search Console's Top linking sites table. Go back \
         to the Links report, click Export external links and choose Latest links."
            .to_owned()
    } else if !links.urls.is_empty() && links.urls.iter().all(|u| scope.is_internal(u)) {
        "That file lists pages of your own site, like Search Console's Top linked pages table. Go \
         back to the Links report, click Export external links and choose Latest links."
            .to_owned()
    } else if links.urls.is_empty() {
        "There is no page address in that file.".to_owned()
    } else {
        "Every page in that file is already on your list.".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> Links {
        let mut t = Table::new(Some(&site()));
        // In odd pieces, as an upload arrives.
        for chunk in text.as_bytes().chunks(7) {
            t.push(chunk).unwrap();
        }
        t.finish()
    }

    fn strs(urls: &[Url]) -> Vec<&str> {
        urls.iter().map(Url::as_str).collect()
    }

    fn site() -> Url {
        Url::parse("https://www.shop.test/").unwrap()
    }

    #[test]
    fn an_export_is_read_whatever_its_language_quotes_and_separator() {
        let want = ["https://a.example.org/1", "https://b.example.org/x,y"];
        for text in [
            "Linking page,Last crawled\nhttps://a.example.org/1,2026-12-01\n\"https://b.example.org/x,y\",2026-11-30\n",
            "\u{feff}Verweisende Seite;Zuletzt gecrawlt\r\nhttps://a.example.org/1;2026-12-01\r\n\"https://b.example.org/x,y\";2026-11-30",
            "Target\tSource\nhttps://shop.test/\thttps://a.example.org/1\nhome\thttps://b.example.org/x,y",
        ] {
            let l = table(text);
            assert_eq!(strs(&l.urls), want, "{text:?}");
            assert_eq!((l.listed, l.bare), (2, 0));
        }
    }

    #[test]
    fn repeats_count_once_and_a_huge_line_is_skipped() {
        let l = table(&format!(
            "https://a.example.org/1\nhttps://a.example.org/1#top\n{}\nblog.example.net/post\nftp://x.test/\n",
            "x".repeat(MAX_LINE * 2)
        ));
        assert_eq!(
            strs(&l.urls),
            ["https://a.example.org/1", "https://blog.example.net/post"]
        );
    }

    #[test]
    fn binary_files_are_refused_with_what_to_do() {
        let e = Table::new(None).push(b"\xd0\xcf\x11\xe0\0\0").unwrap_err();
        assert!(e.contains("Download CSV"));
    }

    #[test]
    fn a_big_export_keeps_a_page_of_every_site() {
        let mut text = String::new();
        for i in 0..KEEP + 500 {
            text.push_str(&format!("https://big.example.org/{i},2026-12-01\n"));
        }
        text.push_str("https://small.example.net/last,2020-01-01\n");
        let l = table(&text);
        assert_eq!(l.listed, KEEP + 501);
        assert_eq!(l.urls.len(), KEEP + 1);
        let p = pick(&l, &site(), &[], 3, Mode::Cloud);
        assert_eq!(
            strs(&p.urls),
            [
                "https://big.example.org/0",
                "https://small.example.net/last",
                "https://big.example.org/1"
            ]
        );
        assert_eq!(p.sites, 2);
    }

    #[test]
    fn new_sites_come_first_and_known_own_and_private_pages_never() {
        let l = table(
            "https://a.example.org/1\nhttps://www.a.example.org/2\nhttps://b.example.org/1\n\
             https://shop.test/own\nhttps://blog.shop.test/own\nhttp://10.0.0.1/x\n\
             https://c.example.org/1\nhttps://c.example.org/2\n",
        );
        let known = [Url::parse("https://a.example.org/1").unwrap()];
        let p = pick(&l, &site(), &known, 10, Mode::Cloud);
        assert_eq!(
            strs(&p.urls),
            [
                "https://b.example.org/1",
                "https://c.example.org/1",
                "https://www.a.example.org/2",
                "https://c.example.org/2"
            ]
        );
        assert_eq!((p.sites, p.usable), (3, 4));
        // A self-hosted copy may watch its own network.
        assert_eq!(pick(&l, &site(), &known, 10, Mode::SelfHost).usable, 5);
        assert!(pick(&l, &site(), &known, 0, Mode::Cloud).urls.is_empty());
    }

    #[test]
    fn the_wrong_table_is_named() {
        let sites = table("Site,Linking pages\ngithub.com,120\nexample.org,3\n");
        assert_eq!(sites.bare, 2);
        assert!(nothing_usable(&sites, &site()).contains("Top linking sites"));
        let own = table("Target page,Incoming links\nhttps://shop.test/,40\n");
        assert!(nothing_usable(&own, &site()).contains("Top linked pages"));
        let none = table("hello\nworld\n");
        assert!(nothing_usable(&none, &site()).contains("no page address"));
    }

    fn zipped(files: &[(&str, &str)]) -> Vec<u8> {
        use std::io::Write as _;
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, text) in files {
            z.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(text.as_bytes()).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    #[test]
    fn a_zip_is_read_and_a_workbook_is_not() {
        let l = read_zip(
            zipped(&[
                (
                    "Latest links.csv",
                    "Linking page,Last crawled\nhttps://a.example.org/1,x",
                ),
                ("Filters.csv", "Filter,Value\n"),
            ]),
            Table::new(None),
        )
        .unwrap();
        assert_eq!(strs(&l.urls), ["https://a.example.org/1"]);
        let e = read_zip(zipped(&[("xl/workbook.xml", "<x/>")]), Table::new(None)).unwrap_err();
        assert!(e.contains(".csv"));
        assert!(read_zip(b"PK\x03\x04junk".to_vec(), Table::new(None)).is_err());
    }

    #[test]
    fn a_zip_that_unpacks_past_the_limit_is_stopped() {
        let row = "https://a.example.org/1\n";
        let text = row.repeat(MAX_FILE_BYTES / row.len() + 10);
        let bytes = zipped(&[("a.csv", &text)]);
        assert!(bytes.len() < MAX_ZIP_BYTES);
        assert_eq!(read_zip(bytes, Table::new(None)).unwrap_err(), too_big());
    }
}
