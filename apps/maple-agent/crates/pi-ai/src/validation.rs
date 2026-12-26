use regex::Regex;
use serde_json::{Map, Number, Value};

use crate::types::{Tool, ToolCall};

/// Validate a tool call's arguments against the tool's JSON Schema.
///
/// Models often send `"5"` for a number, a single value for an array, or `null` for an
/// omitted optional field, so before validating, optional `null`s the schema rejects are
/// dropped and values are coerced to the schema's types (following Pi's `pi-schema`
/// three-pass coercion), through `allOf`, `anyOf` and `oneOf` too. Returns the arguments
/// to execute with, or an error message written for the model.
pub fn validate_tool_arguments(tool: &Tool, call: &ToolCall) -> Result<Value, String> {
    if let Some(error) = &call.arguments_error {
        return Err(format!(
            "Invalid arguments for tool \"{}\": {error}",
            call.name
        ));
    }
    let mut args = Value::Object(call.arguments.clone());
    normalize_optional_nulls(&mut args, &tool.parameters);
    convert_typebox(&mut args, &tool.parameters, 0);
    coerce(&mut args, &tool.parameters);

    let validator = jsonschema::validator_for(&tool.parameters).map_err(|error| {
        format!(
            "Tool \"{}\" has an invalid parameter schema: {error}",
            tool.name
        )
    })?;
    let errors: Vec<String> = validator
        .iter_errors(&args)
        .map(|error| {
            let path = format_validation_path(error.instance_path().as_str());
            format!("  - {path}: {error}")
        })
        .collect();
    if errors.is_empty() {
        return Ok(args);
    }
    let received = serde_json::to_string_pretty(&call.arguments).unwrap_or_default();
    Err(format!(
        "Validation failed for tool \"{}\":\n{}\n\nReceived arguments:\n{received}",
        call.name,
        errors.join("\n")
    ))
}

/// Format an RFC 6901 JSON Pointer as a dotted path (`~1` -> `/`, `~0` -> `~`).
fn format_validation_path(pointer: &str) -> String {
    if pointer.is_empty() {
        return "root".to_string();
    }
    pointer
        .strip_prefix('/')
        .unwrap_or(pointer)
        .split('/')
        .map(|segment| segment.replace("~1", "/").replace("~0", "~"))
        .collect::<Vec<_>>()
        .join(".")
}

fn schema_types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(kind)) => vec![kind.as_str()],
        Some(Value::Array(kinds)) => kinds.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn matches_type(value: &Value, kind: &str) -> bool {
    match kind {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64()
                || value.is_u64()
                || value
                    .as_f64()
                    .is_some_and(|number| number.is_finite() && number.fract() == 0.0)
        }
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => false,
    }
}

/// Whether `value` is valid for `schema` taken on its own. A schema that does not compile
/// alone accepts nothing.
fn is_valid_for(schema: &Value, value: &Value) -> bool {
    jsonschema::validator_for(schema).is_ok_and(|validator| validator.is_valid(value))
}

/// Whether a property may be `null`. A reference, or a schema that does not compile on
/// its own, cannot be checked alone, so it may.
fn accepts_null(schema: &Value) -> bool {
    schema.get("$ref").is_some_and(Value::is_string)
        || jsonschema::validator_for(schema)
            .map_or(true, |validator| validator.is_valid(&Value::Null))
}

fn pattern_schemas(schema: &Value) -> Vec<(Regex, &Value)> {
    let Some(Value::Object(patterns)) = schema.get("patternProperties") else {
        return Vec::new();
    };
    patterns
        .iter()
        .filter_map(|(pattern, subschema)| {
            subschema
                .is_object()
                .then(|| Regex::new(pattern).ok().map(|re| (re, subschema)))
                .flatten()
        })
        .collect()
}

