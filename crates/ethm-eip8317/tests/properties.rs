//! P4 and P6 over generated layouts in all three formula families.
//!
//! The generator is seeded, so a failure prints the seed that replays it.

mod common;

use alloy_primitives::U256;
use common::Rng;
use ethm_eip8317::{EntryPath, Layout};
use serde_json::{Map, Value, json};

const FAMILIES: [(&str, &str); 3] = [
    ("Solidity", "0.8.24"),
    ("Vyper", "0.3.10"),
    ("Vyper", "0.2.12"),
];

#[derive(Clone, Copy, PartialEq)]
enum Family {
    Solidity,
    Vyper,
    Legacy,
}

/// A generated type: its id in `types`, its size, and how to reach an
/// innermost value inside it.
#[derive(Clone)]
struct Made {
    id: String,
    bytes: u64,
    /// Slots the type takes where it is declared.
    slots: u64,
    /// Whether it can share a slot.
    small: bool,
    shape: Shape,
}

#[derive(Clone)]
enum Shape {
    Leaf,
    Bitfield(Vec<String>),
    Struct(Vec<(String, Made)>),
    Array(Box<Made>, u64),
    DynArray(Box<Made>),
    Mapping(Key, Box<Made>),
}

#[derive(Clone, Copy)]
enum Key {
    Uint(u64),
    Text,
}

struct Gen {
    rng: Rng,
    family: Family,
    types: Map<String, Value>,
    made: u32,
}

impl Gen {
    fn fresh(&mut self, kind: &str) -> String {
        self.made += 1;
        format!("t_{kind}{}", self.made)
    }

    fn scalar(&mut self) -> Made {
        let (decode, bytes) = match self.rng.below(5) {
            0 => ("address", 20),
            1 => ("bool", 1),
            2 => ("int", 1 + self.rng.below(32)),
            3 => ("bytes", 1 + self.rng.below(32)),
            _ => ("uint", 1 + self.rng.below(32)),
        };
        let id = format!("t_{decode}{bytes}");
        self.types.insert(
            id.clone(),
            json!({ "encoding": "inplace", "decodeAs": decode, "label": id, "numberOfBytes": bytes.to_string() }),
        );
        Made {
            id,
            bytes,
            slots: 1,
            small: true,
            shape: Shape::Leaf,
        }
    }

    fn uint(&mut self, bytes: u64) -> String {
        let id = format!("t_uint{bytes}");
        self.types.insert(
            id.clone(),
            json!({ "encoding": "inplace", "decodeAs": "uint", "label": id, "numberOfBytes": bytes.to_string() }),
        );
        id
    }

    fn text(&mut self) -> Made {
        // A Vyper String[64]: a length slot and two data slots, in place.
        let (bytes, slots) = match self.family {
            Family::Solidity => (32, 1),
            Family::Vyper => (96, 3),
            // Before 0.2.13 the EIP fixes the size of every hashed type at 32.
            Family::Legacy => (32, 1),
        };
        let id = "t_string".to_string();
        self.types.insert(
            id.clone(),
            json!({ "encoding": "bytes", "decodeAs": "string", "label": "string", "numberOfBytes": bytes.to_string() }),
        );
        Made {
            id,
            bytes,
            slots,
            small: false,
            shape: Shape::Leaf,
        }
    }

    fn bitfield(&mut self) -> Made {
        let bytes = 1 + self.rng.below(32);
        let width = bytes * 8;
        let uint = self.uint(32);
        let mut ranges = Vec::new();
        let mut labels = Vec::new();
        let mut lo = 0;
        while lo + 2 <= width && ranges.len() < 4 {
            let size = 2 + self.rng.below((width - lo - 1).min(40));
            let label = format!("r{}", ranges.len());
            ranges.push(json!({ "label": label, "bits": [lo + size - 1, lo], "type": uint }));
            labels.push(label);
            lo += size + self.rng.below(3);
        }
        let id = self.fresh("bitfield");
        self.types.insert(
            id.clone(),
            json!({ "encoding": "bitfield", "label": id, "numberOfBytes": bytes.to_string(), "bitranges": ranges }),
        );
        Made {
            id,
            bytes,
            slots: 1,
            small: true,
            shape: Shape::Bitfield(labels),
        }
    }

    fn any(&mut self, depth: u32) -> Made {
        let pick = if depth == 0 {
            self.rng.below(3)
        } else {
            self.rng.below(8)
        };
        match pick {
            0 | 1 => self.scalar(),
            2 if self.family == Family::Solidity => self.bitfield(),
            2 => self.text(),
            3 => self.structure(depth - 1),
            4 => self.array(depth - 1),
            5 if self.family != Family::Legacy => self.dyn_array(depth - 1),
            5 => self.scalar(),
            _ => self.mapping(depth - 1),
        }
    }

