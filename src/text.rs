//! Text helpers shared by the sidecar index and the re-ranker.

pub const STOP: &[&str] = &[
    "a", "an", "the", "of", "to", "in", "on", "at", "by", "for", "from", "with", "without", "as",
    "is", "are", "was", "be", "been", "it", "its", "this", "that", "these", "those", "and", "or",
    "not", "no", "do", "does", "how", "what", "which", "who", "when", "where", "why", "can",
    "could", "should", "would", "i", "my", "me", "we", "you", "your", "use", "using", "used",
    "get", "make", "into", "than", "then", "so", "if", "there", "about", "up", "out", "any", "all",
    "one", "some", "via", "per", "has", "have", "had", "will", "may", "want", "need", "way",
    "show", "until",
];

pub fn is_stop(w: &str) -> bool {
    STOP.contains(&w)
}

/// Split `revalidatePath` / `HTTPServer` / `f64` style identifiers into lowercase words.
pub fn camel_split(tok: &str) -> Vec<String> {
    let chars: Vec<char> = tok.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let boundary = i > 0 && {
            let p = chars[i - 1];
            (p.is_lowercase() && c.is_uppercase())
                || (p.is_uppercase()
                    && c.is_uppercase()
                    && chars.get(i + 1).is_some_and(|n| n.is_lowercase()))
        };
        if boundary && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        cur.extend(c.to_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn has_camel(tok: &str) -> bool {
    camel_split(tok).len() > 1
        && tok.chars().any(|c| c.is_uppercase())
        && tok.chars().any(|c| c.is_lowercase())
}

/// Alphanumeric runs, original case.
pub fn raw_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() {
            cur.push(c);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Lowercase words with camelCase split (digits stay attached: `f64`, `v15`).
pub fn words(text: &str) -> Vec<String> {
    raw_tokens(text)
        .iter()
        .flat_map(|t| camel_split(t))
        .collect()
}

/// Cheap, deterministic suffix stripper. Only used to compare query and document words.
pub fn stem(w: &str) -> String {
    let mut s = w.to_lowercase();
    if s.chars().count() <= 3 {
        return s;
    }
    if s.ends_with("ies") && s.len() > 4 {
        s.truncate(s.len() - 3);
        s.push('y');
        return s;
    }
    for suf in [
        "ations", "ation", "ings", "ing", "ed", "ers", "er", "es", "s",
    ] {
        if s.ends_with(suf)
            && s.len() > suf.len() + 3
            && !(suf == "s" && (s.ends_with("ss") || s.ends_with("us") || s.ends_with("is")))
        {
            s.truncate(s.len() - suf.len());
            break;
        }
    }
    if s.ends_with('e') && s.len() > 4 {
        s.pop();
    }
    s
}

/// Index-side text: the original plus the camelCase parts, so `revalidatePath` also finds `path`.
pub fn expand_for_index(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    out.push_str(text);
    let mut extra = String::new();
    for t in raw_tokens(text) {
        if has_camel(&t) {
            for part in camel_split(&t) {
                extra.push(' ');
                extra.push_str(&part);
            }
        }
    }
    out.push(' ');
    out.push_str(&extra);
    out
}

/// URL path words, last segments first-class.
pub fn url_words(url: &str) -> Vec<String> {
    let path = url.split("://").nth(1).unwrap_or(url);
    let path = path.split('?').next().unwrap_or(path);
    words(path)
}

/// A page's one-line summary when its first block is a `json metadata` fence carrying a
/// `"description"` (Redis command pages): the sentence that says what the page is about, which the
/// title (`TTL`) does not. Empty for any other block.
pub fn summary(section: &str, body: &str) -> String {
    const FENCE: &str = "```json metadata";
    const KEY: &str = "\"description\": \"";
    const MAX: usize = 300;
    if !section.is_empty() || !body.starts_with(FENCE) {
        return String::new();
    }
    let fence = &body[FENCE.len()..];
    let fence = fence.find("\n```").map_or(fence, |end| &fence[..end]);
    // Top-level keys start their own line; nested objects sit inside one-line arrays.
    let Some(value) = fence.lines().find_map(|l| l.trim_start().strip_prefix(KEY)) else {
        return String::new();
    };
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return out.chars().take(MAX).collect(),
            '\\' => match chars.next() {
                Some('n' | 't' | 'r') => out.push(' '),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(
                        u32::from_str_radix(&hex, 16)
                            .ok()
                            .and_then(char::from_u32)
                            .unwrap_or(' '),
                    );
                }
                Some(e) => out.push(e),
                None => break,
            },
            c => out.push(c),
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_identifiers() {
        assert_eq!(camel_split("revalidatePath"), ["revalidate", "path"]);
        assert_eq!(camel_split("HTTPServer"), ["http", "server"]);
        assert_eq!(camel_split("f64"), ["f64"]);
    }

    #[test]
    fn stems_agree_on_inflections() {
        assert_eq!(stem("caches"), stem("cache"));
        assert_eq!(stem("redirects"), stem("redirect"));
        assert_eq!(stem("iterating"), stem("iterate"));
    }
}
