//! The JSON shape of an EIP-8317 file, before any rule is checked.
//!
//! Every object refuses members the EIP does not define, as its JSON Schema
//! does with `additionalProperties: false`, and a member given twice.

use alloc::{collections::BTreeMap, string::String, vec::Vec};
use core::fmt;

use serde::{
    Deserialize,
    de::{MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};

/// A JSON value, and the first member an object in it gives twice.
///
/// RFC 8785 is defined over values with no such member, which would give one
/// file two readings. `serde_json` keeps the last one in silence, so the file
/// is read into this first and everything else is read from it. The name is
/// kept apart from any message, because whoever prints it has to quote it.
#[derive(Default)]
pub(crate) struct Unique {
    pub(crate) value: Value,
    pub(crate) twice: Option<String>,
}

impl From<Value> for Unique {
    fn from(value: Value) -> Self {
        Self { value, twice: None }
    }
}

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Any;

        impl<'de> Visitor<'de> for Any {
            type Value = Unique;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON value")
            }

            fn visit_unit<E>(self) -> Result<Unique, E> {
                Ok(Value::Null.into())
            }

            fn visit_bool<E>(self, value: bool) -> Result<Unique, E> {
                Ok(Value::from(value).into())
            }

            fn visit_i64<E>(self, value: i64) -> Result<Unique, E> {
                Ok(Value::from(value).into())
            }

            fn visit_u64<E>(self, value: u64) -> Result<Unique, E> {
                Ok(Value::from(value).into())
            }

            fn visit_f64<E>(self, value: f64) -> Result<Unique, E> {
                Ok(Value::from(value).into())
            }

            fn visit_str<E>(self, value: &str) -> Result<Unique, E> {
                Ok(Value::from(value).into())
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unique, A::Error> {
                let (mut items, mut twice) = (Vec::new(), None);
                while let Some(item) = seq.next_element::<Unique>()? {
                    items.push(item.value);
                    twice = twice.or(item.twice);
                }
                Ok(Unique {
                    value: items.into(),
                    twice,
                })
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unique, A::Error> {
                let (mut members, mut twice) = (Map::new(), None);
                while let Some((name, member)) = map.next_entry::<String, Unique>()? {
                    twice = twice.or(member.twice);
                    if members.contains_key(&name) {
                        twice = twice.or_else(|| Some(name.clone()));
                    }
                    members.insert(name, member.value);
                }
                Ok(Unique {
                    value: members.into(),
                    twice,
                })
            }
        }

        deserializer.deserialize_any(Any)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawFile {
    // The prose of the EIP lists `$schema` and `$comment` as required and its
    // JSON Schema does not. The schema is the checkable artifact, so both are
    // optional here.
    #[serde(rename = "$schema")]
    pub(crate) _schema: Option<String>,
    #[serde(rename = "$comment")]
    pub(crate) _comment: Option<String>,
    pub(crate) compiler: RawCompiler,
    pub(crate) context: RawContext,
    pub(crate) storage: Vec<RawEntry>,
    pub(crate) types: BTreeMap<String, RawType>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawCompiler {
    pub(crate) language: String,
    pub(crate) version: Option<String>,
    #[serde(rename = "settings")]
    pub(crate) _settings: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawContext {
    pub(crate) deployments: Option<Vec<RawDeployment>>,
    pub(crate) factory: Option<RawFactory>,
    #[serde(rename = "codeHashes")]
    pub(crate) code_hashes: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawDeployment {
    #[serde(rename = "chainId")]
    pub(crate) chain_id: u64,
    pub(crate) address: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawFactory {
    #[serde(rename = "deployEvent")]
    pub(crate) deploy_event: String,
    pub(crate) deployments: Vec<RawDeployment>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawEntry {
    pub(crate) label: String,
    pub(crate) slot: Option<String>,
    pub(crate) offset: Option<u64>,
    #[serde(rename = "type")]
    pub(crate) ty: String,
    #[serde(rename = "baseSlotDerivation")]
    pub(crate) derivation: Option<RawDerivation>,
    pub(crate) display: Option<RawDisplay>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawDerivation {
    pub(crate) scheme: String,
    pub(crate) role: Option<String>,
    #[serde(rename = "namespaceId")]
    pub(crate) namespace_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawType {
    pub(crate) encoding: String,
    #[serde(rename = "decodeAs")]
    pub(crate) decode_as: Option<String>,
    #[serde(rename = "enumValues")]
    pub(crate) enum_values: Option<Vec<String>>,
    #[serde(rename = "label")]
    pub(crate) _label: String,
    #[serde(rename = "numberOfBytes")]
    pub(crate) number_of_bytes: String,
    pub(crate) key: Option<String>,
    pub(crate) value: Option<String>,
    pub(crate) length: Option<u64>,
    pub(crate) members: Option<Vec<RawEntry>>,
    pub(crate) bitranges: Option<Vec<RawBitRange>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawBitRange {
    pub(crate) label: String,
    pub(crate) bit: Option<u64>,
    pub(crate) bits: Option<Vec<u64>>,
    #[serde(rename = "type")]
    pub(crate) ty: String,
    pub(crate) display: Option<RawDisplay>,
}

/// Display annotations are checked for shape and then left alone: rendering
/// them is a wallet's job, and a wallet reads them from the file itself.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawDisplay {
    #[serde(rename = "label")]
    pub(crate) _label: Option<String>,
    #[serde(rename = "description")]
    pub(crate) _description: Option<String>,
    #[serde(rename = "keyFormats")]
    pub(crate) _key_formats: Option<Vec<RawKeyFormat>>,
    #[serde(rename = "format")]
    pub(crate) _format: Option<String>,
    #[serde(rename = "params")]
    pub(crate) _params: Option<Map<String, Value>>,
    pub(crate) template: Option<RawTemplate>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawKeyFormat {
    #[serde(rename = "format")]
    pub(crate) _format: String,
    #[serde(rename = "params")]
    pub(crate) _params: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum RawTemplate {
    Plain(#[allow(dead_code)] String),
    Conditional(Vec<RawTemplateCase>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawTemplateCase {
    pub(crate) condition: Option<Value>,
    #[serde(rename = "value")]
    pub(crate) _value: String,
}

/// Checks a condition against the JSON Logic subset the EIP defines.
pub(crate) fn check_logic(expression: &Value) -> Result<(), String> {
    let Value::Object(members) = expression else {
        return Err("a condition must be a JSON Logic object".into());
    };
    let mut members = members.iter();
    let (Some((operator, operands)), None) = (members.next(), members.next()) else {
        return Err("a JSON Logic object must have exactly one operator".into());
    };
    if operator == "var" {
        return match operands {
            Value::String(_) => Ok(()),
            _ => Err("the operand of `var` must be a string".into()),
        };
    }
    let arity = match operator.as_str() {
        "==" | "!=" | ">" | ">=" | "<" | "<=" => 2..=2,
        "!" => 1..=1,
        "and" | "or" => 1..=usize::MAX,
        other => {
            return Err(alloc::format!(
                "`{other}` is not a JSON Logic operator this format defines"
            ));
        }
    };
    let Value::Array(operands) = operands else {
        return Err(alloc::format!(
            "the operands of `{operator}` must be an array"
        ));
    };
    if !arity.contains(&operands.len()) {
        return Err(alloc::format!(
            "`{operator}` takes {arity:?} operands, found {}",
            operands.len()
        ));
    }
    for operand in operands {
        match operand {
            Value::Object(_) => check_logic(operand)?,
            Value::Array(_) => return Err("an operand cannot be an array".into()),
            _ => {}
        }
    }
    Ok(())
}
