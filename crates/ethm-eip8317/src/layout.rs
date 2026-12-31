//! A validated Layout File: parsing, every rule of the EIP, the file id, the
//! binding to accounts and the join of Layout Parts.

use alloc::{
    collections::BTreeMap,
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::str::FromStr;

use alloy_primitives::{Address, B256, U256, keccak256};

use crate::{
    file::{RawBitRange, RawDisplay, RawEntry, RawFile, RawTemplate, RawType, Unique, check_logic},
    jcs,
    path::{Erc1967Role, Root, SlotPath},
    place::{self, Place, SearchPlan, Stride, slots_of},
};

/// The identity of a Layout File: `keccak256` of its RFC 8785 canonical JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LayoutId(pub B256);

/// Why a file is not a valid EIP-8317 layout.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    /// Not JSON, or not the shape of a layout file. An unknown member lands
    /// here.
    #[error("not an EIP-8317 file: {0}")]
    Json(String),
    /// An object gives this member twice, so the file has two readings.
    #[error("not an EIP-8317 file: member `{0}` is given twice")]
    MemberTwice(String),
    /// The `compiler` object breaks a rule.
    #[error("compiler: {0}")]
    Compiler(String),
    /// The `context` object breaks a rule.
    #[error("context: {0}")]
    Context(String),
    /// A type definition breaks a rule.
    #[error("type `{name}`: {problem}")]
    Type {
        /// The type identifier.
        name: String,
        /// The rule and what was found.
        problem: String,
    },
    /// A storage entry or struct member breaks a rule.
    #[error("entry `{label}`: {problem}")]
    Entry {
        /// The entry's label.
        label: String,
        /// The rule and what was found.
        problem: String,
    },
    /// Two fixed entries cover the same byte of the same slot.
    #[error("entries `{first}` and `{second}` both cover slot {slot}")]
    Overlap {
        /// The entry that comes first in the file.
        first: String,
        /// The entry that comes second.
        second: String,
        /// A slot both cover.
        slot: U256,
    },
}

/// Two Layout Parts that describe the same storage differently.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("parts clash at slot {slot}: `{first}` and `{second}`")]
pub struct Clash {
    /// A slot both parts cover.
    pub slot: U256,
    /// The entry of the earlier part.
    pub first: String,
    /// The entry of the later part.
    pub second: String,
}

/// Why Layout Parts do not join into the layout of one account.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ComposeError {
    /// No part was given, so there is nothing to describe the account with.
    #[error("no layout part was given")]
    NoParts,
    /// Two parts use one top-level label for different entries, so a name
    /// would not say which of them it means.
    #[error("two parts both have an entry `{0}`")]
    Label(String),
    /// Two parts describe the same storage differently.
    #[error(transparent)]
    Clash(#[from] Clash),
}

/// What a Layout Part describes for an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartRole {
    /// The account's own code, with nothing delegated.
    Account,
    /// A proxy's own slots.
    Proxy,
    /// The slots of the code a proxy delegates to.
    Implementation,
}

/// One Layout File to join into an account's layout.
#[derive(Clone, Copy, Debug)]
pub struct LayoutPart<'a> {
    /// The file.
    pub layout: &'a Layout,
    /// What it describes for the account.
    pub role: PartRole,
}

