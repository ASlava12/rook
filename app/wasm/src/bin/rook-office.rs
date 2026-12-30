//! Office Open XML text extraction. Read bounded members in memory only.
use roxmltree::{Document, Node, ParsingOptions};
use std::{
    collections::HashMap,
    io::{self, Cursor, Read, Write},
};
use zip::ZipArchive;

const INPUT: usize = 16 << 20;
const OUTPUT: usize = 1 << 20;
type Result<T> = std::result::Result<T, &'static str>;
type Archive<'a> = ZipArchive<Cursor<&'a [u8]>>;
const INVALID: &str = "invalid";
const LIMIT: &str = "limit";

fn member(zip: &mut Archive<'_>, name: &str, budget: &mut usize) -> Result<String> {
    let f = zip.by_name(name).map_err(|_| INVALID)?;
    if f.size() > *budget as u64 {
        return Err(LIMIT);
    }
    let mut text = String::new();
    f.take(*budget as u64 + 1).read_to_string(&mut text).map_err(|_| INVALID)?;
    *budget = budget.checked_sub(text.len()).ok_or(LIMIT)?;
    Ok(text)
}
fn xml(text: &str) -> Result<Document<'_>> {
    Document::parse_with_options(
        text,
        ParsingOptions { allow_dtd: false, nodes_limit: 100_000, ..Default::default() },
    )
    .map_err(|_| INVALID)
}
fn named(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().name() == name
}
fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes().find(|a| a.name() == name).map(|a| a.value())
}
fn hidden(n: Node<'_, '_>) -> bool {
    matches!(attr(n, "hidden"), Some("1" | "true" | "on"))
}

#[derive(Default)]
struct Excerpts {
    rows: Vec<(String, String, String, bool)>,
    bytes: usize,
}
impl Excerpts {
    fn add(&mut self, section: &str, location: String, value: &str, formula: bool) -> Result<()> {
        if value.trim().is_empty() {
            return Ok(());
        }
        self.bytes += section.len() + location.len() + value.len();
        if self.bytes > OUTPUT || self.rows.len() >= 12000 || value.len() > 65536 {
            return Err(LIMIT);
        }
        self.rows.push((section.into(), location, value.into(), formula));
        Ok(())
    }
}
fn word(data: &str, out: &mut Excerpts) -> Result<()> {
    let doc = xml(data)?;
    if !named(doc.root_element(), "document") {
        return Err(INVALID);
    }
    let body = doc.root_element().children().find(|n| named(*n, "body")).ok_or(INVALID)?;
    for (i, p) in body.descendants().filter(|n| named(*n, "p")).enumerate() {
        if p.ancestors().any(|n| named(n, "del") || named(n, "moveFrom")) {
            continue;
        }
        let mut value = String::new();
        for r in p.descendants().filter(|n| named(*n, "r")) {
            if r.ancestors().find(|n| named(*n, "p")) != Some(p)
                || r.ancestors().take_while(|n| *n != p).any(|n| named(n, "del") || named(n, "moveFrom"))
            {
                continue;
            }
            if r.children()
                .filter(|n| named(*n, "rPr"))
                .any(|n| n.children().any(|v| named(v, "vanish") || named(v, "webHidden")))
            {
                continue;
            }
            for t in r.children().filter(Node::is_element) {
                match t.tag_name().name() {
                    "t" => value.push_str(t.text().unwrap_or_default()),
                    "tab" => value.push('\t'),
                    "br" | "cr" => value.push('\n'),
                    _ => {}
                }
            }
        }
        out.add("", (i + 1).to_string(), &value, false)?;
    }
    Ok(())
}

fn rich(n: Node<'_, '_>) -> String {
    n.descendants()
        .filter(|t| named(*t, "t") && !t.ancestors().any(|a| named(a, "rPh")))
        .filter_map(|t| t.text())
        .collect()
}
fn column(cell: &str) -> Result<usize> {
    let width = cell.bytes().take_while(u8::is_ascii_uppercase).count();
    if !(1..=3).contains(&width) || cell.len() > 10 {
        return Err(INVALID);
    }
    let index = cell[..width].bytes().fold(0usize, |x, b| x * 26 + (b - b'A' + 1) as usize);
    if index > 16384 || !matches!(cell[width..].parse::<usize>(), Ok(1..=1048576)) {
        return Err(INVALID);
    }
    Ok(index)
}
fn sheet(data: &str, name: &str, strings: &[String], out: &mut Excerpts) -> Result<()> {
    let doc = xml(data)?;
    if !named(doc.root_element(), "worksheet") {
        return Err(INVALID);
    }
    let mut excluded = vec![false; 16385];
    let mut budget = 65536usize;
    for col in doc.descendants().filter(|n| named(*n, "col") && hidden(*n)) {
        let num = |key| attr(col, key).and_then(|v| v.parse::<usize>().ok()).ok_or(INVALID);
        let (lo, hi) = (num("min")?, num("max")?);
        if lo == 0 || lo > hi || hi > 16384 {
            return Err(INVALID);
        }
        budget = budget.checked_sub(hi - lo + 1).ok_or(LIMIT)?;
        excluded[lo..=hi].fill(true);
    }
    let rows = doc.root_element().children().find(|n| named(*n, "sheetData")).ok_or(INVALID)?;
    for row in rows.children().filter(|r| named(*r, "row") && !hidden(*r)) {
        for cell in row.children().filter(|c| named(*c, "c")) {
            let addr = attr(cell, "r").ok_or(INVALID)?;
            if excluded[column(addr)?] {
                continue;
            }
            let formula = cell.children().any(|n| named(n, "f"));
            let raw = cell.children().find(|n| named(*n, "v")).and_then(|n| n.text()).unwrap_or_default();
            let inline;
            let value = match attr(cell, "t") {
                Some("inlineStr") => {
                    inline = rich(cell);
                    &inline
                }
                Some("s") => strings.get(raw.parse::<usize>().map_err(|_| INVALID)?).ok_or(INVALID)?.as_str(),
                Some("b") => {
                    if raw == "1" {
                        "TRUE"
                    } else {
                        "FALSE"
                    }
                }
                _ => raw,
            };
            out.add(name, addr.to_owned(), value, formula)?;
        }
    }
    Ok(())
}