/// The item schema at `index` for an array schema: `prefixItems` (draft 2020-12) or a
/// draft-07 `items` array for the prefix, then `items` schema for the remaining elements.
fn item_schema_at(schema: &Value, index: usize) -> Option<&Value> {
    if let Some(Value::Array(schemas)) = schema.get("items") {
        return schemas.get(index);
    }
    if let Some(Value::Array(prefix)) = schema.get("prefixItems")
        && let Some(item_schema) = prefix.get(index)
    {
        return Some(item_schema);
    }
    schema.get("items").filter(|item| item.is_object())
}

/// Pass 1: drop `null` values of optional properties whose schema does not accept `null`,
/// walking nested objects (including `patternProperties` and `additionalProperties`) and
/// arrays (including `prefixItems` and `items`).
fn normalize_optional_nulls(value: &mut Value, schema: &Value) {
    match value {
        Value::Array(items) => {
            for (index, item) in items.iter_mut().enumerate() {
                if let Some(item_schema) = item_schema_at(schema, index) {
                    normalize_optional_nulls(item, item_schema);
                }
            }
        }
        Value::Object(map) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            let patterns = pattern_schemas(schema);
            let additional = schema
                .get("additionalProperties")
                .filter(|additional| additional.is_object());
            if properties.is_none() && patterns.is_empty() && additional.is_none() {
                return;
            }
            let required: Vec<&str> = schema
                .get("required")
                .and_then(Value::as_array)
                .map(|names| names.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if let Some(properties) = properties {
                for (key, property) in properties {
                    let optional_null = map.get(key).is_some_and(|value| {
                        value.is_null()
                            && !required.contains(&key.as_str())
                            && !accepts_null(property)
                    });
                    if optional_null {
                        map.remove(key);
                    } else if let Some(value) = map.get_mut(key) {
                        normalize_optional_nulls(value, property);
                    }
                }
            }
            if !patterns.is_empty() || additional.is_some() {
                for (key, value) in map.iter_mut() {
                    let mut matched = properties.is_some_and(|props| props.contains_key(key));
                    for (pattern, subschema) in &patterns {
                        if pattern.is_match(key) {
                            matched = true;
                            normalize_optional_nulls(value, subschema);
                        }
                    }
                    if !matched && let Some(additional_schema) = additional {
                        normalize_optional_nulls(value, additional_schema);
                    }
                }
            }
        }
        _ => {}
    }
}

const MAX_CONVERT_DEPTH: usize = 32;

/// Pass 2: TypeBox-aligned conversion rules keyed on JSON Schema structure (single `type`,
/// `const`, `enum`, `anyOf`/`oneOf`, `allOf`, objects and arrays including single-value
/// array wrapping). Type arrays like `["boolean", "number"]` are left to Pass 3.
fn convert_typebox(value: &mut Value, schema: &Value, depth: usize) {
    if !schema.is_object() || depth > MAX_CONVERT_DEPTH {
        return;
    }
    if schema.get("$ref").is_some_and(Value::is_string) {
        return;
    }
    if let Some(literal) = schema.get("const") {
        if let Some(converted) = convert_literal(literal, value) {
            *value = converted;
        }
        return;
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        if !values.contains(value) {
            for member in values {
                if let Some(converted) = convert_literal(member, value)
                    && is_valid_for(schema, &converted)
                {
                    *value = converted;
                    break;
                }
            }
        }
        return;
    }
    if let Some(branches) = schema.get("anyOf").and_then(Value::as_array) {
        convert_union_typebox(value, schema, branches, depth);
        return;
    }
    if let Some(branches) = schema.get("oneOf").and_then(Value::as_array) {
        convert_union_typebox(value, schema, branches, depth);
        return;
    }
    if let Some(members) = schema.get("allOf").and_then(Value::as_array) {
        for member in members {
            convert_typebox(value, member, depth + 1);
        }
        convert_members_typebox(value, schema, depth);
        return;
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("string") => {
            if let Some(converted) = try_string(value) {
                *value = converted;
            }
        }
        Some("number") => {
            if let Some(converted) = try_number(value) {
                *value = converted;
            }
        }
        Some("integer") => {
            if let Some(converted) = try_integer(value) {
                *value = converted;
            }
        }
        Some("boolean") => {
            if let Some(converted) = try_boolean(value) {
                *value = converted;
            }
        }
        Some("null") => {
            if let Some(converted) = try_null(value) {
                *value = converted;
            }
        }
        Some("array") => convert_array_typebox(value, schema, depth),
        Some("object") => convert_object_typebox(value, schema, depth),
        None if schema.get("type").is_none() => {
            if schema.get("properties").is_some() || schema.get("patternProperties").is_some() {
                convert_object_typebox(value, schema, depth);
            } else if schema.get("items").is_some() || schema.get("prefixItems").is_some() {
                convert_array_typebox(value, schema, depth);
            }
        }
        _ => {}
    }
}

