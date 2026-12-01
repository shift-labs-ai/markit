//! Markdown rendering for PDF pages.
//!
//! Converts table grids and free text boxes into markdown, handling:
//! - Table grid → markdown table (`| col | col |`)
//! - Free text → paragraphs with heading detection (by font size)
//! - Content ordering (top-to-bottom via Y coordinate)
//! - Paragraph wrap merging (lines broken across PDF line boundaries)
//!
//! Ported from `@oharato/pdf2md-ts`, stripped of CJK/TDnet-specific logic.

use crate::converters::pdf::types::*;
use crate::utils::md_table;

// ---------------------------------------------------------------------------
// Utility
// ---------------------------------------------------------------------------

/// Convert full-width ASCII characters (Ａ→A, ！→! etc.) to normal ASCII.
fn normalize_full_width_ascii(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ('\u{FF01}'..='\u{FF5E}').contains(&ch) {
                char::from_u32(ch as u32 - 0xFEE0).unwrap_or(ch)
            } else {
                ch
            }
        })
        .collect()
}

/// Keep numeric citations readable while escaping every other square
/// bracket as literal Markdown text.
fn escape_square_brackets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after_open) = rest.strip_prefix('[') {
            if let Some(close) = after_open.find(']') {
                let inner = &after_open[..close];
                let is_numeric_reference = inner.chars().any(|ch| ch.is_ascii_digit())
                    && inner.chars().all(|ch| {
                        ch.is_ascii_digit()
                            || ch.is_whitespace()
                            || matches!(ch, ',' | ';' | '-' | '\u{2013}' | '\u{2014}')
                    });
                if is_numeric_reference {
                    out.push('[');
                    out.push_str(inner);
                    out.push(']');
                    rest = &after_open[close + 1..];
                    continue;
                }
            }
            out.push_str("\\[");
            rest = after_open;
            continue;
        }

        let ch = rest.chars().next().unwrap();
        if ch == ']' {
            out.push_str("\\]");
        } else {
            out.push(ch);
        }
        rest = &rest[ch.len_utf8()..];
    }
    out
}

fn escape_free_text(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('`', "\\`")
        .replace('*', "\\*")
        .replace('_', "\\_");
    let mut escaped = escape_square_brackets(&escaped);

    let marker_at = escaped
        .char_indices()
        .take_while(|(_, ch)| ch.is_ascii_whitespace())
        .take(4)
        .last()
        .map_or(0, |(index, ch)| index + ch.len_utf8());
    if marker_at <= 3 {
        let tail = &escaped[marker_at..];
        let block_marker = ["# ", "> ", "+ ", "- "]
            .iter()
            .any(|marker| tail.starts_with(marker));
        let ordered_marker = tail
            .find(". ")
            .is_some_and(|dot| dot > 0 && tail[..dot].bytes().all(|byte| byte.is_ascii_digit()));
        if block_marker {
            escaped.insert(marker_at, '\\');
        } else if ordered_marker {
            let dot = tail.find(". ").unwrap();
            escaped.insert(marker_at + dot, '\\');
        }
    }
    escaped
}

fn escape_table_html(text: &str) -> String {
    normalize_full_width_ascii(&super::math::strip_script_sentinels(text))
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\n', "<br>")
}

fn render_spanning_table(table: &TableGrid) -> String {
    let mut covered = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for row in 0..table.rows {
        let mut cells: Vec<_> = table.cells.iter().filter(|cell| cell.row == row).collect();
        cells.sort_by_key(|cell| cell.col);
        let mut rendered = Vec::new();
        for cell in cells {
            if covered.contains(&(cell.row, cell.col)) {
                continue;
            }
            let row_span = cell.row_span.max(1);
            let col_span = cell.col_span.max(1);
            for r in cell.row..table.rows.min(cell.row.saturating_add(row_span)) {
                for c in cell.col..table.cols.min(cell.col.saturating_add(col_span)) {
                    if r != cell.row || c != cell.col {
                        covered.insert((r, c));
                    }
                }
            }
            let tag = if row == 0 { "th" } else { "td" };
            let row_attr = if row_span > 1 {
                format!(" rowspan=\"{row_span}\"")
            } else {
                String::new()
            };
            let col_attr = if col_span > 1 {
                format!(" colspan=\"{col_span}\"")
            } else {
                String::new()
            };
            rendered.push(format!(
                "<{tag}{row_attr}{col_attr}>{}</{tag}>",
                escape_table_html(cell.text.trim())
            ));
        }
        rows.push(format!("<tr>{}</tr>", rendered.join("")));
    }
    format!("<table>\n{}\n</table>", rows.join("\n"))
}

// ---------------------------------------------------------------------------
// Table rendering
// ---------------------------------------------------------------------------

/// Render a TableGrid as a markdown table.
pub fn render_table_to_markdown(table: &TableGrid) -> String {
    if table.rows == 0 || table.cols == 0 {
        return String::new();
    }
    if table
        .cells
        .iter()
        .any(|cell| cell.row_span > 1 || cell.col_span > 1)
    {
        return render_spanning_table(table);
    }

    let mut matrix: Vec<Vec<String>> = (0..table.rows)
        .map(|_| vec![String::new(); table.cols])
        .collect();

    for cell in &table.cells {
        if cell.row < table.rows && cell.col < table.cols {
            matrix[cell.row][cell.col] =
                normalize_full_width_ascii(&super::math::strip_script_sentinels(&cell.text));
        }
    }
    md_table::render(&matrix)
}

