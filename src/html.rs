//! A port of the parts of CPython 3.14 `html.parser.HTMLParser` (with `convert_charrefs=True`)
//! that the documentation updater relies on, plus `html.unescape`. Behaviour follows CPython so
//! the Rust and Python updaters produce identical page text.

use crate::entities::{HTML5, INVALID_CHARREFS, INVALID_CODEPOINTS};
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

static NAMED: LazyLock<HashMap<&'static str, &'static str>> =
    LazyLock::new(|| HTML5.iter().copied().collect());
static CHARREF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"&(#[0-9]+;?|#[xX][0-9a-fA-F]+;?|[^\t\n\x0c <&#;]{1,32};?)").unwrap()
});

fn numeric(digits: &str, radix: u32) -> String {
    let num = u64::from_str_radix(digits, radix).unwrap_or(u64::MAX);
    if let Some((_, v)) = INVALID_CHARREFS.iter().find(|(k, _)| *k as u64 == num) {
        return v.to_string();
    }
    if (0xD800..=0xDFFF).contains(&num) || num > 0x10FFFF {
        return "\u{FFFD}".into();
    }
    if INVALID_CODEPOINTS.contains(&(num as u32)) {
        return String::new();
    }
    char::from_u32(num as u32)
        .map(String::from)
        .unwrap_or_else(|| "\u{FFFD}".into())
}

/// `html.unescape`.
pub fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    CHARREF
        .replace_all(s, |c: &regex::Captures| {
            let g = &c[1];
            if let Some(rest) = g.strip_prefix('#') {
                return if let Some(hex) = rest.strip_prefix(['x', 'X']) {
                    numeric(hex.trim_end_matches(';'), 16)
                } else {
                    numeric(rest.trim_end_matches(';'), 10)
                };
            }
            if let Some(v) = NAMED.get(g) {
                return v.to_string();
            }
            let chars: Vec<(usize, char)> = g.char_indices().collect();
            for x in (2..chars.len()).rev() {
                let cut = chars[x].0;
                if let Some(v) = NAMED.get(&g[..cut]) {
                    return format!("{v}{}", &g[cut..]);
                }
            }
            format!("&{g}")
        })
        .into_owned()
}

static ATTR_CHARREF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"&(#[0-9]+|#[xX][0-9a-fA-F]+|[a-zA-Z][a-zA-Z0-9]*)[;=]?").unwrap()
});

fn unescape_attr(s: &str) -> String {
    ATTR_CHARREF
        .replace_all(s, |c: &regex::Captures| {
            let r = &c[0];
            if r.starts_with("&#") || (!r.ends_with('=') && NAMED.contains_key(&r[1..])) {
                unescape(r)
            } else {
                r.to_string()
            }
        })
        .into_owned()
}

// Hand-written equivalents of CPython's `tagfind_tolerant`, `attrfind_tolerant` and `locatetagend`.
// They run in linear time on any input (the regex versions can exhaust a backtracking budget on
// hostile pages) and all delimiters are ASCII, so byte offsets stay on character boundaries.

fn ws(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | b'\r' | 0x0c | b' ')
}

/// `[\t\n\r\f ]|/(?!>)` repeated from `j`.
fn skip_tag_space(b: &[u8], mut j: usize, end: usize) -> usize {
    while j < end && (ws(b[j]) || (b[j] == b'/' && b.get(j + 1) != Some(&b'>'))) {
        j += 1;
    }
    j
}

/// `([a-zA-Z][^\t\n\r\f />]*)(?:[\t\n\r\f ]|/(?!>))*` at `pos`: (name end, match end).
fn tagfind(b: &[u8], pos: usize, end: usize) -> (usize, usize) {
    let mut j = pos + 1;
    while j < end && !(ws(b[j]) || b[j] == b'/' || b[j] == b'>') {
        j += 1;
    }
    (j, skip_tag_space(b, j, end))
}

/// Optional `[ws]*=[ws]*(quoted|bare)` after an attribute name ending at `j`.
/// Returns the value span and the new end, or `None` when the group does not match.
fn attr_value(b: &[u8], j: usize, end: usize) -> Option<((usize, usize), usize)> {
    let mut p = j;
    while p < end && ws(b[p]) {
        p += 1;
    }
    if p >= end || b[p] != b'=' {
        return None;
    }
    let mut q = p + 1;
    while q < end && ws(b[q]) {
        q += 1;
    }
    if q < end && (b[q] == b'\'' || b[q] == b'"') {
        match b[q + 1..end].iter().position(|c| *c == b[q]) {
            Some(r) => Some(((q, q + r + 2), q + r + 2)),
            // An unclosed quote: the regex backtracks one space so the bare value matches empty.
            None if q > p + 1 => Some(((q - 1, q - 1), q - 1)),
            None => None,
        }
    } else {
        let mut r = q;
        while r < end && !(b[r] == b'>' || ws(b[r])) {
            r += 1;
        }
        Some(((q, r), r))
    }
}

/// (name span, value span including quotes, match end).
type Attr = ((usize, usize), Option<(usize, usize)>, usize);

