use anyhow::{Context, Result};
use regex::Regex;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use crate::types::{ParseResult, RecordField, Translation, TypeField};

pub fn parse_i18n_file_with_record_name(
    path: &Path,
    record_name: &str,
    languages: &[String],
) -> Result<ParseResult> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read file: {}", path.display()))?;

    let lines: Vec<&str> = content.lines().collect();
    let bounds = find_record_bounds(&lines, record_name, languages)?;

    let mut lang_values: HashMap<String, HashMap<String, String>> = HashMap::new();
    for (lang, start, end) in &bounds.languages {
        let fields = parse_record_fields(&lines, *start, *end);
        lang_values.insert(lang.clone(), values_by_name(fields));
    }

    // Parse all translations
    let type_fields = parse_type_fields(&lines, bounds.type_start, bounds.type_end);

    // Build translation map
    let mut translations = HashMap::new();

    for type_field in &type_fields {
        let mut values = HashMap::new();
        for lang in languages {
            let value = lang_values
                .get(lang)
                .and_then(|values| values.get(&type_field.name))
                .cloned()
                .unwrap_or_default();
            values.insert(lang.clone(), value);
        }

        let is_function = type_field.type_annotation.contains("->");

        translations.insert(
            type_field.name.clone(),
            Translation {
                key: type_field.name.clone(),
                values,
                is_function,
                type_signature: if is_function {
                    Some(type_field.type_annotation.clone())
                } else {
                    None
                },
            },
        );
    }

    Ok(ParseResult {
        lang_bounds: bounds.languages,
        translations,
    })
}

/// The lines on which the type of a translation file and the record of each
/// language start and end
pub struct RecordBounds {
    pub type_start: usize,
    pub type_end: usize,
    pub languages: Vec<(String, usize, usize)>,
}

/// Find where the records of a translation file are, without reading what is
/// in them
pub fn find_record_bounds<L: AsRef<str>>(
    lines: &[L],
    record_name: &str,
    languages: &[String],
) -> Result<RecordBounds> {
    let (type_start, type_end) = find_type_definition_with_name(lines, record_name)?;
    let languages = languages
        .iter()
        .map(|lang| {
            let name = format!("translations{}", capitalize_first(lang));
            let (start, end) = find_translation_record_with_type(lines, &name, record_name)
                .or_else(|_| find_translation_record_with_type(lines, lang, record_name))?;
            Ok((lang.clone(), start, end))
        })
        .collect::<Result<_>>()?;

    Ok(RecordBounds {
        type_start,
        type_end,
        languages,
    })
}

/// Whether the type of a translation file has the field `key`
pub fn has_type_field<L: AsRef<str>>(lines: &[L], bounds: &RecordBounds, key: &str) -> bool {
    parse_type_fields(lines, bounds.type_start, bounds.type_end)
        .iter()
        .any(|field| field.name == key)
}