    fn structure(&mut self, depth: u32) -> Made {
        let count = 1 + self.rng.below(4);
        let mut members = Vec::new();
        let mut raw = Vec::new();
        let (mut slot, mut offset) = (0u64, 0u64);
        for position in 0..count {
            let member = self.any(depth);
            let packs = self.family == Family::Solidity && member.small;
            if !packs || offset + member.bytes > 32 {
                if offset > 0 {
                    slot += 1;
                }
                offset = 0;
            }
            let label = format!("m{position}");
            let mut entry = json!({ "label": label, "slot": slot.to_string(), "type": member.id });
            if offset > 0 {
                entry["offset"] = json!(offset);
            }
            raw.push(entry);
            if packs {
                offset += member.bytes;
            } else {
                slot += member.slots;
            }
            members.push((label, member));
        }
        if offset > 0 {
            slot += 1;
        }
        let id = self.fresh("struct");
        let slots = if self.family == Family::Legacy {
            1
        } else {
            slot
        };
        self.types.insert(
            id.clone(),
            json!({ "encoding": "inplace_struct", "label": id, "numberOfBytes": (slots * 32).to_string(), "members": raw }),
        );
        Made {
            id,
            bytes: slots * 32,
            slots,
            small: false,
            shape: Shape::Struct(members),
        }
    }

    /// Slots of `length` elements, under the family's own rule.
    fn span(&self, elem: &Made, length: u64) -> u64 {
        match self.family {
            Family::Solidity if elem.bytes <= 32 => length.div_ceil(32 / elem.bytes),
            Family::Legacy => length,
            _ => length * elem.bytes.div_ceil(32),
        }
    }

    fn array(&mut self, depth: u32) -> Made {
        let elem = self.any(depth);
        let length = 1 + self.rng.below(40);
        let slots = if self.family == Family::Legacy {
            1
        } else {
            self.span(&elem, length)
        };
        let id = self.fresh("array");
        self.types.insert(
            id.clone(),
            json!({ "encoding": "inplace_array", "value": elem.id, "length": length, "label": id, "numberOfBytes": (slots * 32).to_string() }),
        );
        Made {
            id,
            bytes: slots * 32,
            slots,
            small: false,
            shape: Shape::Array(Box::new(elem), length),
        }
    }

    fn dyn_array(&mut self, depth: u32) -> Made {
        let elem = self.any(depth);
        let (bytes, slots) = match self.family {
            Family::Solidity => (32, 1),
            // A Vyper DynArray[T, 8]: the length and then eight elements.
            _ => {
                let slots = 1 + self.span(&elem, 8);
                (slots * 32, slots)
            }
        };
        let id = self.fresh("dyn");
        self.types.insert(
            id.clone(),
            json!({ "encoding": "dynamic_array", "value": elem.id, "label": id, "numberOfBytes": bytes.to_string() }),
        );
        Made {
            id,
            bytes,
            slots,
            small: false,
            shape: Shape::DynArray(Box::new(elem)),
        }
    }

    fn mapping(&mut self, depth: u32) -> Made {
        let (key, key_id) = if self.rng.below(4) == 0 {
            (Key::Text, self.text().id)
        } else {
            let bytes = 1 + self.rng.below(32);
            (Key::Uint(bytes), self.uint(bytes))
        };
        let value = self.any(depth);
        let id = self.fresh("mapping");
        self.types.insert(
            id.clone(),
            json!({ "encoding": "mapping", "key": key_id, "value": value.id, "label": id, "numberOfBytes": "32" }),
        );
        Made {
            id,
            bytes: 32,
            slots: 1,
            small: false,
            shape: Shape::Mapping(key, Box::new(value)),
        }
    }

    /// Walks down to one innermost value, adding the labels, keys and
    /// indices that select it.
    fn descend(&mut self, made: &Made, mut name: EntryPath) -> EntryPath {
        match &made.shape {
            Shape::Leaf => name,
            Shape::Bitfield(labels) => {
                let label = &labels[self.rng.below(labels.len() as u64) as usize];
                name.labels.push(label.clone());
                name
            }
            Shape::Struct(members) => {
                let (label, member) = &members[self.rng.below(members.len() as u64) as usize];
                name.labels.push(label.clone());
                self.descend(member, name)
            }
            Shape::Array(elem, length) => {
                let index = self.rng.below(*length);
                self.descend(elem, name.index(index))
            }
            Shape::DynArray(elem) => {
                let limit = if self.family == Family::Solidity {
                    1 << 40
                } else {
                    8
                };
                let index = self.rng.below(limit);
                self.descend(elem, name.index(index))
            }
            Shape::Mapping(key, value) => {
                let name = match key {
                    Key::Uint(bytes) => {
                        let word = self.rng.word() >> (256 - 8 * *bytes as usize);
                        name.word_key(word)
                    }
                    Key::Text => {
                        let length = self.rng.below(70) as usize;
                        name.key(
                            (0..length)
                                .map(|_| self.rng.next() as u8)
                                .collect::<Vec<u8>>(),
                        )
                    }
                };
                self.descend(value, name)
            }
        }
    }
}

