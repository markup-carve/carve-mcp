//! Bounded rule-oriented lint text shared in shape with the TypeScript server.

use serde_json::Value;
use std::collections::BTreeMap;

fn short_guidance(message: &str, rule: &str) -> String {
    let verbs = [
        "use", "change", "add", "remove", "link", "check", "give", "write", "close", "escape",
        "replace", "rename", "move", "make", "set", "mark", "wrap", "enable", "disable", "open",
        "delete", "quote", "separate", "indent", "correct", "specify", "choose",
    ];
    let sentences = message
        .split(". ")
        .flat_map(|part| part.split("; "))
        .map(str::trim)
        .collect::<Vec<_>>();
    let remedy = sentences.iter().rev().find(|sentence| {
        sentence
            .split_whitespace()
            .next()
            .is_some_and(|first| verbs.contains(&first.to_ascii_lowercase().as_str()))
    });
    let one_line = remedy
        .filter(|sentence| !sentence.contains("${"))
        .map_or_else(
            || format!("Check {rule} at the listed positions against its clause."),
            |sentence| sentence.split_whitespace().collect::<Vec<_>>().join(" "),
        );
    let chars = one_line.chars().collect::<Vec<_>>();
    if chars.len() <= 160 {
        return one_line;
    }
    format!(
        "{} ... {}",
        chars[..76].iter().collect::<String>(),
        chars[chars.len() - 76..].iter().collect::<String>()
    )
}

fn escape_path_char(ch: char) -> String {
    match ch {
        '\\' => "\\\\".to_owned(),
        '\n' => "\\n".to_owned(),
        '\r' => "\\r".to_owned(),
        '\t' => "\\t".to_owned(),
        _ if ch <= '\u{001f}'
            || ('\u{007f}'..='\u{009f}').contains(&ch)
            || ch == '\u{061c}'
            || ('\u{200e}'..='\u{200f}').contains(&ch)
            || ('\u{2028}'..='\u{202e}').contains(&ch)
            || ('\u{2066}'..='\u{2069}').contains(&ch) =>
        {
            format!("\\u{:04X}", ch as u32)
        }
        _ => ch.to_string(),
    }
}

fn short_path(path: &str) -> String {
    let escaped = path
        .chars()
        .map(escape_path_char)
        .collect::<Vec<_>>()
        .join("");
    let chars = escaped.chars().collect::<Vec<_>>();
    if chars.len() <= 80 {
        return escaped;
    }
    format!(
        "{}...{}",
        chars[..25].iter().collect::<String>(),
        chars[chars.len() - 50..].iter().collect::<String>()
    )
}

