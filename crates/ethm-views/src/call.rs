//! A View as a person writes it: a function's signature and its arguments.

use alloy_dyn_abi::{DynSolType, DynSolValue, JsonAbiExt, Specifier};
use alloy_json_abi::{Function, JsonAbi, Param};
use alloy_primitives::{Address, Bytes, I256, U256};
use serde::{Deserialize, Serialize};

use crate::{
    argument::{self, Names, Wrong},
    run::{Outcome, ViewSpec},
};

/// A function of a contract with its arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewCall {
    /// The function, with the types it returns when they are known.
    pub function: Function,
    /// What is run.
    pub spec: ViewSpec,
}

/// One value a View returned or a call was given.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    /// Its name in the signature. It can be empty.
    pub name: String,
    /// The value.
    pub value: Value,
}

/// A decoded value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Value {
    /// An unsigned integer.
    Uint(U256),
    /// A signed integer.
    Int(I256),
    /// An address.
    Address(Address),
    /// A `bool`.
    Bool(bool),
    /// Bytes of any length.
    Bytes(Bytes),
    /// A `string`, which can hold anything.
    String(String),
    /// An array.
    List(Vec<Value>),
    /// A tuple, with the names its type gives the fields.
    Tuple(Vec<Output>),
}

fn arguments(count: usize) -> String {
    match count {
        0 => "no arguments".into(),
        1 => "1 argument".into(),
        _ => format!("{count} arguments"),
    }
}

/// Why a signature and its arguments make no call.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    /// It is not a signature.
    #[error(
        "`{0}` is not a function: write it as `balanceOf(address)(uint256)`, with the types it returns last"
    )]
    Signature(String),
    /// Only a name was given, and no ABI says the rest.
    #[error(
        "no ABI says what `{0}` takes and returns: write it as `{0}(address)(uint256)`, with its own types"
    )]
    NoAbi(String),
    /// The ABI has no function like that.
    #[error("the ABI has no function `{}` that takes {}", .0, arguments(*.1))]
    Unknown(String, usize),
    /// The ABI has several.
    #[error("the ABI has more than one: give one of {0}")]
    Several(String),
    /// Not as many arguments as the function takes.
    #[error("`{signature}` takes {}, not {given}", arguments(*.takes))]
    Count {
        /// The function.
        signature: String,
        /// How many it takes.
        takes: usize,
        /// How many there were.
        given: usize,
    },
    /// An argument is not a value of its type.
    #[error("argument {at}, `{given}`, is not a value of type {ty}")]
    Argument {
        /// Which one, from 1.
        at: usize,
        /// What was given.
        given: String,
        /// The type.
        ty: String,
    },
    /// A name in an argument stands for no address.
    #[error("argument {at}: {problem}")]
    Name {
        /// Which one, from 1.
        at: usize,
        /// Why.
        problem: String,
    },
}

/// The function a reader means: a signature as `cast` takes it, or only a
/// name when a verified ABI is there to say the rest.
pub fn function(
    signature: &str,
    given: usize,
    abi: Option<&JsonAbi>,
) -> Result<Function, CallError> {
    let wrong = || CallError::Signature(signature.into());
    if signature.contains('(') {
        let function = Function::parse(signature).map_err(|_| wrong())?;
        if function.name.is_empty() {
            return Err(wrong());
        }
        // The types it returns can be left out when the ABI has them.
        let known = abi
            .filter(|_| function.outputs.is_empty())
            .and_then(|abi| abi.function(&function.name))
            .and_then(|all| {
                let same = |one: &&Function| one.selector() == function.selector();
                all.iter().find(same).cloned()
            });
        return Ok(known.unwrap_or(function));
    }
    let is_name = |byte: u8| byte.is_ascii_alphanumeric() || b"_$".contains(&byte);
    if signature.is_empty() || !signature.bytes().all(is_name) {
        return Err(wrong());
    }
    let abi = abi.ok_or_else(|| CallError::NoAbi(signature.into()))?;
    let named = abi.function(signature).map_or(&[][..], Vec::as_slice);
    let fits: Vec<&Function> = named
        .iter()
        .filter(|one| one.inputs.len() == given)
        .collect();
    match fits.as_slice() {
        [one] => Ok((*one).clone()),
        [] => match named {
            [one] => Err(CallError::Count {
                signature: one.signature(),
                takes: one.inputs.len(),
                given,
            }),
            _ => Err(CallError::Unknown(signature.into(), given)),
        },
        several => {
            let all: Vec<String> = several.iter().map(|one| one.signature()).collect();
            Err(CallError::Several(all.join(", ")))
        }
    }
}

