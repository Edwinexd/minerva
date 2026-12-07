//! The readable text of a web page, for a syllabus pasted as a link or
//! uploaded as HTML.
//!
//! Course pages carry menus, search boxes, cookie banners and scripts
//! around the syllabus. Those are skipped, the page's `main` element is
//! read when it has one, and block elements become line breaks so a list
//! of learning outcomes stays one outcome per line.
//!
//! The page comes from a link or an upload, so a hostile one is expected.
//! The tree is walked without recursion (a recursive walk over a deeply
//! nested page overflows the stack and aborts the process), and a page
//! nested deeper than [`MAX_DEPTH`] is refused before parsing: the HTML
//! parser's scope checks are quadratic in nesting depth (40k levels take
//! about 2 s, 200k minutes).

use ego_tree::iter::Edge;
use scraper::{ElementRef, Html, Node, Selector};

/// Elements whose text is never page content.
const SKIP: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "nav", "aside", "form", "button", "select",
    "iframe", "head",
];

/// Page chrome when outside the content, but part of it inside `main` or
/// `article` (an article's header often holds the course code and credits).
const CHROME: &[&str] = &["header", "footer"];

/// Elements that hold the content.
const CONTENT: &[&str] = &["main", "article"];

const BLOCK: &[&str] = &[
    "p",
    "div",
    "section",
    "article",
    "main",
    "header",
    "footer",
    "li",
    "ul",
    "ol",
    "dl",
    "dt",
    "dd",
    "tr",
    "table",
    "caption",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "br",
    "hr",
    "blockquote",
    "pre",
    "details",
    "summary",
];

/// Table cells: kept apart, so a module row reads `0001 Tentamen 7.5`.
const CELL: &[&str] = &["td", "th"];

/// Deeper than any real page; syllabus pages nest a few dozen levels.
pub const MAX_DEPTH: usize = 1024;

/// A page nested deeper than [`MAX_DEPTH`].
#[derive(Debug, PartialEq)]
pub struct TooDeep;

/// The page's title (`<title>`, else its first `h1`) and its text.
pub fn page_text(html: &str) -> Result<(Option<String>, String), TooDeep> {
    if nesting_depth(html, MAX_DEPTH) > MAX_DEPTH {
        return Err(TooDeep);
    }
    let doc = Html::parse_document(html);
    let first = |sel: &str| {
        let sel = Selector::parse(sel).expect("static selector");
        doc.select(&sel).next()
    };
    let squash = |s: String| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = first("title")
        .map(|t| squash(t.text().collect()))
        .filter(|t| !t.is_empty())
        .or_else(|| first("h1").map(|h| squash(h.text().collect())))
        .filter(|t| !t.is_empty());

    let main = first("main").or_else(|| first("[role=main]"));
    let root = main
        .or_else(|| first("body"))
        .unwrap_or_else(|| doc.root_element());
    let raw = walk(root, main.is_some());

    let mut out = String::new();
    for line in raw.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !line.is_empty() {
            out.push_str(&line);
            out.push('\n');
        }
    }
    Ok((title, out.trim_end().to_string()))
}

/// Elements that never hold children.
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Elements commonly left unclosed, which the parser closes implicitly;
/// counting them would mistake a long legacy list for deep nesting.
const IMPLIED_END: &[&str] = &[
    "p", "li", "dt", "dd", "tr", "td", "th", "option", "optgroup", "rp", "rt", "colgroup", "tbody",
    "thead", "tfoot",
];

