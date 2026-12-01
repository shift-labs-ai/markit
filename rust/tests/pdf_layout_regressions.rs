//! Layout invariants for invoices, payslips and reports, on synthetic
//! PDFs: the documents that show these shapes carry personal data.
//!
//! - mirrored text state (negative Tf and Tz under a y-flipped CTM, as
//!   pdf-lib payroll output sets it) keeps every word and space
//! - a table ruled by rows alone stays one table, while rules that only
//!   cross a page gutter leave two columns of prose in reading order
//! - a row-ruled table beside a block of text is read as one unit
//! - cells of a ruled table running over several pages survive running
//!   header removal, and running headers still go
//!
//! Lines of amounts set larger than the body are covered in render.rs.

use markit::converters::pdf::index::PdfConverter;
use markit::types::{Converter, StreamInfo};

/// Assemble a PDF from page content streams, Helvetica as /F1, with a
/// correct xref table.
fn build_pdf(width: f64, height: f64, pages: &[String]) -> Vec<u8> {
    let n = pages.len();
    // 1 catalog, 2 pages, 3 font, then (page, contents) pairs.
    let mut objects: Vec<String> = Vec::new();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".into());
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {n} >>",
        kids.join(" ")
    ));
    objects.push(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    );
    for (i, content) in pages.iter().enumerate() {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            5 + 2 * i
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref_at = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref_at}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn convert(pdf: &[u8]) -> String {
    let info = StreamInfo {
        extension: Some(".pdf".into()),
        ..Default::default()
    };
    PdfConverter
        .convert(pdf, &info)
        .expect("conversion")
        .markdown
}

fn text(x: f64, y: f64, size: f64, s: &str) -> String {
    format!("BT /F1 {size} Tf {x} {y} Td ({s}) Tj ET\n")
}

fn hrule(x0: f64, x1: f64, y: f64) -> String {
    format!("{x0} {y} m {x1} {y} l S\n")
}

/// `lines` lines of two-column prose at an 11pt pitch from `top` down,
/// reading `Left {name} line {k}` and `right {name} line {k}`.
fn two_columns(name: &str, top: f64, lines: usize) -> String {
    (0..lines)
        .map(|k| {
            let y = top - 11.0 * k as f64;
            text(
                40.0,
                y,
                9.0,
                &format!("Left {name} line {k} runs on to the gutter and"),
            ) + &text(
                310.0,
                y,
                9.0,
                &format!("right {name} line {k} runs to the margin and"),
            )
        })
        .collect()
}

/// The left column is read to its last line before the right one starts.
fn assert_columns_in_turn(md: &str, name: &str, lines: usize) {
    let last_left = md
        .find(&format!("Left {name} line {}", lines - 1))
        .expect("left column");
    let first_right = md
        .find(&format!("right {name} line 0"))
        .expect("right column");
    assert!(last_left < first_right, "columns interleaved:\n{md}");
}

/// pdf-lib payroll output: y-down page via `1 0 0 -1 0 H cm`, negative
/// font size, and Tz -100. The three flips cancel; every word and space
/// must survive, and each run sits where its glyphs are drawn: to the
/// right of an upright run that starts the same line.
#[test]
fn mirrored_text_state_keeps_words_and_spaces() {
    let mut content = text(40.0, 742.0, 12.0, "Upright");
    content.push_str("q 1 0 0 -1 0 842 cm -100 Tz\n");
    content.push_str("BT /F1 -12 Tf 1 0 0 1 100 100 Tm (then mirrored words follow) Tj ET\n");
    let lines = [
        "Example Corp payslip for November",
        "Employee number 0042 department archives",
        "Gross salary 1250.00 net salary 940.75",
    ];
    for (i, line) in lines.iter().enumerate() {
        // y-down: baseline grows downward from the top.
        content.push_str(&format!(
            "BT /F1 -12 Tf 1 0 0 1 60 {} Tm ({line}) Tj ET\n",
            140 + 20 * i
        ));
    }
    content.push('Q');
    let md = convert(&build_pdf(595.0, 842.0, &[content]));
    for line in lines {
        assert!(md.contains(line), "missing {line:?} in:\n{md}");
    }
    assert!(
        md.contains("Upright then mirrored words follow"),
        "mirrored run misplaced:\n{md}"
    );
}

