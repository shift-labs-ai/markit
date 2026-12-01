//! Running header/footer detection and removal.
//!
//! Many PDFs have repeated text at the top or bottom of every page:
//! document titles, chapter names, page numbers, copyright notices.
//! These pollute the markdown output as false headings or noise.
//!
//! Algorithm:
//!   1. For each page, bucket text boxes by Y position (top/bottom zones)
//!   2. Collect the text content at each zone across all pages
//!   3. Text appearing on >20% of pages OR 8+ consecutive pages is a
//!      running header/footer
//!   4. Remove matching text boxes before further processing, sparing
//!      text that repeats because it is a cell of a ruled table running
//!      over several pages

use std::collections::{HashMap, HashSet};

use super::types::{PageContent, TextBox};

/// Minimum number of pages to enable header/footer detection.
const MIN_PAGES: usize = 5;

/// Fraction of page height treated as each running-margin zone.
const MARGIN_ZONE_RATIO: f64 = 0.12;

fn in_margin_zone(mid_y: f64, page_height: f64) -> bool {
    let margin = page_height * MARGIN_ZONE_RATIO;
    mid_y >= page_height - margin || mid_y <= margin
}

/// Minimum consecutive pages a text must appear on to be considered a
/// running header/footer.
const MIN_CONSECUTIVE_PAGES: usize = 8;

/// Detect and remove running headers and footers from all pages.
/// Mutates the pages slice in place, removing header/footer text boxes.
pub fn strip_headers_footers(pages: &mut [PageContent]) {
    if pages.len() < MIN_PAGES {
        return;
    }

    // Step 1: Build per-page zone text sets
    let mut page_zone_texts: Vec<HashSet<String>> = Vec::with_capacity(pages.len());

    for page in pages.iter() {
        let mut zone_texts: HashSet<String> = HashSet::new();
        for tb in &page.text_boxes {
            let mid_y = (tb.bounds.top + tb.bounds.bottom) / 2.0;
            if in_margin_zone(mid_y, page.page_height) {
                let key = normalize_whitespace(tb.text.trim());
                if !key.is_empty() {
                    zone_texts.insert(key);
                }
            }
        }
        page_zone_texts.push(zone_texts);
    }

    // Step 2: Collect all unique zone texts
    let mut all_texts: HashSet<String> = HashSet::new();
    for zts in &page_zone_texts {
        for t in zts {
            all_texts.insert(t.clone());
        }
    }

    // Step 3: Count global frequency AND longest consecutive run
    let mut global_count: HashMap<&str, usize> = HashMap::new();
    let mut max_consecutive: HashMap<&str, usize> = HashMap::new();

    for text in &all_texts {
        let mut total: usize = 0;
        let mut consecutive: usize = 0;
        let mut max_run: usize = 0;

        for zts in &page_zone_texts {
            if zts.contains(text.as_str()) {
                total += 1;
                consecutive += 1;
                if consecutive > max_run {
                    max_run = consecutive;
                }
            } else {
                consecutive = 0;
            }
        }

        global_count.insert(text.as_str(), total);
        max_consecutive.insert(text.as_str(), max_run);
    }

    // Step 4: Identify running headers/footers
    let global_threshold = 3_usize.max(pages.len() / 5); // floor(len * 0.2)
    let mut repeated_texts: HashSet<&str> = HashSet::new();

    for text in &all_texts {
        let gc = global_count.get(text.as_str()).copied().unwrap_or(0);
        let mc = max_consecutive.get(text.as_str()).copied().unwrap_or(0);

        if gc >= global_threshold {
            repeated_texts.insert(text.as_str());
            continue;
        }

        if mc >= MIN_CONSECUTIVE_PAGES {
            repeated_texts.insert(text.as_str());
        }
    }

    if repeated_texts.is_empty() {
        return;
    }

    // A repeated text is table content, not chrome, when nearly every
    // time it turns up in the margin zone it is a cell of a ruled row.
    // One page where a running header happens to sit over a ruled form
    // does not make it a cell.
    let page_cells: Vec<HashSet<usize>> = pages
        .iter()
        .map(|page| ruled_row_cells(page, &repeated_texts))
        .collect();
    let mut cell_pages: HashMap<String, usize> = HashMap::new();
    for (page, cells) in pages.iter().zip(&page_cells) {
        let texts: HashSet<String> = cells
            .iter()
            .map(|&i| normalize_whitespace(page.text_boxes[i].text.trim()))
            .collect();
        for text in texts {
            *cell_pages.entry(text).or_insert(0) += 1;
        }
    }
    let is_table_content = |text: &str| {
        let as_cell = cell_pages.get(text).copied().unwrap_or(0);
        let in_zone = global_count.get(text).copied().unwrap_or(0);
        as_cell as f64 >= MIN_CELL_PAGE_SHARE * in_zone as f64
    };

    // Step 5: Remove matching text boxes from each page
    for (page, cells) in pages.iter_mut().zip(&page_cells) {
        let page_height = page.page_height;
        let mut index = 0;
        page.text_boxes.retain(|tb| {
            let is_cell = cells.contains(&index);
            index += 1;
            let mid_y = (tb.bounds.top + tb.bounds.bottom) / 2.0;
            if !in_margin_zone(mid_y, page_height) {
                return true;
            }

            let normalized = normalize_whitespace(tb.text.trim());
            !repeated_texts.contains(normalized.as_str())
                || (is_cell && is_table_content(&normalized))
        });
    }
}

/// Share of the pages carrying a repeated text in the margin zone on
/// which it must be a ruled-row cell to count as table content.
const MIN_CELL_PAGE_SHARE: f64 = 0.8;

/// How far from a cell its own row rule may lie, in cell heights.
const ROW_RULE_REACH: f64 = 1.5;

/// Tallest row, in cell heights, between a cell's rule and the next.
const MAX_ROW_PITCH: f64 = 4.0;

/// Indices of this page's boxes that repeat in the margin zone across
/// pages yet are, here, cells of a ruled table row rather than running
/// chrome. A long table that continues over several pages puts the same
/// label ("Charges", "Total") in the top or bottom row again and again.
///
/// Never a box that itself reads as chrome (a date, a page label).
/// Otherwise both pieces of evidence are required:
///   - the box shares its line with a box that is neither repeated nor
///     chrome (the row's value); a running header's companions are the
///     page number, a date, or another repeated box;
///   - two row rules lie on one side of the box, both spanning it, the
///     first hard against it and a line of text between the two: the
///     box's row and the next one are both ruled.
fn ruled_row_cells(page: &PageContent, repeated: &HashSet<&str>) -> HashSet<usize> {
    let mut cells = HashSet::new();
    if page.segments.len() < 2 {
        return cells;
    }
    let boxes = &page.text_boxes;
    let mid = |tb: &TextBox| (tb.bounds.top + tb.bounds.bottom) / 2.0;
    let height = |tb: &TextBox| (tb.bounds.top - tb.bounds.bottom).abs().max(0.5);
    let is_repeated =
        |tb: &TextBox| repeated.contains(normalize_whitespace(tb.text.trim()).as_str());

    for (i, tb) in boxes.iter().enumerate() {
        if !in_margin_zone(mid(tb), page.page_height)
            || !is_repeated(tb)
            || matches_chrome_pattern(tb.text.trim())
        {
            continue;
        }
        let h = height(tb);
        let has_value = boxes.iter().enumerate().any(|(j, other)| {
            let text = other.text.trim();
            j != i
                && (mid(other) - mid(tb)).abs() <= 0.5 * h.min(height(other))
                && !text.is_empty()
                && !is_repeated(other)
                && !matches_chrome_pattern(text)
        });
        if !has_value {
            continue;
        }

        // Horizontal rules spanning the box, as (y, x_min, x_max).
        let rules: Vec<(f64, f64, f64)> = page
            .segments
            .iter()
            .filter(|s| s.is_horizontal())
            .map(|s| (s.y1, s.x1.min(s.x2), s.x1.max(s.x2)))
            .filter(|&(_, x0, x1)| x0 <= tb.bounds.left + 1.0 && x1 >= tb.bounds.right - 1.0)
            .collect();
        let ruled_on = |below: bool| -> bool {
            // Distance outward from the box's edge on that side.
            let outward = |y: f64| {
                if below {
                    tb.bounds.bottom - y
                } else {
                    y - tb.bounds.top
                }
            };
            // The rules on that side, nearest first. A rule drawn
            // through the edge of the glyph box still belongs to the row.
            let mut side: Vec<(f64, f64, f64)> = rules
                .iter()
                .map(|&(y, x0, x1)| (outward(y), x0, x1))
                .filter(|&(d, _, _)| d >= -0.5 * h)
                .collect();
            side.sort_by(|a, b| a.0.total_cmp(&b.0));
            let Some(&(own, _, _)) = side.first().filter(|r| r.0 <= ROW_RULE_REACH * h) else {
                return false;
            };
            let Some(&(next, x0, x1)) = side
                .iter()
                .find(|r| r.0 > own + 0.5 * h && r.0 - own <= MAX_ROW_PITCH * h)
            else {
                return false;
            };
            // The neighbouring row: a line of text between the two rules.
            boxes.iter().any(|other| {
                let d = outward(mid(other));
                d > own && d < next && other.bounds.right >= x0 && other.bounds.left <= x1
            })
        };
        if ruled_on(true) || ruled_on(false) {
            cells.insert(i);
        }
    }
    cells
}