/// Which slot formulas apply to an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Family {
    /// Solidity, and `manual` files, which may only use the encodings whose
    /// placement Solidity and Vyper agree on.
    Solidity,
    /// Vyper from 0.2.13.
    Vyper,
    /// Vyper before 0.2.13.
    VyperLegacy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scalar {
    Uint,
    Int,
    Address,
    Bool,
    Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Type {
    /// `numberOfBytes`.
    pub(crate) bytes: u64,
    pub(crate) kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Inplace { decode: Scalar, enums: Vec<String> },
    Struct { members: Vec<Member> },
    Array { elem: usize, length: u64 },
    Bitfield { ranges: Vec<BitRange> },
    Mapping { key: usize, value: usize },
    DynArray { elem: usize },
    Bytes { string: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Member {
    pub(crate) label: String,
    /// The slot relative to the start of the struct.
    pub(crate) slot: u64,
    pub(crate) offset: u8,
    pub(crate) ty: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BitRange {
    pub(crate) label: String,
    pub(crate) lo: u16,
    pub(crate) bits: u16,
    pub(crate) decode: Scalar,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) label: String,
    pub(crate) root: Root,
    /// `root` evaluated.
    pub(crate) slot: U256,
    pub(crate) offset: u8,
    /// The position of its type in the layout's places.
    pub(crate) place: usize,
    /// The file this entry was read from, which differs from the layout's own
    /// id after [`Layout::compose`].
    pub(crate) source: LayoutId,
    /// Whether the file gives a `baseSlotDerivation` for the entry.
    pub(crate) derived: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Binding {
    deployments: Option<Vec<(u64, Address)>>,
    factories: Option<Vec<(u64, Address)>>,
    code_hashes: Option<Vec<B256>>,
}

/// A valid EIP-8317 storage layout, pinned to `ethereum/EIPs@b02c5f5`.
///
/// [`Layout::parse`] is the only way in from bytes, so a value of this type
/// has passed every rule the EIP states about a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    id: LayoutId,
    /// The files the entries were read from, in the order they were joined.
    parts: Vec<LayoutId>,
    binding: Binding,
    pub(crate) entries: Vec<Entry>,
    pub(crate) places: Vec<Place>,
    plan: SearchPlan,
}

impl Layout {
    /// Parses and validates a layout file.
    pub fn parse(json: &[u8]) -> Result<Self, LayoutError> {
        let as_json = |error: serde_json::Error| LayoutError::Json(error.to_string());
        let Unique { value, twice } = serde_json::from_slice(json).map_err(as_json)?;
        if let Some(name) = twice {
            return Err(LayoutError::MemberTwice(name));
        }
        let id = LayoutId(keccak256(jcs::canonical(&value)));
        let file: RawFile = serde_json::from_value(value).map_err(as_json)?;

        let family = family(&file)?;
        let binding = binding(&file)?;
        let manual = file.compiler.language == "manual";
        let types = Types::build(&file.types, family, manual)?;

        let mut entries = Vec::with_capacity(file.storage.len());
        for raw in &file.storage {
            if entries.iter().any(|entry: &Entry| entry.label == raw.label) {
                return Err(entry_error(
                    &raw.label,
                    "the label is used twice, so a path cannot name one value",
                ));
            }
            entries.push(types.entry(raw, family, id)?);
        }
        let places = place::compile(&types.types, family);
        Self::build(id, vec![id], binding, entries, places).map_err(|clash| LayoutError::Overlap {
            first: clash.first,
            second: clash.second,
            slot: clash.slot,
        })
    }

    /// The last step of both ways in: refuses entries that share a byte, and
    /// compiles the search plan.
    fn build(
        id: LayoutId,
        parts: Vec<LayoutId>,
        binding: Binding,
        entries: Vec<Entry>,
        places: Vec<Place>,
    ) -> Result<Self, Clash> {
        check_overlap(&entries, &places)?;
        let plan = SearchPlan::compile(&entries, &places);
        Ok(Self {
            id,
            parts,
            binding,
            entries,
            places,
            plan,
        })
    }

    /// Where the layout's hashed storage starts, for a key search.
    pub fn search_plan(&self) -> &SearchPlan {
        &self.plan
    }

    /// The file's identity. For a layout joined by [`Layout::compose`] this is
    /// `keccak256` of the part ids in the order they were given.
    pub fn id(&self) -> LayoutId {
        self.id
    }

    /// Whether the file's `context` matches an account.
    ///
    /// `code_hash` is the `keccak256` of the account's code and `factory` is
    /// the factory that deployed it, each `None` when the caller has not
    /// established it. An unknown fact never satisfies a binding that asks for
    /// it.
    pub fn applies(
        &self,
        chain_id: u64,
        account: Address,
        code_hash: Option<B256>,
        factory: Option<Address>,
    ) -> bool {
        self.located(chain_id, account, factory)
            && self
                .code_hashes()
                .is_none_or(|hashes| code_hash.is_some_and(|hash| hashes.contains(&hash)))
    }

    /// The part of [`applies`](Self::applies) that needs no code: whether
    /// the `context` leaves out where an account is, or names it.
    pub fn located(&self, chain_id: u64, account: Address, factory: Option<Address>) -> bool {
        let binding = &self.binding;
        let by_address = binding
            .deployments
            .as_ref()
            .is_some_and(|list| list.contains(&(chain_id, account)));
        let by_factory = binding
            .factories
            .as_ref()
            .is_some_and(|list| factory.is_some_and(|factory| list.contains(&(chain_id, factory))));
        match (&binding.deployments, &binding.factories) {
            (None, None) => true,
            _ => by_address || by_factory,
        }
    }

    /// The code the file's `context` binds it to, when it names any.
    pub fn code_hashes(&self) -> Option<&[B256]> {
        self.binding.code_hashes.as_deref()
    }

    /// The files this layout's entries were read from: the file itself for a
    /// parsed layout, and every part in the order given for a layout joined
    /// by [`Layout::compose`].
    pub fn parts(&self) -> &[LayoutId] {
        &self.parts
    }

    /// The top-level labels of the file `part` whose slot is derived through
    /// a `baseSlotDerivation`. A compiler does not emit these entries.
    pub fn derived_entries(&self, part: LayoutId) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .filter(move |entry| entry.derived && entry.source == part)
            .map(|entry| entry.label.as_str())
    }

    /// The top-level labels, in the order of the file.
    pub fn labels(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.label.as_str())
    }

    /// The top-level labels that `other` does not put at the same place with
    /// the same values under the same names. A label it does not have is one
    /// of them. The names of types are not compared: no value is read or
    /// named by them.
    pub fn differing<'a>(&'a self, other: &'a Self) -> impl Iterator<Item = &'a str> {
        self.entries
            .iter()
            .filter(|entry| {
                !other.entries.iter().any(|twin| {
                    twin.label == entry.label
                        && twin.slot == entry.slot
                        && twin.offset == entry.offset
                        && place::same((&self.places, entry.place), (&other.places, twin.place))
                })
            })
            .map(|entry| entry.label.as_str())
    }

    /// Joins Layout Parts into the layout of one account, such as a proxy's
    /// own slots with the slots of its implementation.
    ///
    /// Two parts may state the same scalar at the same place under the same
    /// compiler family, and it is kept once. Any other shared byte is a
    /// [`Clash`], and one label for two different entries is refused, because
    /// names and evidence are kept by label. The result is bound to accounts
    /// as its first part is.
    pub fn compose(parts: &[LayoutPart<'_>]) -> Result<Self, ComposeError> {
        let first = parts.first().ok_or(ComposeError::NoParts)?;
        let mut ids = Vec::with_capacity(parts.len() * 32);
        let mut sources: Vec<LayoutId> = Vec::new();
        let mut entries: Vec<Entry> = Vec::new();
        let mut places: Vec<Place> = Vec::new();
        for part in parts {
            ids.extend_from_slice(part.layout.id.0.as_slice());
            for source in &part.layout.parts {
                if !sources.contains(source) {
                    sources.push(*source);
                }
            }
            let shift = places.len();
            places.extend(part.layout.places.iter().map(|place| place.shifted(shift)));
            for entry in &part.layout.entries {
                let mut entry = entry.clone();
                entry.place += shift;
                // A Vyper value explains its whole slot and a Solidity one
                // only its own bytes, so the same scalar under the two is two
                // places and never a restatement.
                let restated = entries.iter().any(|kept| {
                    kept.slot == entry.slot
                        && kept.offset == entry.offset
                        && places[kept.place].is_scalar()
                        && places[kept.place] == places[entry.place]
                });
                if restated {
                    continue;
                }
                if entries.iter().any(|kept| kept.label == entry.label) {
                    return Err(ComposeError::Label(entry.label));
                }
                entries.push(entry);
            }
        }
        Ok(Self::build(
            LayoutId(keccak256(&ids)),
            sources,
            first.layout.binding.clone(),
            entries,
            places,
        )?)
    }
}

fn check_overlap(entries: &[Entry], places: &[Place]) -> Result<(), Clash> {
    // (first slot, slot count, first byte, byte count) per entry.
    let spans: Vec<(U256, u128, u8, u8)> = entries
        .iter()
        .map(|entry| {
            let place = &places[entry.place];
            let (first, bytes) = match place.shares {
                Some(bytes) => (entry.offset, bytes),
                None => (0, 32),
            };
            (entry.slot, place.slots, first, bytes)
        })
        .collect();
    // Only a neighbour in slot order can share a slot, unless it is covered
    // by an earlier entry that runs longer, so the walk keeps every entry
    // that still reaches the current one.
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|position| (spans[*position].0, *position));
    let mut reaching: Vec<usize> = Vec::new();
    let mut clash: Option<(usize, usize, U256)> = None;
    for high in order {
        let b = spans[high];
        reaching.retain(|low| b.0 - spans[*low].0 < U256::from(spans[*low].1));
        for low in &reaching {
            let a = spans[*low];
            let shares_bytes = a.2 < b.2 + b.3 && b.2 < a.2 + a.3;
            if a.1 > 1 || b.1 > 1 || shares_bytes {
                // The pair a reader of the file meets first.
                let pair = (high.max(*low), high.min(*low), b.0);
                if clash.is_none_or(|kept| pair < kept) {
                    clash = Some(pair);
                }
            }
        }
        reaching.push(high);
    }
    match clash {
        None => Ok(()),
        Some((later, earlier, slot)) => Err(Clash {
            slot,
            first: entries[earlier].label.clone(),
            second: entries[later].label.clone(),
        }),
    }
}

fn type_error(name: &str, problem: impl Into<String>) -> LayoutError {
    LayoutError::Type {
        name: name.into(),
        problem: problem.into(),
    }
}

fn entry_error(label: &str, problem: impl Into<String>) -> LayoutError {
    LayoutError::Entry {
        label: label.into(),
        problem: problem.into(),
    }
}

fn family(file: &RawFile) -> Result<Family, LayoutError> {
    let compiler = &file.compiler;
    let version = || {
        compiler.version.as_deref().ok_or_else(|| {
            LayoutError::Compiler(format!("`version` is required for {}", compiler.language))
        })
    };
    match compiler.language.as_str() {
        "Solidity" => version().map(|_| Family::Solidity),
        "manual" => Ok(Family::Solidity),
        "Vyper" => {
            let version = version()?;
            let mut numbers = version
                .trim_start_matches('v')
                .split(|c: char| !c.is_ascii_digit())
                .map(u64::from_str);
            let mut next = || {
                numbers.next().and_then(Result::ok).ok_or_else(|| {
                    LayoutError::Compiler(format!(
                        "Vyper version `{version}` must start with major.minor.patch, which selects the slot formulas"
                    ))
                })
            };
            let triple = (next()?, next()?, next()?);
            Ok(if triple < (0, 2, 13) {
                Family::VyperLegacy
            } else {
                Family::Vyper
            })
        }
        other => Err(LayoutError::Compiler(format!(
            "`language` must be Solidity, Vyper or manual, found `{other}`"
        ))),
    }
}

fn binding(file: &RawFile) -> Result<Binding, LayoutError> {
    let context = &file.context;
    let deployments = |list: &[crate::file::RawDeployment], what: &str| {
        if list.is_empty() {
            return Err(LayoutError::Context(format!("`{what}` must not be empty")));
        }
        list.iter()
            .map(|deployment| {
                if deployment.chain_id == 0 {
                    return Err(LayoutError::Context(format!(
                        "`chainId` in `{what}` must be at least 1"
                    )));
                }
                let address = hex_exact::<20>(&deployment.address).ok_or_else(|| {
                    LayoutError::Context(format!(
                        "`address` in `{what}` must be 0x and 40 hex digits, found `{}`",
                        deployment.address
                    ))
                })?;
                Ok((deployment.chain_id, Address::from(address)))
            })
            .collect::<Result<Vec<_>, _>>()
    };
    if context
        .factory
        .as_ref()
        .is_some_and(|factory| factory.deploy_event.is_empty())
    {
        return Err(LayoutError::Context(
            "`factory.deployEvent` must name the event a deployment emits, found an empty string"
                .into(),
        ));
    }
    let binding = Binding {
        deployments: context
            .deployments
            .as_ref()
            .map(|list| deployments(list, "deployments"))
            .transpose()?,
        factories: context
            .factory
            .as_ref()
            .map(|factory| deployments(&factory.deployments, "factory.deployments"))
            .transpose()?,
        code_hashes: context
            .code_hashes
            .as_ref()
            .map(|hashes| {
                if hashes.is_empty() {
                    return Err(LayoutError::Context(
                        "`codeHashes` must not be empty".into(),
                    ));
                }
                hashes
                    .iter()
                    .map(|hash| {
                        hex_exact::<32>(hash).map(B256::from).ok_or_else(|| {
                            LayoutError::Context(format!(
                                "a code hash must be 0x and 64 hex digits, found `{hash}`"
                            ))
                        })
                    })
                    .collect()
            })
            .transpose()?,
    };
    if binding.deployments.is_none() && binding.factories.is_none() && binding.code_hashes.is_none()
    {
        return Err(LayoutError::Context(
            "at least one of `deployments`, `factory` and `codeHashes` is required".into(),
        ));
    }
    Ok(binding)
}

fn hex_exact<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digits = text.strip_prefix("0x")?;
    if digits.len() != 2 * N {
        return None;
    }
    let mut out = [0u8; N];
    alloy_primitives::hex::decode_to_slice(digits, &mut out).ok()?;
    Some(out)
}