/// One negative sign alone, Tf or Tz, draws the run leftward from its
/// origin. Both runs start past the right edge of the page and reach
/// back onto it, so they are kept only if their boxes follow the glyphs.
#[test]
fn a_run_mirrored_by_one_sign_lies_where_it_is_drawn() {
    let content = "BT /F1 12 Tf -100 Tz 1 0 0 1 600 700 Tm (negative scaling) Tj ET\n\
                   BT /F1 -12 Tf 100 Tz 1 0 0 1 600 600 Tm (negative size) Tj ET";
    let md = convert(&build_pdf(595.0, 842.0, &[content.to_string()]));
    assert!(md.contains("negative scaling"), "{md}");
    assert!(md.contains("negative size"), "{md}");
}

/// A positive Tz below 100 keeps consecutive runs whole and in order.
#[test]
fn horizontal_scaling_keeps_adjacent_runs_in_order() {
    let content = "BT /F1 12 Tf 50 Tz 1 0 0 1 60 700 Tm (Alpha Beta) Tj (Gamma Delta) Tj ET";
    let md = convert(&build_pdf(595.0, 842.0, &[content.to_string()]));
    assert!(md.contains("Alpha Beta"), "{md}");
    assert!(md.contains("Gamma Delta"), "{md}");
    let a = md.find("Alpha").unwrap();
    let g = md.find("Gamma").unwrap();
    assert!(a < g, "runs out of order: {md}");
}

/// A ruled label/amount table under a header block: the whitespace
/// between labels and amounts is crossed by every row rule and must not
/// split the page into two columns.
#[test]
fn ruled_label_amount_table_is_not_split_into_columns() {
    let mut content = String::new();
    content.push_str(&text(40.0, 780.0, 18.0, "Tax Invoice"));
    content.push_str(&text(40.0, 750.0, 9.0, "Account number: 1234"));
    content.push_str(&text(300.0, 750.0, 9.0, "Invoice date: September 1"));
    content.push_str(&text(40.0, 738.0, 9.0, "Address: Example Street 4"));
    content.push_str(&text(300.0, 738.0, 9.0, "Total amount: USD 42.00"));
    content.push_str(&text(40.0, 690.0, 12.0, "Detail"));
    let rows = [
        ("Service A", "USD 10.00"),
        ("Charges", "USD 8.47"),
        ("VAT", "USD 1.53"),
        ("Service B", "USD 20.00"),
        ("Charges", "USD 16.95"),
        ("VAT", "USD 3.05"),
        ("Service C", "USD 12.00"),
        ("Charges", "USD 10.17"),
        ("VAT", "USD 1.83"),
    ];
    let mut y = 670.0;
    content.push_str(&hrule(40.0, 560.0, y + 14.0));
    for (label, amount) in rows {
        content.push_str(&text(44.0, y, 9.0, label));
        content.push_str(&text(500.0, y, 9.0, amount));
        content.push_str(&hrule(40.0, 560.0, y - 5.0));
        y -= 19.0;
    }
    // The table's outer frame, outside the text it encloses.
    content.push_str(&format!(
        "40 {} m 40 684 l S 560 {} m 560 684 l S\n",
        y + 14.0,
        y + 14.0
    ));
    let md = convert(&build_pdf(595.0, 842.0, &[content]));
    assert!(md.contains("| Service B | USD 20.00 |"), "{md}");
    assert!(md.contains("| Charges | USD 16.95 |"), "{md}");
}