/// One value as a person writes it, and its words as the ABI encodes them.
pub fn written(param: &Param, text: &str, names: Names<'_>) -> Result<(Value, Bytes), CallError> {
    let wrong = || CallError::Argument {
        at: 1,
        given: text.into(),
        ty: param.selector_type().into_owned(),
    };
    let ty: DynSolType = param.resolve().map_err(|_| wrong())?;
    let read = argument::read(&ty, text, names).map_err(|error| match error {
        Wrong::Form => wrong(),
        Wrong::Name(problem) => CallError::Name { at: 1, problem },
    })?;
    let words = read.abi_encode().into();
    Ok((value(read, &param.components).ok_or_else(wrong)?, words))
}

impl ViewCall {
    /// A call of `function` on `target`.
    pub fn new(target: Address, function: Function, args: &[String]) -> Result<Self, CallError> {
        let mut none = |name: &str| Err(format!("`{name}` is not an address"));
        Self::with_names(target, function, args, &mut none)
    }

    /// The same, where a name can stand for an address in the arguments.
    pub fn with_names(
        target: Address,
        function: Function,
        args: &[String],
        names: Names<'_>,
    ) -> Result<Self, CallError> {
        if function.inputs.len() != args.len() {
            return Err(CallError::Count {
                signature: function.signature(),
                takes: function.inputs.len(),
                given: args.len(),
            });
        }
        let mut values = Vec::new();
        for (at, (input, given)) in function.inputs.iter().zip(args).enumerate() {
            let wrong = || CallError::Argument {
                at: at + 1,
                given: given.clone(),
                ty: input.selector_type().into_owned(),
            };
            let ty: DynSolType = input.resolve().map_err(|_| wrong())?;
            let value = argument::read(&ty, given, &mut *names);
            values.push(value.map_err(|error| match error {
                Wrong::Form => wrong(),
                Wrong::Name(problem) => CallError::Name {
                    at: at + 1,
                    problem,
                },
            })?);
        }
        let call = function
            .abi_encode_input(&values)
            .map_err(|_| CallError::Signature(function.signature()))?;
        Ok(Self {
            spec: ViewSpec {
                target,
                call: call.into(),
            },
            function,
        })
    }

    /// The arguments, by the function's own types.
    pub fn args(&self) -> Option<Vec<Output>> {
        args(&self.function, &self.spec.call)
    }

    /// What a run returned, by the function's own types. `None` when it
    /// returned nothing, when its types are not known, or when the bytes are
    /// not of those types.
    pub fn outputs(&self, outcome: &Outcome) -> Option<Vec<Output>> {
        let Outcome::Returned(bytes) = outcome else {
            return None;
        };
        if self.function.outputs.is_empty() {
            return None;
        }
        decoded(&self.function.outputs, bytes)
    }
}

/// The function that calldata is for, and its arguments, by a verified ABI.
/// `None` when the ABI has no such function or the bytes are not of its types.
pub fn called(abi: &JsonAbi, calldata: &[u8]) -> Option<(Function, Vec<Output>)> {
    let selector = calldata.get(..4)?;
    let function = abi.functions().find(|one| one.selector() == selector)?;
    Some((function.clone(), args(function, calldata)?))
}

fn args(function: &Function, calldata: &[u8]) -> Option<Vec<Output>> {
    decoded(&function.inputs, calldata.get(4..)?)
}

/// The values that ABI-encoded bytes hold, by their types and names. `None`
/// when the bytes are not of those types.
pub fn decoded(params: &[Param], bytes: &[u8]) -> Option<Vec<Output>> {
    let types: Option<Vec<DynSolType>> = params.iter().map(|it| it.resolve().ok()).collect();
    let values = match DynSolType::Tuple(types?).abi_decode_params(bytes).ok()? {
        DynSolValue::Tuple(values) => values,
        _ => return None,
    };
    named(params, values)
}

fn named(params: &[Param], values: Vec<DynSolValue>) -> Option<Vec<Output>> {
    let one = |(param, value): (&Param, DynSolValue)| {
        Some(Output {
            name: param.name.clone(),
            value: self::value(value, &param.components)?,
        })
    };
    params.iter().zip(values).map(one).collect()
}