/// The value of each field of a record by its name, so that a file with
/// thousands of keys is not searched from its start for every one of them.
/// A name that comes twice keeps its first value.
fn values_by_name(fields: Vec<RecordField>) -> HashMap<String, String> {
    let mut values = HashMap::with_capacity(fields.len());
    for field in fields {
        values.entry(field.name).or_insert(field.value);
    }
    values
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

fn find_type_definition_with_name<L: AsRef<str>>(
    lines: &[L],
    record_name: &str,
) -> Result<(usize, usize)> {
    let head = format!("type alias {}", record_name);
    let mut start = None;
    let mut brace_count = 0;

    for (i, line) in lines.iter().map(AsRef::as_ref).enumerate() {
        if line.contains(&head) {
            start = Some(i);
            continue;
        }

        if let Some(_) = start {
            brace_count += line.matches('{').count();
            brace_count -= line.matches('}').count();

            if brace_count == 0 && line.contains('}') {
                return Ok((start.unwrap(), i));
            }
        }
    }

    anyhow::bail!("Could not find {} type definition", record_name)
}

fn find_translation_record_with_type<L: AsRef<str>>(
    lines: &[L],
    name: &str,
    record_type: &str,
) -> Result<(usize, usize)> {
    let mut start = None;
    let mut brace_count = 0;

    for (i, line) in lines.iter().map(AsRef::as_ref).enumerate() {
        if line.starts_with(name) && line.contains(record_type) {
            start = Some(i);
            continue;
        }

        if let Some(_) = start {
            brace_count += line.matches('{').count();
            brace_count -= line.matches('}').count();

            if brace_count == 0 && line.trim().starts_with('}') {
                return Ok((start.unwrap(), i));
            }
        }
    }

    anyhow::bail!("Could not find {} definition", name)
}

fn parse_type_fields<L: AsRef<str>>(lines: &[L], start: usize, end: usize) -> Vec<TypeField> {
    let mut fields = Vec::new();

    // Track brace depth to only capture top-level fields
    // Depth 0 = before first {, Depth 1 = inside top-level record, Depth 2+ = inside nested records
    let mut brace_depth = 0;

    for line in lines[(start + 1).min(end)..end].iter().map(AsRef::as_ref) {
        // Update brace depth BEFORE checking for field
        // Count opening braces
        let open_braces = line.matches('{').count();
        let close_braces = line.matches('}').count();

        // Only capture fields at depth 1 (top level of the record)
        // We need to be at depth 1 before the line's braces are processed
        let current_depth = brace_depth;

        // Update depth after capturing current depth
        brace_depth += open_braces;
        brace_depth = brace_depth.saturating_sub(close_braces);

        // Only capture fields at the top level (depth 1)
        // Note: first line with { puts us at depth 1, so fields are at depth 1
        if current_depth == 1 || (current_depth == 0 && open_braces > 0) {
            match split_field(strip_leading_record_brace(line), ':') {
                Some((name, annotation)) if !annotation.is_empty() => fields.push(TypeField {
                    name: name.to_string(),
                    type_annotation: annotation.trim().to_string(),
                }),
                _ => {}
            }
        }
    }

    fields
}

fn parse_record_fields(lines: &[&str], start: usize, end: usize) -> Vec<RecordField> {
    let mut fields = Vec::new();
    // Whether a line starts a new field (an optional comma, then identifier = ...)
    let starts_field = |line: &str| split_field(line, '=').is_some();

    let mut i = start + 1;
    while i < end {
        let line = lines[i];
        let normalized_line = strip_leading_record_brace(line);

        if let Some((name, value)) = split_field(normalized_line, '=') {
            let name = name.to_string();
            let mut value = value.trim_start().to_string();

            // Check if this is a multiline value (function or case expression)
            // Only treat as multiline if the next line doesn't start a new field
            if (value.starts_with('\\') || value.contains("case")) && i + 1 < end {
                // Check if next line is a continuation (not a new field)
                let next_line = lines[i + 1];
                if !starts_field(next_line) {
                    let mut j = i + 1;

                    // Collect all lines until we find a new field
                    while j < end {
                        let current = lines[j];

                        // Stop if this line starts a new field
                        if starts_field(current) {
                            break;
                        }

                        // Add this line to the value
                        value.push('\n');
                        value.push_str(&format!("        {}", current.trim_start()));

                        j += 1;
                    }

                    // Position i at the last line we consumed
                    i = j - 1;
                }
            }

            fields.push(RecordField {
                name,
                value: value.trim().to_string(),
            });
        }

        i += 1;
    }

    fields
}

/// Split the first line of a field into its name and what follows the
/// separator: `, name = value` or `name : Type`, with or without the comma.
///
/// A translation file has a line for every text in every language, and a
/// regular expression run on each of them was half of the time of a command.
fn split_field(line: &str, separator: char) -> Option<(&str, &str)> {
    let line = line.trim_start();
    let line = line.strip_prefix(',').unwrap_or(line).trim_start();
    let end = line.find(|c| !is_word(c)).unwrap_or(line.len());
    let (name, rest) = line.split_at(end);
    if name.is_empty() {
        return None;
    }
    Some((name, rest.trim_start().strip_prefix(separator)?))
}

/// Whether a regular expression's `\w` matches this character
fn is_word(c: char) -> bool {
    static WORD: OnceLock<Regex> = OnceLock::new();
    if c.is_ascii() {
        return c.is_ascii_alphanumeric() || c == '_';
    }
    let word = WORD.get_or_init(|| Regex::new(r"^\w$").expect("the pattern is valid"));
    word.is_match(c.encode_utf8(&mut [0; 4]))
}

fn strip_leading_record_brace(line: &str) -> &str {
    line.trim_start()
        .strip_prefix('{')
        .map(str::trim_start)
        .unwrap_or(line)
}

pub fn check_key_exists_with_record_name(
    path: &Path,
    key: &str,
    record_name: &str,
    languages: &[String],
) -> Result<Option<Translation>> {
    let result = parse_i18n_file_with_record_name(path, record_name, languages)?;
    Ok(result.translations.get(key).cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The patterns `split_field` stands for
    fn matched(line: &str, separator: char) -> Option<(String, String)> {
        let pattern = Regex::new(&format!(r"^\s*,?\s*(\w+)\s*{separator}\s*(.*)$")).unwrap();
        pattern
            .captures(line)
            .map(|captures| (captures[1].to_string(), captures[2].to_string()))
    }

    #[test]
    fn a_field_is_split_as_the_regular_expression_would() {
        let lines = [
            "    , save = \"Save\"",
            "    , save= \"Save\"",
            "    save = \"Save\"",
            "save=",
            ",save   =   ",
            "    , count = \\n ->",
            "            case n of",
            "                Ticket.Low -> \"Low\"",
            "            if n == 1 then",
            "                { a | b = c }",
            "    , été = \"Été\"",
            "    , m² = \"m²\"",
            "\u{a0}, spaced\u{3000}= \"wide\"",
            "    , two words = \"no\"",
            "    , , twice = \"no\"",
            "    , = \"no name\"",
            "    -- comment = no",
            "    }",
            "    , note : String",
            "    , note : Int -> String",
            "note :",
            "",
            "   ",
            ",",
        ];
        for line in lines {
            for separator in ['=', ':'] {
                let split = split_field(line, separator)
                    .map(|(name, rest)| (name.to_string(), rest.trim_start().to_string()));
                assert_eq!(split, matched(line, separator), "{line:?} at {separator:?}");
            }
        }
    }

    #[test]
    fn a_name_that_comes_twice_keeps_its_first_value() {
        let field = |name: &str, value: &str| RecordField {
            name: name.to_string(),
            value: value.to_string(),
        };
        let values = values_by_name(vec![field("a", "1"), field("b", "2"), field("a", "3")]);
        assert_eq!(values["a"], "1");
        assert_eq!(values["b"], "2");
    }
}
