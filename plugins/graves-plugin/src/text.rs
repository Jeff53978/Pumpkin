//! The text format of UniversalGraves' config: simplified MiniMessage tags, `<lang:'key':'arg'>`
//! and `${placeholder}`. Rendered to legacy `§` codes, which `TextComponent::from_legacy_string`
//! understands.

use std::{collections::HashMap, sync::OnceLock};

use pumpkin_plugin_api::text::TextComponent;

const LANG_JSON: &str = include_str!("en_us.json");

fn lang() -> &'static HashMap<String, String> {
    static LANG: OnceLock<HashMap<String, String>> = OnceLock::new();
    LANG.get_or_init(|| serde_json::from_str(LANG_JSON).unwrap_or_default())
}

/// Translation of a lang key, `%s` replaced by the arguments in order.
fn translate(key: &str, args: &[String]) -> String {
    let Some(template) = lang().get(key) else {
        return key.to_string();
    };
    let mut out = String::new();
    let mut next = 0;
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' && chars.peek() == Some(&'s') {
            chars.next();
            out.push_str(args.get(next).map_or("", String::as_str));
            next += 1;
        } else {
            out.push(c);
        }
    }
    out
}

fn hex_code(hex: &str) -> Option<String> {
    let digits = hex.strip_prefix('#')?;
    if digits.len() != 6 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = String::from("§x");
    for c in digits.chars() {
        out.push('§');
        out.push(c.to_ascii_lowercase());
    }
    Some(out)
}

fn tag_code(tag: &str) -> Option<String> {
    let code = match tag {
        "r" | "reset" => "§r",
        "b" | "bold" => "§l",
        "i" | "italic" | "em" => "§o",
        "u" | "underlined" => "§n",
        "st" | "strikethrough" => "§m",
        "obf" | "obfuscated" => "§k",
        "black" => "§0",
        "dark_blue" => "§1",
        "dark_green" => "§2",
        "dark_aqua" => "§3",
        "dark_red" => "§4",
        "dark_purple" => "§5",
        "gold" => "§6",
        "gray" | "grey" => "§7",
        "dark_gray" | "dark_grey" => "§8",
        "blue" => "§9",
        "green" => "§a",
        "aqua" => "§b",
        "red" => "§c",
        "light_purple" => "§d",
        "yellow" => "§e",
        "white" => "§f",
        hex if hex.starts_with('#') => return hex_code(hex),
        _ => return None,
    };
    Some(code.to_string())
}

/// Index of the `>` that closes the tag opened just before `from`, quotes and nesting respected.
fn tag_end(text: &str, from: usize) -> Option<usize> {
    let mut depth = 1;
    let mut quoted = false;
    for (offset, c) in text[from..].char_indices() {
        match c {
            '\'' => quoted = !quoted,
            '<' if !quoted => depth += 1,
            '>' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return Some(from + offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// Splits `lang:'key':'a':'b'` on the colons outside quotes.
fn split_args(body: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut depth = 0;
    for c in body.chars() {
        match c {
            '\'' if depth == 0 => {
                quoted = !quoted;
            }
            '<' if quoted => {
                depth += 1;
                current.push(c);
            }
            '>' if quoted => {
                depth -= 1;
                current.push(c);
            }
            ':' if !quoted => parts.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    parts.push(current);
    parts
}

/// Renders a template to a legacy coloured string.
pub fn render(template: &str, vars: &HashMap<String, String>) -> String {
    let mut out = String::new();
    // Formatting codes since the last reset, so a nested tag can hand the colour back.
    let mut active = String::new();
    let mut rest = template;
    while !rest.is_empty() {
        let next_tag = rest.find('<');
        let next_var = rest.find("${");
        let start = match (next_tag, next_var) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => {
                out.push_str(rest);
                break;
            }
        };
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        if rest.starts_with("${") {
            let Some(end) = rest.find('}') else {
                out.push_str(rest);
                break;
            };
            let name = &rest[2..end];
            out.push_str(vars.get(name).map_or("", String::as_str));
            out.push_str(&active);
            rest = &rest[end + 1..];
            continue;
        }
        let Some(end) = tag_end(rest, 1) else {
            out.push_str(rest);
            break;
        };
        let tag = &rest[1..end];
        if let Some(body) = tag.strip_prefix("lang:") {
            let mut parts = split_args(body);
            if parts.is_empty() {
                rest = &rest[end + 1..];
                continue;
            }
            let key = parts.remove(0);
            let args: Vec<String> = parts.iter().map(|arg| render(arg, vars)).collect();
            out.push_str(&translate(&key, &args));
            out.push_str(&active);
        } else if let Some(code) = tag_code(tag) {
            if code == "§r" {
                active.clear();
            } else {
                active.push_str(&code);
            }
            out.push_str(&code);
        } else if tag.starts_with('/') {
            // Closing tags: fall back to the surrounding formatting.
            out.push_str("§r");
            out.push_str(&active);
        } else {
            out.push_str(&rest[..=end]);
        }
        rest = &rest[end + 1..];
    }
    out
}

pub fn component(template: &str, vars: &HashMap<String, String>) -> TextComponent {
    TextComponent::from_legacy_string(&render(template, vars))
}

pub fn plain(template: &str, vars: &HashMap<String, String>) -> String {
    render(template, vars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lang_with_nested_placeholder() {
        let mut vars = HashMap::new();
        vars.insert("player".to_string(), "Steve".to_string());
        let text = render("<gold><lang:'text.graves.grave_of':'<yellow>${player}'>", &vars);
        assert!(text.contains("Grave of"));
        assert!(text.contains("Steve"));
    }

    #[test]
    fn translate_fills_percent_s_in_order() {
        let text = translate(
            "text.graves.items_xp",
            &["3".to_string(), "40".to_string()],
        );
        assert_eq!(text, "Items: 3 XP: 40");
    }
}