/// A decoded value. `fields` are those of the tuple in it.
fn value(value: DynSolValue, fields: &[Param]) -> Option<Value> {
    Some(match value {
        DynSolValue::Uint(value, _) => Value::Uint(value),
        DynSolValue::Int(value, _) => Value::Int(value),
        DynSolValue::Address(value) => Value::Address(value),
        DynSolValue::Bool(value) => Value::Bool(value),
        DynSolValue::FixedBytes(word, size) => {
            Value::Bytes(Bytes::copy_from_slice(word.get(..size)?))
        }
        DynSolValue::Function(value) => Value::Bytes(Bytes::copy_from_slice(value.as_slice())),
        DynSolValue::Bytes(value) => Value::Bytes(value.into()),
        DynSolValue::String(value) => Value::String(value),
        DynSolValue::Array(values) | DynSolValue::FixedArray(values) => {
            let values = values.into_iter().map(|it| self::value(it, fields));
            Value::List(values.collect::<Option<_>>()?)
        }
        DynSolValue::Tuple(values) => Value::Tuple(named(fields, values)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABI: &str = r#"[
        {"type":"function","name":"balanceOf","stateMutability":"view",
         "inputs":[{"name":"who","type":"address"}],
         "outputs":[{"name":"held","type":"uint256"}]},
        {"type":"function","name":"get","stateMutability":"view",
         "inputs":[{"name":"","type":"uint8"}],"outputs":[]},
        {"type":"function","name":"get","stateMutability":"view",
         "inputs":[{"name":"","type":"bytes4"}],"outputs":[]}
    ]"#;

    fn abi() -> JsonAbi {
        serde_json::from_str(ABI).unwrap()
    }

    /// What somebody looks for in an event is written as an argument is, and
    /// is found by the word that a topic has.
    #[test]
    fn a_value_is_its_word_as_well() {
        let mut names = |name: &str| match name {
            "Pool" => Ok(Address::with_last_byte(7)),
            _ => Err("nobody".to_owned()),
        };
        let mut read = |ty: &str, text: &str| {
            let param: Param = serde_json::from_value(serde_json::json!({
                "name": "it", "type": ty
            }))
            .unwrap();
            written(&param, text, &mut names)
        };
        let word = |last: u8| Bytes::from(U256::from(last).to_be_bytes::<32>());
        let pool = Value::Address(Address::with_last_byte(7));
        assert_eq!(read("address", "Pool").unwrap(), (pool, word(7)));
        let nine = Value::Uint(U256::from(9));
        assert_eq!(read("uint256", "9").unwrap(), (nine, word(9)));
        assert!(matches!(
            read("uint8", "256"),
            Err(CallError::Argument { .. })
        ));
        assert!(matches!(
            read("address", "Nobody"),
            Err(CallError::Name { .. })
        ));
    }

    #[test]
    fn a_signature_is_read_as_cast_reads_it() {
        let whole = function("balanceOf(address)(uint256)", 1, None).unwrap();
        let who = "0x00000000000000000000000000000000000000aa".to_owned();
        let call = ViewCall::new(Address::ZERO, whole, &[who]).unwrap();
        // `cast calldata "balanceOf(address)" 0x…aa`.
        assert_eq!(
            call.spec.call.to_string(),
            "0x70a0823100000000000000000000000000000000000000000000000000000000000000aa"
        );
        let answer = Outcome::Returned(Bytes::copy_from_slice(&U256::from(7).to_be_bytes::<32>()));
        let outputs = call.outputs(&answer).unwrap();
        assert_eq!(outputs[0].value, Value::Uint(U256::from(7)));
        // Bytes that are not of the type are not made into one.
        assert_eq!(call.outputs(&Outcome::Returned(Bytes::new())), None);
        assert_eq!(call.outputs(&Outcome::Reverted(Bytes::new())), None);
    }

    #[test]
    fn a_name_alone_needs_an_abi_that_has_it_once() {
        let abi = abi();
        let named = function("balanceOf", 1, Some(&abi)).unwrap();
        assert_eq!(named.outputs[0].name, "held");
        // The ABI also says what a signature leaves out.
        let short = function("balanceOf(address)", 1, Some(&abi)).unwrap();
        assert_eq!(short, named);
        for (signature, given, problem) in [
            ("balanceOf", 2, "takes 1 argument, not 2"),
            ("supply", 0, "has no function `supply`"),
            ("get", 1, "get(uint8), get(bytes4)"),
            ("balance of", 0, "is not a function"),
            ("", 0, "is not a function"),
            ("balanceOf(address", 1, "is not a function"),
        ] {
            let error = function(signature, given, Some(&abi)).unwrap_err();
            assert!(error.to_string().contains(problem), "{signature}: {error}");
        }
        let bare = function("balanceOf", 1, None).unwrap_err().to_string();
        assert!(bare.contains("no ABI says"), "{bare}");
    }

    #[test]
    fn an_argument_that_is_not_of_its_type_is_refused() {
        let get = function("get(uint8)(uint256)", 1, None).unwrap();
        for wrong in ["256", "-1", "abc", ""] {
            let error = ViewCall::new(Address::ZERO, get.clone(), &[wrong.into()]).unwrap_err();
            assert!(
                matches!(error, CallError::Argument { at: 1, .. }),
                "{wrong}"
            );
        }
    }
}
