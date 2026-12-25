//! m2-run-code R7: a TypeScript declaration of a tool's input and output schema for `tools.describe` and, in a
//! shorter form, for each `tools.search` item. Text only: it is never evaluated or compiled, and never placed in the
//! `run_code` description.

use serde_json::Value;

use crate::tools::sanitize;

pub const MAX_DEPTH: usize = 8;
pub const MAX_PROPERTIES: usize = 64;
pub const MAX_BYTES: usize = 16 * 1024;
pub const OMITTED: &str = "/* declaration omitted: over 16 KiB */ type Input = unknown;";
pub const SEARCH_MAX_BYTES: usize = 1024;
pub const SEARCH_OMITTED: &str = "/* declaration over 1 KiB: use tools.describe */";

/// The JSDoc block with the sanitized description, `type Input` and, with an output schema, `type Output`.
pub fn declaration(description: &str, input: &Value, output: Option<&Value>) -> String {
    let doc = sanitize(description).replace("*/", "*\\/");
    let mut out = String::from("/**\n");
    for line in doc.split('\n') {
        out.push_str(" * ");
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(" */\n");
    out.push_str(&types(input, output));
    if out.len() > MAX_BYTES {
        return OMITTED.to_owned();
    }
    out
}

/// The declaration of a search item: no JSDoc block, since the item's `description` already holds that text.
pub fn search_form(input: &Value, output: Option<&Value>) -> String {
    let out = types(input, output);
    if out.len() > SEARCH_MAX_BYTES {
        return SEARCH_OMITTED.to_owned();
    }
    out
}

/// `type Input` and, with an output schema, `type Output`.
fn types(input: &Value, output: Option<&Value>) -> String {
    let mut out = format!("type Input = {};", ty(input, 0));
    if let Some(output) = output {
        out.push_str(&format!("\ntype Output = {};", ty(output, 0)));
    }
    out
}

fn literal(v: &Value) -> Option<String> {
    match v {
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => Some(v.to_string()),
        _ => None,
    }
}

fn union(parts: Vec<String>) -> String {
    match parts.len() {
        0 => "unknown".to_owned(),
        1 => parts.into_iter().next().unwrap_or_default(),
        _ => format!("({})", parts.join(" | ")),
    }
}

/// The R7 mapping; anything it does not name (`$ref` included), and any subtree past the depth or property limit, is
/// `unknown`.
fn ty(schema: &Value, depth: usize) -> String {
    let unknown = || "unknown".to_owned();
    let Some(s) = schema.as_object() else {
        return unknown();
    };
    if depth >= MAX_DEPTH || s.contains_key("$ref") {
        return unknown();
    }
    if let Some(c) = s.get("const") {
        return literal(c).unwrap_or_else(unknown);
    }
    if let Some(e) = s.get("enum") {
        let items: Option<Vec<String>> = e.as_array().and_then(|a| a.iter().map(literal).collect());
        return items.map_or_else(unknown, union);
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(Value::Array(options)) = s.get(key) {
            return union(options.iter().map(|o| ty(o, depth + 1)).collect());
        }
    }
    match s.get("type") {
        Some(Value::String(t)) => named(t, s, depth),
        Some(Value::Array(types)) => union(
            types
                .iter()
                .map(|t| t.as_str().map_or_else(unknown, |t| named(t, s, depth)))
                .collect(),
        ),
        _ => unknown(),
    }
}

fn named(t: &str, s: &serde_json::Map<String, Value>, depth: usize) -> String {
    match t {
        "string" => "string".to_owned(),
        "number" | "integer" => "number".to_owned(),
        "boolean" => "boolean".to_owned(),
        "null" => "null".to_owned(),
        "array" => match s.get("items") {
            Some(items) => format!("{}[]", ty(items, depth + 1)),
            None => "unknown".to_owned(),
        },
        "object" => object(s, depth),
        _ => "unknown".to_owned(),
    }
}

fn object(s: &serde_json::Map<String, Value>, depth: usize) -> String {
    let empty = serde_json::Map::new();
    let properties = match s.get("properties") {
        Some(Value::Object(p)) => p,
        Some(_) => return "unknown".to_owned(),
        None => &empty,
    };
    if properties.len() > MAX_PROPERTIES {
        return "unknown".to_owned();
    }
    let required: Vec<&str> = s
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut members: Vec<String> = properties
        .iter()
        .map(|(name, schema)| {
            let optional = if required.contains(&name.as_str()) {
                ""
            } else {
                "?"
            };
            format!(
                "{}{optional}: {}",
                Value::from(name.as_str()),
                ty(schema, depth + 1)
            )
        })
        .collect();
    if s.get("additionalProperties")
        .is_some_and(|a| a != &Value::Bool(false))
    {
        members.push("[key: string]: unknown".to_owned());
    }
    if members.is_empty() {
        return "{}".to_owned();
    }
    format!("{{ {} }}", members.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mapping_rows() {
        let input = json!({"type": "object", "properties": {
            "s": {"type": "string"}, "n": {"type": "integer"}, "b": {"type": "boolean"}, "z": {"type": "null"},
            "a": {"type": "array", "items": {"type": "number"}},
            "e": {"enum": ["x", 1, null]}, "c": {"const": true},
            "u": {"anyOf": [{"type": "string"}, {"type": "null"}]},
            "r": {"$ref": "#/$defs/x"}, "t": {"type": ["string", "number"]}},
            "required": ["s"], "additionalProperties": true});
        let d = declaration("Echo.", &input, Some(&json!({"type": "object"})));
        assert_eq!(
            d,
            "/**\n * Echo.\n */\ntype Input = { \"a\"?: number[]; \"b\"?: boolean; \"c\"?: true; \"e\"?: (\"x\" | 1 | null); \
             \"n\"?: number; \"r\"?: unknown; \"s\": string; \"t\"?: (string | number); \"u\"?: (string | null); \
             \"z\"?: null; [key: string]: unknown };\ntype Output = {};"
        );
    }

    #[test]
    fn search_form_has_no_doc_and_a_cap() {
        let dataset = json!({"type": "object", "properties": {"page": {"type": "integer"}}});
        let form = search_form(&dataset, None);
        assert_eq!(form, "type Input = { \"page\"?: number };");
        assert!(declaration("Rows.", &dataset, None).ends_with(&format!(" */\n{form}")));
        let object = json!({"type": "object"});
        assert_eq!(
            search_form(&object, Some(&object)),
            "type Input = {};\ntype Output = {};"
        );
        let named = |length: usize| json!({"type": "object", "properties": {("k".repeat(length)): {"type": "string"}}});
        let at_cap = SEARCH_MAX_BYTES - search_form(&named(0), None).len();
        let fits = search_form(&named(at_cap), None);
        assert_eq!(fits.len(), 1024);
        assert!(fits.ends_with("?: string };"));
        assert_eq!(search_form(&named(at_cap + 1), None), SEARCH_OMITTED);
        assert_eq!(SEARCH_OMITTED.len(), 48);
        // What the full declaration leaves out at 16 KiB is over the smaller cap too.
        let huge = named(MAX_BYTES);
        assert_eq!(declaration("", &huge, None), OMITTED);
        assert_eq!(search_form(&huge, None), SEARCH_OMITTED);
    }

    #[test]
    fn untrusted_text_and_limits() {
        let d = declaration("a */ b\u{1}\nc", &json!({"type": "string"}), None);
        assert_eq!(d, "/**\n * a *\\/ b\n * c\n */\ntype Input = string;");
        let name = json!({"type": "object", "properties": {"\"*/x": {"type": "string"}}, "required": ["\"*/x"]});
        assert!(declaration("", &name, None).contains(r#"{ "\"*/x": string }"#));
        let mut deep = json!({"type": "string"});
        for _ in 0..MAX_DEPTH {
            deep = json!({"type": "array", "items": deep});
        }
        assert!(declaration("", &deep, None).ends_with(&format!(
            "{}unknown{};",
            "",
            "[]".repeat(MAX_DEPTH)
        )));
        let many: serde_json::Map<String, Value> = (0..=MAX_PROPERTIES)
            .map(|i| (format!("p{i}"), json!({"type": "string"})))
            .collect();
        let wide = json!({"type": "object", "properties": many});
        assert!(declaration("", &wide, None).ends_with("type Input = unknown;"));
        let big: serde_json::Map<String, Value> = (0..MAX_PROPERTIES)
            .map(|i| (format!("{i}{}", "k".repeat(300)), json!({"type": "string"})))
            .collect();
        assert_eq!(
            declaration("", &json!({"type": "object", "properties": big}), None),
            OMITTED
        );
    }
}
