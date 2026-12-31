//! What calldata, events and reverts say.

use alloy_json_abi::{Error, Event, EventParam, Function, JsonAbi, Param};
use alloy_primitives::{B256, FixedBytes, U256};
use alloy_sol_types::{Panic, Revert, SolError};
use ethm_providers::{Log, NameOrigin};
use ethm_views::{Output, Value, called, decoded};

use crate::answer::{CalledFunction, DecodedError, Shown};

/// An ABI with where it came from.
pub(crate) type Origined<'a> = (&'a JsonAbi, NameOrigin);

impl From<Output> for Shown {
    fn from(output: Output) -> Self {
        Self {
            name: output.name,
            value: output.value,
            reading: None,
        }
    }
}

pub(crate) fn shown(outputs: Vec<Output>) -> Vec<Shown> {
    outputs.into_iter().map(Shown::from).collect()
}

/// The first four bytes, when there are as many.
pub(crate) fn selector(data: &[u8]) -> Option<FixedBytes<4>> {
    data.get(..4).map(FixedBytes::from_slice)
}

/// The function that calldata is for: by an ABI, and then by the signatures
/// that a database has for its selector. The first whose types the bytes are of
/// is taken.
pub(crate) fn function(
    data: &[u8],
    abi: Option<Origined<'_>>,
    signatures: &[String],
) -> Option<CalledFunction> {
    if let Some((abi, origin)) = abi {
        if let Some((function, arguments)) = called(abi, data) {
            return Some(CalledFunction {
                name: function.name.clone(),
                signature: function.signature(),
                origin,
                arguments: Some(shown(arguments)),
            });
        }
        let selector = selector(data)?;
        if let Some(function) = abi.functions().find(|it| it.selector() == selector) {
            return Some(CalledFunction {
                name: function.name.clone(),
                signature: function.signature(),
                origin,
                arguments: None,
            });
        }
    }
    let known: Vec<Function> = signatures
        .iter()
        .filter_map(|it| Function::parse(it).ok())
        .collect();
    let read = |function: &Function| Some(shown(decoded(&function.inputs, data.get(4..)?)?));
    let fits = known.iter().find_map(|it| Some((it, Some(read(it)?))));
    let (function, arguments) = fits.or_else(|| Some((known.first()?, None)))?;
    Some(CalledFunction {
        name: function.name.clone(),
        signature: function.signature(),
        origin: NameOrigin::FourByte,
        arguments,
    })
}

/// What a revert says: in the language's own two errors, then by each ABI in
/// its order, then by the signatures of a database.
///
/// Four bytes say little. So an error counts only when the rest of the bytes
/// are of its types.
pub(crate) fn error(
    data: &[u8],
    abis: &[Origined<'_>],
    signatures: &dyn Fn(FixedBytes<4>) -> Vec<String>,
) -> Option<DecodedError> {
    let selector = selector(data)?;
    let own = |name: &str, value: Value| {
        Some(DecodedError {
            name: name.into(),
            selector,
            arguments: shown(vec![Output {
                name: String::new(),
                value,
            }]),
            origin: None,
        })
    };
    if let Ok(revert) = Revert::abi_decode(data) {
        return own("Error", Value::String(revert.reason));
    }
    if let Ok(panic) = Panic::abi_decode(data) {
        return own("Panic", Value::Uint(panic.code));
    }
    let read = |error: &Error, origin: NameOrigin| {
        Some(DecodedError {
            name: error.name.clone(),
            selector,
            arguments: shown(decoded(&error.inputs, &data[4..])?),
            origin: Some(origin),
        })
    };
    let of_abi = abis.iter().find_map(|(abi, origin)| {
        let mut same = abi.errors().filter(|it| it.selector() == selector);
        same.find_map(|it| read(it, *origin))
    });
    of_abi.or_else(|| {
        let known = signatures(selector);
        let mut known = known.iter().filter_map(|it| Error::parse(it).ok());
        known.find_map(|it| read(&it, NameOrigin::FourByte))
    })
}

/// What a `Panic` code means, from the Solidity documentation.
pub fn panic_words(code: U256) -> Option<&'static str> {
    Some(match u8::try_from(code).ok()? {
        0x01 => "an assert failed",
        0x11 => "arithmetic overflow",
        0x12 => "division by zero",
        0x21 => "no such enum member",
        0x22 => "a storage byte array is encoded wrong",
        0x31 => "pop of an empty array",
        0x32 => "index out of bounds",
        0x41 => "too much memory",
        0x51 => "call of a function that is not set",
        _ => return None,
    })
}

/// The event of an ABI that a log is. Two can have one signature and differ in
/// what is indexed.
pub(crate) fn event_of<'a>(abi: &'a JsonAbi, log: &Log) -> Option<&'a Event> {
    abi.events().find(|it| is_of(it, log))
}

/// Whether a log can be this event.
pub(crate) fn is_of(event: &Event, log: &Log) -> bool {
    let indexed = event.inputs.iter().filter(|it| it.indexed).count();
    !event.anonymous
        && log.topics.first() == Some(&event.selector())
        && indexed + 1 == log.topics.len()
}