/// Fewest pages a band line must appear on before repetition counts as
/// evidence that it is a running fixture rather than that page's own
/// content. Deliberately low: two accidental matches are plausible,
/// three at the same margin are not.
const MIN_REPEAT_PAGES: usize = 3;

/// Detect and remove the document's page-number series.
///
/// Printed folios form an arithmetic progression: the number rises by
/// one from page to page at a constant offset from the physical index,
/// because front matter shifts the printed numbering. The progression
/// is the evidence, at any offset. A lone number that happens to equal
/// its physical index proves nothing on its own.
///
/// Runs before the per-page chrome detector so that a real folio is
/// already gone when that detector looks, and a lone number that is NOT
/// part of a series is left alone as content.
pub fn strip_folio_series(pages: &mut [PageContent]) {
    if pages.len() < MIN_PAGES {
        return;
    }

    // (top band?, folio − physical index) → the pages voting for it.
    let mut series: HashMap<(bool, i64), Vec<(usize, String)>> = HashMap::new();
    for (idx, page) in pages.iter().enumerate() {
        if page.page_height <= 0.0 {
            continue;
        }
        for tb in &page.text_boxes {
            let Some(value) = folio_value(&tb.text) else {
                continue;
            };
            let mid_y = (tb.bounds.top + tb.bounds.bottom) / 2.0;
            if !in_margin_zone(mid_y, page.page_height) {
                continue;
            }
            let band_top = mid_y >= page.page_height / 2.0;
            let offset = value - (idx as i64 + 1);
            series
                .entry((band_top, offset))
                .or_default()
                .push((idx, tb.id.clone()));
        }
    }

    // A series qualifies on three consecutive pages — n, n+1, n+2 at one
    // margin is already a progression — or on a fifth of the document,
    // which catches numbering that skips plates and inserts. Either way it
    // needs MIN_REPEAT_PAGES members: on a short document a fifth is one
    // or two pages, and that is a coincidence, not a series.
    let mut strip: HashSet<&str> = HashSet::new();
    for members in series.values() {
        let mut pages_seen: Vec<usize> = members.iter().map(|(idx, _)| *idx).collect();
        pages_seen.sort_unstable();
        pages_seen.dedup();
        let mut run = 1usize;
        let mut longest_run = 1usize;
        for pair in pages_seen.windows(2) {
            run = if pair[1] == pair[0] + 1 { run + 1 } else { 1 };
            longest_run = longest_run.max(run);
        }
        let spans_a_fifth =
            pages_seen.len() >= MIN_REPEAT_PAGES && pages_seen.len() * 5 >= pages.len();
        if longest_run >= MIN_REPEAT_PAGES || spans_a_fifth {
            strip.extend(members.iter().map(|(_, id)| id.as_str()));
        }
    }

    if strip.is_empty() {
        return;
    }
    for page in pages.iter_mut() {
        page.text_boxes.retain(|tb| !strip.contains(tb.id.as_str()));
    }
}

/// How many pages carry each normalized band line, counted over the
/// per-page detector's own band so the census and the detector see the
/// same boxes. One page per line at most: a line repeated twice on the
/// same page is still one page's worth of evidence.
fn band_page_counts(pages: &[PageContent]) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for page in pages {
        let h = page.page_height;
        if h <= 0.0 {
            continue;
        }
        let mut seen: HashSet<String> = HashSet::new();
        for tb in &page.text_boxes {
            if chrome_band(tb, h).is_none() {
                continue;
            }
            let key = normalize_whitespace(tb.text.trim());
            if !key.is_empty() {
                seen.insert(key);
            }
        }
        for key in seen {
            *counts.entry(key).or_insert(0) += 1;
        }
    }
    counts
}

/// Fraction of page height treated as the top/bottom band for the
/// single-page chrome detector. Wider than the repetition band: chrome on
/// a first page can sit a little deeper (e.g. a citation banner above a
/// paper title).
const SP_BAND_RATIO: f64 = 0.15;

/// The per-page detector's band a box sits in: `Some(true)` for the
/// top band, `Some(false)` for the bottom, `None` for the body. The one
/// definition both the detector and `band_page_counts` read, so the
/// census always counts the boxes the detector judges.
fn chrome_band(tb: &TextBox, page_height: f64) -> Option<bool> {
    if tb.bounds.bottom >= page_height * (1.0 - SP_BAND_RATIO) {
        Some(true)
    } else if tb.bounds.top <= page_height * SP_BAND_RATIO {
        Some(false)
    } else {
        None
    }
}

/// Minimum gap, in multiples of the page's body font size, between a
/// chrome candidate and the nearest body-side line. Real chrome is
/// visually separated from content.
const SP_ISOLATION_GAP_RATIO: f64 = 1.0;

/// Chrome candidates longer than this are body prose, never chrome.
const SP_MAX_CHARS: usize = 200;

/// Maximum lines in a strippable chrome group. Running chrome is 1–4
/// short lines; a larger block is a title/abstract and must survive
/// even when a stray page number rides along.
const SP_MAX_GROUP_LINES: usize = 4;

/// Script sentinels (see shared.rs) ride along in extracted text until
/// render. Every signature test reads through them, so a superscript
/// number is the same number to all of them.
fn without_script_sentinels(text: &str) -> std::borrow::Cow<'_, str> {
    if text.chars().any(super::shared::is_script_sentinel) {
        text.chars()
            .filter(|c| !super::shared::is_script_sentinel(*c))
            .collect::<String>()
            .into()
    } else {
        text.into()
    }
}

/// Strip decorative rules and bullets from both ends: banner lines like
/// `||WWW.EXAMPLE.COM` or `- 8 -` carry ornaments that would defeat
/// every prefix/whole-line signature.
fn trim_ornaments(text: &str) -> &str {
    text.trim_matches(|c: char| {
        c.is_whitespace() || "|\u{2022}\u{00b7}\u{25aa}\u{2013}\u{2014}-_=~*".contains(c)
    })
}