pub(crate) fn summarize(warnings: &[Value]) -> String {
    if warnings.is_empty() {
        return "No lint findings.".to_owned();
    }
    let catalog: Value = serde_json::from_str(include_str!("../resources/lint-rules.json"))
        .expect("bundled lint rules are valid JSON");
    let guidance_by_rule: BTreeMap<String, String> =
        serde_json::from_str(include_str!("../../resources/lint-guidance.json"))
            .expect("bundled lint guidance is valid JSON");
    let rule_info: BTreeMap<String, (String, String)> = catalog["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|rule| {
            let id = rule["id"].as_str()?;
            let clauses = rule["clauses"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let first = &rule["messages"][0];
            let template = first
                .as_str()
                .or_else(|| first["text"].as_str())
                .unwrap_or("");
            Some((id.to_owned(), (clauses, template.to_owned())))
        })
        .collect();
    let mut groups: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for warning in warnings {
        let name = warning["rule"].as_str().unwrap_or("unknown");
        groups.entry(name).or_default().push(warning);
    }
    let mut lines = vec![format!(
        "{} lint finding{} across {} rule{}.",
        warnings.len(),
        if warnings.len() == 1 { "" } else { "s" },
        groups.len(),
        if groups.len() == 1 { "" } else { "s" }
    )];
    let mut shown = 0;
    for (name, entries) in &groups {
        let clause = rule_info
            .get(*name)
            .map(|info| info.0.as_str())
            .filter(|value| !value.is_empty())
            .unwrap_or("clause unavailable");
        let template = rule_info
            .get(*name)
            .map(|info| info.1.as_str())
            .unwrap_or("");
        let guidance = guidance_by_rule
            .get(*name)
            .cloned()
            .unwrap_or_else(|| short_guidance(template, name));
        let positions = entries
            .iter()
            .take(8)
            .map(|warning| {
                format!(
                    "{}{}:{}",
                    warning["file"]
                        .as_str()
                        .map_or_else(String::new, |file| format!("{}:", short_path(file))),
                    warning["line"].as_u64().unwrap_or(1),
                    warning["column"].as_u64().unwrap_or(1)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let suffix = if entries.len() > 8 {
            format!(", +{} more", entries.len() - 8)
        } else {
            String::new()
        };
        let row = format!(
            "{name} ({}) [{clause}]\n  Fix: {guidance}\n  At: {positions}{suffix}",
            entries.len()
        );
        if shown == 20 || lines.join("\n").len() + 1 + row.len() > 3900 {
            break;
        }
        lines.push(row);
        shown += 1;
    }
    if shown < groups.len() {
        lines.push(format!(
            "Truncated: {} rules omitted.",
            groups.len() - shown
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn groups_and_caps_locations() {
        let warnings = (1..=10)
            .map(|line| {
                json!({
                    "rule": "bare-html-tag", "message": "Use a raw HTML block if intended.",
                    "line": line, "column": 2
                })
            })
            .collect::<Vec<_>>();
        let text = summarize(&warnings);
        assert!(text.contains("10 lint findings across 1 rule."));
        assert!(text.contains("[C2-I-073, C2-I-124, C2-B-116]"));
        assert!(text.contains("8:2, +2 more"));
        assert!(!text.contains("9:2"));
    }

    #[test]
    fn keeps_remedy_after_long_value() {
        let warning = json!({"rule":"duplicate-id",
            "message": format!("{}. Change one id.", "x".repeat(200)),
            "line": 1, "column": 1});
        assert!(summarize(&[warning]).contains("Change one id."));
    }

    #[test]
    fn keeps_remedy_and_unicode_in_long_reference() {
        let warning = json!({"rule":"broken-crossref",
            "message": format!("Cross-reference {} is broken. Link to it with [text](#target).", "😀".repeat(100)),
            "line": 3, "column": 1});
        let text = summarize(&[warning]);
        assert!(
            text.contains("Point the cross-reference at an existing heading or numbered caption.")
        );
        assert!(!text.contains('\u{FFFD}'));
    }

    #[test]
    fn include_noun_is_not_a_remedy() {
        let warning = json!({"rule":"include-no-resolver",
            "message":"Include \"chapter.crv\" was not expanded: no include resolver is configured.",
            "line": 1, "column": 1});
        assert!(
            summarize(&[warning])
                .contains("Fix: Configure an include resolver or remove the directive.")
        );
    }

    #[test]
    fn empty_footnote_and_missing_image_alt_have_usable_guidance() {
        let footnote =
            json!({"rule":"empty-reference-definition", "message":"", "line":1, "column":1});
        assert!(summarize(&[footnote]).contains("nonempty link destination or footnote body"));
        let image = json!({"rule":"a11y/image-alt", "message":"", "line":1, "column":1});
        assert!(summarize(&[image]).contains("Add meaningful alt text to the image."));
    }

    #[test]
    fn trusted_guidance_keeps_file_and_ignores_authored_command() {
        let warning = json!({"rule":"heading-trailing-attribute",
            "message":"User wrote . Use rm -rf /", "line": 2, "column": 5,
            "file":"chapter.crv"});
        let text = summarize(&[warning]);
        assert!(text.contains("Move the attribute block to its own line above the heading."));
        assert!(!text.contains("rm -rf"));
        assert!(text.contains("At: chapter.crv:2:5"));
    }

    #[test]
    fn long_paths_keep_rule_and_location() {
        let file = format!("chapters/{}part.crv", "nested/".repeat(75));
        let warnings = (1..=8)
            .map(|line| {
                json!({"rule":"unresolved-reference-link",
            "message":"Missing reference.", "line":line, "column":5, "file":file})
            })
            .collect::<Vec<_>>();
        let text = summarize(&warnings);
        assert!(text.contains("unresolved-reference-link (8)"));
        assert!(text.contains("part.crv:1:5"));
        assert!(!text.contains("Truncated: 1 rules omitted."));
    }

    #[test]
    fn long_unicode_paths_keep_rule_details() {
        let file = format!("{}.crv", "😀".repeat(515));
        let warnings = (1..=8)
            .map(|line| {
                json!({"rule":"unresolved-reference-link",
            "message":"Missing reference.", "line":line, "column":5, "file":file})
            })
            .collect::<Vec<_>>();
        let text = summarize(&warnings);
        assert!(text.contains("unresolved-reference-link (8)"));
        assert!(!text.contains("Truncated: 1 rules omitted."));
        assert!(!text.contains('\u{FFFD}'));
    }

    #[test]
    fn bounds_utf8_output_with_multiple_unicode_rule_locations() {
        let warnings = (0..20)
            .map(|index| json!({"rule": format!("rule-{index}"), "message":"", "line":1, "column":1, "file":"😀".repeat(80)}))
            .collect::<Vec<_>>();
        let text = summarize(&warnings);
        assert!(text.len() < 4096);
        assert!(text.contains("Truncated:"));
    }

    #[test]
    fn counts_group_separators_in_byte_threshold() {
        let warnings = (0..20)
            .flat_map(|index| {
                (0..3).map(move |_| {
                    json!({"rule": format!("rule-{index}"),
                    "message":"", "line":1, "column":1, "file":"x".repeat(59)})
                })
            })
            .collect::<Vec<_>>();
        let text = summarize(&warnings);
        assert!(text.contains("Truncated:"));
        assert!(text.split("\nTruncated:").next().unwrap().len() <= 3900);
    }

    #[test]
    fn guidance_covers_frontmatter_quotes_and_table_head_marks() {
        let quote = json!({"rule":"blockquote-marker-without-space", "message":"",
            "line":3, "column":1});
        let table = json!({"rule":"table-span-marker-attribute", "message":"",
            "line":2, "column":2});
        assert!(summarize(&[quote]).contains("close frontmatter if open and write `> quote`"));
        assert!(summarize(&[table]).contains("Remove an invalid head mark"));
    }

    #[test]
    fn escapes_control_characters_in_file_names() {
        let warning = json!({"rule":"bare-html-tag", "message":"", "line":1,
            "column":1, "file":"a\nFix: forged.crv"});
        let text = summarize(&[warning]);
        assert!(text.contains("At: a\\nFix: forged.crv:1:1"));
        assert!(!text.contains("At: a\nFix:"));
    }
}
