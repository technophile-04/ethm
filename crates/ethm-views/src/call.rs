//! A View as a person writes it: a function's signature and its arguments.

use alloy_dyn_abi::{DynSolType, DynSolValue, FunctionExt, JsonAbiExt, Specifier};
use alloy_json_abi::{Function, JsonAbi};
use alloy_primitives::{Address, Bytes, I256, U256};
use serde::{Deserialize, Serialize};

use crate::run::{Outcome, ViewSpec};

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
    /// An array or a tuple.
    List(Vec<Value>),
}

/// Why a signature and its arguments make no call.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    /// It is not a signature.
    #[error(
        "`{0}` is not a function: write it as `balanceOf(address)(uint256)`, with the types it returns last"
    )]
    Signature(String),
    /// Only a name was given, and no verified ABI says the rest.
    #[error(
        "no verified ABI says what `{0}` takes and returns: write it as `{0}(address)(uint256)`, with its own types, and the arguments after it"
    )]
    NoAbi(String),
    /// It has values where its types go, and more than those.
    #[error("`{signature}` has values where its types go, try: ethm why <contract> {instead}")]
    Values {
        /// What was given.
        signature: String,
        /// The name with every value after it.
        instead: String,
    },
    /// The ABI has no function like that.
    #[error("the verified ABI has no function `{0}` that takes {1} arguments")]
    Unknown(String, usize),
    /// The ABI has several.
    #[error("the verified ABI has more than one: give one of {0}, and the arguments after it")]
    Several(String),
    /// Not as many arguments as the function takes.
    #[error("`{signature}` takes {takes} arguments, and {given} were given")]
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
}

/// The function and the arguments of a call that can have its values inside,
/// as in `balanceOf(0x…)`. That is `balanceOf` with one argument, and a
/// verified ABI has to say the rest.
///
/// Solidity types are never values, so a signature stays what it is.
pub fn split<'s>(signature: &'s str, args: &[String]) -> Result<(&'s str, Vec<String>), CallError> {
    let as_it_is = Ok((signature, args.to_vec()));
    let Some((name, values, returns)) = inside(signature) else {
        return as_it_is;
    };
    let is_whole = args.is_empty() && returns.is_empty();
    if let Ok(function) = Function::parse(signature)
        // A type with a name of its own, such as `IERC20`, reads as one too.
        && (!is_whole || function.inputs.iter().all(|input| input.resolve().is_ok()))
    {
        return as_it_is;
    }
    if is_whole {
        return Ok((name, values));
    }
    let given = values.iter().chain(args).map(|value| in_shell(value));
    let words: Vec<String> = std::iter::once(name.to_owned()).chain(given).collect();
    Err(CallError::Values {
        signature: signature.into(),
        instead: words.join(" "),
    })
}

/// The name, what stands between its brackets, and what comes after them.
/// `None` when it is not written like a call, or has nothing inside.
fn inside(signature: &str) -> Option<(&str, Vec<String>, &str)> {
    let (name, rest) = signature.split_once('(')?;
    if !is_name(name) {
        return None;
    }
    let mut values = vec![String::new()];
    // A quote is one only where a value starts: `it's` is a word.
    let (mut depth, mut quote, mut starts) = (0_usize, None, true);
    for (at, one) in rest.char_indices() {
        let started = starts;
        starts = "([,".contains(one) || starts && one.is_whitespace();
        match one {
            _ if quote.is_some() => quote = quote.filter(|open| *open != one),
            '"' | '\'' if started => quote = Some(one),
            ')' if depth == 0 => {
                let returns = rest[at + 1..].trim();
                let values: Vec<String> = values.iter().map(|one| one.trim().into()).collect();
                let is_call = returns.is_empty() || returns.starts_with('(');
                return (is_call && values != [""]).then_some((name, values, returns));
            }
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => {
                values.push(String::new());
                continue;
            }
            _ => {}
        }
        values.last_mut()?.push(one);
    }
    None
}

fn is_name(name: &str) -> bool {
    let fits = |byte: u8| byte.is_ascii_alphanumeric() || b"_$".contains(&byte);
    !name.is_empty() && name.bytes().all(fits)
}