/// A decimal string with no sign and no leading zero.
fn decimal(text: &str, allow_zero: bool) -> Option<U256> {
    let plain = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let canonical = text == "0" || !text.starts_with('0');
    if !plain || !canonical || (text == "0" && !allow_zero) {
        return None;
    }
    U256::from_str_radix(text, 10).ok()
}

fn check_label(label: &str) -> Result<(), String> {
    if label.is_empty() || label.contains('.') {
        return Err("a label must not be empty or contain `.`".into());
    }
    Ok(())
}

fn check_display(display: Option<&RawDisplay>) -> Result<(), String> {
    let Some(RawTemplate::Conditional(cases)) = display.and_then(|d| d.template.as_ref()) else {
        return Ok(());
    };
    cases
        .iter()
        .filter_map(|case| case.condition.as_ref())
        .try_for_each(check_logic)
}

/// The type table while it is being checked.
struct Types {
    /// Sorted, as the file's object is read.
    names: Vec<String>,
    types: Vec<Type>,
}

fn position(names: &[String], name: &str) -> Option<usize> {
    names
        .binary_search_by(|known| known.as_str().cmp(name))
        .ok()
}

impl Types {
    fn build(
        raw: &BTreeMap<String, RawType>,
        family: Family,
        manual: bool,
    ) -> Result<Self, LayoutError> {
        let names: Vec<String> = raw.keys().cloned().collect();
        let known = names.clone();
        let index = |name: &str, from: &str| {
            position(&known, name).ok_or_else(|| {
                type_error(
                    from,
                    format!("refers to `{name}`, which `types` does not define"),
                )
            })
        };

        // Scalars first: bit ranges and struct members read their sizes.
        let mut types: Vec<Type> = Vec::with_capacity(raw.len());
        for (name, ty) in raw {
            types.push(Self::shell(name, ty, family, manual, &index)?);
        }
        let mut table = Self { names, types };
        for (position, (name, ty)) in raw.iter().enumerate() {
            table.fill(position, name, ty, &index)?;
        }
        for position in 0..table.types.len() {
            table.check_finite(position, &mut vec![0u8; table.types.len()])?;
        }
        for position in 0..table.types.len() {
            table.check_size(position, family)?;
        }
        Ok(table)
    }

