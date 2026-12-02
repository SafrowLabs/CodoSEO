//! The two spreadsheet formats every tabular download comes in.
//!
//! - CSV streams: each batch of rows is encoded and sent as one chunk, and every text cell a
//!   spreadsheet would run as a formula gets a leading `'` ([`crate::routes::export::text`]),
//!   the same as the pages export.
//! - XLSX cannot be sent before it is complete, so it is built from at most [`XLSX_MAX_ROWS`]
//!   rows. The worksheet is written in `rust_xlsxwriter`'s constant memory mode: each row goes
//!   to a temporary file as it is written, so memory stays near a few megabytes whatever the row
//!   count, and only the finished, compressed file is held in memory. At most
//!   [`XLSX_AT_ONCE`] are built at a time. Every text cell is written as a string cell, never a
//!   formula or a hyperlink, so `=HYPERLINK(...)` in a page title stays text.

use std::io;

use rust_xlsxwriter::{Format, Workbook, XlsxError};
use tokio::sync::Semaphore;

/// The most data rows a spreadsheet download builds. Measured with a counting allocator, a
/// 50,000 by 22 column workbook peaks at 13 MB in constant memory mode (versus about 290 MB
/// for 50,000 by 12 held in memory), and Excel opens it in seconds. Larger downloads are
/// offered as CSV, which streams.
pub const XLSX_MAX_ROWS: i64 = 50_000;

/// Spreadsheets built at once; the next waits its turn.
const XLSX_AT_ONCE: usize = 2;
static XLSX_SLOTS: Semaphore = Semaphore::const_new(XLSX_AT_ONCE);

/// Excel's limit on one cell's text, in UTF-16 units.
const XLSX_MAX_CELL: usize = 32_767;

/// One cell of a download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cell {
    /// Text from the crawl (titles, URLs, anchors) or a label of ours.
    Text(String),
    Int(i64),
    Empty,
}

impl Cell {
    pub fn text(s: impl Into<String>) -> Cell {
        Cell::Text(s.into())
    }

    /// Text, or an empty cell for `None`.
    pub fn opt(s: Option<&str>) -> Cell {
        s.map_or(Cell::Empty, |s| Cell::Text(s.to_owned()))
    }

    pub fn int(n: impl Into<i64>) -> Cell {
        Cell::Int(n.into())
    }

    /// A number, or an empty cell for `None`.
    pub fn opt_int(n: Option<impl Into<i64>>) -> Cell {
        n.map_or(Cell::Empty, |n| Cell::Int(n.into()))
    }

    pub fn yes_no(b: bool) -> Cell {
        Cell::text(if b { "Yes" } else { "No" })
    }

    /// The cell as CSV text: text a spreadsheet would run as a formula gets a leading `'`.
    fn csv(&self) -> String {
        match self {
            Cell::Text(s) => crate::routes::export::text(Some(s)),
            Cell::Int(n) => n.to_string(),
            Cell::Empty => String::new(),
        }
    }
}

pub type Row = Vec<Cell>;

/// One CSV chunk: the header row first if given, then a record per row.
pub fn csv_chunk(header: Option<&[String]>, rows: &[Row]) -> Result<Vec<u8>, io::Error> {
    let mut w = csv::WriterBuilder::new()
        .flexible(false)
        .from_writer(Vec::with_capacity(rows.len() * 256 + 256));
    if let Some(h) = header {
        w.write_record(h).map_err(io::Error::other)?;
    }
    for r in rows {
        w.write_record(r.iter().map(Cell::csv))
            .map_err(io::Error::other)?;
    }
    w.into_inner().map_err(|e| e.into_error())
}

/// A workbook being filled, one sheet, header row first.
pub struct Sheet {
    book: Workbook,
    row: u32,
    /// Holds one of [`XLSX_SLOTS`] until dropped.
    _slot: tokio::sync::SemaphorePermit<'static>,
}

