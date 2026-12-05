//! Bounded rule-oriented lint text shared in shape with the TypeScript server.

use serde_json::Value;
use std::collections::BTreeMap;

fn short_guidance(message: &str) -> String {
    let one_line = message.split_whitespace().collect::<Vec<_>>().join(" ");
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

pub(crate) fn summarize(warnings: &[Value]) -> String {
    if warnings.is_empty() {
        return "No lint findings.".to_owned();
    }
    let catalog: Value = serde_json::from_str(include_str!("../resources/lint-rules.json"))
        .expect("bundled lint rules are valid JSON");
    let clauses: BTreeMap<String, String> = catalog["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|rule| {
            let id = rule["id"].as_str()?;
            let list = rule["clauses"].as_array()?;
            let value = list
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            Some((id.to_owned(), value))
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
        let clause = clauses
            .get(*name)
            .filter(|value| !value.is_empty())
            .map(String::as_str)
            .unwrap_or("clause unavailable");
        let guidance = short_guidance(entries[0]["message"].as_str().unwrap_or(""));
        let positions = entries
            .iter()
            .take(8)
            .map(|warning| {
                format!(
                    "{}:{}",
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
        if shown == 20 || lines.join("\n").len() + row.len() > 3900 {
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
        let warning = json!({"rule":"duplicate-heading-id",
            "message": format!("{}. Change one id.", "x".repeat(200)),
            "line": 1, "column": 1});
        assert!(summarize(&[warning]).contains("Change one id."));
    }
}