fn convert_union_typebox(value: &mut Value, schema: &Value, branches: &[Value], depth: usize) {
    if branches.iter().any(|branch| is_valid_for(branch, value)) {
        convert_members_typebox(value, schema, depth);
        return;
    }
    for branch in branches {
        let mut candidate = value.clone();
        convert_typebox(&mut candidate, branch, depth + 1);
        convert_members_typebox(&mut candidate, schema, depth);
        if is_valid_for(schema, &candidate) {
            *value = candidate;
            return;
        }
    }
    convert_members_typebox(value, schema, depth);
}

fn convert_members_typebox(value: &mut Value, schema: &Value, depth: usize) {
    if schema.get("properties").is_some()
        || schema.get("patternProperties").is_some()
        || schema.get("additionalProperties").is_some()
    {
        convert_object_typebox(value, schema, depth);
    }
}

fn convert_array_typebox(value: &mut Value, schema: &Value, depth: usize) {
    let is_tuple = schema.get("items").is_some_and(Value::is_array)
        || schema.get("prefixItems").is_some_and(Value::is_array);
    if is_tuple {
        let Value::Array(items) = value else {
            return;
        };
        for (index, item) in items.iter_mut().enumerate() {
            if let Some(item_schema) = item_schema_at(schema, index) {
                convert_typebox(item, item_schema, depth + 1);
            }
        }
        return;
    }
    let item_schema = schema.get("items").filter(|item| item.is_object());
    match value {
        Value::Array(items) => {
            if let Some(item_schema) = item_schema {
                for item in items {
                    convert_typebox(item, item_schema, depth + 1);
                }
            }
        }
        other => {
            let mut single = other.take();
            if let Some(item_schema) = item_schema {
                convert_typebox(&mut single, item_schema, depth + 1);
            }
            *other = Value::Array(vec![single]);
        }
    }
}

fn convert_object_typebox(value: &mut Value, schema: &Value, depth: usize) {
    let Value::Object(map) = value else {
        return;
    };
    let properties = schema.get("properties").and_then(Value::as_object);
    let patterns = pattern_schemas(schema);
    let additional = schema
        .get("additionalProperties")
        .filter(|additional| additional.is_object());
    for (key, prop_value) in map.iter_mut() {
        let mut matched = false;
        if let Some(property) = properties.and_then(|props| props.get(key)) {
            matched = true;
            convert_typebox(prop_value, property, depth + 1);
        }
        for (pattern, subschema) in &patterns {
            if pattern.is_match(key) {
                matched = true;
                convert_typebox(prop_value, subschema, depth + 1);
            }
        }
        if !matched && let Some(additional_schema) = additional {
            convert_typebox(prop_value, additional_schema, depth + 1);
        }
    }
}

fn convert_literal(literal: &Value, value: &Value) -> Option<Value> {
    if literal == value {
        return None;
    }
    let candidate = match literal {
        Value::String(_) => try_string(value),
        Value::Number(_) => try_number(value),
        Value::Bool(_) => try_boolean(value),
        _ => None,
    }?;
    (candidate == *literal).then_some(candidate)
}