    /// Checks everything a type says about itself and builds it without the
    /// parts that read other types.
    fn shell(
        name: &str,
        raw: &RawType,
        family: Family,
        manual: bool,
        index: &impl Fn(&str, &str) -> Result<usize, LayoutError>,
    ) -> Result<Type, LayoutError> {
        let err = |problem: String| type_error(name, problem);
        let bytes = decimal(&raw.number_of_bytes, false)
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or_else(|| {
                err(format!(
                    "`numberOfBytes` must be a positive decimal string, found `{}`",
                    raw.number_of_bytes
                ))
            })?;

        // Each member is allowed for some encodings only.
        let allowed: &[&str] = match raw.encoding.as_str() {
            "inplace" => &["decodeAs", "enumValues"],
            "bytes" => &["decodeAs"],
            "inplace_struct" => &["members"],
            "inplace_array" => &["value", "length"],
            "bitfield" => &["bitranges"],
            "mapping" => &["key", "value"],
            "dynamic_array" => &["value"],
            other => return Err(err(format!("unknown encoding `{other}`"))),
        };
        let present = [
            ("decodeAs", raw.decode_as.is_some()),
            ("enumValues", raw.enum_values.is_some()),
            ("key", raw.key.is_some()),
            ("value", raw.value.is_some()),
            ("length", raw.length.is_some()),
            ("members", raw.members.is_some()),
            ("bitranges", raw.bitranges.is_some()),
        ];
        for (member, is_present) in present {
            let wanted = allowed.contains(&member) && member != "enumValues";
            if is_present && !allowed.contains(&member) {
                return Err(err(format!(
                    "`{member}` is not allowed with encoding `{}`",
                    raw.encoding
                )));
            }
            if wanted && !is_present {
                return Err(err(format!(
                    "`{member}` is required with encoding `{}`",
                    raw.encoding
                )));
            }
        }
        if manual
            && !matches!(
                raw.encoding.as_str(),
                "inplace" | "inplace_struct" | "bitfield"
            )
        {
            return Err(err(format!(
                "a `manual` file defines no slot formulas, so encoding `{}` cannot be used",
                raw.encoding
            )));
        }
        let whole_slots = || {
            if bytes % 32 == 0 {
                Ok(())
            } else {
                Err(err(format!(
                    "`numberOfBytes` of a {} must be a multiple of 32, found {bytes}",
                    raw.encoding
                )))
            }
        };

        // A mapping in every language, and a Solidity `string`, `bytes` or
        // dynamic array, keeps one slot where it is declared and everything
        // else behind a hash. A smaller size would let an array pack several
        // of these one-slot heads into the same slot.
        let one_slot = || {
            if bytes == 32 {
                Ok(())
            } else {
                Err(err(format!(
                    "a {} keeps one slot where it is declared, so `numberOfBytes` is 32, found {bytes}",
                    raw.encoding
                )))
            }
        };

        let decode_as = raw.decode_as.as_deref().unwrap_or_default();
        let kind = match raw.encoding.as_str() {
            "inplace" => {
                let (decode, sizes) = match decode_as {
                    "uint" => (Scalar::Uint, 1..=32),
                    "int" => (Scalar::Int, 1..=32),
                    "bytes" => (Scalar::Bytes, 1..=32),
                    "address" => (Scalar::Address, 20..=20),
                    "bool" => (Scalar::Bool, 1..=1),
                    other => {
                        return Err(err(format!(
                            "`decodeAs` of an inplace type must be uint, int, address, bool or bytes, found `{other}`"
                        )));
                    }
                };
                if !sizes.contains(&bytes) {
                    return Err(err(format!(
                        "`numberOfBytes` of a `{decode_as}` must be in {sizes:?}, found {bytes}"
                    )));
                }
                let enums = raw.enum_values.clone().unwrap_or_default();
                if raw.enum_values.is_some() {
                    if decode != Scalar::Uint {
                        return Err(err("`enumValues` needs `decodeAs` uint".into()));
                    }
                    if enums.is_empty() {
                        return Err(err("`enumValues` must not be empty".into()));
                    }
                    if (1..enums.len()).any(|i| enums[..i].contains(&enums[i])) {
                        return Err(err("`enumValues` must not repeat a name".into()));
                    }
                }
                Kind::Inplace { decode, enums }
            }
            "bytes" => {
                if family == Family::Solidity {
                    one_slot()?;
                }
                match decode_as {
                    "string" => Kind::Bytes { string: true },
                    "bytes" => Kind::Bytes { string: false },
                    other => {
                        return Err(err(format!(
                            "`decodeAs` of a bytes type must be string or bytes, found `{other}`"
                        )));
                    }
                }
            }
            "inplace_struct" => {
                whole_slots()?;
                Kind::Struct {
                    members: Vec::new(),
                }
            }
            "inplace_array" => {
                whole_slots()?;
                let length = raw.length.unwrap_or_default();
                if length == 0 {
                    return Err(err("`length` must be at least 1".into()));
                }
                Kind::Array {
                    elem: index(raw.value.as_deref().unwrap_or_default(), name)?,
                    length,
                }
            }
            "bitfield" => {
                if bytes > 32 {
                    return Err(err(format!(
                        "a bitfield is read from one slot, so `numberOfBytes` is at most 32, found {bytes}"
                    )));
                }
                Kind::Bitfield { ranges: Vec::new() }
            }
            "mapping" => {
                one_slot()?;
                Kind::Mapping {
                    key: index(raw.key.as_deref().unwrap_or_default(), name)?,
                    value: index(raw.value.as_deref().unwrap_or_default(), name)?,
                }
            }
            _ => {
                if family == Family::VyperLegacy {
                    return Err(err("Vyper before 0.2.13 has no dynamic arrays".into()));
                }
                // Vyper stores the length and then the data, in place.
                if family == Family::Solidity {
                    one_slot()?;
                } else {
                    whole_slots()?;
                }
                Kind::DynArray {
                    elem: index(raw.value.as_deref().unwrap_or_default(), name)?,
                }
            }
        };
        if family == Family::VyperLegacy
            && matches!(
                kind,
                Kind::Struct { .. } | Kind::Array { .. } | Kind::Bytes { .. }
            )
            && bytes != 32
        {
            return Err(err(format!(
                "before Vyper 0.2.13 a {} takes one slot where it is declared, so `numberOfBytes` is 32, found {bytes}",
                raw.encoding
            )));
        }
        if family == Family::Vyper && matches!(kind, Kind::Bytes { .. }) && bytes % 32 != 0 {
            return Err(err(format!(
                "a Vyper bytes type holds a length slot and whole data slots, so `numberOfBytes` is a multiple of 32, found {bytes}"
            )));
        }
        Ok(Type { bytes, kind })
    }

