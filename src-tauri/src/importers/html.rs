//! Minimal HTML to Markdown conversion for export bodies (Gemini Takeout,
//! provider HTML transcripts). Intentionally small and dependency-free.

/// Convert an HTML fragment to Markdown, or return already-Markdown text with
/// whitespace normalized when no tags are present.
pub fn html_to_markdown(input: &str) -> String {
    if !input.contains('<') {
        return normalize_markdown(input);
    }

    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    let mut in_pre = false;
    let mut pre_has_code = false;
    let mut skip_tag: Option<&'static str> = None;
    let mut pending_link: Option<Option<String>> = None;
    let mut list_item_open = false;

    while let Some(start) = rest.find('<') {
        let (before, after) = rest.split_at(start);
        if skip_tag.is_none() {
            output.push_str(&decode_entities(before));
        }

        let Some(end) = after.find('>') else {
            if skip_tag.is_none() {
                output.push_str(&decode_entities(after));
            }
            rest = "";
            break;
        };

        let tag = after[1..end].trim();
        rest = &after[end + 1..];

        if tag.is_empty() || tag.starts_with('!') || tag.starts_with('?') {
            continue;
        }

        let closing = tag.starts_with('/');
        let body = tag.trim_start_matches('/').trim();
        let name_end = body
            .find(|character: char| !character.is_ascii_alphanumeric())
            .unwrap_or(body.len());
        let name = body[..name_end].to_ascii_lowercase();
        let attributes = &body[name_end..];

        if let Some(active) = skip_tag {
            if closing && name == active {
                skip_tag = None;
            }
            continue;
        }

        match name.as_str() {
            "script" => {
                if !closing && !tag.ends_with('/') {
                    skip_tag = Some("script");
                }
            }
            "style" => {
                if !closing && !tag.ends_with('/') {
                    skip_tag = Some("style");
                }
            }
            "img" => {
                if !closing {
                    let alt = attribute(attributes, "alt").unwrap_or_default();
                    if let Some(src) = attribute(attributes, "src") {
                        output.push_str(&format!("![{alt}]({})", src.trim()));
                    } else if !alt.is_empty() {
                        output.push_str(&alt);
                    }
                }
            }
            "td" | "th" => {
                if closing {
                    output.push_str(" | ");
                }
            }
            "br" => output.push('\n'),
            "p" | "div" | "section" | "article" | "tr" => {
                if closing {
                    if name == "tr" {
                        if output.ends_with(" | ") {
                            output.truncate(output.len() - 3);
                        }
                        output.push('\n');
                    } else {
                        output.push_str("\n\n");
                    }
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if closing {
                    output.push_str("\n\n");
                } else {
                    let level = name[1..].parse::<usize>().unwrap_or(1).min(6);
                    if !output.ends_with("\n\n") && !output.is_empty() {
                        output.push_str("\n\n");
                    }
                    for _ in 0..level {
                        output.push('#');
                    }
                    output.push(' ');
                }
            }
            "li" => {
                if closing {
                    output.push('\n');
                    list_item_open = false;
                } else {
                    if !output.is_empty() && !output.ends_with('\n') {
                        output.push('\n');
                    }
                    output.push_str("- ");
                    list_item_open = true;
                }
            }
            "ul" | "ol" => {
                if closing {
                    if list_item_open {
                        output.push('\n');
                    }
                    output.push('\n');
                }
            }
            "blockquote" => {
                if closing {
                    output.push_str("\n\n");
                } else if !output.is_empty() && !output.ends_with('\n') {
                    output.push_str("\n\n> ");
                } else {
                    output.push_str("> ");
                }
            }
            "pre" => {
                if closing {
                    if !pre_has_code {
                        output.push_str("\n```\n\n");
                    } else {
                        output.push('\n');
                    }
                    in_pre = false;
                    pre_has_code = false;
                } else {
                    in_pre = true;
                    pre_has_code = false;
                    if !rest.trim_start().to_ascii_lowercase().starts_with("<code") {
                        if !output.is_empty() && !output.ends_with("\n\n") {
                            output.push_str("\n\n");
                        }
                        output.push_str("```\n");
                    } else {
                        pre_has_code = true;
                    }
                }
            }
            "code" => {
                if in_pre {
                    pre_has_code = true;
                    if closing {
                        output.push_str("\n```\n\n");
                    } else {
                        let language = attribute(attributes, "class")
                            .and_then(|class| {
                                class.split_whitespace().find_map(|token| {
                                    token.strip_prefix("language-").map(str::to_string)
                                })
                            })
                            .unwrap_or_default();
                        if !output.is_empty() && !output.ends_with("\n\n") {
                            output.push_str("\n\n");
                        }
                        output.push_str("```");
                        output.push_str(&language);
                        output.push('\n');
                    }
                } else {
                    output.push('`');
                }
            }
            "a" => {
                if closing {
                    match pending_link.take().flatten() {
                        Some(href) => {
                            output.push_str("](");
                            output.push_str(href.trim());
                            output.push(')');
                        }
                        None => output.push(']'),
                    }
                } else {
                    pending_link = Some(attribute(attributes, "href"));
                    output.push('[');
                }
            }
            "strong" | "b" => output.push_str("**"),
            "em" | "i" => output.push('*'),
            _ => {}
        }
    }

    output.push_str(&decode_entities(rest));
    normalize_markdown(&output)
}

fn attribute(attributes: &str, name: &str) -> Option<String> {
    let lower = attributes.to_ascii_lowercase();
    let mut cursor = 0usize;
    let bytes = lower.as_bytes();

    while let Some(position) = lower[cursor..].find(name) {
        let start = cursor + position;
        let before_ok =
            start == 0 || !bytes[start - 1].is_ascii_alphanumeric() && bytes[start - 1] != b'-';
        let after = start + name.len();
        let rest = attributes.get(after..)?.trim_start();
        let rest_lower = lower.get(after..)?.trim_start();

        if before_ok && rest_lower.starts_with('=') {
            let value_part = rest.trim_start_matches('=').trim_start();
            let mut characters = value_part.chars();
            let quote = characters.next()?;
            if quote == '"' || quote == '\'' {
                let remainder = &value_part[quote.len_utf8()..];
                let end = remainder.find(quote)?;
                return Some(decode_entities(&remainder[..end]));
            }
            let end = value_part
                .find(char::is_whitespace)
                .unwrap_or(value_part.len());
            return Some(decode_entities(&value_part[..end]));
        }

        cursor = after;
    }

    None
}

pub(crate) fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }

    let mut output = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find('&') {
        output.push_str(&rest[..start]);
        let after = &rest[start..];
        let Some(semicolon) = after[..after.len().min(12)].find(';') else {
            output.push_str(after);
            rest = "";
            break;
        };

        let entity = &after[1..semicolon];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ if entity.starts_with('#') => {
                let code = if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).ok()
                } else {
                    entity[1..].parse::<u32>().ok()
                };
                code.and_then(char::from_u32)
            }
            _ => None,
        };

        match decoded {
            Some(character) => output.push(character),
            None => output.push_str(&after[..=semicolon]),
        }
        rest = &after[semicolon + 1..];
    }

    output.push_str(rest);
    output
}