// ---------------------------------------------------------------------------
// Free text rendering
// ---------------------------------------------------------------------------

/// Y tolerance for grouping text boxes onto the same visual line.
const TEXT_LINE_Y_TOLERANCE: f64 = 3.0;

/// Minimum X gap between adjacent boxes to mark line as tabular.
const TABULAR_X_GAP: f64 = 30.0;

struct TextLine {
    text: String,
    top_y: f64,
    font_size: f64,
    is_bold: bool,
    is_tabular: bool,
}

/// Minimum font size (pts) to consider when computing the modal body font.
/// Tiny labels from diagrams, footnote markers, and superscripts are excluded
/// so they don't skew the modal toward small sizes.
const MIN_BODY_FONT_SIZE: f64 = 7.0;

/// Compute the most frequent font size among text boxes, ignoring very small
/// text that likely comes from diagrams, footnotes, or superscripts.
fn modal_font_size(text_boxes: &[TextBox]) -> f64 {
    // JS Map iterates in INSERTION order — on count ties the size that was
    // first encountered in text-box order wins, not the smallest.
    let modal_of = |min_size: f64| -> f64 {
        let mut counts: Vec<(i64, usize)> = Vec::new();
        for tb in text_boxes {
            let size = (tb.font_size * 10.0).round() / 10.0;
            if size < min_size || size <= 0.0 {
                continue;
            }
            let key = (size * 10.0).round() as i64;
            match counts.iter_mut().find(|(k, _)| *k == key) {
                Some((_, c)) => *c += 1,
                None => counts.push((key, 1)),
            }
        }
        let mut modal = 0.0;
        let mut max_count = 0;
        for &(key, count) in &counts {
            if count > max_count {
                max_count = count;
                modal = key as f64 / 10.0;
            }
        }
        modal
    };
    let modal = modal_of(MIN_BODY_FONT_SIZE);
    if modal > 0.0 {
        return modal;
    }
    // Nothing at body size: the page is set in a tiny font (dense
    // dictionaries, dvips Type3 output). Fall back to the modal over all
    // positive sizes so paragraph merging and heading detection still work.
    modal_of(0.1)
}

/// Join a wrapped line onto its paragraph, resolving end-of-line
/// hyphenation: `tech-` + `niques` → `techniques`. A hyphen after a word
/// that itself contains a hyphen is a compound (`state-of-the-` +
/// `art`) and is kept. Only joins without a space when the continuation
/// starts with a lowercase letter — anything else keeps the hyphen and
/// a space separator.
fn join_wrapped_line(cur: &str, next: &str) -> String {
    let c = cur.trim_end();
    let n = next.trim_start();
    if let Some(stripped) = c.strip_suffix('-') {
        let last_char_alpha = stripped.chars().last().is_some_and(|ch| ch.is_alphabetic());
        let next_lower = n.chars().next().is_some_and(|ch| ch.is_lowercase());
        if last_char_alpha && next_lower {
            let last_word = stripped.split_whitespace().last().unwrap_or("");
            if last_word.contains('-') {
                return format!("{c}{n}");
            }
            return format!("{stripped}{n}");
        }
    }
    format!("{c} {n}")
}

/// Group free text boxes into horizontal lines, sorted top-to-bottom.
fn group_free_text_into_lines(text_boxes: &[TextBox]) -> Vec<TextLine> {
    if text_boxes.is_empty() {
        return vec![];
    }

    let mut sorted: Vec<&TextBox> = text_boxes.iter().collect();
    // Sort: higher Y first (top of page), then left-to-right
    // TS: dy = yb - ya; if abs(dy) > tolerance return dy; else left-to-left
    // yb - ya > 0 means a comes first (higher midY)
    // Tolerance-band comparator (not a total order) — see js_stable_sort.
    super::js_stable_sort(&mut sorted, |a, b| {
        let ya = (a.bounds.top + a.bounds.bottom) / 2.0;
        let yb = (b.bounds.top + b.bounds.bottom) / 2.0;
        let dy = yb - ya;
        if dy.abs() > TEXT_LINE_Y_TOLERANCE {
            // TS returns dy (JS: negative ⇒ a first). dy < 0 ⇔ a higher on the
            // page ⇔ a sorts first — i.e. plain partial_cmp, NO reversal.
            dy.partial_cmp(&0.0f64).unwrap_or(std::cmp::Ordering::Equal)
        } else {
            a.bounds
                .left
                .partial_cmp(&b.bounds.left)
                .unwrap_or(std::cmp::Ordering::Equal)
        }
    });

    let mut lines: Vec<TextLine> = Vec::new();
    let mut cur_parts: Vec<String> = vec![sorted[0].text.clone()];
    let mut cur_boxes: Vec<&TextBox> = vec![sorted[0]];
    let mut cur_y = (sorted[0].bounds.top + sorted[0].bounds.bottom) / 2.0;
    let cur_top_y_init = cur_y;
    let mut cur_top_y = cur_top_y_init;
    let mut cur_font_size = sorted[0].font_size;
    let mut cur_is_bold = sorted[0].is_bold;

    let finish_line = |parts: &[String],
                       boxes: &[&TextBox],
                       top_y: f64,
                       font_size: f64,
                       is_bold: bool,
                       lines: &mut Vec<TextLine>| {
        let mut is_tabular = false;
        for j in 1..boxes.len() {
            if boxes[j].bounds.left - boxes[j - 1].bounds.right > TABULAR_X_GAP {
                is_tabular = true;
                break;
            }
        }
        lines.push(TextLine {
            text: parts.join(" "),
            top_y,
            font_size,
            is_bold,
            is_tabular,
        });
    };

    for i in 1..sorted.len() {
        let bx = sorted[i];
        let cy = (bx.bounds.top + bx.bounds.bottom) / 2.0;
        if (cy - cur_y).abs() <= TEXT_LINE_Y_TOLERANCE {
            cur_parts.push(bx.text.clone());
            cur_boxes.push(bx);
            cur_font_size = cur_font_size.max(bx.font_size);
            cur_is_bold = cur_is_bold || bx.is_bold;
        } else {
            finish_line(
                &cur_parts,
                &cur_boxes,
                cur_top_y,
                cur_font_size,
                cur_is_bold,
                &mut lines,
            );
            cur_parts = vec![bx.text.clone()];
            cur_boxes = vec![bx];
            cur_y = cy;
            cur_top_y = cy;
            cur_font_size = bx.font_size;
            cur_is_bold = bx.is_bold;
        }
    }
    finish_line(
        &cur_parts,
        &cur_boxes,
        cur_top_y,
        cur_font_size,
        cur_is_bold,
        &mut lines,
    );
    lines
}