    /// Fills in the parts of a type that read other types: struct members,
    /// bit ranges and the mapping key.
    fn fill(
        &mut self,
        position: usize,
        name: &str,
        raw: &RawType,
        index: &impl Fn(&str, &str) -> Result<usize, LayoutError>,
    ) -> Result<(), LayoutError> {
        let err = |problem: String| type_error(name, problem);
        let bytes = self.types[position].bytes;
        match &self.types[position].kind {
            Kind::Mapping { key, .. }
                if !matches!(
                    self.types[*key].kind,
                    Kind::Inplace { .. } | Kind::Bytes { .. }
                ) =>
            {
                return Err(err(format!(
                    "a mapping key must be a value type, a string or bytes, and `{}` is neither",
                    self.names[*key]
                )));
            }
            Kind::Mapping { .. } => {}
            Kind::Struct { .. } => {
                let mut members: Vec<Member> = Vec::new();
                for raw_member in raw.members.as_deref().unwrap_or_default() {
                    let label = &raw_member.label;
                    check_label(label)
                        .map_err(|problem| err(format!("member `{label}`: {problem}")))?;
                    if members.iter().any(|member| member.label == *label) {
                        return Err(err(format!("member label `{label}` is used twice")));
                    }
                    if raw_member.derivation.is_some() {
                        return Err(err(format!(
                            "member `{label}`: a struct member sits at its struct's slot plus its own, so it cannot carry `baseSlotDerivation`"
                        )));
                    }
                    check_display(raw_member.display.as_ref())
                        .map_err(|problem| err(format!("member `{label}`: {problem}")))?;
                    let slot = raw_member
                        .slot
                        .as_deref()
                        .and_then(|slot| decimal(slot, true))
                        .and_then(|slot| u64::try_from(slot).ok())
                        .ok_or_else(|| {
                            err(format!("member `{label}`: `slot` must be a decimal string that fits the struct"))
                        })?;
                    let ty = index(&raw_member.ty, name)?;
                    let offset = self
                        .packing(ty, raw_member.offset)
                        .map_err(|problem| err(format!("member `{label}`: {problem}")))?;
                    members.push(Member {
                        label: label.clone(),
                        slot,
                        offset,
                        ty,
                    });
                }
                self.types[position].kind = Kind::Struct { members };
            }
            Kind::Bitfield { .. } => {
                let raw_ranges = raw.bitranges.as_deref().unwrap_or_default();
                if raw_ranges.is_empty() {
                    return Err(err("`bitranges` must not be empty".into()));
                }
                let mut ranges: Vec<BitRange> = Vec::new();
                for raw_range in raw_ranges {
                    let range =
                        self.bit_range(raw_range, bytes, index, name)
                            .map_err(|problem| match problem {
                                RangeError::Rule(problem) => {
                                    err(format!("bit range `{}`: {problem}", raw_range.label))
                                }
                                RangeError::Layout(error) => error,
                            })?;
                    for kept in &ranges {
                        if kept.label == range.label {
                            return Err(err(format!(
                                "bit range label `{}` is used twice",
                                range.label
                            )));
                        }
                        if kept.lo < range.lo + range.bits && range.lo < kept.lo + kept.bits {
                            return Err(err(format!(
                                "bit ranges `{}` and `{}` overlap",
                                kept.label, range.label
                            )));
                        }
                    }
                    ranges.push(range);
                }
                ranges.sort_by_key(|range| range.lo);
                self.types[position].kind = Kind::Bitfield { ranges };
            }
            _ => {}
        }
        Ok(())
    }

