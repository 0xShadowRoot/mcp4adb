//! JSON Schema generation for tool inputs.
//!
//! Schemas are derived from the Rust argument types with `schemars`, then
//! normalized to the conservative subset every MCP client accepts (OpenAI,
//! Gemini and Anthropic function calling all differ slightly):
//! * no `$schema` / `title` / `$ref` / `definitions` (subschemas are inlined)
//! * `"type": ["integer", "null"]` collapsed to `"type": "integer"` (optional
//!   fields are expressed through `required` instead)
//! * Rust-specific numeric `format`s (`uint32`, `int64`, ...) removed

use schemars::generate::SchemaSettings;
use schemars::JsonSchema;
use serde_json::{json, Map, Value};

pub fn input_schema_for<T: JsonSchema>() -> Value {
    let generator = SchemaSettings::draft07()
        .with(|s| {
            s.inline_subschemas = true;
            s.meta_schema = None;
        })
        .into_generator();
    let mut value = generator.into_root_schema_for::<T>().to_value();

    if let Some(obj) = value.as_object_mut() {
        for key in ["$schema", "title", "definitions", "$defs"] {
            obj.remove(key);
        }
        obj.insert("type".into(), json!("object"));
        obj.entry("properties").or_insert_with(|| Value::Object(Map::new()));
        if obj.get("required").and_then(Value::as_array).is_some_and(|r| r.is_empty()) {
            obj.remove("required");
        }
    }
    normalize(&mut value);
    value
}

/// Inject the optional `serial` selector shared by every device-bound tool.
pub fn add_serial_property(schema: &mut Value) {
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        props.insert(
            "serial".into(),
            json!({
                "type": "string",
                "description": "Target device serial from adb_list_devices. Optional when exactly one device is connected or a default is configured."
            }),
        );
    }
}

const RUST_NUMERIC_FORMATS: &[&str] =
    &["int8", "int16", "int32", "int64", "uint", "uint8", "uint16", "uint32", "uint64", "float", "double"];

fn normalize(v: &mut Value) {
    match v {
        Value::Object(map) => {
            if let Some(Value::Array(types)) = map.get("type") {
                let non_null: Vec<Value> = types.iter().filter(|t| *t != "null").cloned().collect();
                if non_null.len() == 1 {
                    map.insert("type".into(), non_null[0].clone());
                }
            }
            if map.get("format").and_then(Value::as_str).is_some_and(|f| RUST_NUMERIC_FORMATS.contains(&f)) {
                map.remove("format");
            }
            // `Option<Enum>` renders as anyOf[{enum}, {const: null}] - keep the non-null branch.
            if let Some(Value::Array(any)) = map.get("anyOf") {
                let non_null: Vec<Value> = any
                    .iter()
                    .filter(|s| s.get("type") != Some(&json!("null")) && s.get("const") != Some(&Value::Null))
                    .cloned()
                    .collect();
                if non_null.len() == 1 {
                    map.remove("anyOf");
                    if let Value::Object(inner) = &non_null[0] {
                        for (k, val) in inner {
                            map.entry(k.clone()).or_insert_with(|| val.clone());
                        }
                    }
                }
            }
            if let Some(Value::Array(en)) = map.get_mut("enum") {
                en.retain(|x| !x.is_null());
            }
            for child in map.values_mut() {
                normalize(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalize),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[allow(dead_code)]
    #[derive(Deserialize, JsonSchema)]
    #[serde(rename_all = "UPPERCASE")]
    enum Level {
        Info,
        Error,
    }

    #[allow(dead_code)]
    #[derive(Deserialize, JsonSchema)]
    struct Sample {
        /// Required count
        count: u32,
        /// Optional label
        label: Option<String>,
        /// Optional level
        level: Option<Level>,
    }

    #[allow(dead_code)]
    #[derive(Deserialize, JsonSchema)]
    struct Empty {}

    #[test]
    fn normalizes_schema() {
        let s = input_schema_for::<Sample>();
        assert_eq!(s["type"], "object");
        assert_eq!(s["properties"]["count"]["type"], "integer");
        assert!(s["properties"]["count"].get("format").is_none());
        assert_eq!(s["properties"]["count"]["description"], "Required count");
        assert_eq!(s["properties"]["label"]["type"], "string");
        assert_eq!(s["properties"]["level"]["enum"], json!(["INFO", "ERROR"]));
        assert_eq!(s["required"], json!(["count"]));
        assert!(s.get("$schema").is_none() && s.get("title").is_none());
    }

    #[test]
    fn empty_args_have_properties() {
        let s = input_schema_for::<Empty>();
        assert_eq!(s, json!({ "type": "object", "properties": {} }));
    }
}