struct Case {
    layout: Layout,
    entries: Vec<(String, Made)>,
    generator: Gen,
}

fn generate(seed: u64, family: usize) -> Case {
    let (language, version) = FAMILIES[family];
    let mut generator = Gen {
        rng: Rng(seed | 1),
        family: [Family::Solidity, Family::Vyper, Family::Legacy][family],
        types: Map::new(),
        made: 0,
    };
    let mut storage = Vec::new();
    let mut entries = Vec::new();
    let mut slot = 0u64;
    for position in 0..(2 + generator.rng.below(5)) {
        let made = generator.any(3);
        let label = format!("e{position}");
        storage.push(json!({ "label": label, "slot": slot.to_string(), "type": made.id }));
        slot += made.slots + generator.rng.below(3);
        entries.push((label, made));
    }
    let file = json!({
        "compiler": { "language": language, "version": version },
        "context": { "codeHashes": ["0x00000000000000000000000000000000000000000000000000000000000000aa"] },
        "storage": storage,
        "types": generator.types.clone(),
    });
    let layout = Layout::parse(&serde_json::to_vec(&file).unwrap())
        .unwrap_or_else(|error| panic!("seed {seed} family {language} {version}: {error}\n{file}"));
    Case {
        layout,
        entries,
        generator,
    }
}

/// P4: for generated layouts in all three formula families, `slot_of` then
/// `locate` returns the entry.
#[test]
fn p4_slot_of_then_locate_returns_the_entry() {
    let mut checked = 0;
    for family in 0..3 {
        for seed in 1..=400u64 {
            let Case {
                layout,
                entries,
                mut generator,
            } = generate(seed * 7919, family);
            for (label, made) in &entries {
                for _ in 0..4 {
                    let name = generator.descend(made, EntryPath::named(label));
                    let path = layout.slot_of(&name).unwrap_or_else(|error| {
                        panic!("seed {seed} family {family} {name:?}: {error}")
                    });
                    let located = layout.locate(path.eval(), Some(&path));
                    let found = located.hits.iter().any(|hit| {
                        hit.entry == name.labels[0]
                            && hit.labels[..] == name.labels[1..]
                            && hit.indices == name.indices
                            && hit.keys.len() == name.keys.len()
                    });
                    assert!(
                        found,
                        "seed {seed} family {family}: {name:?} is not at {path:?}: {located:?}"
                    );
                    assert_eq!(located.path.as_ref(), Some(&path));
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 10_000, "only {checked} names checked");
}

/// P6: explained and unexplained bits together equal the changed bits, with
/// no bit in two classes.
#[test]
fn p6_explained_and_unexplained_bits_partition_the_changed_bits() {
    let mut checked = 0;
    for family in 0..3 {
        for seed in 1..=300u64 {
            let Case {
                layout,
                entries,
                mut generator,
            } = generate(seed * 104_729, family);
            for (label, made) in &entries {
                let name = generator.descend(made, EntryPath::named(label));
                let path = layout.slot_of(&name).unwrap();
                let located = layout.locate(path.eval(), Some(&path));
                for round in 0..6 {
                    let new = generator.rng.word() >> (generator.rng.below(4) * 64) as usize;
                    let old = match round % 3 {
                        0 => None,
                        1 => Some(U256::ZERO),
                        _ => Some(generator.rng.word()),
                    };
                    let decoded = layout.decode(&located, new, old);
                    let changed = old.map_or(new, |old| old ^ new);
                    let (e, u, d) = (
                        decoded.explained,
                        decoded.unexplained,
                        decoded.double_explained,
                    );

                    assert_eq!(e | u | d, changed, "seed {seed} family {family} {name:?}");
                    assert_eq!(e & u, U256::ZERO);
                    assert_eq!(e & d, U256::ZERO);
                    assert_eq!(u & d, U256::ZERO);
                    // One layout never explains a bit twice.
                    assert_eq!(d, U256::ZERO, "seed {seed} family {family} {name:?}");
                    // Decoding is a function of its inputs.
                    assert_eq!(decoded, layout.decode(&located, new, old));
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 10_000, "only {checked} writes checked");
}