    fn bit_range(
        &self,
        raw: &RawBitRange,
        bytes: u64,
        index: &impl Fn(&str, &str) -> Result<usize, LayoutError>,
        name: &str,
    ) -> Result<BitRange, RangeError> {
        check_label(&raw.label).map_err(RangeError::Rule)?;
        check_display(raw.display.as_ref()).map_err(RangeError::Rule)?;
        let width = bytes * 8;
        let within = |bit: u64| {
            if bit < width {
                Ok(bit as u16)
            } else {
                Err(RangeError::Rule(format!(
                    "bit {bit} is outside a value of {width} bits"
                )))
            }
        };
        let ty = index(&raw.ty, name).map_err(RangeError::Layout)?;
        let Kind::Inplace { decode, .. } = self.types[ty].kind else {
            return Err(RangeError::Rule(format!(
                "its type `{}` must be an inplace type",
                raw.ty
            )));
        };
        match (raw.bit, raw.bits.as_deref()) {
            (Some(bit), None) => {
                if decode != Scalar::Bool {
                    return Err(RangeError::Rule(
                        "a single `bit` must decode as bool".into(),
                    ));
                }
                Ok(BitRange {
                    label: raw.label.clone(),
                    lo: within(bit)?,
                    bits: 1,
                    decode,
                })
            }
            (None, Some(&[hi, lo])) => {
                if !matches!(decode, Scalar::Uint | Scalar::Int) {
                    return Err(RangeError::Rule("`bits` must decode as uint or int".into()));
                }
                if hi <= lo {
                    return Err(RangeError::Rule(format!(
                        "`bits` is [hi, lo] with hi above lo, found [{hi}, {lo}]"
                    )));
                }
                Ok(BitRange {
                    label: raw.label.clone(),
                    lo: within(lo)?,
                    bits: within(hi)? - lo as u16 + 1,
                    decode,
                })
            }
            (None, Some(_)) => Err(RangeError::Rule("`bits` must hold two indices".into())),
            _ => Err(RangeError::Rule(
                "exactly one of `bit` and `bits` is required".into(),
            )),
        }
    }