/// Does the text match an unambiguous running-chrome signature?
/// URLs/DOIs, journal-banner phrases, copyright marks, `Page N`,
/// standalone page numbers, volume/issue markers, and journal citation
/// lines (year + page range, short). False positives on body prose are
/// the main risk — every branch here must be unambiguous.
pub(crate) fn matches_chrome_pattern(text: &str) -> bool {
    let text = without_script_sentinels(text);
    let t = trim_ornaments(&text);
    if t.is_empty() {
        return false;
    }
    let lower = t.to_lowercase();

    // URL / DOI prefixes — chrome lines are very often a citation URL.
    if lower.contains("http://")
        || lower.contains("https://")
        || lower.starts_with("www.")
        || lower.contains(" www.")
        || lower.contains("doi:")
        || lower.contains("doi.org/")
        || lower.contains("dx.doi.org")
    {
        return true;
    }

    // Common journal-paper banner phrases.
    if lower.contains("please cite this article")
        || lower.contains("contents lists available at")
        || lower.contains("available online at")
        || lower.contains("downloaded from")
    {
        return true;
    }

    // Copyright / trademark chrome.
    if t.contains('\u{a9}') || lower.contains("copyright ") || lower.contains("all rights reserved")
    {
        return true;
    }

    // "Page N" / "Page N of M".
    if let Some(rest) = lower.strip_prefix("page ") {
        if rest.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            return true;
        }
    }

    // Lone page number (≤4 digits) or roman-numeral folio.
    if !t.is_empty() && t.len() <= 4 && t.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if (2..=7).contains(&lower.len()) && is_roman_numeral(&lower) {
        return true;
    }

    // Volume markers ("Vol. 24" / "Volume 81" / "v. 19, n. 1") with a
    // digit later.
    if has_vol_marker(&lower) || has_vn_marker(&lower) {
        return true;
    }

    // Author running heads ("Tao et al.", "Martinez et al. Respiratory
    // Research (2019)") — short lines only.
    if t.len() <= 80 && lower.contains("et al") {
        return true;
    }

    // Journal-cite style: a 4-digit year AND a numeric page range, short
    // enough to plausibly be chrome.
    if t.len() <= 120 && has_year(&lower) && has_digit_range(t) {
        return true;
    }

    // Volume:page citations ("The Astrophysical Journal, 811:51 (9pp)").
    if t.len() <= 120 && has_year(&lower) && has_colon_cite(t) {
        return true;
    }

    // "(1974). 7, 222" reference-style volume/page after a year.
    if t.len() <= 120 && has_paren_year_pages(t) {
        return true;
    }

    // A bare date line ("26 mai 1978", "March 8, 2003").
    if t.len() <= 30 && is_bare_date_line(t) {
        return true;
    }

    false
}

/// `NNN:NN` volume:page marker.
fn has_colon_cite(t: &str) -> bool {
    let b = t.as_bytes();
    for i in 1..b.len().saturating_sub(1) {
        if b[i] == b':' && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit() {
            return true;
        }
    }
    false
}

/// `(19xx)` or `(20xx)` followed by `N, N` volume/pages.
fn has_paren_year_pages(t: &str) -> bool {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\((?:19|20)\d\d\)\.? *\d+, *\d+").unwrap());
    RE.is_match(t)
}

/// `26 mai 1978` / `March 8, 2003` — a whole line that is only a date.
fn is_bare_date_line(t: &str) -> bool {
    static DMY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^\d{1,2}\.? +\p{L}+\.? +(?:19|20)\d\d\.?$").unwrap()
    });
    static MDY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^\p{L}+ +\d{1,2}, +(?:19|20)\d\d\.?$").unwrap()
    });
    DMY.is_match(t) || MDY.is_match(t)
}

/// `vol`/`volume` at a word start followed by `.`, ` ` or `,`, with any
/// digit later.
fn has_vol_marker(lower: &str) -> bool {
    let b = lower.as_bytes();
    for i in 0..b.len().saturating_sub(4) {
        let starts_word = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        if !starts_word || b[i] != b'v' || b[i + 1] != b'o' || b[i + 2] != b'l' {
            continue;
        }
        // Optional "ume" suffix.
        let sep_at = if b[i + 3..].starts_with(b"ume") {
            i + 6
        } else {
            i + 3
        };
        if sep_at < b.len()
            && matches!(b[sep_at], b'.' | b' ' | b',')
            && b[sep_at + 1..].iter().any(u8::is_ascii_digit)
        {
            return true;
        }
    }
    false
}

/// Journal `v. N` / `n. N` abbreviations at a word start.
fn has_vn_marker(lower: &str) -> bool {
    let b = lower.as_bytes();
    for i in 0..b.len().saturating_sub(2) {
        let starts_word = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        if starts_word && matches!(b[i], b'v' | b'n') && b[i + 1] == b'.' {
            let mut j = i + 2;
            if j < b.len() && b[j] == b' ' {
                j += 1;
            }
            if j < b.len() && b[j].is_ascii_digit() {
                return true;
            }
        }
    }
    false
}

/// Strict roman numeral (folio pages: `xvii`, `iv`, `xii`).
fn is_roman_numeral(lower: &str) -> bool {
    if lower.is_empty() || !lower.bytes().all(|b| b"mdclxvi".contains(&b)) {
        return false;
    }
    // Validate with the canonical grammar: thousands, hundreds, tens,
    // units, each segment optional.
    let mut s = lower;
    for _ in 0..3 {
        s = s.strip_prefix('m').unwrap_or(s);
    }
    for (nine, four, five, one) in [
        ("cm", "cd", 'd', 'c'),
        ("xc", "xl", 'l', 'x'),
        ("ix", "iv", 'v', 'i'),
    ] {
        if let Some(rest) = s.strip_prefix(nine).or_else(|| s.strip_prefix(four)) {
            s = rest;
            continue;
        }
        s = s.strip_prefix(five).unwrap_or(s);
        for _ in 0..3 {
            s = s.strip_prefix(one).unwrap_or(s);
        }
    }
    s.is_empty()
}

/// A 19xx/20xx group standing alone as a word.
fn has_year(lower: &str) -> bool {
    let b = lower.as_bytes();
    for i in 0..b.len().saturating_sub(3) {
        let starts_word = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        if !starts_word {
            continue;
        }
        if ((b[i] == b'1' && b[i + 1] == b'9') || (b[i] == b'2' && b[i + 1] == b'0'))
            && b[i + 2].is_ascii_digit()
            && b[i + 3].is_ascii_digit()
        {
            let ends_word = i + 4 >= b.len() || !b[i + 4].is_ascii_alphanumeric();
            if ends_word {
                return true;
            }
        }
    }
    false
}

/// A digits–digits range that is not a `YYYY-MM`/`YYYY-MM-DD` calendar
/// date (a 4-digit 19xx/20xx group followed by a 1-2 digit group is a
/// date, not a page range).
fn has_digit_range(t: &str) -> bool {
    let chars: Vec<char> = t.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < chars.len() && chars[j].is_ascii_digit() {
            j += 1;
        }
        let g1_len = j - i;
        let mut k = j;
        while k < chars.len() && chars[k] == ' ' {
            k += 1;
        }
        if k < chars.len() && matches!(chars[k], '-' | '\u{2013}' | '\u{2014}') {
            let mut m = k + 1;
            while m < chars.len() && chars[m] == ' ' {
                m += 1;
            }
            if m < chars.len() && chars[m].is_ascii_digit() {
                let mut n = m + 1;
                while n < chars.len() && chars[n].is_ascii_digit() {
                    n += 1;
                }
                let g2_len = n - m;
                let g1_is_year = g1_len == 4
                    && ((chars[i] == '1' && chars[i + 1] == '9')
                        || (chars[i] == '2' && chars[i + 1] == '0'));
                if !(g1_is_year && g2_len <= 2) {
                    return true;
                }
                i = n;
                continue;
            }
        }
        i = j;
    }
    false
}

/// Median font size of a page's text boxes — the body-size reference.
fn body_font_size(page: &PageContent) -> f64 {
    let mut sizes: Vec<f64> = page
        .text_boxes
        .iter()
        .map(|tb| tb.font_size)
        .filter(|s| *s > 0.0)
        .collect();
    if sizes.is_empty() {
        return 0.0;
    }
    sizes.sort_by(|a, b| a.total_cmp(b));
    sizes[sizes.len() / 2]
}

