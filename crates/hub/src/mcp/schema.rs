//! Load the checked-in, versioned MCP contracts, without fetching remote references.
//! This small validator recognizes only the keywords used by the implemented slice.
//! Unknown schema keywords or formats fail closed rather than widening a tool.

use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};
use uuid::Uuid;

type Object = Map<String, Value>;
const INPUT: &str = include_str!("../../../../docs/04-integrations/schemas/mcp-tools.schema.json");
const OUTPUT: &str =
    include_str!("../../../../docs/04-integrations/schemas/mcp-tool-results.schema.json");
const API: &str = include_str!("../../../../docs/03-contracts/schemas/api.schema.json");
const COMMON: &str = include_str!("../../../../docs/03-contracts/schemas/common.schema.json");
const ERRORS: &str = include_str!("../../../../docs/03-contracts/schemas/error.schema.json");

const INVALID_SCHEMA: &str = "the MCP contract registry is invalid";

pub(super) struct Schemas {
    input: Value,
    output: Value,
    api: Value,
    common: Value,
    errors: Value,
}

impl Schemas {
    pub(super) fn load() -> Result<Self, &'static str> {
        fn load(source: &str) -> Result<Value, &'static str> {
            serde_json::from_str(source).map_err(|_| INVALID_SCHEMA)
        }
        Ok(Self {
            input: load(INPUT)?,
            output: load(OUTPUT)?,
            api: load(API)?,
            common: load(COMMON)?,
            errors: load(ERRORS)?,
        })
    }

    pub(super) fn get(
        &self,
        name: &str,
        operation: &str,
    ) -> Result<(Object, Object), &'static str> {
        let input = self.input["$defs"].get(name).ok_or(INVALID_SCHEMA)?;
        let output = self.output["$defs"].get(name).ok_or(INVALID_SCHEMA)?;
        if input["x-aw-operation-id"] != operation {
            return Err(INVALID_SCHEMA);
        }
        let mut input = self.expand(input, &self.input, 0)?;
        let mut output = self.expand(output, &self.output, 0)?;
        let input = input.as_object_mut().ok_or(INVALID_SCHEMA)?;
        let output = output.as_object_mut().ok_or(INVALID_SCHEMA)?;
        Ok((std::mem::take(input), std::mem::take(output)))
    }

    fn expand(&self, node: &Value, source: &Value, depth: usize) -> Result<Value, &'static str> {
        if depth >= 32 {
            return Err(INVALID_SCHEMA);
        }
        Ok(match node {
            Value::Object(object) => {
                if let Some(reference) = object.get("$ref") {
                    let (path, pointer) = reference
                        .as_str()
                        .and_then(|s| s.split_once('#'))
                        .ok_or(INVALID_SCHEMA)?;
                    let target = match path.rsplit('/').next() {
                        Some("") => source,
                        Some("api.schema.json") => &self.api,
                        Some("common.schema.json") => &self.common,
                        Some("error.schema.json") => &self.errors,
                        _ => return Err(INVALID_SCHEMA),
                    };
                    return self.expand(
                        target.pointer(pointer).ok_or(INVALID_SCHEMA)?,
                        target,
                        depth + 1,
                    );
                }
                Value::Object(
                    object
                        .iter()
                        .map(|(k, v)| self.expand(v, source, depth + 1).map(|v| (k.clone(), v)))
                        .collect::<Result<_, _>>()?,
                )
            }
            Value::Array(array) => Value::Array(
                array
                    .iter()
                    .map(|v| self.expand(v, source, depth + 1))
                    .collect::<Result<_, _>>()?,
            ),
            atom => atom.clone(),
        })
    }
}

/// Validate both tool arguments and projected results against the bundled schemas.
pub(super) fn matches(value: &Value, schema: &Object) -> bool {
    let nested =
        |value: &Value, schema: &Value| schema.as_object().is_some_and(|s| matches(value, s));
    let contains = |allowed: &Value| {
        allowed
            .as_array()
            .is_some_and(|items| items.contains(value))
    };

    schema.iter().all(|(key, param)| match key.as_str() {
        "description" | "title" | "default" | "x-aw-operation-id" => true,
        "type" => match param.as_str() {
            Some("object") => value.is_object(),
            Some("array") => value.is_array(),
            Some("string") => value.is_string(),
            Some("boolean") => value.is_boolean(),
            Some("integer") => value.is_i64() || value.is_u64(),
            Some("null") => value.is_null(),
            _ => false,
        },
        "enum" => contains(param),
        "anyOf" => param
            .as_array()
            .is_some_and(|xs| xs.iter().any(|x| nested(value, x))),
        "oneOf" => param
            .as_array()
            .is_some_and(|xs| xs.iter().filter(|x| nested(value, x)).count() == 1),
        "required" => param.as_array().is_some_and(|required| {
            required
                .iter()
                .all(|k| k.as_str().is_some_and(|k| value.get(k).is_some()))
        }),
        "properties" => param.as_object().is_some_and(|fields| {
            fields
                .iter()
                .all(|(k, s)| value.get(k).is_none_or(|v| nested(v, s)))
        }),
        "propertyNames" => value
            .as_object()
            .is_some_and(|o| o.keys().all(|k| nested(&Value::String(k.clone()), param))),
        "additionalProperties" => value.as_object().is_some_and(|o| {
            let named = schema.get("properties").and_then(Value::as_object);
            o.iter().all(|(k, v)| {
                named.is_some_and(|fields| fields.contains_key(k))
                    || *param == Value::Bool(true)
                    || nested(v, param)
            })
        }),
        "items" => value
            .as_array()
            .is_some_and(|xs| xs.iter().all(|v| nested(v, param))),
        "uniqueItems" => {
            *param == Value::Bool(false)
                || value
                    .as_array()
                    .is_some_and(|xs| xs.iter().enumerate().all(|(i, x)| !xs[..i].contains(x)))
        }
        "minLength" | "maxLength" => value.as_str().zip(param.as_u64()).is_some_and(|(s, n)| {
            let len = s.chars().count() as u64;
            if key == "minLength" {
                len >= n
            } else {
                len <= n
            }
        }),
        "minItems" | "maxItems" => value.as_array().zip(param.as_u64()).is_some_and(|(a, n)| {
            if key == "minItems" {
                a.len() as u64 >= n
            } else {
                a.len() as u64 <= n
            }
        }),
        "maxProperties" => value
            .as_object()
            .zip(param.as_u64())
            .is_some_and(|(o, n)| o.len() as u64 <= n),
        "minimum" | "maximum" => value
            .as_i64()
            .zip(param.as_i64())
            .is_some_and(|(v, n)| if key == "minimum" { v >= n } else { v <= n }),
        "pattern" => value
            .as_str()
            .zip(param.as_str())
            .is_some_and(|(value, pattern)| fixed_pattern(value, pattern)),
        "format" => value.as_str().is_some_and(|s| match param.as_str() {
            Some("uuid") => Uuid::parse_str(s).is_ok_and(|id| id.to_string() == s),
            Some("date-time") => timestamp(s),
            Some("uri") => s
                .parse::<axum::http::Uri>()
                .is_ok_and(|uri| uri.scheme().is_some() && uri.authority().is_some()),
            _ => false,
        }),
        _ => false,
    })
}