    /// The byte offset of a value of type `ty`, checked against its size.
    fn packing(&self, ty: usize, offset: Option<u64>) -> Result<u8, String> {
        let offset = offset.unwrap_or(0);
        let ty = &self.types[ty];
        // `offset` is whatever number the file gives, so the sum is checked.
        let fits = match ty.kind {
            Kind::Inplace { .. } | Kind::Bitfield { .. } => {
                offset.checked_add(ty.bytes).is_some_and(|end| end <= 32)
            }
            _ => offset == 0,
        };
        if !fits {
            return Err(format!(
                "`offset` {offset} does not fit a value of {} bytes, which must stay inside its first slot",
                ty.bytes
            ));
        }
        Ok(offset as u8)
    }

    /// Refuses a type that holds itself in place, which has no size.
    fn check_finite(&self, ty: usize, state: &mut [u8]) -> Result<(), LayoutError> {
        match state[ty] {
            1 => {
                return Err(type_error(
                    &self.names[ty],
                    "the type holds itself in place, so it has no size",
                ));
            }
            2 => return Ok(()),
            _ => {}
        }
        state[ty] = 1;
        match &self.types[ty].kind {
            Kind::Struct { members } => {
                for member in members {
                    self.check_finite(member.ty, state)?;
                }
            }
            Kind::Array { elem, .. } => self.check_finite(*elem, state)?,
            _ => {}
        }
        state[ty] = 2;
        Ok(())
    }