/// An invoice header: the billing address on the left and, beside it,
/// a summary table ruled by rows. Their lines do not share baselines,
/// so read across the page they interleave; each is read whole.
#[test]
fn ruled_summary_beside_an_address_reads_as_two_blocks() {
    let mut c = text(40.0, 790.0, 18.0, "Tax Invoice");
    c.push_str(&text(
        40.0,
        770.0,
        8.0,
        "Questions about this bill go to the billing desk of Example Corp.",
    ));
    let address = [
        "Account number:",
        "Example Corp",
        "ATTN: A. Person",
        "4 Example Street",
        "Springfield, 12345",
    ];
    for (i, line) in address.iter().enumerate() {
        c.push_str(&text(36.0, 652.0 - 14.0 * i as f64, 10.0, line));
    }
    c.push_str(&text(250.0, 660.0, 14.0, "Summary"));
    let rows = [
        ("Invoice number:", "INV-0042"),
        ("Invoice date:", "September 1"),
        ("Total amount", "USD 42.00"),
        ("Total tax", "USD 6.41"),
    ];
    for (i, (label, value)) in rows.iter().enumerate() {
        let y = 637.0 - 19.0 * i as f64;
        c.push_str(&hrule(245.0, 559.0, y + 13.0));
        c.push_str(&text(250.0, y, 10.0, label));
        c.push_str(&text(500.0, y, 10.0, value));
    }
    let md = convert(&build_pdf(595.0, 842.0, &[c]));
    let address_md = address.join("\n\n");
    assert!(md.contains(&address_md), "address interleaved:\n{md}");
    for (label, value) in rows {
        assert!(md.contains(&format!("| {label} | {value} |")), "{md}");
    }
    assert!(
        md.find("Springfield").unwrap() < md.find("Summary").unwrap(),
        "{md}"
    );
}

/// A ruled table continuing over five pages: its first rows sit in the
/// top band and repeat their labels ("Charges", "VAT", "Total") on every
/// page. They are cells, each beside a value and between row rules, and
/// must survive. The real running header above them must still go.
#[test]
fn repeated_cells_of_a_ruled_table_are_not_running_headers() {
    let pages: Vec<String> = (1..=5)
        .map(|page| {
            let mut c = String::new();
            c.push_str(&text(40.0, 820.0, 8.0, "Example Corp running header"));
            c.push_str(&text(540.0, 820.0, 8.0, &format!("{page}")));
            for (row, label) in ["Charges", "VAT", "Total"].iter().enumerate() {
                let y = 790.0 - 19.0 * row as f64;
                c.push_str(&text(44.0, y, 9.0, label));
                c.push_str(&text(500.0, y, 9.0, &format!("USD {page}{row}7.18")));
                c.push_str(&hrule(40.0, 560.0, y - 5.0));
            }
            for k in 0..12 {
                c.push_str(&text(
                    44.0,
                    680.0 - 30.0 * k as f64,
                    10.0,
                    &format!("Body line {k} on page {page} with enough words to read as prose."),
                ));
            }
            c
        })
        .collect();
    let md = convert(&build_pdf(595.0, 842.0, &pages));
    let pages_md: Vec<&str> = md.split("<!-- page").skip(1).collect();
    assert_eq!(pages_md.len(), 5, "{md}");
    for (i, page) in pages_md.iter().enumerate() {
        for label in ["Charges", "VAT", "Total"] {
            assert!(
                page.contains(label),
                "page {}: {label} stripped:\n{page}",
                i + 1
            );
        }
        assert!(
            !page.contains("running header"),
            "page {}: running header kept:\n{page}",
            i + 1
        );
    }
}

/// A running header whose neighbour on the line changes every page
/// ("Page 3 of 5") is stripped: the neighbour is a page label, not a
/// row's value.
#[test]
fn running_header_beside_a_changing_page_label_is_still_stripped() {
    let pages: Vec<String> = (1..=5)
        .map(|page| {
            let mut c = String::new();
            c.push_str(&text(40.0, 820.0, 8.0, "Quarterly report for Example Corp"));
            c.push_str(&text(480.0, 820.0, 8.0, &format!("Page {page} of 5")));
            for k in 0..14 {
                c.push_str(&text(
                    44.0,
                    740.0 - 30.0 * k as f64,
                    10.0,
                    &format!("Body line {k} on page {page} with enough words to read as prose."),
                ));
            }
            c
        })
        .collect();
    let md = convert(&build_pdf(595.0, 842.0, &pages));
    assert!(!md.contains("Quarterly report for Example Corp"), "{md}");
    assert!(md.contains("Body line 0 on page 3"), "{md}");
}