fn timestamp(value: &str) -> bool {
    let Some((b'Z', stem)) = value.as_bytes().split_last() else {
        return false;
    };
    let (date_and_time, fraction) = match stem.iter().position(|b| *b == b'.') {
        Some(split) => (&stem[..split], Some(&stem[split + 1..])),
        None => (stem, None),
    };
    if date_and_time.len() != 19
        || fraction
            .is_some_and(|f| f.is_empty() || f.len() > 6 || !f.iter().all(u8::is_ascii_digit))
    {
        return false;
    }
    date_and_time.iter().enumerate().all(|(i, b)| match i {
        4 | 7 => *b == b'-',
        10 => *b == b'T',
        13 | 16 => *b == b':',
        _ => b.is_ascii_digit(),
    })
}

fn fixed_pattern(value: &str, pattern: &str) -> bool {
    let bytes = value.as_bytes();
    let first_lower = bytes.first().is_some_and(u8::is_ascii_lowercase);
    match pattern {
        "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$" => {
            Uuid::parse_str(value).is_ok_and(|id| id.to_string() == value)
        }
        "^[1-9][0-9]{0,18}$" => {
            !bytes.is_empty()
                && bytes.len() <= 19
                && bytes[0] != b'0'
                && bytes.iter().all(u8::is_ascii_digit)
        }
        "^(?:[a-f0-9]{40}|[a-f0-9]{64})$" => {
            matches!(bytes.len(), 40 | 64)
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }
        r"^1\.(0|[1-9][0-9]{0,5})$" => value.strip_prefix("1.").is_some_and(|v| {
            v == "0"
                || (!v.is_empty()
                    && v.len() <= 6
                    && !v.starts_with('0')
                    && v.bytes().all(|b| b.is_ascii_digit()))
        }),
        "^[A-Za-z0-9._~-]+$" => {
            !bytes.is_empty()
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(b))
        }
        "^[a-z][a-z0-9_.-]*$" => {
            first_lower
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(b))
        }
        "^[a-z][A-Za-z0-9]{0,100}$" => {
            first_lower && bytes.len() <= 101 && bytes.iter().all(u8::is_ascii_alphanumeric)
        }
        r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,6})?Z$" => {
            timestamp(value)
        }
        "^https://" => value.starts_with("https://"),
        _ => false,
    }
}

pub(super) fn unique_json(input: &[u8]) -> Result<Value, serde_json::Error> {
    serde_json::from_slice::<Unique>(input).map(|value| value.0)
}

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(UniqueVisitor)
    }
}

struct UniqueVisitor;

impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = Unique;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON value with unique object fields")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unique, A::Error> {
        let mut fields = Map::new();
        while let Some((key, Unique(value))) = map.next_entry()? {
            if fields.insert(key, value).is_some() {
                return Err(de::Error::custom("duplicate object field"));
            }
        }
        Ok(Unique(Value::Object(fields)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unique, A::Error> {
        let mut values = Vec::new();
        while let Some(Unique(value)) = seq.next_element()? {
            values.push(value);
        }
        Ok(Unique(Value::Array(values)))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Unique, E> {
        Ok(Unique(Value::Null))
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Unique, E> {
        Ok(Unique(value.into()))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Unique, E> {
        Ok(Unique(value.into()))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Unique, E> {
        Ok(Unique(value.into()))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Unique, E> {
        Ok(Unique(value.into()))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Unique, E> {
        Ok(Unique(value.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_json_rejects_nested_duplicates_and_multiple_messages() {
        assert!(unique_json(br#"{"params":{"body":{"x":1,"\u0078":2}}}"#).is_err());
        assert!(unique_json(br#"{} {}"#).is_err());
        assert_eq!(
            unique_json(br#"{"args":[{"x":1},null]}"#).unwrap()["args"][0]["x"],
            1
        );
    }
}