/// A standalone page-number line: bare digits or a roman folio.
fn is_lone_folio(text: &str) -> bool {
    folio_value(text).is_some()
}

/// The number a standalone page-number line carries: bare digits (≤4)
/// or a roman folio. `None` for anything else.
fn folio_value(text: &str) -> Option<i64> {
    let text = without_script_sentinels(text);
    let t = trim_ornaments(&text);
    if !t.is_empty() && t.len() <= 4 && t.bytes().all(|b| b.is_ascii_digit()) {
        return t.parse().ok();
    }
    let lower = t.to_lowercase();
    if (1..=7).contains(&lower.len()) && is_roman_numeral(&lower) {
        return Some(roman_value(&lower));
    }
    None
}

/// Value of a validated roman numeral (`is_roman_numeral` first).
fn roman_value(lower: &str) -> i64 {
    let digit = |c: char| match c {
        'm' => 1000,
        'd' => 500,
        'c' => 100,
        'l' => 50,
        'x' => 10,
        'v' => 5,
        _ => 1,
    };
    let chars: Vec<char> = lower.chars().collect();
    let mut total = 0i64;
    for (i, c) in chars.iter().enumerate() {
        let v = digit(*c);
        if chars[i + 1..].iter().any(|next| digit(*next) > v) {
            total -= v;
        } else {
            total += v;
        }
    }
    total
}

/// Edge fraction of page height where extreme-most folios always strip.
const SP_EDGE_RATIO: f64 = 0.1;

/// Does this line carry a chrome signature the per-page detector may act
/// on? A bare number or roman numeral is the weakest signature there is
/// — it is equally a table cell, a list marker, or a code — so once the
/// document is long enough for `strip_folio_series` to rule on page
/// numbers, the shape alone stops licensing a strip here.
fn is_chrome_line(text: &str, series_available: bool) -> bool {
    if series_available && is_lone_folio(text) {
        return false;
    }
    matches_chrome_pattern(text)
}

/// Per-page chrome detection: position + isolation + pattern signature.
///
/// Complements `strip_headers_footers`: the repetition detector needs ≥5
/// pages, so single pages (and inconsistent per-page chrome) slip
/// through. A box is stripped when it sits fully inside the top or
/// bottom band, matches an unambiguous chrome pattern, is short, and is
/// separated from the nearest body-side non-chrome line by at least one
/// body-line height. Titles and headings never match the pattern gate,
/// so they survive regardless of position.
///
/// **Position alone never proves chrome.** Where the document is long
/// enough to supply cross-page evidence, two further gates apply, and
/// both exist because a page that opens or closes tight against its
/// margin chains its own first or last lines into the chrome group:
///
///   1. A bare number stops counting as a chrome signature —
///      `strip_folio_series` owns page numbers there, and a lone digit
///      is otherwise indistinguishable from a table cell or a code.
///   2. A group holding a line that carries no chrome signature of its
///      own and appears on fewer than `MIN_REPEAT_PAGES` pages is that
///      page's content and survives whole. Keeping a stray banner is a
///      blemish; deleting a page's opening line is data loss.
///
/// Coordinates are PDF user space: Y grows upward, `bounds.top` is the
/// numerically larger edge.
pub fn strip_single_page_chrome(pages: &mut [PageContent]) {
    // Below MIN_PAGES there is no repetition to appeal to, so the
    // signature-and-isolation heuristic stands on its own.
    let band_pages = (pages.len() >= MIN_PAGES).then(|| band_page_counts(pages));

    for page in pages.iter_mut() {
        let h = page.page_height;
        if h <= 0.0 || page.text_boxes.is_empty() {
            continue;
        }
        let body_size = body_font_size(page);
        let required_gap = SP_ISOLATION_GAP_RATIO * if body_size > 0.0 { body_size } else { 10.0 };
        let page_lines = count_lines(page.text_boxes.iter());

        // Band boxes chained into groups: consecutive lines (by Y) whose
        // inter-line gap is below the isolation gap belong together. A
        // running footer is often several lines (citation + page number);
        // one pattern hit licenses the whole group once the GROUP is
        // isolated from the body.
        let mut strip: HashSet<String> = HashSet::new();
        for band_top in [true, false] {
            let mut band_boxes: Vec<&TextBox> = page
                .text_boxes
                .iter()
                .filter(|tb| !tb.text.trim().is_empty() && chrome_band(tb, h) == Some(band_top))
                .collect();
            band_boxes.sort_by(|a, b| b.bounds.top.total_cmp(&a.bounds.top));
            if band_boxes.is_empty() {
                continue;
            }

            // Chain into groups.
            let mut groups: Vec<Vec<&TextBox>> = Vec::new();
            let mut cur: Vec<&TextBox> = vec![band_boxes[0]];
            for tb in band_boxes.iter().skip(1) {
                let prev = cur.last().unwrap();
                let gap = prev.bounds.bottom - tb.bounds.top;
                if gap <= required_gap {
                    cur.push(tb);
                } else {
                    groups.push(std::mem::take(&mut cur));
                    cur.push(tb);
                }
            }
            groups.push(cur);

            for group in groups {
                // Both caps count visual LINES, not boxes: a wide
                // spread repeats its banner side by side, several
                // boxes on one line.
                let line_count = count_lines(group.iter().copied());
                // Lines carrying at least one chrome-pattern hit.
                let pattern_lines = {
                    let mut hits = 0usize;
                    let mut last_top = f64::INFINITY;
                    let mut line_hit = false;
                    for tb in &group {
                        if (last_top - tb.bounds.top).abs() > 3.0 {
                            hits += usize::from(line_hit);
                            line_hit = false;
                            last_top = tb.bounds.top;
                        }
                        line_hit |= is_chrome_line(tb.text.trim(), band_pages.is_some());
                    }
                    hits + usize::from(line_hit)
                };
                // A short group strips on a single pattern hit; a
                // longer one (7-line journal banners: ISSN, volume,
                // copyright, URL…) needs a MAJORITY of chrome lines —
                // titles and abstracts never have that.
                if line_count > SP_MAX_GROUP_LINES && pattern_lines * 2 < line_count {
                    continue;
                }
                // A group that is most of the page is content, not chrome.
                if line_count * 2 > page_lines {
                    continue;
                }
                if group.iter().any(|tb| tb.text.trim().len() > SP_MAX_CHARS) {
                    continue;
                }
                if pattern_lines == 0 {
                    continue;
                }
                // One line of this page's own content in the group is
                // enough to spare the whole group.
                if let Some(counts) = &band_pages {
                    let carries_content = group.iter().any(|tb| {
                        let text = tb.text.trim();
                        !is_chrome_line(text, true)
                            && counts
                                .get(&normalize_whitespace(text))
                                .copied()
                                .unwrap_or(0)
                                < MIN_REPEAT_PAGES
                    });
                    if carries_content {
                        continue;
                    }
                }

                // Isolation: gap from the group's body-side edge to the
                // nearest line outside the group.
                let group_ids: HashSet<&str> = group.iter().map(|tb| tb.id.as_str()).collect();
                let edge = if band_top {
                    group
                        .iter()
                        .map(|tb| tb.bounds.bottom)
                        .fold(f64::INFINITY, f64::min)
                } else {
                    group
                        .iter()
                        .map(|tb| tb.bounds.top)
                        .fold(f64::NEG_INFINITY, f64::max)
                };
                let mut nearest = f64::INFINITY;
                for other in &page.text_boxes {
                    if group_ids.contains(other.id.as_str()) {
                        continue;
                    }
                    if band_top && other.bounds.top < edge {
                        nearest = nearest.min(edge - other.bounds.top);
                    } else if !band_top && other.bounds.bottom > edge {
                        nearest = nearest.min(other.bounds.bottom - edge);
                    }
                }
                if nearest < required_gap {
                    continue;
                }

                for tb in group {
                    strip.insert(tb.id.clone());
                }
            }
        }

        // A lone number that is the extreme-most line of the page, hard
        // against the margin, is a page number regardless of isolation —
        // folios sit directly beneath footnotes all the time. Runs after
        // group stripping so a folio can still anchor its chrome group.
        // Only where no series evidence was obtainable: with it,
        // `strip_folio_series` has already taken the real folios and
        // what is left is a number the document never numbered a page
        // with.
        if band_pages.is_none() && page.text_boxes.len() > 2 {
            if let Some(bottom_most) = page
                .text_boxes
                .iter()
                .filter(|tb| !strip.contains(&tb.id))
                .min_by(|a, b| a.bounds.bottom.total_cmp(&b.bounds.bottom))
            {
                if is_lone_folio(&bottom_most.text)
                    && bottom_most.bounds.bottom <= h * SP_EDGE_RATIO
                {
                    strip.insert(bottom_most.id.clone());
                }
            }
            if let Some(top_most) = page
                .text_boxes
                .iter()
                .filter(|tb| !strip.contains(&tb.id))
                .max_by(|a, b| a.bounds.top.total_cmp(&b.bounds.top))
            {
                if is_lone_folio(&top_most.text) && top_most.bounds.top >= h * (1.0 - SP_EDGE_RATIO)
                {
                    strip.insert(top_most.id.clone());
                }
            }
        }

        if !strip.is_empty() {
            page.text_boxes.retain(|tb| !strip.contains(&tb.id));
        }
    }
}

