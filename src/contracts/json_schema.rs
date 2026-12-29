//! Strict, local subset of JSON Schema Draft 2020-12 for document contracts.

use crate::json::exact::{self as json_value, parse, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};

const MAX_ERRORS: usize = 100;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Schema {
    reject: bool,
    types: Vec<String>,
    choices: BTreeSet<Value>,
    constant: Option<Value>,
    properties: BTreeMap<String, Schema>,
    required: Vec<String>,
    additional: Option<Box<Schema>>,
    items: Option<Box<Schema>>,
    min_items: Option<usize>,
    max_items: Option<usize>,
    min_length: Option<usize>,
    max_length: Option<usize>,
    minimum: Option<json_value::Decimal>,
    maximum: Option<json_value::Decimal>,
    exclusive_minimum: Option<json_value::Decimal>,
    exclusive_maximum: Option<json_value::Decimal>,
}

fn child(path: &str, name: &str) -> String {
    format!("{path}/{}", name.replace('~', "~0").replace('/', "~1"))
}

pub(crate) fn compile(text: &str) -> Result<Schema, String> {
    let value = parse(text).map_err(|e| format!("invalid JSON schema: {e}"))?;
    compile_at(value, "")
}

fn compile_at(value: Value, path: &str) -> Result<Schema, String> {
    let mut schema = Schema::default();
    let entries = match value {
        Value::Bool(accept) => {
            schema.reject = !accept;
            return Ok(schema);
        }
        Value::Object(entries) => entries,
        _ => return Err(format!("{path:?}: expected an object or boolean schema")),
    };
    for (key, value) in entries {
        let at = child(path, &key);
        match key.as_str() {
            "$schema" => {
                const DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";
                if !path.is_empty() {
                    return Err(format!("{at:?}: $schema is only allowed at the root"));
                }
                if !matches!(value, Value::String(s) if s.strip_suffix('#').unwrap_or(&s) == DIALECT)
                {
                    return Err(format!("{at:?}: expected {DIALECT}"));
                }
            }
            "title" | "description" => {
                if !matches!(value, Value::String(_)) {
                    return Err(format!("{at:?}: expected a string"));
                }
            }
            "type" => {
                schema.types = match value {
                    Value::String(name) => vec![name],
                    other => string_list(other, &at)?,
                };
                if schema.types.is_empty() {
                    return Err(format!("{at:?}: expected at least one type"));
                }
                for name in &schema.types {
                    if !matches!(
                        name.as_str(),
                        "null" | "boolean" | "object" | "array" | "number" | "integer" | "string"
                    ) {
                        return Err(format!("{at:?}: unknown type {name:?}"));
                    }
                }
            }
            "enum" => {
                let Value::Array(values) = value else {
                    return Err(format!("{at:?}: expected an array"));
                };
                let count = values.len();
                schema.choices = values.into_iter().collect();
                if count == 0 || schema.choices.len() != count {
                    return Err(format!(
                        "{at:?}: expected a nonempty array of unique values"
                    ));
                }
            }
            "const" => schema.constant = Some(value),
            "properties" => {
                let Value::Object(fields) = value else {
                    return Err(format!("{at:?}: expected an object"));
                };
                for (name, field) in fields {
                    let compiled = compile_at(field, &child(&at, &name))?;
                    schema.properties.insert(name, compiled);
                }
            }
            "required" => schema.required = string_list(value, &at)?,
            "additionalProperties" => schema.additional = Some(Box::new(compile_at(value, &at)?)),
            "items" => schema.items = Some(Box::new(compile_at(value, &at)?)),
            "minItems" => schema.min_items = Some(count(value, &at)?),
            "maxItems" => schema.max_items = Some(count(value, &at)?),
            "minLength" => schema.min_length = Some(count(value, &at)?),
            "maxLength" => schema.max_length = Some(count(value, &at)?),
            "minimum" => schema.minimum = Some(number(value, &at)?),
            "maximum" => schema.maximum = Some(number(value, &at)?),
            "exclusiveMinimum" => schema.exclusive_minimum = Some(number(value, &at)?),
            "exclusiveMaximum" => schema.exclusive_maximum = Some(number(value, &at)?),
            _ => return Err(format!("{at:?}: unsupported JSON Schema keyword {key:?}")),
        }
    }
    Ok(schema)
}

fn string_list(value: Value, path: &str) -> Result<Vec<String>, String> {
    let Value::Array(values) = value else {
        return Err(format!("{path:?}: expected an array of strings"));
    };
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for (i, value) in values.into_iter().enumerate() {
        let at = || format!("{path}/{i}");
        let Value::String(name) = value else {
            return Err(format!("{:?}: expected a string", at()));
        };
        if !seen.insert(name.clone()) {
            return Err(format!("{:?}: duplicate string {name:?}", at()));
        }
        names.push(name);
    }
    Ok(names)
}

fn number(value: Value, path: &str) -> Result<json_value::Decimal, String> {
    match value {
        Value::Number(n) => Ok(n),
        _ => Err(format!("{path:?}: expected a number")),
    }
}