/// The fields of a log in the order of its event. A field of any length that
/// is indexed is there only by its hash.
pub(crate) fn fields(event: &Event, log: &Log) -> Option<Vec<Shown>> {
    let param = |it: &EventParam| Param {
        ty: it.ty.clone(),
        name: it.name.clone(),
        components: it.components.clone(),
        internal_type: it.internal_type.clone(),
    };
    let plain: Vec<Param> = event
        .inputs
        .iter()
        .filter(|it| !it.indexed)
        .map(param)
        .collect();
    let mut plain = decoded(&plain, &log.data)?.into_iter();
    let mut topics = log.topics.iter().skip(1);
    let field = |it: &EventParam| {
        if !it.indexed {
            return plain.next();
        }
        let topic: &B256 = topics.next()?;
        let is_hashed = it.ty.ends_with(']') || matches!(&*it.ty, "string" | "bytes" | "tuple");
        if is_hashed {
            return Some(Output {
                name: it.name.clone(),
                value: Value::Bytes(topic.0.into()),
            });
        }
        decoded(&[param(it)], topic.as_slice())?.pop()
    };
    event
        .inputs
        .iter()
        .map(field)
        .map(|it| it.map(Shown::from))
        .collect()
}

#[cfg(test)]
mod tests {
    use alloy_primitives::{Address, Bytes, U64, bytes, hex, keccak256};

    use super::*;

    fn abi(errors: &str) -> JsonAbi {
        JsonAbi::parse(errors.split(';').map(str::trim)).unwrap()
    }

    fn none(_: FixedBytes<4>) -> Vec<String> {
        Vec::new()
    }

    #[test]
    fn the_language_has_two_errors_of_its_own() {
        // `cast abi-encode --packed`-style calldata of Error("SPL").
        let spl = hex!(
            "08c379a0"
            "0000000000000000000000000000000000000000000000000000000000000020"
            "0000000000000000000000000000000000000000000000000000000000000003"
            "53504c0000000000000000000000000000000000000000000000000000000000"
        );
        let said = error(&spl, &[], &none).unwrap();
        assert_eq!((said.name.as_str(), said.origin), ("Error", None));
        assert_eq!(said.arguments[0].value, Value::String("SPL".into()));
        let mut overflow = hex!("4e487b71").to_vec();
        overflow.extend(U256::from(0x11).to_be_bytes::<32>());
        let said = error(&overflow, &[], &none).unwrap();
        assert_eq!(said.arguments[0].value, Value::Uint(U256::from(0x11)));
        assert_eq!(panic_words(U256::from(0x11)), Some("arithmetic overflow"));
        assert_eq!(error(&[], &[], &none), None);
        assert_eq!(error(&[1, 2, 3], &[], &none), None);
    }

    /// The callee's ABI goes before those of the session, and those before a
    /// database.
    #[test]
    fn whose_abi_names_an_error_has_an_order() {
        let data = [&keccak256("TooLittle(uint256)")[..4], &[0; 32]].concat();
        let callee = abi("error TooLittle(uint256 wanted)");
        let session = abi("error TooLittle(uint256 other)");
        let database = |_: FixedBytes<4>| vec!["TooLittle(uint256)".to_owned()];
        let said = |abis: &[Origined<'_>]| {
            let said = error(&data, abis, &database).unwrap();
            (said.arguments[0].name.clone(), said.origin.unwrap())
        };
        let callee = (&callee, NameOrigin::Exact);
        let session = (&session, NameOrigin::PartialAbi);
        assert_eq!(
            said(&[callee, session]),
            ("wanted".into(), NameOrigin::Exact)
        );
        assert_eq!(said(&[session]), ("other".into(), NameOrigin::PartialAbi));
        assert_eq!(said(&[]), (String::new(), NameOrigin::FourByte));
        // Bytes that are not of its types are another error's.
        assert_eq!(error(&data[..20], &[callee], &database), None);
    }

    #[test]
    fn a_function_is_read_by_the_first_signature_that_fits() {
        // `transfer(address,uint256)` and a signature that collides with it.
        let data = [&hex!("a9059cbb")[..], &[0; 64]].concat();
        let database = [
            "many_msg_babbage(bytes1)".to_owned(),
            "transfer(address,uint256)".to_owned(),
        ];
        let said = function(&data[..4], None, &database).unwrap();
        assert_eq!(
            (said.name.as_str(), said.arguments),
            ("many_msg_babbage", None)
        );
        let said = function(&data, None, &database[1..]).unwrap();
        assert_eq!(said.name, "transfer");
        assert_eq!(said.arguments.unwrap().len(), 2);
        assert_eq!(function(&data, None, &[]), None);
    }

    fn log(topics: Vec<B256>, data: Bytes) -> Log {
        Log {
            address: Address::ZERO,
            topics,
            data,
            block_number: U64::ZERO,
            block_hash: B256::ZERO,
            transaction_hash: B256::ZERO,
            transaction_index: U64::ZERO,
            log_index: U64::ZERO,
            removed: false,
        }
    }

    #[test]
    fn the_fields_of_an_event_keep_their_order() {
        let event =
            "Mixed(uint256 first, address indexed second, string indexed third, bool fourth)";
        let event = Event::parse(event).unwrap();
        let who = Address::repeat_byte(7);
        let word = |last: u8| B256::with_last_byte(last);
        let log = log(
            vec![event.selector(), who.into_word(), word(9)],
            [word(5), word(1)].concat().into(),
        );
        let fields = fields(&event, &log).unwrap();
        let names: Vec<_> = fields.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, ["first", "second", "third", "fourth"]);
        assert_eq!(fields[0].value, Value::Uint(U256::from(5)));
        assert_eq!(fields[1].value, Value::Address(who));
        assert_eq!(fields[2].value, Value::Bytes(word(9).0.into()));
        assert_eq!(fields[3].value, Value::Bool(true));
        let short = super::tests::log(vec![event.selector()], bytes!("00"));
        assert_eq!(super::fields(&event, &short), None);
    }
}
