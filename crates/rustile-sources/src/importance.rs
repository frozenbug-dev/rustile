//! Nominatim's Wikipedia importance file.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

use flate2::bufread::MultiGzDecoder;

const HEADER: &str = "language\ttype\ttitle\timportance\twikidata_id";

/// Reads `(Wikidata item number, importance 0..=1)` of every article in `path`, gzipped or not. An
/// item repeats for each language that has an article.
pub fn read_importance(path: &Path) -> io::Result<Vec<(u32, f32)>> {
    let mut file = BufReader::with_capacity(1 << 20, File::open(path)?);
    if file.fill_buf()?.starts_with(&[0x1f, 0x8b]) {
        parse(BufReader::with_capacity(1 << 20, MultiGzDecoder::new(file)))
    } else {
        parse(file)
    }
}

fn parse(mut input: BufReader<impl Read>) -> io::Result<Vec<(u32, f32)>> {
    // Bytes, not strings: checking the UTF-8 of 19 million titles is not free.
    let mut line = Vec::new();
    input.read_until(b'\n', &mut line)?;
    if line.trim_ascii_end() != HEADER.as_bytes() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a Wikipedia importance file: unexpected header",
        ));
    }
    let mut entries = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            return Ok(entries);
        }
        entries.extend(article(line.trim_ascii_end()));
    }
}

/// The item and importance of an article's line. Redirects (type `r`) repeat their target's.
fn article(line: &[u8]) -> Option<(u32, f32)> {
    let mut columns = line.split(|&b| b == b'\t');
    let kind = columns.nth(1)?;
    let importance = columns.nth(1)?;
    let item = columns.next()?.strip_prefix(b"Q")?;
    if kind != b"a" {
        return None;
    }
    let number = |bytes| std::str::from_utf8(bytes).ok();
    Some((
        number(item)?.parse().ok()?,
        number(importance)?.parse().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_articles_and_skips_redirects() {
        let text = format!(
            "{HEADER}\nen\ta\tEiffel_Tower\t0.62\tQ243\nen\tr\tTour_Eiffel\t0.62\tQ243\n\
             ro\ta\tTurnul_Eiffel\t0.5\tQ243\nen\ta\tNo_item\t0.1\t\n"
        );
        let entries = parse(BufReader::new(text.as_bytes())).unwrap();
        assert_eq!(entries, [(243, 0.62), (243, 0.5)]);
        assert!(parse(BufReader::new(&b"<html>"[..])).is_err());
    }
}