/// Determine markdown heading prefix based on font size relative to body.
fn heading_prefix(font_size: f64, body_font_size: f64, is_bold: bool) -> &'static str {
    if body_font_size <= 0.0 {
        return "";
    }

    let ratio = font_size / body_font_size;

    // Large headings (>2x body size)
    if ratio >= 2.0 {
        return "# ";
    }
    // Medium headings (~1.5x body size)
    if ratio >= 1.4 {
        return "## ";
    }
    // Small headings (bold and slightly larger)
    if ratio >= 1.1 && is_bold {
        return "### ";
    }

    ""
}

/// A line of decimal amounts rather than words: every token is a number
/// and one is an amount (`1250.00`), or at least two amounts make up
/// half the line or more (`Net 1250.00 310.25`). Forms set totals larger
/// than body text; they are values, not headings.
///
/// Deliberately narrow: a lone numeral (`3`), a year, a date or a
/// numbered title may be a real heading and is left to the size rule.
fn is_line_of_amounts(text: &str) -> bool {
    let is_number = |t: &str| {
        t.chars().any(|c| c.is_ascii_digit())
            && t.chars()
                .all(|c| c.is_ascii_digit() || ".,-+%()$€£₪".contains(c))
    };
    // Two fraction digits: money and percentages, not `1.2` or `v2.1`.
    let is_amount = |t: &str| {
        let digits = t.trim_end_matches(|c: char| !c.is_ascii_digit()).as_bytes();
        let n = digits.len();
        is_number(t)
            && n >= 3
            && matches!(digits[n - 3], b'.' | b',')
            && digits[n - 2].is_ascii_digit()
    };
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let amounts = tokens.iter().filter(|t| is_amount(t)).count();
    if amounts == 0 {
        return false;
    }
    tokens.iter().all(|t| is_number(t)) || (amounts >= 2 && amounts * 2 >= tokens.len())
}

/// A line with no words in it: no letter at all (`576772206016`,
/// `0 125 250 375`, `□`), and not a bare section or page number (`3`,
/// `1.2`, `2023`, `§ 570.6`), which a document may well set as a
/// heading.
fn has_no_words(text: &str) -> bool {
    if text.chars().any(char::is_alphabetic) {
        return false;
    }
    let mut tokens = text
        .trim_start_matches(|c: char| c == '§' || c.is_whitespace())
        .split_whitespace();
    let is_section_number = |t: &str| {
        t.starts_with(|c: char| c.is_ascii_digit())
            && t.chars().all(|c| c.is_ascii_digit() || c == '.')
            && t.chars().filter(char::is_ascii_digit).count() <= 4
    };
    !matches!((tokens.next(), tokens.next()), (Some(only), None) if is_section_number(only))
}

/// The heading prefix of every free-text line.
///
/// Size and weight propose a level; the text can veto it. A line of
/// amounts is a value however large it is set. A line with no words is
/// a heading only as part of one: the second line of a wrapped title
/// (`Registrations by County` / `1999 - 2003`) is set like the first
/// and sits against it, while an account number, an axis scale or a
/// checkbox glyph stands alone.
fn heading_prefixes(lines: &[TextLine], body_fs: f64) -> Vec<&'static str> {
    let proposed: Vec<&'static str> = lines
        .iter()
        .map(|line| {
            if is_line_of_amounts(&line.text) {
                ""
            } else {
                heading_prefix(line.font_size, body_fs, line.is_bold)
            }
        })
        .collect();
    let max_gap = heading_merge_gap(body_fs);
    let continues_heading = |i: usize, j: usize| {
        proposed[j] == proposed[i]
            && !has_no_words(&lines[j].text)
            && (lines[i].top_y - lines[j].top_y).abs() <= max_gap
    };
    (0..lines.len())
        .map(|i| {
            let wordless = !proposed[i].is_empty() && has_no_words(&lines[i].text);
            let joined = (i > 0 && continues_heading(i, i - 1))
                || (i + 1 < lines.len() && continues_heading(i, i + 1));
            if wordless && !joined {
                ""
            } else {
                proposed[i]
            }
        })
        .collect()
}

/// Farthest apart two lines of one wrapped heading sit.
fn heading_merge_gap(body_fs: f64) -> f64 {
    (body_fs * 3.0).max(30.0)
}