fn try_string(value: &Value) -> Option<Value> {
    match value {
        Value::String(_) => None,
        Value::Null => Some(Value::String("null".into())),
        Value::Bool(flag) => Some(Value::String(flag.to_string())),
        Value::Number(number) => Some(Value::String(number.to_string())),
        _ => None,
    }
}

fn try_number(value: &Value) -> Option<Value> {
    match value {
        Value::Number(_) => None,
        Value::Bool(flag) => Some(Value::from(u8::from(*flag))),
        Value::Null => Some(Value::from(0)),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            exact_integer(trimmed).or_else(|| {
                if let Ok(parsed) = trimmed.parse::<f64>()
                    && parsed.is_finite()
                {
                    return Some(number_value(parsed));
                }
                match trimmed.to_ascii_lowercase().as_str() {
                    "false" => Some(Value::from(0)),
                    "true" => Some(Value::from(1)),
                    _ => None,
                }
            })
        }
        _ => None,
    }
}

fn try_integer(value: &Value) -> Option<Value> {
    match value {
        Value::Number(number) if number.is_i64() || number.is_u64() => None,
        Value::Number(number) => {
            let parsed = number.as_f64()?;
            (parsed.is_finite() && parsed.abs() < MAX_EXACT_FLOAT_INTEGER)
                .then(|| Value::from(parsed.trunc() as i64))
        }
        Value::Bool(flag) => Some(Value::from(u8::from(*flag))),
        Value::Null => Some(Value::from(0)),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            exact_integer(trimmed).or_else(|| {
                if let Ok(parsed) = trimmed.parse::<f64>()
                    && parsed.is_finite()
                    && parsed.abs() < MAX_EXACT_FLOAT_INTEGER
                {
                    return Some(Value::from(parsed.trunc() as i64));
                }
                match trimmed.to_ascii_lowercase().as_str() {
                    "false" => Some(Value::from(0)),
                    "true" => Some(Value::from(1)),
                    _ => None,
                }
            })
        }
        _ => None,
    }
}

fn try_boolean(value: &Value) -> Option<Value> {
    match value {
        Value::Bool(_) => None,
        Value::Null => Some(Value::Bool(false)),
        Value::Number(number) => match number.as_f64() {
            Some(1.0) => Some(Value::Bool(true)),
            Some(0.0) => Some(Value::Bool(false)),
            _ => None,
        },
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "true" | "1" => Some(Value::Bool(true)),
            "false" | "0" => Some(Value::Bool(false)),
            _ => None,
        },
        _ => None,
    }
}

fn try_null(value: &Value) -> Option<Value> {
    match value {
        Value::Null => None,
        Value::Bool(false) => Some(Value::Null),
        Value::Number(number) if number.as_f64() == Some(0.0) => Some(Value::Null),
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "" | "0" | "null" | "undefined" => Some(Value::Null),
            _ => None,
        },
        _ => None,
    }
}

/// Pass 3: primitive coercion by `type` (including type arrays such as
/// `["boolean", "number"]`), through `allOf`, `anyOf`/`oneOf`, objects and arrays.
fn coerce(value: &mut Value, schema: &Value) {
    for nested in schema
        .get("allOf")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        coerce(value, nested);
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(branches) = schema.get(key).and_then(Value::as_array) {
            coerce_to_union(value, branches);
        }
    }
    let types = schema_types(schema);
    if !types.is_empty()
        && !types.iter().any(|kind| matches_type(value, kind))
        && let Some(converted) = types.iter().find_map(|kind| convert(value, kind))
    {
        *value = converted;
    }
    match value {
        Value::Object(map) if types.contains(&"object") => coerce_object(map, schema),
        Value::Array(items) if types.contains(&"array") => {
            for (index, item) in items.iter_mut().enumerate() {
                if let Some(item_schema) = item_schema_at(schema, index) {
                    coerce(item, item_schema);
                }
            }
        }
        _ => {}
    }
}