/// Number of distinct visual lines (y-top clusters, 3pt tolerance)
/// among boxes sorted or not — sorts internally.
fn count_lines<'a>(boxes: impl Iterator<Item = &'a TextBox>) -> usize {
    let mut tops: Vec<f64> = boxes.map(|tb| tb.bounds.top).collect();
    tops.sort_by(|a, b| b.total_cmp(a));
    let mut lines = 0usize;
    let mut last_top = f64::INFINITY;
    for top in tops {
        if (last_top - top).abs() > 3.0 {
            lines += 1;
            last_top = top;
        }
    }
    lines
}

/// Collapse runs of whitespace to a single space.
fn normalize_whitespace(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                result.push(' ');
                prev_space = true;
            }
        } else {
            result.push(ch);
            prev_space = false;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::super::types::{Bounds, Segment, TextBox};
    use super::*;

    fn make_text_box(text: &str, top: f64, bottom: f64, page_number: u32) -> TextBox {
        TextBox {
            id: format!("p{}-t0", page_number),
            text: text.to_string(),
            page_number,
            font_size: 10.0,
            is_bold: false,
            bounds: Bounds {
                left: 50.0,
                right: 200.0,
                top,
                bottom,
            },
        }
    }

    fn make_page(page_number: u32, texts: Vec<TextBox>) -> PageContent {
        PageContent {
            page_number,
            page_width: 612.0,
            page_height: 792.0,
            text_boxes: texts,
            segments: Vec::new(),
            images: Vec::new(),
        }
    }

    #[test]
    fn does_nothing_with_few_pages() {
        let mut pages = vec![
            make_page(1, vec![make_text_box("Header", 750.0, 740.0, 1)]),
            make_page(2, vec![make_text_box("Header", 750.0, 740.0, 2)]),
        ];
        strip_headers_footers(&mut pages);
        // Should not remove anything since < MIN_PAGES
        assert_eq!(pages[0].text_boxes.len(), 1);
    }

    #[test]
    fn strips_repeated_header() {
        let mut pages: Vec<PageContent> = (1..=10)
            .map(|i| {
                make_page(
                    i,
                    vec![
                        make_text_box("Document Title", 750.0, 740.0, i),
                        make_text_box("Body text here", 500.0, 490.0, i),
                    ],
                )
            })
            .collect();

        strip_headers_footers(&mut pages);

        // "Document Title" appears in top zone on all 10 pages — should be stripped
        for page in &pages {
            assert!(
                !page.text_boxes.iter().any(|tb| tb.text == "Document Title"),
                "Header should be stripped from page {}",
                page.page_number
            );
            // Body text should remain
            assert!(
                page.text_boxes.iter().any(|tb| tb.text == "Body text here"),
                "Body text should remain on page {}",
                page.page_number
            );
        }
    }

    #[test]
    fn strips_repeated_header_on_short_pages() {
        let mut pages: Vec<PageContent> = (1..=10)
            .map(|i| {
                let mut page = make_page(
                    i,
                    vec![
                        make_text_box("Short-page header", 370.0, 360.0, i),
                        make_text_box("Body", 220.0, 210.0, i),
                    ],
                );
                page.page_height = 400.0;
                page
            })
            .collect();
        strip_headers_footers(&mut pages);
        assert!(pages.iter().all(|page| page
            .text_boxes
            .iter()
            .all(|text| text.text != "Short-page header")));
    }

    #[test]
    fn strips_repeated_footer() {
        let mut pages: Vec<PageContent> = (1..=10)
            .map(|i| {
                make_page(
                    i,
                    vec![
                        make_text_box("Body text", 500.0, 490.0, i),
                        make_text_box("Copyright 2024", 40.0, 30.0, i),
                    ],
                )
            })
            .collect();

        strip_headers_footers(&mut pages);

        for page in &pages {
            assert!(
                !page.text_boxes.iter().any(|tb| tb.text == "Copyright 2024"),
                "Footer should be stripped from page {}",
                page.page_number
            );
        }
    }

    #[test]
    fn keeps_non_repeated_text() {
        let mut pages: Vec<PageContent> = (1..=10)
            .map(|i| {
                make_page(
                    i,
                    vec![
                        make_text_box(&format!("Unique title {}", i), 750.0, 740.0, i),
                        make_text_box("Body text", 500.0, 490.0, i),
                    ],
                )
            })
            .collect();

        strip_headers_footers(&mut pages);

        // Unique titles should remain (each appears only once)
        for page in &pages {
            assert!(
                page.text_boxes
                    .iter()
                    .any(|tb| tb.text.starts_with("Unique title")),
                "Unique title should remain on page {}",
                page.page_number
            );
        }
    }

    #[test]
    fn strips_consecutive_chapter_header() {
        let mut pages: Vec<PageContent> = (1..=20)
            .map(|i| {
                let mut texts = vec![make_text_box("Body", 500.0, 490.0, i)];
                // Chapter header appears on pages 5-15 (11 consecutive)
                if (5..=15).contains(&i) {
                    texts.push(make_text_box("Chapter 3", 750.0, 740.0, i));
                }
                make_page(i, texts)
            })
            .collect();

        strip_headers_footers(&mut pages);

        // "Chapter 3" appears on 11 consecutive pages (>= MIN_CONSECUTIVE_PAGES)
        for page in &pages {
            assert!(
                !page.text_boxes.iter().any(|tb| tb.text == "Chapter 3"),
                "Chapter header should be stripped from page {}",
                page.page_number
            );
        }
    }

    fn chrome_box(id: &str, text: &str, top: f64, bottom: f64) -> TextBox {
        TextBox {
            id: id.to_string(),
            text: text.to_string(),
            page_number: 1,
            font_size: 10.0,
            is_bold: false,
            bounds: Bounds {
                left: 50.0,
                right: 200.0,
                top,
                bottom,
            },
        }
    }

    fn single_page(text_boxes: Vec<TextBox>) -> Vec<PageContent> {
        vec![PageContent {
            page_number: 1,
            page_width: 612.0,
            page_height: 792.0,
            text_boxes,
            segments: Vec::new(),
            images: Vec::new(),
        }]
    }

    #[test]
    fn chrome_pattern_recognizes_common_signatures() {
        assert!(matches_chrome_pattern("http://example.com/foo"));
        assert!(matches_chrome_pattern("www.nature.com/scientificreports/"));
        assert!(matches_chrome_pattern(
            "Please cite this article in press as:"
        ));
        assert!(matches_chrome_pattern("Page 12 of 24"));
        assert!(matches_chrome_pattern("9"));
        assert!(matches_chrome_pattern("\u{a9} 2023 Acme Corp"));
        assert!(matches_chrome_pattern(
            "Cell Chemical Biology 24, 1\u{2013}9, November 16, 2017"
        ));
    }

    #[test]
    fn chrome_pattern_never_matches_body_prose_or_titles() {
        assert!(!matches_chrome_pattern(
            "The quick brown fox jumps over the lazy dog."
        ));
        assert!(!matches_chrome_pattern("Introduction"));
        // Year without a page range is a title, not chrome.
        assert!(!matches_chrome_pattern("Acme Annual Report 2023"));
        // YYYY-MM tracking dates are not page ranges.
        assert!(!matches_chrome_pattern("Company Tracking #: MS-2024-07"));
    }

    #[test]
    fn strips_isolated_top_band_url_on_single_page() {
        // 792pt page: top band is y >= 673.2.
        let mut pages = single_page(vec![
            chrome_box("chrome", "www.nature.com/scientificreports/", 780.0, 770.0),
            chrome_box("title", "Main Body Title", 600.0, 586.0),
            chrome_box("b1", "Body prose line one.", 570.0, 560.0),
        ]);
        strip_single_page_chrome(&mut pages);
        let ids: Vec<&str> = pages[0].text_boxes.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["title", "b1"]);
    }

    #[test]
    fn strips_bottom_journal_citation() {
        let mut pages = single_page(vec![
            chrome_box("b1", "Body line.", 500.0, 490.0),
            chrome_box("b2", "More body.", 480.0, 470.0),
            chrome_box(
                "cite",
                "Cell Chemical Biology 24, 1\u{2013}9, November 16, 2017",
                30.0,
                20.0,
            ),
        ]);
        strip_single_page_chrome(&mut pages);
        let ids: Vec<&str> = pages[0].text_boxes.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["b1", "b2"]);
    }

    #[test]
    fn preserves_band_title_without_chrome_pattern() {
        let mut pages = single_page(vec![
            chrome_box("title", "My Important Document", 770.0, 750.0),
            chrome_box("author", "Author Name", 730.0, 720.0),
            chrome_box("b1", "Body prose here.", 500.0, 490.0),
        ]);
        strip_single_page_chrome(&mut pages);
        assert_eq!(pages[0].text_boxes.len(), 3);
    }

    #[test]
    fn strips_multi_line_footer_group_with_one_pattern_hit() {
        // A citation line (patternless) directly above a page number:
        // the group strips as one unit.
        let mut pages = single_page(vec![
            chrome_box("b1", "Body prose one.", 500.0, 490.0),
            chrome_box("b2", "Body prose two.", 480.0, 470.0),
            chrome_box("b3", "Body prose three.", 460.0, 450.0),
            chrome_box("b4", "Body prose four.", 440.0, 430.0),
            chrome_box(
                "cite",
                "IRIARTE, Sara. El conjuro del matrerismo.",
                48.0,
                38.0,
            ),
            chrome_box("folio", "362", 30.0, 20.0),
        ]);
        strip_single_page_chrome(&mut pages);
        let ids: Vec<&str> = pages[0].text_boxes.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["b1", "b2", "b3", "b4"]);
    }

    #[test]
    fn chrome_pattern_sees_through_banner_ornaments() {
        assert!(matches_chrome_pattern("||WWW.CROUZET-MOTORS.COM"));
        assert!(matches_chrome_pattern("- 8 -"));
        assert!(matches_chrome_pattern("\u{2014} xii \u{2014}"));
        // Pure ornament is not chrome.
        assert!(!matches_chrome_pattern("||\u{2014}||"));
    }

    #[test]
    fn wide_spread_banner_on_one_line_strips_as_a_group() {
        // A landscape double-page spread repeats its banner side by
        // side: six boxes on ONE visual line must not blow the
        // group-line cap.
        fn banner(id: &str, text: &str, left: f64, right: f64) -> TextBox {
            TextBox {
                id: id.to_string(),
                text: text.to_string(),
                page_number: 1,
                font_size: 8.0,
                is_bold: false,
                bounds: Bounds {
                    left,
                    right,
                    top: 780.0,
                    bottom: 772.0,
                },
            }
        }
        let mut pages = single_page(vec![
            banner("h1", "||WWW.CROUZET-MOTORS.COM", 50.0, 170.0),
            banner("h2", "|| 8", 200.0, 212.0),
            banner("h3", "||DCmind MOTORS", 250.0, 440.0),
            banner("h4", "||WWW.CROUZET-MOTORS.COM", 640.0, 760.0),
            banner("h5", "|| 9", 790.0, 802.0),
            banner("h6", "||DCmind MOTORS", 840.0, 1030.0),
            chrome_box("b1", "Body prose line one.", 600.0, 590.0),
            chrome_box("b2", "Body prose line two.", 580.0, 570.0),
        ]);
        strip_single_page_chrome(&mut pages);
        let ids: Vec<&str> = pages[0].text_boxes.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["b1", "b2"]);
    }

    #[test]
    fn recognizes_et_al_vn_markers_and_roman_folios() {
        assert!(matches_chrome_pattern("Tao et al."));
        assert!(matches_chrome_pattern(
            "Scripta Uniandrade, v. 19, n. 1 (2021)"
        ));
        assert!(matches_chrome_pattern("xvii"));
        assert!(matches_chrome_pattern("Volume 81, Number 6, November 1975"));
        assert!(!matches_chrome_pattern("seven"));
        assert!(!matches_chrome_pattern("mixed"));
    }

    #[test]
    fn extreme_edge_folio_strips_despite_adjacent_footnotes() {
        // A page number directly beneath a footnote block: vertical
        // isolation fails, but the extreme-most lone number at the
        // margin is chrome regardless.
        let mut pages = single_page(vec![
            chrome_box("b1", "Body prose one.", 500.0, 490.0),
            chrome_box("b2", "Body prose two.", 480.0, 470.0),
            chrome_box("fn1", "8 Response given by the Minister.", 110.0, 100.0),
            chrome_box("fn2", "9 Ibid.", 96.0, 86.0),
            chrome_box("folio", "6", 85.0, 71.0),
        ]);
        strip_single_page_chrome(&mut pages);
        let ids: Vec<&str> = pages[0].text_boxes.iter().map(|t| t.id.as_str()).collect();
        assert!(!ids.contains(&"folio"), "{ids:?}");
        assert!(ids.contains(&"fn1"), "footnotes must survive: {ids:?}");
    }

    #[test]
    fn keeps_chrome_without_isolation_gap() {
        let mut pages = single_page(vec![
            chrome_box("url", "http://example.com/foo", 780.0, 770.0),
            // Next line 5pt below — well within one body-line height.
            chrome_box("b1", "Body line right after.", 765.0, 755.0),
            chrome_box("b2", "Continuing body.", 750.0, 740.0),
        ]);
        strip_single_page_chrome(&mut pages);
        assert_eq!(pages[0].text_boxes.len(), 3);
    }

    /// Boxes with distinct ids on one page — `make_text_box` reuses a
    /// single id per page, which the id-keyed passes cannot tell apart.
    fn ided_box(id: &str, text: &str, top: f64, page_number: u32) -> TextBox {
        TextBox {
            id: id.to_string(),
            text: text.to_string(),
            page_number,
            font_size: 10.0,
            is_bold: false,
            bounds: Bounds {
                left: 50.0,
                right: 200.0,
                top,
                bottom: top - 10.0,
            },
        }
    }

    fn texts(page: &PageContent) -> Vec<&str> {
        page.text_boxes.iter().map(|tb| tb.text.as_str()).collect()
    }

    /// The folio series: printed numbers rising by one, offset from the
    /// physical index by the front matter. Detecting the progression is
    /// what licenses removal.
    fn folio_pages(offset: i64, count: u32) -> Vec<PageContent> {
        (1..=count)
            .map(|i| {
                make_page(
                    i,
                    vec![
                        ided_box(&format!("p{i}-body"), "Body prose line.", 500.0, i),
                        ided_box(
                            &format!("p{i}-folio"),
                            &(i as i64 + offset).to_string(),
                            40.0,
                            i,
                        ),
                    ],
                )
            })
            .collect()
    }

    #[test]
    fn folio_series_strips_at_any_constant_offset() {
        // Front matter shifts the printed number: physical 1 prints 21.
        let mut pages = folio_pages(20, 12);
        strip_folio_series(&mut pages);
        for page in &pages {
            assert_eq!(
                texts(page),
                ["Body prose line."],
                "page {}",
                page.page_number
            );
        }
    }

    #[test]
    fn folio_series_strips_when_printed_equals_physical() {
        let mut pages = folio_pages(0, 12);
        strip_folio_series(&mut pages);
        for page in &pages {
            assert_eq!(
                texts(page),
                ["Body prose line."],
                "page {}",
                page.page_number
            );
        }
    }

    #[test]
    fn roman_front_matter_folios_form_their_own_series() {
        let numerals = ["i", "ii", "iii", "iv", "v", "vi", "vii", "viii"];
        let mut pages: Vec<PageContent> = (1..=8u32)
            .map(|i| {
                make_page(
                    i,
                    vec![
                        ided_box(&format!("p{i}-body"), "Front matter prose.", 500.0, i),
                        ided_box(&format!("p{i}-folio"), numerals[i as usize - 1], 40.0, i),
                    ],
                )
            })
            .collect();
        strip_folio_series(&mut pages);
        for page in &pages {
            assert_eq!(
                texts(page),
                ["Front matter prose."],
                "page {}",
                page.page_number
            );
        }
    }

    #[test]
    fn a_number_that_is_not_a_series_is_content() {
        // One page carries a bare number in the margin; nothing else in
        // the document continues it, so it is not a page number.
        let mut pages: Vec<PageContent> = (1..=12u32)
            .map(|i| {
                let mut boxes = vec![ided_box(
                    &format!("p{i}-body"),
                    "Body prose line.",
                    500.0,
                    i,
                )];
                if i == 5 {
                    boxes.push(ided_box("p5-count", "7", 40.0, i));
                }
                make_page(i, boxes)
            })
            .collect();
        strip_folio_series(&mut pages);
        strip_single_page_chrome(&mut pages);
        assert!(texts(&pages[4]).contains(&"7"), "{:?}", texts(&pages[4]));
    }

    #[test]
    fn one_or_two_numbers_are_never_a_series_on_a_short_document() {
        // On five pages a fifth of the document is a single page; a lone
        // margin number there is a table cell or a code, not a folio.
        for count in [5u32, 9, 10] {
            let mut pages: Vec<PageContent> = (1..=count)
                .map(|i| {
                    let mut boxes = vec![ided_box(
                        &format!("p{i}-body"),
                        "Body prose line.",
                        500.0,
                        i,
                    )];
                    if i == 3 || i == 5 {
                        // Same offset (+39) on both pages: two coincidences.
                        boxes.push(ided_box(
                            &format!("p{i}-cell"),
                            &(i + 39).to_string(),
                            40.0,
                            i,
                        ));
                    }
                    make_page(i, boxes)
                })
                .collect();
            strip_folio_series(&mut pages);
            assert!(texts(&pages[2]).contains(&"42"), "{count} pages");
            assert!(texts(&pages[4]).contains(&"44"), "{count} pages");
        }
    }

    #[test]
    fn a_superscript_number_is_a_bare_number_to_every_gate() {
        let footnote_mark = format!(
            "{}3{}",
            super::super::shared::SUP_OPEN,
            super::super::shared::SUP_CLOSE
        );
        assert_eq!(folio_value(&footnote_mark), Some(3));
        assert!(matches_chrome_pattern(&footnote_mark));
        // Where series evidence exists, neither shape licenses a strip.
        assert!(!is_chrome_line(&footnote_mark, true));
        assert!(!is_chrome_line("3", true));
    }

    #[test]
    fn a_page_opening_under_the_running_header_keeps_its_heading() {
        // The shape that loses content: a folio at the top margin with
        // the page's own first line one body-height below it. The two
        // chain into one group, and the folio alone must not take the
        // heading with it.
        let mut pages: Vec<PageContent> = (1..=12u32)
            .map(|i| {
                make_page(
                    i,
                    vec![
                        ided_box(&format!("p{i}-folio"), &i.to_string(), 760.0, i),
                        ided_box(
                            &format!("p{i}-head"),
                            &format!("Entry {i} — what this page defines"),
                            748.0,
                            i,
                        ),
                        ided_box(&format!("p{i}-body"), "Body prose line.", 500.0, i),
                    ],
                )
            })
            .collect();
        strip_headers_footers(&mut pages);
        strip_folio_series(&mut pages);
        strip_single_page_chrome(&mut pages);
        for page in &pages {
            let kept = texts(page);
            assert!(
                kept.iter().any(|t| t.starts_with("Entry ")),
                "page {} lost its heading: {kept:?}",
                page.page_number
            );
            assert!(
                !kept.contains(&page.page_number.to_string().as_str()),
                "page {} kept its folio: {kept:?}",
                page.page_number
            );
        }
    }

    #[test]
    fn a_running_header_goes_and_the_heading_under_it_stays() {
        // The whole shape at once: a genuine repeating header, the
        // page's own first line one body-height beneath it, and the
        // folio at the foot. The header and the folio are running
        // fixtures; the heading between them is not.
        let mut pages: Vec<PageContent> = (1..=12u32)
            .map(|i| {
                make_page(
                    i,
                    vec![
                        ided_box(&format!("p{i}-run"), "Acme Handbook", 760.0, i),
                        ided_box(&format!("p{i}-head"), &format!("Entry {i}"), 748.0, i),
                        ided_box(&format!("p{i}-body"), "Body prose line.", 500.0, i),
                        ided_box(&format!("p{i}-folio"), &i.to_string(), 40.0, i),
                    ],
                )
            })
            .collect();
        strip_headers_footers(&mut pages);
        strip_folio_series(&mut pages);
        strip_single_page_chrome(&mut pages);
        for (i, page) in pages.iter().enumerate() {
            assert_eq!(
                texts(page),
                [format!("Entry {}", i + 1), "Body prose line.".into()],
                "page {}",
                page.page_number
            );
        }
    }

    #[test]
    fn a_line_unique_to_its_page_spares_the_group_it_sits_in() {
        // A banner tight above a page's own content chains with it. The
        // content has no chrome signature and appears nowhere else, so
        // the group is not chrome — keeping a stray banner is a blemish,
        // dropping the line under it is data loss.
        let mut pages: Vec<PageContent> = (1..=10u32)
            .map(|i| {
                let mut boxes = vec![ided_box(
                    &format!("p{i}-body"),
                    "Body prose line.",
                    500.0,
                    i,
                )];
                if i == 4 {
                    boxes.insert(0, ided_box("p4-url", "http://example.com/x", 770.0, i));
                    boxes.insert(1, ided_box("p4-title", "The Only Title Here", 758.0, i));
                }
                make_page(i, boxes)
            })
            .collect();
        strip_headers_footers(&mut pages);
        strip_folio_series(&mut pages);
        strip_single_page_chrome(&mut pages);
        assert!(
            texts(&pages[3]).contains(&"The Only Title Here"),
            "{:?}",
            texts(&pages[3])
        );
    }

    #[test]
    fn a_line_on_two_pages_is_content_and_on_three_is_a_fixture() {
        // A URL banner tight above a section title. The title spares the
        // group while it appears on fewer than MIN_REPEAT_PAGES pages;
        // from that many on, it recurs like any running head. Three body
        // lines keep the group a minority of the page, so this gate is
        // the only one deciding.
        fn kept_titles(pages_with_title: u32) -> usize {
            let mut pages: Vec<PageContent> = (1..=10u32)
                .map(|i| {
                    let mut boxes = vec![
                        ided_box(&format!("p{i}-b1"), "Body prose one.", 500.0, i),
                        ided_box(&format!("p{i}-b2"), "Body prose two.", 480.0, i),
                        ided_box(&format!("p{i}-b3"), "Body prose three.", 460.0, i),
                    ];
                    if i <= pages_with_title {
                        boxes.push(ided_box(
                            &format!("p{i}-url"),
                            "http://example.com/x",
                            770.0,
                            i,
                        ));
                        boxes.push(ided_box(&format!("p{i}-title"), "Part One", 758.0, i));
                    }
                    make_page(i, boxes)
                })
                .collect();
            strip_single_page_chrome(&mut pages);
            pages
                .iter()
                .filter(|page| texts(page).contains(&"Part One"))
                .count()
        }
        assert_eq!(kept_titles(2), 2);
        assert_eq!(kept_titles(3), 0);
    }

    #[test]
    fn a_repeating_footer_still_strips_in_a_long_document() {
        // Inside the per-page detector's band but outside the repetition
        // detector's narrower zone, so this is the per-page detector's
        // own verdict: the line recurs, so it is a running fixture.
        let mut pages: Vec<PageContent> = (1..=10u32)
            .map(|i| {
                make_page(
                    i,
                    vec![
                        ided_box(&format!("p{i}-b1"), "Body prose one.", 500.0, i),
                        ided_box(&format!("p{i}-b2"), "Body prose two.", 480.0, i),
                        ided_box(&format!("p{i}-b3"), "Body prose three.", 460.0, i),
                        ided_box(&format!("p{i}-cite"), "http://journal.example/x", 115.0, i),
                    ],
                )
            })
            .collect();
        strip_single_page_chrome(&mut pages);
        for page in &pages {
            assert!(
                !texts(page).iter().any(|t| t.starts_with("http")),
                "page {} kept its running footer: {:?}",
                page.page_number,
                texts(page)
            );
        }
    }

    #[test]
    fn a_document_without_chrome_is_left_alone() {
        let mut pages: Vec<PageContent> = (1..=10u32)
            .map(|i| {
                make_page(
                    i,
                    vec![
                        ided_box(&format!("p{i}-head"), &format!("Section {i}"), 760.0, i),
                        ided_box(&format!("p{i}-body"), "Body prose line.", 500.0, i),
                        ided_box(
                            &format!("p{i}-last"),
                            &format!("Closing line {i}."),
                            60.0,
                            i,
                        ),
                    ],
                )
            })
            .collect();
        let before: Vec<Vec<String>> = pages
            .iter()
            .map(|p| texts(p).iter().map(|t| t.to_string()).collect())
            .collect();
        strip_headers_footers(&mut pages);
        strip_folio_series(&mut pages);
        strip_single_page_chrome(&mut pages);
        let after: Vec<Vec<String>> = pages
            .iter()
            .map(|p| texts(p).iter().map(|t| t.to_string()).collect())
            .collect();
        assert_eq!(before, after);
    }

    #[test]
    fn a_single_page_document_still_reads_its_own_chrome() {
        // Below MIN_PAGES there is no series and no repetition to appeal
        // to, so the signature-and-isolation heuristic stands alone.
        let mut pages = single_page(vec![
            chrome_box("url", "www.example.com/journal", 780.0, 770.0),
            chrome_box("b1", "Body prose line one.", 600.0, 590.0),
            chrome_box("b2", "Body prose line two.", 580.0, 570.0),
            chrome_box("folio", "4", 30.0, 20.0),
        ]);
        strip_folio_series(&mut pages);
        strip_single_page_chrome(&mut pages);
        assert_eq!(
            texts(&pages[0]),
            ["Body prose line one.", "Body prose line two."]
        );
    }

    /// Ten pages opening with a label beside a per-page value, in the
    /// top margin zone. With `ruled`, that row and the next are ruled.
    fn pages_opening_with(label: &str, ruled: impl Fn(u32) -> bool) -> Vec<PageContent> {
        fn at(id: String, text: &str, left: f64, top: f64, page_number: u32) -> TextBox {
            TextBox {
                id,
                text: text.to_string(),
                page_number,
                font_size: 10.0,
                is_bold: false,
                bounds: Bounds {
                    left,
                    right: left + 80.0,
                    top,
                    bottom: top - 10.0,
                },
            }
        }
        let words = [
            "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india",
            "juliet",
        ];
        (1..=10u32)
            .map(|i| {
                let word = words[i as usize - 1];
                let mut page = make_page(
                    i,
                    vec![
                        at(format!("p{i}-label"), label, 50.0, 760.0, i),
                        at(format!("p{i}-value"), word, 400.0, 760.0, i),
                        at(
                            format!("p{i}-next"),
                            &format!("row of {word}"),
                            50.0,
                            744.0,
                            i,
                        ),
                        at(
                            format!("p{i}-body"),
                            &format!("body of {word}"),
                            50.0,
                            500.0,
                            i,
                        ),
                    ],
                );
                if ruled(i) {
                    for y in [747.0, 731.0] {
                        page.segments.push(Segment {
                            id: String::new(),
                            x1: 40.0,
                            y1: y,
                            x2: 560.0,
                            y2: y,
                        });
                    }
                }
                page
            })
            .collect()
    }

    fn pages_keeping(pages: &[PageContent], text: &str) -> usize {
        pages.iter().filter(|p| texts(p).contains(&text)).count()
    }

    #[test]
    fn a_repeated_cell_of_a_ruled_table_is_content() {
        let mut pages = pages_opening_with("Charges", |_| true);
        strip_headers_footers(&mut pages);
        assert_eq!(pages_keeping(&pages, "Charges"), 10);
        // Unruled, the same label is a running header.
        let mut pages = pages_opening_with("Charges", |_| false);
        strip_headers_footers(&mut pages);
        assert_eq!(pages_keeping(&pages, "Charges"), 0);
    }

    #[test]
    fn rules_on_a_few_pages_do_not_make_a_running_header_a_cell() {
        let mut pages = pages_opening_with("Acme Handbook", |i| i <= 7);
        strip_headers_footers(&mut pages);
        assert_eq!(pages_keeping(&pages, "Acme Handbook"), 0);
        // At the share it is table content, kept where it is a cell.
        let mut pages = pages_opening_with("Acme Handbook", |i| i <= 8);
        strip_headers_footers(&mut pages);
        assert_eq!(pages_keeping(&pages, "Acme Handbook"), 8);
    }

    #[test]
    fn a_ruled_line_with_no_value_beside_it_is_a_running_header() {
        // A header alone on its line above a ruled table on every page.
        let mut pages = pages_opening_with("Acme Handbook", |_| true);
        for page in &mut pages {
            page.text_boxes.retain(|tb| !tb.id.ends_with("-value"));
        }
        strip_headers_footers(&mut pages);
        assert_eq!(pages_keeping(&pages, "Acme Handbook"), 0);
    }

    #[test]
    fn a_repeated_date_is_chrome_even_inside_ruled_rows() {
        let mut pages = pages_opening_with("March 8, 2003", |_| true);
        strip_headers_footers(&mut pages);
        assert_eq!(pages_keeping(&pages, "March 8, 2003"), 0);
    }

    #[test]
    fn preserves_middle_zone_text() {
        let mut pages: Vec<PageContent> = (1..=10)
            .map(|i| {
                make_page(
                    i,
                    vec![
                        make_text_box("Same text everywhere", 400.0, 390.0, i), // middle zone
                    ],
                )
            })
            .collect();

        strip_headers_footers(&mut pages);

        // Text in the middle zone (not top/bottom) should never be stripped
        for page in &pages {
            assert_eq!(page.text_boxes.len(), 1);
        }
    }
}