// ---------------------------------------------------------------------------
// Block merging
// ---------------------------------------------------------------------------

/// Merge consecutive blocks with the same heading prefix (wrapped headings).
fn merge_consecutive_headings(blocks: Vec<ContentBlock>, body_fs: f64) -> Vec<ContentBlock> {
    if blocks.is_empty() {
        return vec![];
    }

    static HEADING_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^(#{1,6} )").unwrap());
    let heading_re = &*HEADING_RE;
    let max_gap = heading_merge_gap(body_fs);
    let mut merged: Vec<ContentBlock> = Vec::new();
    let mut cur = blocks[0].clone();

    for i in 1..blocks.len() {
        let next = &blocks[i];
        let cur_match = heading_re
            .find(&cur.content)
            .map(|m| m.as_str().to_string());
        let next_match = heading_re
            .find(&next.content)
            .map(|m| m.as_str().to_string());
        let gap = cur.top_y - next.top_y;

        if let (Some(ref cp), Some(ref np)) = (&cur_match, &next_match) {
            if cp == np && gap <= max_gap {
                let suffix = &next.content[np.len()..];
                cur = ContentBlock {
                    top_y: cur.top_y,
                    content: format!("{} {}", cur.content, suffix),
                    is_tabular: cur.is_tabular || next.is_tabular,
                };
                continue;
            }
        }

        merged.push(cur);
        cur = next.clone();
    }
    merged.push(cur);
    merged
}

/// Merge consecutive plain-text blocks that are wrapped lines of the same paragraph.
fn merge_paragraph_wraps(blocks: Vec<ContentBlock>, body_fs: f64) -> Vec<ContentBlock> {
    if blocks.is_empty() || body_fs <= 0.0 {
        return blocks;
    }

    static HEADING_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^#{1,6} ").unwrap());
    let heading_re = &*HEADING_RE;
    static SENTENCE_END_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"[.!?…)\]]\s*$").unwrap());
    let sentence_end_re = &*SENTENCE_END_RE;
    let max_gap = body_fs * 2.0;
    let min_wrap_length = 25;

    let mut merged: Vec<ContentBlock> = Vec::new();

    struct Cur {
        top_y: f64,
        last_top_y: f64,
        content: String,
        is_tabular: bool,
    }

    let mut cur = Cur {
        top_y: blocks[0].top_y,
        last_top_y: blocks[0].top_y,
        content: blocks[0].content.clone(),
        is_tabular: blocks[0].is_tabular,
    };

    for i in 1..blocks.len() {
        let next = &blocks[i];
        let cur_is_body = !heading_re.is_match(&cur.content) && !cur.content.starts_with('|');
        let next_is_body = !heading_re.is_match(&next.content) && !next.content.starts_with('|');
        let gap = cur.last_top_y - next.top_y;

        let is_wrap = cur_is_body
            && next_is_body
            && !cur.is_tabular
            && !next.is_tabular
            && gap > 0.0
            && gap <= max_gap
            // TS .length is UTF-16 code units — not bytes ("—" is 1 unit, 3 bytes)
            && cur.content.encode_utf16().count() > min_wrap_length
            && !sentence_end_re.is_match(&cur.content);

        if is_wrap {
            cur = Cur {
                top_y: cur.top_y,
                last_top_y: next.top_y,
                content: join_wrapped_line(&cur.content, &next.content),
                is_tabular: false,
            };
        } else {
            merged.push(ContentBlock {
                top_y: cur.top_y,
                content: cur.content,
                is_tabular: false,
            });
            cur = Cur {
                top_y: next.top_y,
                last_top_y: next.top_y,
                content: next.content.clone(),
                is_tabular: next.is_tabular,
            };
        }
    }
    merged.push(ContentBlock {
        top_y: cur.top_y,
        content: cur.content,
        is_tabular: false,
    });
    merged
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// An image block with position and pre-rendered markdown.
#[derive(Clone)]
pub struct ImageBlock {
    pub top_y: f64,
    pub markdown: String,
}