/// How deep the page's tags nest, from a scan of the raw text without
/// parsing, stopping once past `limit`. Overcounts unclosed elements the
/// parser would close, which only matters for pages far past any real
/// syllabus.
fn nesting_depth(html: &str, limit: usize) -> usize {
    let bytes = html.as_bytes();
    let (mut depth, mut max, mut i) = (0usize, 0usize, 0usize);
    while let Some(off) = bytes[i..].iter().position(|&b| b == b'<') {
        i += off + 1;
        let closing = bytes.get(i) == Some(&b'/');
        let start = if closing { i + 1 } else { i };
        let end = bytes[start..]
            .iter()
            .position(|b| !b.is_ascii_alphanumeric())
            .map_or(bytes.len(), |n| start + n);
        // A tag name starts with a letter; `a < b` or `<3` is text.
        if end == start || !bytes[start].is_ascii_alphabetic() {
            continue;
        }
        let name = html[start..end].to_ascii_lowercase();
        let tag_end = bytes[end..]
            .iter()
            .position(|&b| b == b'>')
            .map_or(bytes.len(), |n| end + n);
        let self_closing = tag_end > end && bytes[tag_end - 1] == b'/';
        i = tag_end.min(bytes.len());
        if VOID.contains(&name.as_str()) || IMPLIED_END.contains(&name.as_str()) {
            continue;
        }
        if closing {
            depth = depth.saturating_sub(1);
            continue;
        }
        if self_closing {
            continue;
        }
        if matches!(name.as_str(), "script" | "style") {
            // Their content is text, `<` and all.
            let close = format!("</{name}");
            let lower = html[i..].to_ascii_lowercase();
            i = lower.find(&close).map_or(bytes.len(), |n| i + n);
            continue;
        }
        depth += 1;
        max = max.max(depth);
        if max > limit {
            break;
        }
    }
    max
}

/// The text under `root`, with line breaks around blocks. `in_content`
/// says whether `root` is itself the page's content.
fn walk(root: ElementRef, in_content: bool) -> String {
    let mut out = String::new();
    // The element whose subtree is being skipped, if any.
    let mut skipping: Option<ego_tree::NodeId> = None;
    // How many `main` / `article` elements enclose the current node.
    let mut content_depth = usize::from(in_content);
    for edge in root.traverse() {
        match edge {
            Edge::Open(node) => {
                if node.id() == root.id() || skipping.is_some() {
                    continue;
                }
                match node.value() {
                    Node::Text(t) => out.push_str(t),
                    Node::Element(e) => {
                        let name = e.name();
                        if SKIP.contains(&name)
                            || (CHROME.contains(&name) && content_depth == 0)
                            || e.attr("hidden").is_some()
                            || e.attr("aria-hidden") == Some("true")
                        {
                            skipping = Some(node.id());
                            continue;
                        }
                        if CONTENT.contains(&name) {
                            content_depth += 1;
                        }
                        if BLOCK.contains(&name) {
                            out.push('\n');
                        }
                        if CELL.contains(&name) {
                            out.push(' ');
                        }
                        if name == "li" {
                            out.push_str("- ");
                        }
                    }
                    _ => {}
                }
            }
            Edge::Close(node) => {
                if node.id() == root.id() {
                    continue;
                }
                if skipping == Some(node.id()) {
                    skipping = None;
                    continue;
                }
                if skipping.is_some() {
                    continue;
                }
                if let Node::Element(e) = node.value() {
                    let name = e.name();
                    if CONTENT.contains(&name) {
                        content_depth -= 1;
                    }
                    if BLOCK.contains(&name) {
                        out.push('\n');
                    }
                    if CELL.contains(&name) {
                        out.push(' ');
                    }
                }
            }
        }
    }
    out
}

/// Decode a web page: a byte-order mark, else the charset the server
/// named, else the page's own `<meta charset>`, else UTF-8 when it is
/// valid, else windows-1252 (what browsers assume for legacy Western
/// pages).
pub fn decode(bytes: &[u8], content_type: Option<&str>) -> String {
    if let Some((encoding, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        return encoding
            .decode_without_bom_handling(&bytes[bom..])
            .0
            .into_owned();
    }
    let named = content_type
        .and_then(charset_param)
        .or_else(|| meta_charset(bytes))
        .and_then(|label| encoding_rs::Encoding::for_label(label.trim().as_bytes()));
    if let Some(encoding) = named {
        return encoding.decode_without_bom_handling(bytes).0.into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned(),
    }
}

/// `charset=` of a `Content-Type` value.
fn charset_param(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| v.trim().trim_matches(['"', '\'']).to_string())
    })
}