/// `attrfind_tolerant` at `k` (bounded by `end`): (name span, value span, match end).
fn attrfind(b: &[u8], k: usize, end: usize) -> Option<Attr> {
    if k == 0 || k >= end || !(matches!(b[k - 1], b'\'' | b'"' | b'/') || ws(b[k - 1])) {
        return None;
    }
    if ws(b[k]) || b[k] == b'/' || b[k] == b'>' {
        return None;
    }
    let mut j = k + 1;
    while j < end && !(ws(b[j]) || matches!(b[j], b'/' | b'=' | b'>')) {
        j += 1;
    }
    let name = (k, j);
    let value = attr_value(b, j, end).map(|(v, e)| {
        j = e;
        v
    });
    Some((name, value, skip_tag_space(b, j, end)))
}

/// `locatetagend` at `pos` (a letter): end of the match.
fn locatetagend(b: &[u8], pos: usize) -> usize {
    let n = b.len();
    let slash_or_space = |j: usize| j < n && (ws(b[j]) || b[j] == b'/');
    let mut j = pos + 1;
    while j < n && !(ws(b[j]) || b[j] == b'/' || b[j] == b'>') {
        j += 1;
    }
    while slash_or_space(j) {
        j += 1;
    }
    while j < n
        && (matches!(b[j - 1], b'\'' | b'"' | b'/') || ws(b[j - 1]))
        && !(ws(b[j]) || b[j] == b'/' || b[j] == b'>')
    {
        j += 1;
        while j < n && !(ws(b[j]) || matches!(b[j], b'/' | b'=' | b'>')) {
            j += 1;
        }
        if let Some((_, e)) = attr_value(b, j, n) {
            j = e;
        }
        while slash_or_space(j) {
            j += 1;
        }
    }
    if j < n && b[j] == b'>' {
        j += 1;
    }
    j
}

static COMMENTCLOSE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"--!?>").unwrap());
static COMMENTABRUPT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-?>").unwrap());

const CDATA: [&str; 6] = ["script", "style", "xmp", "iframe", "noembed", "noframes"];
const RCDATA: [&str; 2] = ["textarea", "title"];

pub trait Handler {
    fn start(&mut self, tag: &str, attrs: &[(String, Option<String>)]);
    fn end(&mut self, tag: &str);
    fn data(&mut self, text: &str);
}

/// End index of `<tag ...>` starting at `i` ('<'), or `None` when not terminated.
fn tag_end(raw: &str, from: usize) -> Option<usize> {
    let end = locatetagend(raw.as_bytes(), from);
    raw[..end].ends_with('>').then_some(end)
}