fn excel(zip: &mut Archive<'_>, budget: &mut usize, out: &mut Excerpts) -> Result<()> {
    let mut strings = Vec::new();
    if zip.file_names().any(|n| n == "xl/sharedStrings.xml") {
        let data = member(zip, "xl/sharedStrings.xml", budget)?;
        let doc = xml(&data)?;
        strings = doc.root_element().children().filter(|n| named(*n, "si")).map(rich).collect();
    }
    let links = member(zip, "xl/_rels/workbook.xml.rels", budget)?;
    let rels = xml(&links)?;
    let targets: HashMap<_, _> = rels
        .root_element()
        .children()
        .filter(|r| {
            named(*r, "Relationship")
                && attr(*r, "TargetMode") != Some("External")
                && attr(*r, "Type").is_some_and(|t| t.ends_with("/worksheet"))
        })
        .filter_map(|r| Some((attr(r, "Id")?, attr(r, "Target")?)))
        .collect();
    let book = member(zip, "xl/workbook.xml", budget)?;
    let doc = xml(&book)?;
    if !named(doc.root_element(), "workbook") {
        return Err(INVALID);
    }
    for s in doc
        .descendants()
        .filter(|n| named(*n, "sheet") && matches!(attr(*n, "state"), None | Some("visible")))
    {
        let name = attr(s, "name").ok_or(INVALID)?;
        if name.is_empty() || name.len() > 128 {
            return Err(INVALID);
        }
        let Some(path) = targets.get(attr(s, "id").ok_or(INVALID)?) else { continue };
        let path = path.strip_prefix("/xl/").unwrap_or(path);
        let leaf = path.strip_prefix("worksheets/").ok_or(INVALID)?;
        if leaf.contains(['/', '\\']) || !leaf.ends_with(".xml") {
            return Err(INVALID);
        }
        let data = member(zip, &format!("xl/{path}"), budget)?;
        sheet(&data, name, &strings, out)?;
    }
    Ok(())
}
fn extract(bytes: &[u8]) -> Result<Vec<u8>> {
    let (&kind, file) = bytes.split_first().ok_or(INVALID)?;
    if file.len() > INPUT {
        return Err(LIMIT);
    }
    let mut zip = ZipArchive::new(Cursor::new(file)).map_err(|_| INVALID)?;
    if zip.len() > 2048 {
        return Err(LIMIT);
    }
    let mut budget = 16 << 20;
    let mut out = Excerpts::default();
    match kind {
        b'D' => word(&member(&mut zip, "word/document.xml", &mut budget)?, &mut out)?,
        b'X' => excel(&mut zip, &mut budget, &mut out)?,
        _ => return Err(INVALID),
    }
    let json = serde_json::to_vec(&out.rows).map_err(|_| INVALID)?;
    if json.len() > OUTPUT {
        return Err(LIMIT);
    }
    Ok(json)
}
fn main() {
    rook_wasm::isolated(|| {
        let mut data = Vec::new();
        let result = io::stdin()
            .take(INPUT as u64 + 2)
            .read_to_end(&mut data)
            .map_err(|_| INVALID)
            .and_then(|_| extract(&data));
        match result {
            Ok(bytes) => io::stdout().write_all(&bytes).unwrap_or_default(),
            Err(reason) => {
                eprintln!("{reason}");
                std::process::exit(1)
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_doctype_and_invalid_archives() {
        assert!(xml("<!DOCTYPE x><x/>").is_err());
        assert!(extract(b"Dnot a zip").is_err());
        assert!(extract(&vec![0; INPUT + 2]).is_err());
    }
    #[test]
    fn word_only_body_without_changes_or_instructions() {
        let mut out = Excerpts::default();
        word(r#"<document><body><p><r><t>public</t><instrText>field</instrText></r><del><r><t>removed</t></r></del><r><rPr><vanish/></rPr><t>private</t></r></p></body></document>"#,&mut out).unwrap();
        assert_eq!(out.rows[0].2, "public");
    }
    #[test]
    fn sparse_workbook_bounds_and_formulas() {
        let mut out = Excerpts::default();
        sheet(r#"<worksheet><sheetData><row><c r="XFD1048576"><f>hidden()</f><v>42</v></c></row></sheetData></worksheet>"#,"data",&[],&mut out).unwrap();
        assert_eq!(out.rows, vec![("data".into(), "XFD1048576".into(), "42".into(), true)]);
        assert!(column("XFE1").is_err());
        assert!(column("A1048577").is_err());
        assert!(out.add("data", "A1".into(), &"x".repeat(65537), false).is_err());
    }
}