/// The charset a page declares in its first kilobyte: `<meta charset=x>`
/// or the `content` of a `http-equiv` Content-Type meta.
fn meta_charset(bytes: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_ascii_lowercase();
    let at = head.find("charset=")? + "charset=".len();
    let value: String = head[at..]
        .trim_start_matches(['"', '\''])
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
        .collect();
    Some(value).filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_main_content_line_by_line() {
        let html = r#"<html><head><title>Kursplan för Grafisk design för spel</title>
            <script>var x = "not text";</script></head>
            <body><nav>Meny Sök</nav><header>Uppsala universitet</header>
            <main><h1>Grafisk design för spel</h1>
            <h2>Mål</h2><p>Efter avslutad kurs ska studenten kunna:</p>
            <ul><li>designa en enkel visuell profil,</li><li>planera   produktionen.</li></ul>
            <div hidden>dold</div></main><footer>Kontakt</footer></body></html>"#;
        let (title, text) = page_text(html).unwrap();
        assert_eq!(
            title.as_deref(),
            Some("Kursplan för Grafisk design för spel")
        );
        assert_eq!(
            text,
            "Grafisk design för spel\nMål\nEfter avslutad kurs ska studenten kunna:\n\
             - designa en enkel visuell profil,\n- planera produktionen."
        );
    }

    #[test]
    fn falls_back_to_the_body() {
        let (title, text) = page_text("<p>Learning outcomes</p><style>p{}</style>").unwrap();
        assert_eq!(title, None);
        assert_eq!(text, "Learning outcomes");
    }

    #[test]
    fn table_cells_stay_apart_and_an_articles_header_is_content() {
        let html = "<body><header>Site menu</header><article><header>\
            <h1>DD1337 Programming</h1><p>7.5 credits</p></header>\
            <table><tr><td>0001</td><td>Tentamen</td><td>7.5</td></tr></table>\
            </article><footer>Contact</footer></body>";
        let (title, text) = page_text(html).unwrap();
        assert_eq!(title.as_deref(), Some("DD1337 Programming"));
        assert_eq!(text, "DD1337 Programming\n7.5 credits\n0001 Tentamen 7.5");
    }

    #[test]
    fn a_deeply_nested_page_is_refused_before_parsing() {
        let nested =
            |depth: usize| format!("{}deep{}", "<div>".repeat(depth), "</div>".repeat(depth));
        let started = std::time::Instant::now();
        assert_eq!(page_text(&nested(200_000)), Err(TooDeep));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        // Just under the limit, on a small stack, where a recursive walk
        // fails.
        let html = nested(MAX_DEPTH);
        let text = std::thread::Builder::new()
            .stack_size(64 * 1024)
            .spawn(move || page_text(&html).unwrap().1)
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(text, "deep");
    }

    #[test]
    fn the_depth_scan_is_not_fooled_by_ordinary_markup() {
        // Long unclosed lists, void and self-closing tags, and `<` inside
        // scripts do not nest.
        let legacy = format!(
            "<html><body><ul>{}</ul><br><img src=x/><script>if (a<b && c<d) {{}}</script></body></html>",
            "<li>outcome".repeat(5_000)
        );
        assert_eq!(nesting_depth(&legacy, MAX_DEPTH), 3);
        assert_eq!(nesting_depth("a < b, <3", MAX_DEPTH), 0);
    }

    #[test]
    fn a_legacy_charset_is_decoded() {
        let latin1 = b"<html><body><p>F\xf6rdjupning: h\xe5llbar</p></body></html>";
        let text = |html: String| page_text(&html).unwrap().1;
        assert_eq!(
            text(decode(latin1, Some("text/html; charset=ISO-8859-1"))),
            "Fördjupning: hållbar"
        );
        let declared = b"<meta charset=\"windows-1252\"><p>\xe4ndrad</p>";
        assert_eq!(text(decode(declared, None)), "ändrad");
        // Undeclared and not UTF-8: windows-1252, as browsers read it.
        assert_eq!(text(decode(b"<p>\xf6</p>", None)), "ö");
        assert_eq!(decode("<p>å</p>".as_bytes(), None), "<p>å</p>");
    }
}