fn count(value: Value, path: &str) -> Result<usize, String> {
    number(value, path)?
        .as_usize()
        .ok_or_else(|| format!("{path:?}: expected a nonnegative integer fitting in usize"))
}

pub(crate) fn validate(schema: &Schema, text: &str) -> Vec<String> {
    let value = match parse(text) {
        Ok(value) => value,
        Err(e) => return vec![format!("\"\": invalid JSON: {e}")],
    };
    let mut errors = Vec::new();
    schema.check(&value, "", &mut errors);
    if errors.len() > MAX_ERRORS {
        errors.truncate(MAX_ERRORS);
        errors.push(format!(
            "additional JSON violations omitted after {MAX_ERRORS} errors"
        ));
    }
    errors
}

impl Schema {
    fn check(&self, value: &Value, path: &str, errors: &mut Vec<String>) {
        if self.reject {
            errors.push(format!("{path:?}: value forbidden by false schema"));
            return;
        }
        let kind = match value {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::String(_) => "string",
            Value::Number(_) => "number",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        if !self.types.is_empty()
            && !self.types.iter().any(|t| {
                t == kind || (t == "integer" && matches!(value, Value::Number(n) if n.is_integer()))
            })
        {
            errors.push(format!(
                "{path:?}: expected type {}, got {kind}",
                self.types.join(" or ")
            ));
        }
        if !self.choices.is_empty() && !self.choices.contains(value) {
            errors.push(format!("{path:?}: value is not in enum"));
        }
        if self.constant.as_ref().is_some_and(|v| v != value) {
            errors.push(format!("{path:?}: value does not match const"));
        }
        match value {
            Value::Object(fields) => {
                for name in &self.required {
                    if errors.len() > MAX_ERRORS {
                        return;
                    }
                    if !fields.contains_key(name) {
                        errors.push(format!("{path:?}: missing required property {name:?}"));
                    }
                }
                for (name, field) in fields {
                    if errors.len() > MAX_ERRORS {
                        return;
                    }
                    if let Some(schema) = self.properties.get(name) {
                        schema.check(field, &child(path, name), errors);
                    } else if let Some(schema) = &self.additional {
                        let at = child(path, name);
                        if schema.reject {
                            errors.push(format!(
                                "{at:?}: additionalProperties forbids this property"
                            ));
                        } else {
                            schema.check(field, &at, errors);
                        }
                    }
                }
            }
            Value::Array(items) => {
                if let Some(min) = self.min_items.filter(|&min| items.len() < min) {
                    errors.push(format!(
                        "{path:?}: expected at least {min} items (minItems)"
                    ));
                }
                if let Some(max) = self.max_items.filter(|&max| items.len() > max) {
                    errors.push(format!("{path:?}: expected at most {max} items (maxItems)"));
                }
                if let Some(schema) = &self.items {
                    for (i, item) in items.iter().enumerate() {
                        if errors.len() > MAX_ERRORS {
                            return;
                        }
                        schema.check(item, &format!("{path}/{i}"), errors);
                    }
                }
            }
            Value::String(text) => {
                let len = text.chars().count();
                if let Some(min) = self.min_length.filter(|&min| len < min) {
                    errors.push(format!(
                        "{path:?}: expected at least {min} characters (minLength)"
                    ));
                }
                if let Some(max) = self.max_length.filter(|&max| len > max) {
                    errors.push(format!(
                        "{path:?}: expected at most {max} characters (maxLength)"
                    ));
                }
            }
            Value::Number(n) => {
                if let Some(min) = self.minimum.as_ref().filter(|min| n < *min) {
                    errors.push(format!("{path:?}: number below minimum {min}"));
                }
                if let Some(max) = self.maximum.as_ref().filter(|max| n > *max) {
                    errors.push(format!("{path:?}: number above maximum {max}"));
                }
                if let Some(min) = self.exclusive_minimum.as_ref().filter(|min| n <= *min) {
                    errors.push(format!(
                        "{path:?}: number must exceed exclusiveMinimum {min}"
                    ));
                }
                if let Some(max) = self.exclusive_maximum.as_ref().filter(|max| n >= *max) {
                    errors.push(format!(
                        "{path:?}: number must be below exclusiveMaximum {max}"
                    ));
                }
            }
            Value::Null | Value::Bool(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_depth_and_errors() {
        let schema = compile(&format!(
            "{}true{}",
            r#"{"items":"#.repeat(128),
            "}".repeat(128)
        ))
        .unwrap();
        let doc = format!("{}{}", "[".repeat(128), "]".repeat(128));
        assert!(validate(&schema, &doc).is_empty());
        assert!(validate(&schema, &format!("[{doc}]"))[0].contains("nesting"));
        let many = format!("[{}0]", "0,".repeat(1000));
        let errors = validate(&compile(r#"{"items":false}"#).unwrap(), &many);
        assert_eq!(errors.len(), MAX_ERRORS + 1);
        assert!(errors[MAX_ERRORS].contains("omitted"));
    }

    #[test]
    fn checks_nested_properties_and_escapes_pointers() {
        let schema = compile(
            r#"{
            "$schema":"https://json-schema.org/draft/2020-12/schema",
            "title":"Results", "description":"One row per job",
            "additionalProperties":false, "required":["id"],
            "properties":{"a~/b":{"items":{"type":["integer","null"]}},"id":true}
        }"#,
        )
        .unwrap();
        assert!(validate(&schema, r#"{"id":null,"a~/b":[null,1.0,12e2]}"#).is_empty());
        let errors = validate(&schema, r#"{"a~/b":[1.1,false],"extra":1}"#);
        assert_eq!(errors.len(), 4);
        for part in ["required property", "/a~0~1b/0", "/a~0~1b/1", "/extra"] {
            assert!(errors.iter().any(|e| e.contains(part)), "{errors:?}");
        }
    }

    #[test]
    fn ignores_inapplicable_keywords_and_counts_unicode_scalars() {
        let schema = compile(
            r#"{"additionalProperties":{"minItems":1,"maxItems":1,
            "items":{"minLength":1.0,"maxLength":1}},"properties":{"free":true}}"#,
        )
        .unwrap();
        assert!(validate(&schema, r#"{"x":["🙂"],"y":null,"free":[]}"#).is_empty());
        let errors = validate(&schema, r#"{"x":["","e\u0301"],"y":[]}"#);
        assert_eq!(errors.len(), 4);
        for keyword in ["minLength", "maxLength", "minItems", "maxItems"] {
            assert!(errors.iter().any(|e| e.contains(keyword)));
        }
    }

    #[test]
    fn type_names_and_literal_data_are_not_schema_keywords() {
        for (kind, input) in [
            ("object", "{}"),
            ("array", "[]"),
            ("number", "1.5"),
            ("integer", "1e0"),
            ("null", "null"),
            ("boolean", "true"),
            ("string", "\"\""),
        ] {
            let schema = compile(&format!(r#"{{"type":"{kind}"}}"#)).unwrap();
            assert!(validate(&schema, input).is_empty());
            let wrong = if kind == "null" { "0" } else { "null" };
            assert!(validate(&schema, wrong)[0].contains(kind));
        }
        let schema = compile(
            r#"{"properties":{"$ref":{"const":{"pattern":0}}},"additionalProperties":false}"#,
        )
        .unwrap();
        assert!(validate(&schema, r#"{"$ref":{"pattern":0}}"#).is_empty());
    }

    #[test]
    fn numeric_bounds_and_equality_are_exact() {
        let schema = compile(
            r#"{"minimum":9007199254740993,"maximum":9007199254740994,
            "exclusiveMinimum":9007199254740992,"exclusiveMaximum":9007199254740995}"#,
        )
        .unwrap();
        for input in ["9007199254740993.0", "9007199254740994"] {
            assert!(validate(&schema, input).is_empty());
        }
        for input in ["9007199254740992", "9007199254740995"] {
            assert_eq!(validate(&schema, input).len(), 2);
        }
        let schema =
            compile(r#"{"enum":[null,{"a":1,"b":[2]}],"const":{"b":[2.0],"a":1e0}}"#).unwrap();
        assert!(validate(&schema, r#"{"a":1.0,"b":[2]}"#).is_empty());
        assert_eq!(validate(&schema, "null").len(), 1);
        assert_eq!(validate(&schema, "false").len(), 2);
    }

    #[test]
    fn boolean_schemas_still_require_valid_json() {
        assert!(validate(&compile("true").unwrap(), "[]").is_empty());
        assert!(validate(&compile("true").unwrap(), "[")[0].contains("invalid JSON"));
        assert_eq!(validate(&compile("false").unwrap(), "null").len(), 1);
        assert_eq!(
            validate(&compile(r#"{"items":false}"#).unwrap(), "[0,1]").len(),
            2
        );
    }

    #[test]
    fn rejects_bad_schemas_even_inside_unused_branches() {
        for input in [
            "{",
            "[]",
            "null",
            r#"{"$ref":"foo"}"#,
            r#"{"$schema":"other"}"#,
            r#"{"title":1}"#,
            r#"{"description":false}"#,
            r#"{"type":[]}"#,
            r#"{"type":"bool"}"#,
            r#"{"type":["null","null"]}"#,
            r#"{"enum":[]}"#,
            r#"{"enum":[1,1.0]}"#,
            r#"{"required":["x","x"]}"#,
            r#"{"required":[1]}"#,
            r#"{"properties":[]}"#,
            r#"{"items":[]}"#,
            r#"{"additionalProperties":0}"#,
            r#"{"minLength":-1}"#,
            r#"{"maxItems":1.1}"#,
            r#"{"exclusiveMinimum":true}"#,
            r#"{"maximum":"0"}"#,
        ] {
            assert!(compile(input).is_err(), "accepted {input}");
        }
        let err = compile(r#"{"properties":{"a/b":{"items":{"pattern":"x"}}}}"#).unwrap_err();
        assert!(err.contains("/properties/a~1b/items/pattern"));
    }
}