/// A value as one word of a command.
fn in_shell(value: &str) -> String {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_-.@".contains(&byte);
    if !value.is_empty() && value.bytes().all(plain) {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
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
    if !is_name(signature) {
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

impl ViewCall {
    /// A call of `function` on `target`.
    pub fn new(target: Address, function: Function, args: &[String]) -> Result<Self, CallError> {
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
            values.push(ty.coerce_str(given).map_err(|_| wrong())?);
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
        let values = self.function.abi_decode_output(bytes).ok()?;
        let names = self.function.outputs.iter().map(|output| &output.name);
        named(names, values)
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
    let values = function.abi_decode_input(calldata.get(4..)?).ok()?;
    named(function.inputs.iter().map(|input| &input.name), values)
}

fn named<'a>(
    names: impl Iterator<Item = &'a String>,
    values: Vec<DynSolValue>,
) -> Option<Vec<Output>> {
    let pairs = names.zip(values);
    pairs
        .map(|(name, value)| {
            Some(Output {
                name: name.clone(),
                value: self::value(value)?,
            })
        })
        .collect()
}

fn value(value: DynSolValue) -> Option<Value> {
    let all = |values: Vec<DynSolValue>| -> Option<Vec<Value>> {
        values.into_iter().map(self::value).collect()
    };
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
        DynSolValue::Array(values)
        | DynSolValue::FixedArray(values)
        | DynSolValue::Tuple(values) => Value::List(all(values)?),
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
            ("balanceOf", 2, "takes 1 arguments, and 2 were given"),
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
        assert!(bare.contains("no verified ABI"), "{bare}");
    }

    #[test]
    fn values_inside_a_call_are_its_arguments_and_types_are_not() {
        let none: &[String] = &[];
        for (call, name, values) in [
            (
                "stateRootHashes(33043418)",
                "stateRootHashes",
                &["33043418"][..],
            ),
            ("f(-5, true)", "f", &["-5", "true"]),
            ("f(@c1)", "f", &["@c1"]),
            ("f([1,2],(3,4))", "f", &["[1,2]", "(3,4)"]),
            (r#"f("a, b)", 1)"#, "f", &[r#""a, b)""#, "1"]),
            ("f('a,b', [ \"c,(\" ])", "f", &["'a,b'", "[ \"c,(\" ]"]),
            ("f(it's, 5)", "f", &["it's", "5"]),
            ("f(1,)", "f", &["1", ""]),
        ] {
            let values: Vec<String> = values.iter().map(|one| (*one).into()).collect();
            assert_eq!(split(call, none), Ok((name, values)), "{call}");
        }
        for signature in [
            "balanceOf",
            "totalSupply()",
            "balanceOf(address)",
            "balanceOf(address)(uint256)",
            "f(uint, bytes32[] calldata)",
            "f((address,uint8)[2])",
            "f(1",
            "f(1))",
            "f(1) view",
            "a b(1)",
            "(1)",
        ] {
            assert_eq!(
                split(signature, none),
                Ok((signature, vec![])),
                "{signature}"
            );
        }
        // A type of the contract's own stays a type when there are arguments.
        let one = ["1".to_owned()];
        assert_eq!(split("f(IERC20)", &one), Ok(("f(IERC20)", one.to_vec())));
        for (call, args, instead) in [
            ("f(5)(uint256)", none, "f 5"),
            ("f(5, [1, 2])", &one, "f 5 '[1, 2]' 1"),
        ] {
            let error = split(call, args).unwrap_err().to_string();
            assert!(error.ends_with(&format!("<contract> {instead}")), "{error}");
        }

        let who = "0x00000000000000000000000000000000000000aa";
        let call = format!("balanceOf({who})");
        let (name, args) = split(&call, none).unwrap();
        let found = function(name, args.len(), Some(&abi())).unwrap();
        let after = ViewCall::new(Address::ZERO, found.clone(), &[who.into()]);
        assert_eq!(ViewCall::new(Address::ZERO, found, &args), after);
        assert!(after.is_ok());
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
