//! From the storage layout `solc` emits to an EIP-8317 Layout File.
//!
//! The two are close. EIP-8317 drops the compiler's `astId` and `contract`,
//! gives structs and fixed arrays their own encodings, and says how each
//! value is read (`decodeAs`), which the compiler leaves to the type's name.

use std::collections::{BTreeMap, BTreeSet};

use ethm_eip8317::{Layout, LayoutEnvelope};
use ethm_state::Source;
use serde_json::{Map, Value, json};

/// Why a verified source gives no layout.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SolcError {
    /// The compiler emitted no layout, as `solc` before 0.5.13, or it is one
    /// whose layout has another form.
    #[error("the compiler gave no storage layout this build can read")]
    None,
    /// The layout has a type this build does not know.
    #[error("the compiler's layout has a type this build does not know: {0}")]
    Type(String),
    /// The result is not a valid Layout File.
    #[error("the compiler's layout is not one EIP-8317 can hold: {0}")]
    Layout(String),
}

/// A Layout File made from verified source, with its evidence.
#[derive(Clone, Debug)]
pub struct Converted {
    /// The file's bytes, which a reader can keep and hand back.
    pub file: Vec<u8>,
    /// The file, parsed.
    pub layout: Layout,
    /// Its evidence.
    pub envelope: LayoutEnvelope,
}

/// The Layout File and its evidence for one verified source. It is bound to
/// the code hash alone, so it holds wherever that code runs.
///
/// Evidence of an exact match earns every name the `build` grade. A partial
/// match earns none: the names may be another version's.
pub fn from_source(source: &Source) -> Result<Converted, SolcError> {
    if source.language != "Solidity" {
        return Err(SolcError::None);
    }
    let layout = source.storage_layout.as_ref().ok_or(SolcError::None)?;
    let storage = layout["storage"].as_array().ok_or(SolcError::None)?;
    let empty = Map::new();
    let types = layout["types"].as_object().unwrap_or(&empty);

    let mut converted = Map::new();
    for (id, ty) in types {
        converted.insert(id.clone(), self::ty(id, ty, source)?);
    }
    let version = source
        .compiler
        .trim_start_matches('v')
        .split(['+', '-'])
        .next()
        .unwrap_or_default();
    let file = json!({
        "compiler": { "language": "Solidity", "version": version },
        "context": { "codeHashes": [source.code_hash] },
        "storage": entries(storage),
        "types": converted,
    });
    let file = file.to_string().into_bytes();
    let invalid = |error: String| SolcError::Layout(error);
    let layout = Layout::parse(&file).map_err(|error| invalid(error.to_string()))?;
    let evidence = json!({
        "envelope": 1,
        "layout": layout.id().0,
        "code_hash": source.code_hash,
        "part": "account",
        "status": "active",
        "build": { "source": "sourcify", "match": source.matched.word() },
    });
    let envelope = LayoutEnvelope::parse(evidence.to_string().as_bytes())
        .map_err(|error| invalid(error.to_string()))?;
    Ok(Converted {
        file,
        layout,
        envelope,
    })
}

/// The top-level entries. Inherited contracts can declare one private name
/// each, such as `__gap`, and EIP-8317 wants a label to name one value. So a
/// label that is there more than once gets its slot added, on every one of
/// them, and no reader takes one for another.
fn entries(storage: &[Value]) -> Vec<Value> {
    let label = |entry: &Value| entry["label"].as_str().unwrap_or_default().to_owned();
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for entry in storage {
        *count.entry(label(entry)).or_default() += 1;
    }
    storage
        .iter()
        .map(|entry| {
            let mut name = label(entry);
            if count[&name] > 1 {
                let slot = entry["slot"].as_str().unwrap_or_default();
                name = format!("{name}${slot}");
            }
            member(entry, &name)
        })
        .collect()
}

fn member(entry: &Value, label: &str) -> Value {
    json!({
        "label": label,
        "slot": entry["slot"],
        "offset": entry["offset"],
        "type": entry["type"],
    })
}

fn ty(id: &str, ty: &Value, source: &Source) -> Result<Value, SolcError> {
    let unknown = || SolcError::Type(id.to_owned());
    let mut out = json!({
        "label": ty["label"],
        "numberOfBytes": ty["numberOfBytes"],
    });
    let encoding = ty["encoding"].as_str().ok_or_else(unknown)?;
    let encoding = match encoding {
        "mapping" => {
            out["key"] = ty["key"].clone();
            out["value"] = ty["value"].clone();
            encoding
        }
        "dynamic_array" => {
            out["value"] = ty["base"].clone();
            encoding
        }
        "bytes" => {
            let string = id.starts_with("t_string");
            out["decodeAs"] = json!(if string { "string" } else { "bytes" });
            encoding
        }
        "inplace" if ty["members"].is_array() => {
            let members = ty["members"].as_array().into_iter().flatten();
            out["members"] = members
                .map(|entry| member(entry, entry["label"].as_str().unwrap_or_default()))
                .collect();
            "inplace_struct"
        }
        "inplace" if ty["base"].is_string() => {
            // `t_array(<element>)<length>_storage`.
            let length: u64 = id
                .strip_suffix("_storage")
                .and_then(|id| id.rsplit(')').next())
                .and_then(|length| length.parse().ok())
                .ok_or_else(unknown)?;
            out["value"] = ty["base"].clone();
            out["length"] = json!(length);
            "inplace_array"
        }
        "inplace" => {
            out["decodeAs"] = json!(decode_as(id, ty, source).ok_or_else(unknown)?);
            encoding
        }
        _ => return Err(unknown()),
    };
    out["encoding"] = json!(encoding);
    Ok(out)
}

/// How a value type is read.
fn decode_as(id: &str, ty: &Value, source: &Source) -> Option<&'static str> {
    let elementary = |name: &str| -> Option<&'static str> {
        let digits = |prefix: &str| {
            name.strip_prefix(prefix)
                .is_some_and(|rest| rest.bytes().all(|byte| byte.is_ascii_digit()))
        };
        Some(match name {
            "address" | "address_payable" => "address",
            "bool" => "bool",
            _ if digits("uint") => "uint",
            _ if digits("int") => "int",
            _ if digits("bytes") => "bytes",
            _ => return None,
        })
    };
    let name = id.strip_prefix("t_")?;
    if let Some(known) = elementary(name) {
        return Some(known);
    }
    if name.starts_with("contract(") {
        return Some("address");
    }
    if name.starts_with("enum(") {
        return Some("uint");
    }
    if name.starts_with("function_") {
        return Some("bytes");
    }
    if name.starts_with("userDefinedValueType(") {
        // The layout names the type and not what it is made of. The source
        // says that. With no single answer the raw bytes are shown.
        let full = ty["label"].as_str()?;
        let name = full.rsplit('.').next()?;
        return Some(
            underlying(name, source)
                .and_then(|name| elementary(&name))
                .unwrap_or("bytes"),
        );
    }
    None
}

/// The type `name` is made of, from its declaration `type <name> is <type>;`
/// in the source. `None` when the files declare two of that name that differ.
fn underlying(name: &str, source: &Source) -> Option<String> {
    let mut found = BTreeSet::new();
    for file in source.files.values() {
        let words: Vec<&str> = file.split_whitespace().take(MAX_WORDS).collect();
        for four in words.windows(4) {
            if four[0] == "type" && four[1] == name && four[2] == "is" {
                found.insert(four[3].trim_end_matches(';').to_owned());
            }
        }
    }
    (found.len() == 1).then(|| found.pop_first()).flatten()
}

/// The most words of one file that are read for a declaration.
const MAX_WORDS: usize = 200_000;