/// A value valid for one of the branches stays as it is. Otherwise it takes the first
/// coercion that a branch accepts.
fn coerce_to_union(value: &mut Value, branches: &[Value]) {
    if branches.iter().any(|branch| is_valid_for(branch, value)) {
        return;
    }
    for branch in branches {
        let mut candidate = value.clone();
        coerce(&mut candidate, branch);
        if is_valid_for(branch, &candidate) {
            *value = candidate;
            return;
        }
    }
}

fn coerce_object(map: &mut Map<String, Value>, schema: &Value) {
    let properties = schema.get("properties").and_then(Value::as_object);
    let patterns = pattern_schemas(schema);
    let additional = schema
        .get("additionalProperties")
        .filter(|additional| additional.is_object());
    for (key, value) in map.iter_mut() {
        let mut matched = false;
        if let Some(property) = properties.and_then(|properties| properties.get(key)) {
            matched = true;
            coerce(value, property);
        }
        for (pattern, subschema) in &patterns {
            if pattern.is_match(key) {
                matched = true;
                coerce(value, subschema);
            }
        }
        if !matched && let Some(additional) = additional {
            coerce(value, additional);
        }
    }
}

/// Integers above this are not exact as `f64`.
const MAX_EXACT_FLOAT_INTEGER: f64 = 9_007_199_254_740_992.0;

/// Integer text as an exact JSON integer.
fn exact_integer(text: &str) -> Option<Value> {
    text.parse::<i64>()
        .map(Value::from)
        .or_else(|_| text.parse::<u64>().map(Value::from))
        .ok()
}

/// A lossless conversion of a primitive to `kind`. `null` stands for the type's empty
/// value, and an empty value for `null`.
fn convert(value: &Value, kind: &str) -> Option<Value> {
    match (kind, value) {
        ("number" | "integer", Value::Null) => Some(Value::from(0)),
        ("boolean", Value::Null) => Some(Value::Bool(false)),
        ("string", Value::Null) => Some(Value::String(String::new())),
        ("null", Value::String(text)) if text.is_empty() => Some(Value::Null),
        ("null", Value::Number(number)) if number.as_f64() == Some(0.0) => Some(Value::Null),
        ("null", Value::Bool(false)) => Some(Value::Null),
        ("number", Value::String(text)) => exact_integer(text.trim()).or_else(|| {
            let parsed: f64 = text.trim().parse().ok()?;
            parsed.is_finite().then(|| number_value(parsed))
        }),
        ("integer", Value::String(text)) => exact_integer(text.trim()).or_else(|| {
            // Forms like "1e3" or "10.0", only while the float holds the value exactly.
            let parsed: f64 = text.trim().parse().ok()?;
            (parsed.fract() == 0.0 && parsed.abs() < MAX_EXACT_FLOAT_INTEGER)
                .then(|| number_value(parsed))
        }),
        ("integer", Value::Number(number)) => {
            let parsed = number.as_f64()?;
            (parsed.fract() == 0.0).then(|| number_value(parsed))
        }
        ("number" | "integer", Value::Bool(flag)) => Some(Value::from(u8::from(*flag))),
        ("boolean", Value::String(text)) => match text.as_str() {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        },
        ("boolean", Value::Number(number)) => match number.as_f64() {
            Some(1.0) => Some(Value::Bool(true)),
            Some(0.0) => Some(Value::Bool(false)),
            _ => None,
        },
        ("string", Value::Number(number)) => Some(Value::String(number.to_string())),
        ("string", Value::Bool(flag)) => Some(Value::String(flag.to_string())),
        _ => None,
    }
}

