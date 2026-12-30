//! The JSON shape of an EIP-8317 file, before any rule is checked.
//!
//! Every object refuses members the EIP does not define, as its JSON Schema
//! does with `additionalProperties: false`, and a member given twice.

use alloc::{string::String, vec::Vec};
use core::fmt;

use serde::{
    Deserialize,
    de::{MapAccess, Visitor},
};
use serde_json::{Map, Value};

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
    pub(crate) types: RawTypes,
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
    pub(crate) _deploy_event: String,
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

/// The `types` object, in file order, with a type identifier given twice
/// refused.
pub(crate) struct RawTypes(pub(crate) Vec<(String, RawType)>);

impl<'de> Deserialize<'de> for RawTypes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Types;

        impl<'de> Visitor<'de> for Types {
            type Value = RawTypes;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object mapping type identifiers to type definitions")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<RawTypes, A::Error> {
                let mut types: Vec<(String, RawType)> = Vec::new();
                while let Some((name, ty)) = map.next_entry::<String, RawType>()? {
                    if types.iter().any(|(seen, _)| *seen == name) {
                        return Err(serde::de::Error::custom(alloc::format!(
                            "type `{name}` is defined twice"
                        )));
                    }
                    types.push((name, ty));
                }
                Ok(RawTypes(types))
            }
        }

        deserializer.deserialize_map(Types)
    }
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