/// Render one page's content: free text and tables interleaved top-to-bottom.
pub fn render_page_content(
    free_text_boxes: &[TextBox],
    tables: &[TableGrid],
    image_blocks: &[ImageBlock],
    all_text_boxes: Option<&[TextBox]>,
) -> String {
    let mut blocks: Vec<ContentBlock> = Vec::new();
    // Use ALL text boxes (before table/diagram filtering) for modal font size,
    // so that diagram labels released as free text don't skew the body size.
    let body_fs = modal_font_size(all_text_boxes.unwrap_or(free_text_boxes));

    // On a page written in Greek, Greek letters are language, not
    // notation. A short line may not show it, so the page decides.
    let greek_prose = all_text_boxes
        .unwrap_or(free_text_boxes)
        .iter()
        .any(|tb| super::math::writes_greek(&tb.text));

    // Free text lines, including headings: math runs render as $LaTeX$.
    let lines = group_free_text_into_lines(free_text_boxes);
    let prefixes = heading_prefixes(&lines, body_fs);
    for (line, prefix) in lines.iter().zip(prefixes) {
        let content = super::math::render_line_with_math(&line.text, greek_prose, escape_free_text);
        blocks.push(ContentBlock {
            top_y: line.top_y,
            content: format!("{prefix}{content}"),
            is_tabular: prefix.is_empty() && line.is_tabular,
        });
    }

    // Tables
    for table in tables {
        let md = render_table_to_markdown(table);
        if !md.is_empty() {
            blocks.push(ContentBlock {
                top_y: table.top_y,
                content: md,
                is_tabular: false,
            });
        }
    }

    // Images
    for img in image_blocks {
        blocks.push(ContentBlock {
            top_y: img.top_y,
            content: img.markdown.clone(),
            is_tabular: false,
        });
    }

    // Sort top-to-bottom (higher Y = higher on page = comes first)
    blocks.sort_by(|a, b| {
        b.top_y
            .partial_cmp(&a.top_y)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let headings_merged = merge_consecutive_headings(blocks, body_fs);
    let merged = merge_paragraph_wraps(headings_merged, body_fs);
    merged
        .iter()
        .map(|b| b.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    use std::sync::atomic::{AtomicU32, Ordering};
    static ID_COUNTER: AtomicU32 = AtomicU32::new(0);

    fn reset_id() {
        ID_COUNTER.store(0, Ordering::SeqCst);
    }

    fn make_box(
        text: &str,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        font_size: f64,
        is_bold: bool,
    ) -> TextBox {
        let id = ID_COUNTER.fetch_add(1, Ordering::SeqCst);
        TextBox {
            id: format!("t{}", id),
            text: text.to_string(),
            page_number: 1,
            font_size,
            is_bold,
            bounds: Bounds {
                left: x,
                right: x + w,
                bottom: y,
                top: y + h,
            },
        }
    }

    fn bx(text: &str) -> TextBox {
        make_box(text, 100.0, 500.0, 100.0, 10.0, 9.0, false)
    }

    fn bx_at(text: &str, x: f64, y: f64) -> TextBox {
        make_box(text, x, y, 100.0, 10.0, 9.0, false)
    }

    fn bx_y(text: &str, y: f64) -> TextBox {
        make_box(text, 100.0, y, 100.0, 10.0, 9.0, false)
    }

    fn bx_font(text: &str, y: f64, font_size: f64) -> TextBox {
        make_box(text, 100.0, y, 100.0, 10.0, font_size, false)
    }

    fn bx_bold_font(text: &str, y: f64, font_size: f64) -> TextBox {
        make_box(text, 100.0, y, 100.0, 10.0, font_size, true)
    }

    fn make_grid(overrides: Option<TableGridOverrides>) -> TableGrid {
        let o = overrides.unwrap_or_default();
        TableGrid {
            rows: o.rows.unwrap_or(2),
            cols: o.cols.unwrap_or(2),
            top_y: o.top_y.unwrap_or(300.0),
            warnings: vec![],
            is_borderless: false,
            cells: o.cells.unwrap_or_else(|| {
                vec![
                    TableCell {
                        row: 0,
                        col: 0,
                        text: "Name".to_string(),
                        row_span: 1,
                        col_span: 1,
                    },
                    TableCell {
                        row: 0,
                        col: 1,
                        text: "Role".to_string(),
                        row_span: 1,
                        col_span: 1,
                    },
                    TableCell {
                        row: 1,
                        col: 0,
                        text: "Alice".to_string(),
                        row_span: 1,
                        col_span: 1,
                    },
                    TableCell {
                        row: 1,
                        col: 1,
                        text: "CEO".to_string(),
                        row_span: 1,
                        col_span: 1,
                    },
                ]
            }),
        }
    }

    #[derive(Default)]
    struct TableGridOverrides {
        rows: Option<usize>,
        cols: Option<usize>,
        top_y: Option<f64>,
        cells: Option<Vec<TableCell>>,
    }

    // -----------------------------------------------------------------------
    // renderTableToMarkdown
    // -----------------------------------------------------------------------

    #[test]
    fn renders_a_2x2_table() {
        reset_id();
        let md = render_table_to_markdown(&make_grid(None));
        assert!(md.contains("| Name | Role |"));
        assert!(md.contains("| --- | --- |"));
        assert!(md.contains("| Alice | CEO |"));
    }

    #[test]
    fn returns_empty_string_for_rows_0() {
        reset_id();
        let g = make_grid(Some(TableGridOverrides {
            rows: Some(0),
            cells: Some(vec![]),
            ..Default::default()
        }));
        assert_eq!(render_table_to_markdown(&g), "");
    }

    #[test]
    fn returns_empty_string_for_cols_0() {
        reset_id();
        let g = make_grid(Some(TableGridOverrides {
            cols: Some(0),
            cells: Some(vec![]),
            ..Default::default()
        }));
        assert_eq!(render_table_to_markdown(&g), "");
    }

    #[test]
    fn escapes_pipe_characters_in_cell_text() {
        reset_id();
        let g = make_grid(Some(TableGridOverrides {
            rows: Some(1),
            cols: Some(1),
            cells: Some(vec![TableCell {
                row: 0,
                col: 0,
                text: "A|B".to_string(),
                row_span: 1,
                col_span: 1,
            }]),
            ..Default::default()
        }));
        assert!(render_table_to_markdown(&g).contains("A\\|B"));
    }

    #[test]
    fn converts_newlines_to_br() {
        reset_id();
        let g = make_grid(Some(TableGridOverrides {
            rows: Some(1),
            cols: Some(1),
            cells: Some(vec![TableCell {
                row: 0,
                col: 0,
                text: "line1\nline2".to_string(),
                row_span: 1,
                col_span: 1,
            }]),
            ..Default::default()
        }));
        assert!(render_table_to_markdown(&g).contains("line1<br>line2"));
    }

    #[test]
    fn normalizes_full_width_ascii_characters() {
        reset_id();
        let g = make_grid(Some(TableGridOverrides {
            rows: Some(1),
            cols: Some(1),
            cells: Some(vec![TableCell {
                row: 0,
                col: 0,
                text: "Ａ＋Ｂ".to_string(),
                row_span: 1,
                col_span: 1,
            }]),
            ..Default::default()
        }));
        assert!(render_table_to_markdown(&g).contains("A+B"));
    }

    #[test]
    fn does_not_move_or_delete_legitimate_sparse_columns() {
        let rows = [
            ["H0", "", "H2", "", "H4", "H5"],
            ["A", "keep-1", "", "keep-3", "", "E"],
            ["B", "", "C", "", "F", "G"],
        ];
        let cells = rows
            .iter()
            .enumerate()
            .flat_map(|(row, values)| {
                values.iter().enumerate().map(move |(col, text)| TableCell {
                    row,
                    col,
                    text: (*text).into(),
                    row_span: 1,
                    col_span: 1,
                })
            })
            .collect();
        let table = TableGrid {
            rows: 3,
            cols: 6,
            cells,
            warnings: vec![],
            top_y: 300.0,
            is_borderless: false,
        };
        let md = render_table_to_markdown(&table);
        assert!(md.contains("| H0 |  | H2 |  | H4 | H5 |"), "{md}");
        assert!(md.contains("| A | keep-1 |  | keep-3 |  | E |"), "{md}");
    }

    #[test]
    fn renders_merged_cells_with_html_span_attributes() {
        let grid = TableGrid {
            top_y: 100.0,
            rows: 2,
            cols: 2,
            cells: vec![
                TableCell {
                    row: 0,
                    col: 0,
                    text: "A&B".into(),
                    row_span: 2,
                    col_span: 1,
                },
                TableCell {
                    row: 0,
                    col: 1,
                    text: "Header".into(),
                    row_span: 1,
                    col_span: 1,
                },
                TableCell {
                    row: 1,
                    col: 1,
                    text: "Value".into(),
                    row_span: 1,
                    col_span: 1,
                },
            ],
            warnings: Vec::new(),
            is_borderless: false,
        };
        assert!(render_table_to_markdown(&grid).contains("<th rowspan=\"2\">A&amp;B</th>"));
    }

    #[test]
    fn renders_a_single_row_table_header_only() {
        reset_id();
        let g = make_grid(Some(TableGridOverrides {
            rows: Some(1),
            cols: Some(2),
            cells: Some(vec![
                TableCell {
                    row: 0,
                    col: 0,
                    text: "Col A".to_string(),
                    row_span: 1,
                    col_span: 1,
                },
                TableCell {
                    row: 0,
                    col: 1,
                    text: "Col B".to_string(),
                    row_span: 1,
                    col_span: 1,
                },
            ]),
            ..Default::default()
        }));
        let md = render_table_to_markdown(&g);
        assert!(md.contains("| Col A | Col B |"));
        assert!(md.contains("| --- | --- |"));
    }

    // -----------------------------------------------------------------------
    // renderPageContent: free text
    // -----------------------------------------------------------------------

    #[test]
    fn outputs_plain_text() {
        reset_id();
        let result = render_page_content(&[bx("Hello world")], &[], &[], None);
        assert!(result.contains("Hello world"));
    }

    #[test]
    fn escapes_literal_markdown_and_html_in_extracted_text() {
        let boxes = vec![
            bx_font("# literal", 600.0, 9.0),
            bx_font("*not emphasis* <tag>", 500.0, 9.0),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(result.contains("\\# literal"), "{result}");
        assert!(
            result.contains("\\*not emphasis\\* &lt;tag&gt;"),
            "{result}"
        );
    }

    #[test]
    fn preserves_numeric_reference_brackets_only() {
        let result = render_page_content(
            &[bx("See [24] and [3–5], not [Appendix A].")],
            &[],
            &[],
            None,
        );
        assert_eq!(result, "See [24] and [3–5], not \\[Appendix A\\].");
        assert_eq!(escape_square_brackets("] before [24]"), "\\] before [24]");
        assert_eq!(escape_square_brackets("[[24]]"), "\\[[24]\\]");
    }

    #[test]
    fn leading_blockquote_marker_is_escaped() {
        let result = render_page_content(&[bx("> quoted-looking text")], &[], &[], None);
        assert_eq!(result, "&gt; quoted-looking text");
    }

    #[test]
    fn merges_text_boxes_on_the_same_y_line() {
        reset_id();
        let boxes = vec![
            bx_at("first", 100.0, 500.0),
            bx_at("second", 220.0, 501.0), // Y diff=1 → same line
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(result.contains("first second"));
    }

    #[test]
    fn separates_text_boxes_on_different_y_lines() {
        reset_id();
        let boxes = vec![bx_y("line one", 600.0), bx_y("line two", 500.0)];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(result.contains("line one"));
        assert!(result.contains("line two"));
        // line one should come before line two (higher Y = earlier)
        assert!(result.find("line one").unwrap() < result.find("line two").unwrap());
    }

    // -----------------------------------------------------------------------
    // renderPageContent: heading detection
    // -----------------------------------------------------------------------

    #[test]
    fn large_font_becomes_h1_heading() {
        reset_id();
        let boxes = vec![
            bx_font("Body text", 400.0, 9.0),
            bx_font("Big Title", 600.0, 20.0),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(result.contains("# Big Title"));
    }

    #[test]
    fn large_lines_without_words_are_not_headings() {
        reset_id();
        let boxes = vec![
            bx_font("Body text", 400.0, 9.0),
            bx_font("More body text", 380.0, 9.0),
            bx_font("Still body text", 360.0, 9.0),
            bx_font("Body text again", 340.0, 9.0),
            bx_font("And again", 320.0, 9.0),
            bx_font("And once more", 300.0, 9.0),
            bx_font("1250.00", 600.0, 20.0),
            bx_font("סכום 310.25 94.10", 560.0, 14.0),
            bx_font("2024 Annual Report", 520.0, 20.0),
            bx_font("3", 480.0, 20.0),
            bx_font("March 21, 2023", 440.0, 20.0),
            // Clear of every worded heading, so nothing vouches for them.
            bx_font("□", 150.0, 20.0),
            bx_font("0 125 250 375 500", 100.0, 14.0),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(!result.contains("# 1250.00"), "{result}");
        assert!(!result.contains("# סכום"), "{result}");
        assert!(result.contains("# 2024 Annual Report"), "{result}");
        assert!(result.contains("\n\n□\n\n"), "{result}");
        assert!(result.ends_with("\n\n0 125 250 375 500"), "{result}");
        // A bare number and a date keep the size rule's verdict.
        assert!(result.contains("# 3"), "{result}");
        assert!(result.contains("# March 21, 2023"), "{result}");
    }

    #[test]
    fn only_decimal_amounts_make_a_line_of_amounts() {
        assert!(is_line_of_amounts("1250.00"));
        assert!(is_line_of_amounts(".00"));
        assert!(is_line_of_amounts("1,250.00 310.25"));
        assert!(is_line_of_amounts("Net 1250.00 310.25"));
        assert!(is_line_of_amounts("12,50%"));
        assert!(is_line_of_amounts("310.25₪ (94.10)"));
        for heading in ["3", "1.2", "2023", "1.2 Results", "Total 1250.00"] {
            assert!(!is_line_of_amounts(heading), "{heading}");
        }
    }

    #[test]
    fn a_line_has_no_words_without_a_letter_or_a_section_number() {
        for wordless in [
            "576772206016",
            "0 800 119 039",
            "0 125 250 375 500",
            "□",
            "{",
            "1999 - 2003",
        ] {
            assert!(has_no_words(wordless), "{wordless}");
        }
        for worded in [
            "3",
            "12",
            "5.",
            "1.2",
            "2023",
            "§ 570.6",
            "Chapter 1",
            "March 21, 2023",
            "第3章",
        ] {
            assert!(!has_no_words(worded), "{worded}");
        }
    }

    #[test]
    fn a_wordless_line_stays_in_the_heading_it_continues() {
        reset_id();
        let boxes = vec![
            bx_font("Body line 1", 300.0, 9.0),
            bx_font("Body line 2", 280.0, 9.0),
            bx_font("Body line 3", 260.0, 9.0),
            bx_font("Registrations by County", 620.0, 20.0),
            bx_font("1999 - 2003", 600.0, 20.0),
            bx_font("1999 - 2003", 450.0, 20.0),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(
            result.contains("# Registrations by County 1999 - 2003"),
            "{result}"
        );
        // The same line standing alone is not a heading.
        assert_eq!(
            result.lines().filter(|l| l.starts_with('#')).count(),
            1,
            "{result}"
        );
    }

    #[test]
    fn math_in_heading_keeps_latex_and_scripts() {
        let boxes = vec![
            bx_font("Body text", 400.0, 9.0),
            bx_font("Bounds ‖x‖\u{E002}2\u{E003} ≤ ‖y‖", 600.0, 20.0),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(
            result.contains(r"# Bounds $\|x\|_{2} \le \|y\|$"),
            "{result}"
        );
    }

    #[test]
    fn a_page_written_in_greek_keeps_its_greek_as_text() {
        // The short line shows no letter only written Greek uses; the
        // page's other line decides for it.
        let boxes = vec![
            bx_y("σύμφωνα με τα άρθρα 25 έως 39", 600.0),
            bx_y("39 και 42 και 43,", 500.0),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(!result.contains('$'), "{result}");
        assert!(result.contains("39 και 42 και 43,"), "{result}");
        // The same short line on a page of notation is math.
        let result = render_page_content(&[bx_y("39 και 42 και 43,", 500.0)], &[], &[], None);
        assert!(result.contains('$'), "{result}");
    }

    #[test]
    fn medium_font_becomes_h2_heading() {
        reset_id();
        let boxes = vec![
            bx_font("Body text", 400.0, 9.0),
            bx_font("Section", 600.0, 14.0),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(result.contains("## Section"));
    }

    #[test]
    fn bold_slightly_larger_font_becomes_h3_heading() {
        reset_id();
        let boxes = vec![
            bx_font("Body text", 400.0, 9.0),
            bx_bold_font("Subsection", 600.0, 11.0),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(result.contains("### Subsection"));
    }

    #[test]
    fn different_heading_levels_do_not_merge() {
        reset_id();
        let boxes = vec![
            bx_font("Body 1", 200.0, 9.0),
            bx_font("Body 2", 180.0, 9.0),
            bx_font("Body 3", 160.0, 9.0),
            bx_font("Chapter Title", 700.0, 20.0), // # (ratio 2.2)
            bx_font("Section Title", 670.0, 14.0), // ## (ratio 1.5)
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(result.contains("# Chapter Title"));
        assert!(result.contains("## Section Title"));
        // They should be separate headings, not merged
        // Exact line-start matching (## is a substring of #)
        let h1_count_real = result.lines().filter(|l| l.starts_with("# ")).count();
        let h2_count_real = result.lines().filter(|l| l.starts_with("## ")).count();
        assert_eq!(h1_count_real, 1);
        assert_eq!(h2_count_real, 1);
    }

    #[test]
    fn same_size_text_does_not_become_a_heading() {
        reset_id();
        let boxes = vec![
            bx_font("Regular A", 600.0, 9.0),
            bx_font("Regular B", 500.0, 9.0),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(!result.lines().any(|l| l.starts_with('#')));
    }

    #[test]
    fn merges_consecutive_same_level_headings_wrapped_title() {
        reset_id();
        // Need enough body-sized boxes to establish modal font size
        let boxes = vec![
            bx_font("Body line 1", 300.0, 9.0),
            bx_font("Body line 2", 280.0, 9.0),
            bx_font("Body line 3", 260.0, 9.0),
            bx_font("Long Title Part One", 620.0, 20.0),
            bx_font("Part Two of Title", 605.0, 20.0),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        // Both parts should be in a single # heading, joined with a space
        assert!(result.contains("# Long Title Part One Part Two of Title"));
        let heading_count = result.lines().filter(|l| l.starts_with("# ")).count();
        assert_eq!(heading_count, 1);
    }

    // -----------------------------------------------------------------------
    // renderPageContent: text + tables ordering
    // -----------------------------------------------------------------------

    #[test]
    fn orders_text_and_tables_by_y_position() {
        reset_id();
        let title = bx_font("Title", 700.0, 20.0);
        let g = make_grid(Some(TableGridOverrides {
            top_y: Some(300.0),
            ..Default::default()
        }));
        let result = render_page_content(&[title], &[g], &[], None);
        let title_pos = result.find("Title").unwrap();
        let table_pos = result.find("| Name |").unwrap();
        assert!(title_pos < table_pos);
    }

    #[test]
    fn includes_both_text_and_table_content() {
        reset_id();
        let result =
            render_page_content(&[bx_y("Some text", 600.0)], &[make_grid(None)], &[], None);
        assert!(result.contains("Some text"));
        assert!(result.contains("| Name | Role |"));
    }

    // -----------------------------------------------------------------------
    // renderPageContent: image blocks
    // -----------------------------------------------------------------------

    #[test]
    fn includes_image_markdown_at_correct_position() {
        reset_id();
        let title = bx_font("Section Title", 700.0, 20.0);
        let body = bx_y("Body text below", 300.0);
        let image_blocks = vec![ImageBlock {
            top_y: 500.0,
            markdown: "![diagram](images/fig1.png)".to_string(),
        }];
        let result = render_page_content(&[title, body], &[], &image_blocks, None);

        assert!(result.contains("![diagram](images/fig1.png)"));
        // Image should be between title and body
        let title_pos = result.find("Section Title").unwrap();
        let img_pos = result.find("![diagram]").unwrap();
        let body_pos = result.find("Body text below").unwrap();
        assert!(title_pos < img_pos);
        assert!(img_pos < body_pos);
    }

    #[test]
    fn includes_html_comment_placeholders() {
        reset_id();
        let image_blocks = vec![ImageBlock {
            top_y: 500.0,
            markdown: "<!-- image: p5-img0 (page 5, 400x200pt) -->".to_string(),
        }];
        let result = render_page_content(&[], &[], &image_blocks, None);
        assert!(result.contains("<!-- image: p5-img0"));
    }

    // -----------------------------------------------------------------------
    // renderPageContent: paragraph wrap merging
    // -----------------------------------------------------------------------

    #[test]
    fn dehyphenates_wrapped_lines() {
        reset_id();
        let boxes = vec![
            bx_y("several knowledge-based processing tech-", 520.0),
            bx_y("niques were combined into one system.", 508.0),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(result.contains("techniques"), "{result}");
    }

    #[test]
    fn keeps_hyphen_when_joining_a_compound_word() {
        reset_id();
        let boxes = vec![
            bx_y("we evaluated the new state-of-the-", 520.0),
            bx_y("art system on every benchmark corpus.", 508.0),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(result.contains("state-of-the-art"), "{result}");
    }

    #[test]
    fn tiny_font_pages_still_merge_paragraph_wraps() {
        reset_id();
        // All boxes below MIN_BODY_FONT_SIZE: the modal fallback must
        // still produce a body size so wraps merge (gap 6 <= 2*5).
        let boxes = vec![
            make_box(
                "a very small line of dictionary tex-",
                100.0,
                520.0,
                100.0,
                5.0,
                5.0,
                false,
            ),
            make_box(
                "tual content continues here",
                100.0,
                514.0,
                100.0,
                5.0,
                5.0,
                false,
            ),
        ];
        let result = render_page_content(&boxes, &[], &[], None);
        assert!(result.contains("textual"), "{result}");
    }

    // -----------------------------------------------------------------------
    // renderPageContent: numbers are content
    // -----------------------------------------------------------------------

    /// Page numbers are chrome, and chrome is decided before render with
    /// the whole document in view (headers.rs). Render sees one page and
    /// keeps every number it is given, whatever its value.
    #[test]
    fn keeps_standalone_numbers_near_the_bottom() {
        for number in ["1", "42"] {
            reset_id();
            let boxes = vec![bx_y("Real content", 500.0), bx_y(number, 50.0)];
            let result = render_page_content(&boxes, &[], &[], None);
            assert!(result.ends_with(number), "{number}: {result}");
        }
    }
}