impl Sheet {
    /// Waits for a free slot, then starts a workbook with `header` as its bold, frozen top row.
    pub async fn start(header: &[String]) -> Result<Sheet, XlsxError> {
        let slot = XLSX_SLOTS
            .acquire()
            .await
            .expect("the semaphore is never closed");
        let mut book = Workbook::new();
        let bold = Format::new().set_bold();
        let ws = book.add_worksheet_with_constant_memory()?;
        ws.set_name("Export")?;
        ws.set_freeze_panes(1, 0)?;
        for (c, h) in header.iter().enumerate() {
            ws.set_column_width(col(c), width(h))?;
            ws.write_string_with_format(0, col(c), h, &bold)?;
        }
        Ok(Sheet {
            book,
            row: 1,
            _slot: slot,
        })
    }

    /// Writes rows below the last. Text goes in as string cells only.
    pub fn write(&mut self, rows: &[Row]) -> Result<(), XlsxError> {
        let ws = self
            .book
            .worksheet_from_index(0)
            .expect("the sheet was added in start");
        for r in rows {
            for (c, cell) in r.iter().enumerate() {
                match cell {
                    Cell::Text(s) => {
                        ws.write_string(self.row, col(c), fit(s))?;
                    }
                    Cell::Int(n) => {
                        ws.write_number(self.row, col(c), *n as f64)?;
                    }
                    Cell::Empty => {}
                }
            }
            self.row += 1;
        }
        Ok(())
    }

    /// The finished file. The compression runs off the async workers.
    pub async fn finish(self) -> Result<Vec<u8>, XlsxError> {
        let slot = self._slot;
        let mut book = self.book;
        let bytes = tokio::task::spawn_blocking(move || book.save_to_buffer())
            .await
            .map_err(|e| XlsxError::IoError(io::Error::other(e)))?;
        drop(slot);
        bytes
    }

    /// Data rows written so far.
    pub fn rows(&self) -> i64 {
        i64::from(self.row) - 1
    }
}

/// A column's width in characters, from its header: wide for addresses and text.
fn width(header: &str) -> f64 {
    let h = header.to_ascii_lowercase();
    let wide = [
        "url",
        "address",
        "page",
        "linked from",
        "title",
        "text",
        "fix",
        "description",
        "links to",
        "redirects to",
        "target",
        "source",
        "canonical",
        "chain",
        "h1",
        "h2",
    ];
    if wide.iter().any(|w| h.contains(w)) {
        48.0
    } else {
        (header.chars().count() as f64 + 2.0).max(10.0)
    }
}

fn col(c: usize) -> u16 {
    u16::try_from(c).unwrap_or(u16::MAX)
}

/// `s` cut to what one Excel cell holds.
fn fit(s: &str) -> &str {
    let mut units = 0;
    for (i, ch) in s.char_indices() {
        units += ch.len_utf16();
        if units > XLSX_MAX_CELL {
            return &s[..i];
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_cells_are_neutralised_and_quoted() {
        let rows = vec![vec![
            Cell::text("=HYPERLINK(\"https://evil.example\")"),
            Cell::text("a, \"b\"\nc"),
            Cell::int(-5),
            Cell::Empty,
            Cell::text("+1"),
            Cell::text("@x"),
            Cell::text("\tx"),
        ]];
        let header: Vec<String> = ["A", "B", "C", "D", "E", "F", "G"]
            .map(String::from)
            .to_vec();
        let out = String::from_utf8(csv_chunk(Some(&header), &rows).unwrap()).unwrap();
        let mut rdr = csv::Reader::from_reader(out.as_bytes());
        let rec = rdr.records().next().unwrap().unwrap();
        assert_eq!(&rec[0], "'=HYPERLINK(\"https://evil.example\")");
        assert_eq!(&rec[1], "a, \"b\"\nc");
        // A number of ours is a number, not text to neutralise.
        assert_eq!(&rec[2], "-5");
        assert_eq!(&rec[3], "");
        assert_eq!(&rec[4], "'+1");
        assert_eq!(&rec[5], "'@x");
        assert_eq!(&rec[6], "'\tx");
    }

    #[test]
    fn long_text_is_cut_to_one_cell() {
        let long = "é".repeat(40_000);
        assert_eq!(fit(&long).chars().count(), XLSX_MAX_CELL);
        let wide = "😀".repeat(20_000);
        assert_eq!(fit(&wide).chars().count(), XLSX_MAX_CELL / 2);
        assert_eq!(fit("short"), "short");
    }
}