fn number_value(parsed: f64) -> Value {
    if parsed.fract() == 0.0 && parsed.abs() < 9.0e15 {
        Value::from(parsed as i64)
    } else {
        Number::from_f64(parsed)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool() -> Tool {
        Tool::new(
            "read",
            "Read a file",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "offset": { "type": "integer" },
                    "verbose": { "type": "boolean" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                },
                "required": ["path"],
                "additionalProperties": false,
            }),
        )
    }

    fn call(arguments: Value) -> ToolCall {
        ToolCall {
            id: "c1".into(),
            name: "read".into(),
            arguments: arguments.as_object().cloned().unwrap(),
            arguments_error: None,
        }
    }

    #[test]
    fn valid_arguments_pass_through() {
        let args = validate_tool_arguments(&tool(), &call(json!({ "path": "a" }))).unwrap();
        assert_eq!(args, json!({ "path": "a" }));
    }

    #[test]
    fn malformed_argument_text_fails_with_its_error() {
        let mut malformed = call(json!({}));
        malformed.arguments_error = Some("Unexpected token".into());
        assert_eq!(
            validate_tool_arguments(&tool(), &malformed),
            Err("Invalid arguments for tool \"read\": Unexpected token".into())
        );
    }

    #[test]
    fn primitives_are_coerced_to_the_schema_type() {
        let args = validate_tool_arguments(
            &tool(),
            &call(json!({ "path": 7, "offset": "10", "verbose": "true", "tags": [1, true] })),
        )
        .unwrap();
        assert_eq!(
            args,
            json!({ "path": "7", "offset": 10, "verbose": true, "tags": ["1", "true"] })
        );
    }

    #[test]
    fn optional_nulls_are_dropped_and_required_ones_coerced() {
        let args = validate_tool_arguments(&tool(), &call(json!({ "path": "a", "offset": null })))
            .unwrap();
        assert_eq!(args, json!({ "path": "a" }));
        let args = validate_tool_arguments(&tool(), &call(json!({ "path": null }))).unwrap();
        assert_eq!(args, json!({ "path": "null" }));
    }

    /// A tool whose one required argument, `value`, has `schema`.
    fn validate_value(schema: Value, value: Value) -> Result<Value, String> {
        let tool = Tool::new(
            "echo",
            "Echo",
            json!({
                "type": "object",
                "properties": { "value": schema },
                "required": ["value"],
            }),
        );
        validate_tool_arguments(&tool, &call(json!({ "value": value })))
            .map(|args| args["value"].clone())
    }

    #[test]
    fn primitives_follow_pis_coercion_rules() {
        for (schema, input, expected) in [
            (json!({ "type": "number" }), json!("42"), json!(42)),
            (json!({ "type": "number" }), json!(true), json!(1)),
            (json!({ "type": "number" }), json!(null), json!(0)),
            (json!({ "type": "integer" }), json!("42"), json!(42)),
            (json!({ "type": "boolean" }), json!("true"), json!(true)),
            (json!({ "type": "boolean" }), json!("false"), json!(false)),
            (json!({ "type": "boolean" }), json!("TRUE"), json!(true)),
            (json!({ "type": "boolean" }), json!("FALSE"), json!(false)),
            (json!({ "type": "boolean" }), json!("1"), json!(true)),
            (json!({ "type": "boolean" }), json!("0"), json!(false)),
            (json!({ "type": "boolean" }), json!(1), json!(true)),
            (json!({ "type": "boolean" }), json!(0), json!(false)),
            (json!({ "type": "string" }), json!(null), json!("null")),
            (json!({ "type": "string" }), json!(true), json!("true")),
            (json!({ "type": "null" }), json!(""), json!(null)),
            (json!({ "type": "null" }), json!(0), json!(null)),
            (json!({ "type": "null" }), json!(false), json!(null)),
            (json!({ "type": "null" }), json!("null"), json!(null)),
            (json!({ "type": "null" }), json!("NULL"), json!(null)),
            (json!({ "type": "null" }), json!("undefined"), json!(null)),
            (json!({ "type": "null" }), json!("0"), json!(null)),
            (json!({ "type": "integer" }), json!("42.1"), json!(42)),
            (json!({ "type": "integer" }), json!(42.9), json!(42)),
            (
                json!({ "type": "array", "items": { "type": "number" } }),
                json!("7"),
                json!([7]),
            ),
            (
                json!({ "type": ["number", "string"] }),
                json!("1"),
                json!("1"),
            ),
            (
                json!({ "type": ["boolean", "number"] }),
                json!("1"),
                json!(1),
            ),
        ] {
            assert_eq!(
                validate_value(schema.clone(), input.clone()),
                Ok(expected),
                "{schema} {input}"
            );
        }
        for (schema, input) in [
            (json!({ "type": "boolean" }), json!("yes")),
            (json!({ "type": "number" }), json!("abc")),
            (json!({ "type": "null" }), json!("nil")),
            (json!({ "type": "integer" }), json!("4x")),
        ] {
            assert!(
                validate_value(schema.clone(), input.clone()).is_err(),
                "{schema} {input}"
            );
        }
    }

    #[test]
    fn values_are_coerced_through_unions() {
        // As MCP servers and pydantic write optional parameters.
        let nullable = json!({ "anyOf": [{ "type": "integer" }, { "type": "null" }] });
        assert_eq!(validate_value(nullable.clone(), json!("5")), Ok(json!(5)));
        // A value that already fits a branch stays as it is.
        assert_eq!(validate_value(nullable, json!(null)), Ok(json!(null)));
        let one_of = json!({ "oneOf": [{ "type": "number" }, { "type": "null" }] });
        assert_eq!(validate_value(one_of, json!(null)), Ok(json!(null)));
        let all_of = json!({ "allOf": [{ "type": "integer" }, { "minimum": 1 }] });
        assert_eq!(validate_value(all_of, json!("3")), Ok(json!(3)));
        let nullable_list = json!({ "type": ["array", "null"], "items": { "type": "string" } });
        assert_eq!(validate_value(nullable_list, json!(null)), Ok(json!(null)));
        // A branch that refers elsewhere cannot be checked alone, so it takes no coercion.
        let referring = Tool::new(
            "pick",
            "Pick",
            json!({
                "type": "object",
                "properties": {
                    "value": { "anyOf": [{ "$ref": "#/$defs/count" }, { "type": "null" }] },
                },
                "$defs": { "count": { "type": "integer" } },
            }),
        );
        assert!(validate_tool_arguments(&referring, &call(json!({ "value": "5" }))).is_err());
        assert_eq!(
            validate_tool_arguments(&referring, &call(json!({ "value": 5 }))),
            Ok(json!({ "value": 5 }))
        );
        // Tuple items, in the draft that writes them as a list.
        let tuple = Tool::new(
            "pair",
            "A pair",
            json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "properties": {
                    "pair": { "type": "array", "items": [{ "type": "integer" }, { "type": "boolean" }] },
                },
            }),
        );
        assert_eq!(
            validate_tool_arguments(&tuple, &call(json!({ "pair": ["7", "true", "x"] }))),
            Ok(json!({ "pair": [7, true, "x"] }))
        );
    }

    #[test]
    fn optional_nulls_are_dropped_inside_objects_and_arrays() {
        let tool = Tool::new(
            "edit",
            "Edit files",
            json!({
                "type": "object",
                "properties": {
                    "edits": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": { "type": "string" },
                                "all": { "type": "boolean" },
                            },
                            "required": ["text"],
                        },
                    },
                    "metadata": {
                        "type": "object",
                        "properties": { "enabled": { "type": "boolean" } },
                    },
                    "note": { "$ref": "#/$defs/note" },
                },
                "required": ["edits"],
                "$defs": { "note": { "anyOf": [{ "type": "string" }, { "type": "null" }] } },
            }),
        );
        let args = validate_tool_arguments(
            &tool,
            &call(json!({
                "edits": [{ "text": "a", "all": null }],
                "metadata": { "enabled": null },
                "note": null,
            })),
        )
        .unwrap();
        // A reference is not resolved alone, so its null stays.
        assert_eq!(
            args,
            json!({ "edits": [{ "text": "a" }], "metadata": {}, "note": null })
        );
    }

    #[test]
    fn nulls_the_schema_allows_are_kept() {
        let tool = Tool::new(
            "assign",
            "Assign an issue",
            json!({
                "type": "object",
                "properties": {
                    "assignee": { "anyOf": [{ "type": "string" }, { "type": "null" }] },
                    "label": { "type": "string" },
                },
            }),
        );
        let args =
            validate_tool_arguments(&tool, &call(json!({ "assignee": null, "label": null })))
                .unwrap();
        assert_eq!(args, json!({ "assignee": null }));
    }

    #[test]
    fn large_integers_keep_every_digit() {
        let tool = Tool::new(
            "fetch",
            "Fetch a record",
            json!({
                "type": "object",
                "properties": { "id": { "type": "integer" }, "size": { "type": "number" } },
            }),
        );
        let args = validate_tool_arguments(
            &tool,
            &call(json!({ "id": "9007199254740993", "size": "18446744073709551615" })),
        )
        .unwrap();
        assert_eq!(
            args,
            json!({ "id": 9_007_199_254_740_993_i64, "size": u64::MAX })
        );
        assert!(validate_tool_arguments(&tool, &call(json!({ "id": "1e300" }))).is_err());
    }

    #[test]
    fn errors_name_the_tool_the_path_and_the_arguments() {
        let error = validate_tool_arguments(&tool(), &call(json!({ "offset": "x", "extra": 1 })))
            .unwrap_err();
        assert!(
            error.starts_with("Validation failed for tool \"read\":"),
            "{error}"
        );
        assert!(error.contains("  - offset:"), "{error}");
        assert!(error.contains("  - root:"), "{error}");
        assert!(error.contains("Received arguments:"), "{error}");
    }

    #[test]
    fn json_pointer_segments_unescape_rfc6901_and_handle_prefix_items_and_pattern_properties() {
        let escaped = Tool::new(
            "cfg",
            "Config",
            json!({
                "type": "object",
                "properties": {
                    "a/b~c": { "type": "integer" }
                },
                "required": ["a/b~c"]
            }),
        );
        let error =
            validate_tool_arguments(&escaped, &call(json!({ "a/b~c": "bad" }))).unwrap_err();
        assert!(error.contains("  - a/b~c:"), "{error}");

        let tuple_and_patterns = Tool::new(
            "mix",
            "Mix",
            json!({
                "type": "object",
                "properties": {
                    "pair": {
                        "type": "array",
                        "prefixItems": [
                            { "type": "integer" },
                            {
                                "type": "object",
                                "properties": {
                                    "flag": { "type": "boolean" },
                                    "note": { "type": "string" }
                                },
                                "required": ["flag"]
                            }
                        ],
                        "items": { "type": "number" }
                    },
                    "counts": {
                        "type": "object",
                        "patternProperties": {
                            "^n_": {
                                "type": "object",
                                "properties": {
                                    "v": { "type": "integer" },
                                    "opt": { "type": "string" }
                                },
                                "required": ["v"]
                            }
                        }
                    }
                }
            }),
        );
        let args = validate_tool_arguments(
            &tuple_and_patterns,
            &call(json!({
                "pair": ["7.9", { "flag": "1", "note": null }, "3.5"],
                "counts": { "n_one": { "v": "12", "opt": null } }
            })),
        )
        .unwrap();
        assert_eq!(
            args,
            json!({
                "pair": [7, { "flag": true }, 3.5],
                "counts": { "n_one": { "v": 12 } }
            })
        );
    }
}