fn normalize_markdown(input: &str) -> String {
    let mut lines: Vec<String> = input
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(|line| line.trim_end().to_string())
        .collect();

    // Drop leading/trailing blank lines.
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }

    // Collapse runs of blank lines to a single blank line.
    let mut output = String::new();
    let mut blank_run = 0usize;
    for line in lines {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str(&line);
    }

    output.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_paragraphs_links_and_emphasis() {
        let html = "<p>Hello <strong>world</strong> &amp; <a href=\"https://example.test\">friends</a>.</p>\
                    <p>Second&nbsp;line &lt;3</p>";
        let markdown = html_to_markdown(html);
        assert_eq!(
            markdown,
            "Hello **world** & [friends](https://example.test).\n\nSecond line <3"
        );
    }

    #[test]
    fn converts_pre_code_blocks_with_language() {
        let html = "<p>Run this:</p><pre><code class=\"language-rs\">fn main() {\n    println!(\"hi\");\n}</code></pre>";
        let markdown = html_to_markdown(html);
        assert_eq!(
            markdown,
            "Run this:\n\n```rs\nfn main() {\n    println!(\"hi\");\n}\n```"
        );
    }

    #[test]
    fn converts_lists_and_br() {
        let html = "<ul><li>one</li><li>two<br>still two</li></ul>";
        let markdown = html_to_markdown(html);
        assert_eq!(markdown, "- one\n- two\nstill two");
    }

    #[test]
    fn passes_plain_markdown_through_and_decodes_numeric_entities() {
        assert_eq!(
            html_to_markdown("**already** markdown\n\n\n\nnext"),
            "**already** markdown\n\nnext"
        );
        assert_eq!(html_to_markdown("<p>&#169; &#x2764;</p>"), "© ❤");
    }
}
