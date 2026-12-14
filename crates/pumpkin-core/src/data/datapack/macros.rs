//! Function macros: lines that start with `$` and fill in `$(name)` from the arguments.

use pumpkin_data::translation;
use pumpkin_nbt::{NbtCompound, tag::NbtTag};
use pumpkin_util::text::TextComponent;

/// Vanilla `StringTemplate`: the text before each variable, the variables, then the rest.
#[derive(Debug, PartialEq, Eq)]
pub struct StringTemplate<'a> {
    parts: Vec<(&'a str, &'a str)>,
    tail: &'a str,
}

/// Vanilla `StringTemplate.fromString`, without the leading `$` of the line.
pub fn parse(input: &str) -> Result<StringTemplate<'_>, String> {
    let mut parts = Vec::new();
    let mut tail = input;
    while let Some(start) = tail.find("$(") {
        let (text, variable) = tail.split_at(start);
        let Some((name, rest)) = variable[2..].split_once(')') else {
            return Err("Unterminated macro variable".to_string());
        };
        if !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return Err(format!("Invalid macro variable name '{name}'"));
        }
        parts.push((text, name));
        tail = rest;
    }
    if parts.is_empty() {
        return Err("No variables in macro".to_string());
    }
    Ok(StringTemplate { parts, tail })
}

/// Vanilla `MacroFunction.instantiate`: every line with its variables filled in.
pub fn instantiate(
    id: &str,
    lines: &[String],
    arguments: Option<&NbtCompound>,
) -> Result<Vec<String>, Box<TextComponent>> {
    lines
        .iter()
        .map(|line| {
            let Some(template) = line.strip_prefix('$').and_then(|line| parse(line).ok()) else {
                return Ok(line.clone());
            };
            let Some(arguments) = arguments else {
                return Err(Box::new(TextComponent::translate(
                    translation::java::COMMANDS_FUNCTION_ERROR_MISSING_ARGUMENTS,
                    [TextComponent::text(id.to_string())],
                )));
            };
            let mut command = String::new();
            for (text, name) in &template.parts {
                let Some(value) = arguments.get(name) else {
                    return Err(Box::new(TextComponent::translate(
                        translation::java::COMMANDS_FUNCTION_ERROR_MISSING_ARGUMENT,
                        [
                            TextComponent::text(id.to_string()),
                            TextComponent::text((*name).to_string()),
                        ],
                    )));
                };
                command.push_str(text);
                command.push_str(&stringify(value));
            }
            command.push_str(template.tail);
            Ok(command)
        })
        .collect()
}

/// Vanilla `MacroFunction.stringify`: numbers without their type suffix.
fn stringify(tag: &NbtTag) -> String {
    match tag {
        NbtTag::Float(value) => format_decimal(f64::from(*value)),
        NbtTag::Double(value) => format_decimal(*value),
        NbtTag::Byte(value) => value.to_string(),
        NbtTag::Short(value) => value.to_string(),
        NbtTag::Long(value) => value.to_string(),
        NbtTag::String(value) => value.to_string(),
        _ => tag.to_string(),
    }
}

/// Java's `DecimalFormat("#")` with 15 fraction digits, which writes 0.5 as `.5`.
fn format_decimal(value: f64) -> String {
    const MAX_FRACTION_DIGITS: usize = 15;
    if value.is_nan() {
        return "NaN".to_string();
    }
    let sign = if value.is_sign_negative() { "-" } else { "" };
    if value.is_infinite() {
        return format!("{sign}\u{221e}");
    }
    let mut digits = value.abs().to_string();
    if digits
        .split_once('.')
        .is_some_and(|(_, fraction)| fraction.len() > MAX_FRACTION_DIGITS)
    {
        digits = format!("{:.MAX_FRACTION_DIGITS$}", value.abs());
        let trimmed = digits.trim_end_matches('0').trim_end_matches('.').len();
        digits.truncate(trimmed);
    }
    let digits = digits
        .strip_prefix("0.")
        .map_or_else(|| digits.clone(), |fraction| format!(".{fraction}"));
    format!("{sign}{digits}")
}

#[cfg(test)]
mod tests {
    use super::{format_decimal, instantiate};
    use pumpkin_nbt::{NbtCompound, tag::NbtTag};

    #[test]
    fn decimals_match_java_decimal_format() {
        // Outputs of Java 25 for the format in vanilla `MacroFunction`.
        for (value, expected) in [
            (0.0, "0"),
            (-0.0, "-0"),
            (0.5, ".5"),
            (-0.25, "-.25"),
            (1.0, "1"),
            (1.5, "1.5"),
            (f64::from(0.1f32), ".100000001490116"),
            (1.0e20, "100000000000000000000"),
            (1.0e-16, "0"),
            (123_456.789, "123456.789"),
            (5.0e-16, ".000000000000001"),
            (2.5e-15, ".000000000000002"),
            (0.300_000_000_000_000_04, ".3"),
            (-1.0e-17, "-0"),
        ] {
            assert_eq!(format_decimal(value), expected, "{value}");
        }
    }

    #[test]
    fn fills_in_variables() {
        let mut arguments = NbtCompound::new();
        arguments.put("name", NbtTag::String("a b".into()));
        arguments.put("count", NbtTag::Byte(3));
        let lines = [
            "$say $(name) x$(count) costs $5".to_string(),
            "say $(name)".to_string(),
        ];
        assert_eq!(
            instantiate("test:macro", &lines, Some(&arguments)).unwrap(),
            ["say a b x3 costs $5", "say $(name)"]
        );
        assert!(instantiate("test:macro", &lines, None).is_err());
        assert!(instantiate("test:macro", &lines, Some(&NbtCompound::new())).is_err());
    }
}