    /// Checks the sizes the EIP fixes: an array's `numberOfBytes` and the room
    /// a struct gives its members.
    fn check_size(&self, position: usize, family: Family) -> Result<(), LayoutError> {
        let name = &self.names[position];
        let ty = &self.types[position];
        match &ty.kind {
            Kind::Array { elem, length } if family != Family::VyperLegacy => {
                let elem_bytes = self.types[*elem].bytes;
                let slots = Stride::of(elem_bytes, family).span(*length);
                if slots.checked_mul(32) != Some(u128::from(ty.bytes)) {
                    return Err(type_error(
                        name,
                        format!(
                            "`numberOfBytes` must be 32 times the {slots} slots that {length} elements of {elem_bytes} bytes take, found {}",
                            ty.bytes
                        ),
                    ));
                }
            }
            Kind::Struct { members } => {
                let room = u128::from(ty.bytes / 32);
                for (position, member) in members.iter().enumerate() {
                    let size = slots_of(&self.types[member.ty], family);
                    // Before Vyper 0.2.13 a member's slot is its position, and
                    // the struct itself reports one slot.
                    if family != Family::VyperLegacy && u128::from(member.slot) + size > room {
                        return Err(type_error(
                            name,
                            format!(
                                "member `{}` ends past the struct's {room} slots",
                                member.label
                            ),
                        ));
                    }
                    if family != Family::Solidity && member.offset != 0 {
                        return Err(type_error(
                            name,
                            format!(
                                "member `{}`: Vyper never packs, so `offset` must be 0",
                                member.label
                            ),
                        ));
                    }
                    for other in &members[..position] {
                        let other_size = slots_of(&self.types[other.ty], family);
                        let (low, low_size, high) = if other.slot <= member.slot {
                            (other, other_size, member)
                        } else {
                            (member, size, other)
                        };
                        if u128::from(high.slot - low.slot) >= low_size {
                            continue;
                        }
                        let packed = |m: &Member| {
                            matches!(
                                self.types[m.ty].kind,
                                Kind::Inplace { .. } | Kind::Bitfield { .. }
                            )
                        };
                        let end = |m: &Member| u64::from(m.offset) + self.types[m.ty].bytes;
                        let disjoint = packed(low)
                            && packed(high)
                            && (end(low) <= u64::from(high.offset)
                                || end(high) <= u64::from(low.offset));
                        if !disjoint {
                            return Err(type_error(
                                name,
                                format!("members `{}` and `{}` overlap", other.label, member.label),
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn entry(
        &self,
        raw: &RawEntry,
        family: Family,
        source: LayoutId,
    ) -> Result<Entry, LayoutError> {
        let label = raw.label.as_str();
        let err = |problem: String| entry_error(label, problem);
        check_label(label).map_err(&err)?;
        check_display(raw.display.as_ref()).map_err(&err)?;
        let ty = position(&self.names, &raw.ty).ok_or_else(|| {
            err(format!(
                "refers to type `{}`, which `types` does not define",
                raw.ty
            ))
        })?;
        let offset = self.packing(ty, raw.offset).map_err(&err)?;
        if family != Family::Solidity && offset != 0 {
            return Err(err("Vyper never packs, so `offset` must be 0".into()));
        }

        let slot = raw
            .slot
            .as_deref()
            .map(|slot| {
                decimal(slot, true).ok_or_else(|| {
                    err(format!(
                        "`slot` must be a decimal string below 2^256, found `{slot}`"
                    ))
                })
            })
            .transpose()?;
        let scheme = raw.derivation.as_ref().map(|d| d.scheme.as_str());
        let root = match (scheme, raw.derivation.as_ref()) {
            (None, _) | (Some("custom"), _) => {
                if let Some(derivation) = &raw.derivation
                    && (derivation.role.is_some() || derivation.namespace_id.is_some())
                {
                    return Err(err(
                        "the `custom` scheme takes neither `role` nor `namespaceId`".into(),
                    ));
                }
                Root::Slot(slot.ok_or_else(|| err("`slot` is required".into()))?)
            }
            (Some(scheme @ ("erc1967" | "erc7201" | "keccak256")), Some(derivation)) => {
                if slot.is_some() {
                    return Err(err(format!(
                        "`slot` must be omitted with the `{scheme}` scheme, which computes it"
                    )));
                }
                let namespace = |allowed: fn(char) -> bool, rule: &str| {
                    if derivation.role.is_some() {
                        return Err(err(format!("the `{scheme}` scheme takes no `role`")));
                    }
                    match derivation.namespace_id.as_deref() {
                        Some(id) if !id.is_empty() && id.chars().all(allowed) => Ok(id.to_string()),
                        Some(id) => Err(err(format!("`namespaceId` {rule}, found `{id}`"))),
                        None => Err(err(format!("the `{scheme}` scheme needs `namespaceId`"))),
                    }
                };
                match scheme {
                    "erc1967" => {
                        if derivation.namespace_id.is_some() {
                            return Err(err("the `erc1967` scheme takes no `namespaceId`".into()));
                        }
                        let named = derivation.role.as_deref();
                        let role = Erc1967Role::ALL
                            .into_iter()
                            .find(|role| named == Some(role.name()))
                            .ok_or_else(|| {
                                err(format!(
                                    "`role` must be implementation, admin or beacon, found `{}`",
                                    named.unwrap_or_default()
                                ))
                            })?;
                        let address_sized = self.types[ty].bytes == 20
                            && matches!(self.types[ty].kind, Kind::Inplace { .. });
                        if !address_sized {
                            return Err(err(
                                "an ERC-1967 slot holds an address, so its type must be inplace with 20 bytes".into(),
                            ));
                        }
                        Root::Erc1967(role)
                    }
                    "erc7201" => Root::Erc7201(namespace(
                        |c| !c.is_whitespace() && c != '\u{feff}',
                        "must not contain whitespace",
                    )?),
                    _ => Root::Keccak(namespace(
                        |c| (' '..='~').contains(&c),
                        "must be printable ASCII",
                    )?),
                }
            }
            (Some(other), _) => {
                return Err(err(format!(
                    "`scheme` must be erc1967, erc7201, keccak256 or custom, found `{other}`"
                )));
            }
        };
        let slot = root.eval();
        if U256::MAX - slot < U256::from(slots_of(&self.types[ty], family) - 1) {
            return Err(err("the entry runs past the last storage slot".into()));
        }
        Ok(Entry {
            label: label.to_string(),
            root,
            slot,
            offset,
            place: ty,
            source,
            derived: raw.derivation.is_some(),
        })
    }
}

enum RangeError {
    Rule(String),
    Layout(LayoutError),
}

impl Entry {
    /// The Slot Path of the entry's first slot.
    pub(crate) fn path(&self) -> SlotPath {
        SlotPath::at(self.root.clone())
    }
}
