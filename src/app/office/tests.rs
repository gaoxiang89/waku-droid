use super::*;
use std::io::{Cursor, Write};
use zip::{ZipWriter, write::SimpleFileOptions};

fn package(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for &(name, text) in parts {
        zip.start_file(
            name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn workbook(rows: &str) -> Vec<u8> {
    package(&[
        (
            "xl/workbook.xml",
            r#"<workbook xmlns="urn:excel" xmlns:r="urn:rel"><sheets><sheet name="清单" r:id="r2"/><sheet name="Summary" r:id="r1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<Relationships><Relationship Id="r1" Target="worksheets/one.xml"/><Relationship Id="r2" Target="/xl/worksheets/two.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/one.xml",
            r#"<worksheet><sheetData><row><c t="inlineStr"><is><t>OK</t></is></c></row></sheetData></worksheet>"#,
        ),
        (
            "xl/worksheets/two.xml",
            &format!("<worksheet xmlns=\"urn:excel\"><sheetData>{rows}</sheetData></worksheet>"),
        ),
        (
            "xl/sharedStrings.xml",
            r#"<sst><si><r><t>零</t></r><r><t>件</t></r></si></sst>"#,
        ),
    ])
}

#[test]
fn word_long_tables_repeat_headers_without_dropping_rows() {
    let rows = (0..75)
        .map(|i| format!("<tr><tc><p><r><t>item{i}</t></r></p></tc></tr>"))
        .collect::<String>();
    let bytes = package(&[(
        "word/document.xml",
        &format!("<document><body><tbl>{rows}</tbl></body></document>"),
    )]);
    let Content::Document { pages, .. } = parse::parse(&bytes, false).unwrap() else {
        panic!()
    };
    assert_eq!(pages.len(), 3);
    assert!(pages.iter().all(|p| p.starts_with("|item0 |\n|---|")));
    let text = pages.join("");
    for i in 1..75 {
        assert_eq!(text.matches(&format!("item{i} |")).count(), 1);
    }
}

#[test]
fn excel_dates_apply_only_to_cells_with_date_styles() {
    for (epoch, expected) in [("0", "1900-03-01 12:00:00"), ("1", "1904-03-02 12:00:00")] {
        let bytes = package(&[
            (
                "xl/workbook.xml",
                &format!(
                    r#"<workbook><workbookPr date1904="{epoch}"/><sheets><sheet id="a"/></sheets></workbook>"#
                ),
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="a" Target="sheet.xml"/></Relationships>"#,
            ),
            (
                "xl/sheet.xml",
                r#"<worksheet><sheetData><row><c s="1"><v>61.5</v></c><c><v>61.5</v></c></row></sheetData></worksheet>"#,
            ),
            (
                "xl/styles.xml",
                r#"<styleSheet><cellXfs><xf numFmtId="0"/><xf numFmtId="22"/></cellXfs></styleSheet>"#,
            ),
        ]);
        let Content::Workbook(sheets) = parse::parse(&bytes, true).unwrap() else {
            panic!()
        };
        assert_eq!(&*sheets[0].cells[&(0, 0)], expected);
        assert_eq!(&*sheets[0].cells[&(0, 1)], "61.5");
    }
}

#[test]
fn routes_modern_office_only() {
    assert!(supports("data/BOM.XLSX"));
    assert!(supports("notes.DoCx"));
    for name in [
        "x.xls",
        "x.doc",
        "a.xlsx.txt",
        "test.docx/README",
        "image.png",
    ] {
        assert!(!supports(name));
    }
    assert_eq!(column(0), "A");
    assert_eq!(column(26), "AA");
    assert_eq!(column(16383), "XFD");
}

#[test]
fn workbook_preserves_sparse_addresses_sheet_order_and_formula_results() {
    let bytes = workbook(
        r#"<row r="2"><c r="C2" t="s"><v>0</v></c><c r="AA2"><f>1+2</f><v>3</v></c><c r="AB2"><f>A1</f></c></row><row r="1048576"><c r="XFD1048576" t="b"><v>1</v></c></row>"#,
    );
    let Content::Workbook(sheets) = parse::parse(&bytes, true).unwrap() else {
        panic!()
    };
    assert_eq!(sheets[0].name, "清单");
    assert_eq!(sheets[0].cells.len(), 4);
    assert_eq!(&*sheets[0].cells[&(1, 2)], "零件");
    assert_eq!(&*sheets[0].cells[&(1, 26)], "3");
    assert_eq!(&*sheets[0].cells[&(1, 27)], "=A1");
    assert_eq!(&*sheets[0].cells[&(1048575, 16383)], "TRUE");
    assert_eq!(&*sheets[1].cells[&(0, 0)], "OK");
}

#[test]
fn word_formats_body_and_resolves_only_embedded_images() {
    let bytes = package(&[
        (
            "word/document.xml",
            r#"<w:document xmlns:w="urn:word" xmlns:r="urn:rel" xmlns:a="urn:drawing"><w:body>
        <w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>结构</w:t></w:r></w:p>
        <w:p><w:r><w:rPr><w:b/></w:rPr><w:t>内容</w:t></w:r><w:r><w:drawing><a:blip r:embed="img"/></w:drawing></w:r></w:p>
        <w:p><w:hyperlink r:id="url"><w:r><w:t>Link</w:t></w:r></w:hyperlink></w:p>
        <w:tbl><w:tr><w:tc><w:p><w:r><w:t>A|B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
        <w:p><w:r><w:t>![file](/secret)</w:t></w:r></w:p></w:body></w:document>"#,
        ),
        (
            "word/_rels/document.xml.rels",
            r#"<Relationships><Relationship Id="img" Target="media/test.svg"/><Relationship Id="url" Target="https://example.com"/></Relationships>"#,
        ),
        (
            "word/media/test.svg",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"/>"#,
        ),
    ]);
    let Content::Document { pages, images } = parse::parse(&bytes, false).unwrap() else {
        panic!()
    };
    for fragment in [
        "## 结构",
        "**内容**",
        "![image](/media/0)",
        "[Link](<https://example.com>)",
        "A\\|B",
        "|---|",
        "\\!\\[file\\]",
    ] {
        assert!(pages[0].contains(fragment), "{fragment}: {:?}", pages);
    }
    assert_eq!(images["/media/0"].format(), gpui::ImageFormat::Svg);
}

#[test]
fn invalid_archives_and_out_of_range_addresses_fail_cleanly() {
    assert!(parse::parse(b"bad", false).is_err());
    assert!(parse::parse(&workbook(r#"<row r="0"/>"#), true).is_err());
    assert!(parse::parse(&workbook(r#"<row><c r="XFE1"/></row>"#), true).is_err());
    let dtd = package(&[(
        "word/document.xml",
        "<!DOCTYPE doc [<!ENTITY t 'text'>]><doc><body/></doc>",
    )]);
    assert!(parse::parse(&dtd, false).is_err());
}

#[test]
fn large_sheet_keeps_only_populated_cells() {
    let rows = (1..=25000)
        .map(|r| {
            format!(
                r#"<row r="{r}"><c r="A{r}"><v>{r}</v></c><c r="ZZ{r}" t="s"><v>0</v></c></row>"#
            )
        })
        .collect::<String>();
    let bytes = workbook(&rows);
    let start = Instant::now();
    let Content::Workbook(sheets) = parse::parse(&bytes, true).unwrap() else {
        panic!()
    };
    eprintln!(
        "25,000 rows, 50,000 cells, {} compressed bytes: {:?}",
        bytes.len(),
        start.elapsed()
    );
    assert_eq!(sheets[0].cells.len(), 50000);
    assert_eq!(sheets[0].cols, 702);
    assert!(Arc::ptr_eq(
        &sheets[0].cells[&(0, 701)],
        &sheets[0].cells[&(24999, 701)]
    ));
}