/// A headline band underlined by page-wide rules over two columns of
/// prose: the rules cross the gutter but separate no rows, and the
/// columns must still be read one after the other.
#[test]
fn rules_under_a_headline_do_not_merge_prose_columns() {
    // Headline, rules and columns packed closely, as in a magazine
    // spread: no vertical gap sets the headline apart as its own band.
    let mut c = text(40.0, 712.0, 30.0, "A headline across both columns");
    for y in [703.0, 700.0, 697.0] {
        c.push_str(&hrule(40.0, 555.0, y));
    }
    c.push_str(&two_columns("column", 684.0, 12));
    let md = convert(&build_pdf(595.0, 842.0, &[c]));
    assert_columns_in_turn(&md, "column", 12);
}

/// A chart set into two columns of prose: its gridlines cross the gutter
/// between lines of text, but most of the page's lines are nowhere near
/// a rule. The columns must still be read one after the other.
#[test]
fn gridlines_of_a_chart_do_not_merge_prose_columns() {
    let mut c = String::new();
    for y in [650.0, 646.0, 642.0, 638.0, 634.0, 630.0] {
        c.push_str(&hrule(40.0, 555.0, y));
    }
    c.push_str(&two_columns("column", 760.0, 20));
    let md = convert(&build_pdf(595.0, 842.0, &[c]));
    assert_columns_in_turn(&md, "column", 20);
}

/// A running header that sits over a ruled form on one page only is
/// still a running header: one page of rules does not make it a cell.
#[test]
fn running_header_over_a_ruled_form_on_one_page_is_still_stripped() {
    let pages: Vec<String> = (1..=6)
        .map(|page| {
            let mut c = String::new();
            c.push_str(&text(44.0, 800.0, 9.0, "Example Corp incident file"));
            c.push_str(&text(
                400.0,
                800.0,
                9.0,
                &format!("Section {page} of the record"),
            ));
            if page == 1 {
                c.push_str(&hrule(40.0, 560.0, 795.0));
                c.push_str(&text(44.0, 781.0, 9.0, "Location"));
                c.push_str(&text(400.0, 781.0, 9.0, "Springfield"));
                c.push_str(&hrule(40.0, 560.0, 776.0));
            }
            for k in 0..14 {
                c.push_str(&text(
                    44.0,
                    700.0 - 30.0 * k as f64,
                    10.0,
                    &format!("Body line {k} on page {page} with enough words to read as prose."),
                ));
            }
            c
        })
        .collect();
    let md = convert(&build_pdf(595.0, 842.0, &pages));
    assert!(!md.contains("Example Corp incident file"), "{md}");
    assert!(md.contains("Springfield"), "{md}");
}

/// A two-column paper with a dense full-width table: the table's few
/// rules cross the gutter and its many cells sit against them, but the
/// region is mostly prose. The columns must still be read in turn.
#[test]
fn full_width_table_does_not_merge_prose_columns() {
    let mut c = two_columns("intro", 780.0, 2);
    for y in [762.0, 740.0, 707.0, 674.0] {
        c.push_str(&hrule(40.0, 555.0, y));
    }
    for row in 0..8 {
        let y = 752.0 - 11.0 * row as f64;
        for col in 0..12 {
            c.push_str(&text(
                42.0 + 43.0 * col as f64,
                y,
                7.0,
                &format!("{row}.{col}0"),
            ));
        }
    }
    c.push_str(&two_columns("column", 660.0, 12));
    let md = convert(&build_pdf(595.0, 842.0, &[c]));
    assert_columns_in_turn(&md, "column", 12);
}
