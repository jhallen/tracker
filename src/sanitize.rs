//! Sanitising of user-supplied rich text from the editor.

use std::collections::HashSet;

/// Clean HTML produced by the in-browser editor down to a safe subset.
/// Plain text (no-JS fallback textarea) is escaped and line breaks kept.
pub fn clean_rich_text(input: &str) -> String {
    let input = input.trim();
    if !input.contains('<') {
        let escaped = crate::error::html_escape(input);
        return escaped
            .split("\n\n")
            .map(|p| format!("<p>{}</p>", p.trim().replace('\n', "<br>")))
            .collect::<Vec<_>>()
            .join("");
    }
    let tags: HashSet<&str> = [
        "p", "br", "div", "span", "b", "strong", "i", "em", "u", "s", "strike", "ul", "ol",
        "li", "h3", "h4", "blockquote", "code", "pre", "a", "hr",
    ]
    .into_iter()
    .collect();
    ammonia::Builder::default()
        .tags(tags)
        .link_rel(Some("noopener noreferrer nofollow"))
        .url_schemes(["http", "https", "mailto", "tel"].into_iter().collect())
        .clean(input)
        .to_string()
}

/// True if the HTML has no visible text.
pub fn is_blank_html(html: &str) -> bool {
    let text = ammonia::Builder::empty().clean(html).to_string();
    text.replace("&nbsp;", " ").trim().is_empty()
}

/// Trim and turn empty strings into `None`.
pub fn opt(s: Option<&String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Plain-text rendering of sanitised rich text, for text emails.
/// Block elements become line breaks, list items get "- ", links keep
/// their address, and entities are decoded.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    let mut href: Option<String> = None;
    while let Some(lt) = rest.find('<') {
        out.push_str(&decode_entities(&rest[..lt]));
        let Some(gt) = rest[lt..].find('>') else {
            rest = &rest[lt..];
            break;
        };
        let tag = &rest[lt + 1..lt + gt];
        rest = &rest[lt + gt + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        match (name.as_str(), closing) {
            ("br", _) => out.push('\n'),
            ("li", false) => out.push_str("\n- "),
            ("hr", _) => out.push_str("\n----\n"),
            ("p" | "div" | "h3" | "h4" | "blockquote" | "pre" | "ul" | "ol", _) => out.push_str("\n\n"),
            ("a", false) => {
                href = tag
                    .split("href=\"")
                    .nth(1)
                    .and_then(|v| v.split('"').next())
                    .map(decode_entities);
            }
            ("a", true) => {
                if let Some(h) = href.take() {
                    if !out.ends_with(h.as_str()) {
                        out.push_str(&format!(" <{h}>"));
                    }
                }
            }
            _ => {}
        }
    }
    out.push_str(&decode_entities(rest));
    // Tidy whitespace: trim each line, at most one blank line in a row.
    let mut tidy = String::new();
    let mut blank = 0;
    for line in out.lines().map(|l| l.trim_end()) {
        let line = line.trim_start_matches(' ');
        if line.is_empty() {
            blank += 1;
            if blank > 1 || tidy.is_empty() {
                continue;
            }
        } else {
            blank = 0;
        }
        tidy.push_str(line);
        tidy.push('\n');
    }
    tidy.trim_end().to_string()
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let Some(semi) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..semi];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_to_text_keeps_structure() {
        let html = clean_rich_text(
            "<p>Fan <b>broken</b> &amp; noisy</p><ul><li>one</li><li>two</li></ul><p><a href=\"https://x.test/a?b=1&amp;c=2\">manual</a></p>",
        );
        assert_eq!(
            html_to_text(&html),
            "Fan broken & noisy\n\n- one\n- two\n\nmanual <https://x.test/a?b=1&c=2>"
        );
        assert_eq!(html_to_text(&clean_rich_text("a < b\nline2")), "a < b\nline2");
    }
}