/// Feed the whole document and close, as `parser.feed(raw); parser.close()`.
// Byte offsets mirror CPython's index arithmetic, hence the manual prefix slicing.
#[allow(clippy::manual_strip)]
pub fn parse(raw: &str, h: &mut dyn Handler) {
    let n = raw.len();
    let mut i = 0;
    let mut cdata: Option<(String, bool)> = None; // (element, escapable)
    while i < n {
        let j = match &cdata {
            None => raw[i..].find('<').map_or(n, |p| i + p),
            Some((elem, _)) => {
                // ASCII case-insensitive search for `</elem` followed by a delimiter, in place.
                let bytes = raw.as_bytes();
                let needle = elem.as_bytes();
                let mut found = None;
                let mut from = i;
                while let Some(p) = raw[from..].find("</") {
                    let at = from + p;
                    let name = at + 2;
                    if !bytes
                        .get(name..name + needle.len())
                        .is_some_and(|b| b.eq_ignore_ascii_case(needle))
                    {
                        from = at + 2;
                        continue;
                    }
                    let next = bytes.get(name + needle.len()).copied();
                    if matches!(
                        next,
                        Some(b'\t' | b'\n' | b'\r' | 0x0c | b' ' | b'/' | b'>')
                    ) {
                        found = Some(at);
                        break;
                    }
                    from = at + 2;
                }
                match found {
                    Some(p) => p,
                    None => break, // remaining text is handled after the loop
                }
            }
        };
        if i < j {
            let escapable = cdata.as_ref().is_none_or(|c| c.1);
            if escapable {
                h.data(&unescape(&raw[i..j]));
            } else {
                h.data(&raw[i..j]);
            }
        }
        i = j;
        if i == n {
            break;
        }
        let rest = &raw[i..];
        let second = rest.as_bytes().get(1).copied();
        let k: Option<usize> = if second.is_some_and(|b| b.is_ascii_alphabetic()) {
            // start tag
            match tag_end(raw, i + 1) {
                None => None,
                Some(endpos) => {
                    let bytes = raw.as_bytes();
                    let (name_end, mut k) = tagfind(bytes, i + 1, endpos);
                    let tag = raw[i + 1..name_end].to_ascii_lowercase();
                    let mut attrs = Vec::new();
                    while k < endpos {
                        let Some(((ns, ne), value, next)) = attrfind(bytes, k, endpos) else {
                            break;
                        };
                        let name = raw[ns..ne].to_ascii_lowercase();
                        let value = match value {
                            None => None,
                            Some((vs, ve)) => {
                                let v = &raw[vs..ve];
                                let v = if v.len() >= 2
                                    && ((v.starts_with('\'') && v.ends_with('\''))
                                        || (v.starts_with('"') && v.ends_with('"')))
                                {
                                    &v[1..v.len() - 1]
                                } else if v == "'" || v == "\"" {
                                    ""
                                } else {
                                    v
                                };
                                Some(if v.is_empty() {
                                    String::new()
                                } else {
                                    unescape_attr(v)
                                })
                            }
                        };
                        attrs.push((name, value));
                        k = next;
                    }
                    let end = raw[k..endpos].trim_matches(|c: char| {
                        c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
                    });
                    if end != ">" && end != "/>" {
                        h.data(&raw[i..endpos]);
                    } else if end.ends_with("/>") {
                        h.start(&tag, &attrs);
                        h.end(&tag);
                    } else {
                        h.start(&tag, &attrs);
                        if CDATA.contains(&tag.as_str()) {
                            cdata = Some((tag, false));
                        } else if RCDATA.contains(&tag.as_str()) {
                            cdata = Some((tag, true));
                        }
                    }
                    Some(endpos)
                }
            }
        } else if rest.starts_with("</") {
            if !rest[2..].contains('>') {
                None
            } else if !rest
                .as_bytes()
                .get(2)
                .is_some_and(|b| b.is_ascii_alphabetic())
            {
                if rest.as_bytes().get(2) == Some(&b'>') {
                    Some(i + 3)
                } else {
                    rest[2..].find('>').map(|p| i + 2 + p + 1) // bogus comment
                }
            } else {
                match tag_end(raw, i + 2) {
                    None => None,
                    Some(j) => {
                        let (name_end, _) = tagfind(raw.as_bytes(), i + 2, j);
                        let tag = raw[i + 2..name_end].to_ascii_lowercase();
                        h.end(&tag);
                        cdata = None;
                        Some(j)
                    }
                }
            }
        } else if rest.starts_with("<!--") {
            match COMMENTCLOSE.find(&rest[4..]) {
                Some(m) => Some(i + 4 + m.end()),
                None => COMMENTABRUPT.find(&rest[4..]).map(|m| i + 4 + m.end()),
            }
        } else if rest.starts_with("<?") {
            rest[2..].find('>').map(|p| i + 2 + p + 1)
        } else if rest.starts_with("<!") {
            if rest.starts_with("<![CDATA[") {
                rest[9..].find("]]>").map(|p| i + 9 + p + 3)
            } else {
                // doctype or bogus comment: both end at the next '>'
                rest[2..].find('>').map(|p| i + 2 + p + 1)
            }
        } else {
            h.data("<");
            Some(i + 1)
        };
        match k {
            Some(k) => i = k,
            None => {
                // EOF inside markup (close() semantics)
                if rest.starts_with("</") && i + 2 == n {
                    h.data("</");
                }
                i = n;
            }
        }
    }
    if i < n {
        // Unterminated CDATA content: raw text (escapable only for RCDATA).
        match &cdata {
            Some((_, false)) => h.data(&raw[i..n]),
            _ => h.data(&unescape(&raw[i..n])),
        }
    }
}

/// The `Article` collector from magpie-docs `reference.py`.
#[derive(Default)]
pub struct Article {
    pub active: bool,
    skip: Option<String>,
    pub parts: String,
}

fn heading(tag: &str) -> Option<usize> {
    let b = tag.as_bytes();
    (b.len() == 2 && b[0] == b'h' && (b'1'..=b'6').contains(&b[1])).then(|| (b[1] - b'0') as usize)
}

impl Handler for Article {
    fn start(&mut self, tag: &str, attrs: &[(String, Option<String>)]) {
        if tag == "article" {
            self.active = true;
        }
        if !self.active || self.skip.is_some() {
            return;
        }
        // dict(attrs): the last occurrence wins.
        let class = attrs
            .iter()
            .rev()
            .find(|(k, _)| k == "class")
            .and_then(|(_, v)| v.clone())
            .unwrap_or_default();
        if ["nav", "script", "style", "button", "svg", "footer"].contains(&tag)
            || class.contains("hash-link")
        {
            self.skip = Some(tag.to_string());
        } else if let Some(n) = heading(tag) {
            self.parts.push('\n');
            self.parts.push_str(&"#".repeat(n));
            self.parts.push(' ');
        } else if ["li", "tr", "p", "br", "div"].contains(&tag) {
            self.parts.push('\n');
        } else if tag == "td" || tag == "th" {
            self.parts.push_str(" | ");
        } else if tag == "pre" {
            self.parts.push_str("\n```\n");
        }
    }

    fn end(&mut self, tag: &str) {
        if let Some(skip) = &self.skip {
            if skip == tag {
                self.skip = None;
            }
        } else if tag == "article" {
            self.active = false;
        } else if self.active && tag == "pre" {
            self.parts.push_str("\n```\n");
        } else if self.active && (tag == "p" || tag == "li" || heading(tag).is_some()) {
            self.parts.push('\n');
        }
    }

    fn data(&mut self, text: &str) {
        if self.active && self.skip.is_none() {
            self.parts.push_str(text);
        }
    }
}
