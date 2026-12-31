//! The labels a Layout File declares, for whoever judges them.
//!
//! No slot needs them, so a [`Layout`] does not keep them, and a wallet that
//! only parses does not carry the code that reads them.

use alloc::{
    string::{String, ToString},
    vec::Vec,
};

use crate::{
    file::{RawFile, RawType},
    layout::{Layout, LayoutError},
};

/// A label a Layout File declares, of an entry, a struct member or a bit
/// range, and how much it says of what is under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    /// The label.
    pub label: String,
    /// Whether what is under it has labels of its own: a struct or a bitfield.
    pub has_parts: bool,
    /// How many plain numbers or raw bytes it covers with no other label: the
    /// elements of a fixed array, and 1 for a value alone. 0 when what is
    /// under it is anything else.
    pub plain: u64,
}

impl Layout {
    /// [`parse`](Self::parse), with every label the file declares: those of
    /// its entries in the order of the file, then those inside its types.
    pub fn parse_declared(json: &[u8]) -> Result<(Self, Vec<Declared>), LayoutError> {
        let layout = Self::parse(json)?;
        let file: RawFile =
            serde_json::from_slice(json).map_err(|error| LayoutError::Json(error.to_string()))?;
        Ok((layout, file.declared()))
    }
}

impl RawFile {
    /// Every label, those of the entries first. The file is a valid one, so
    /// its types are all there and no array holds itself.
    fn declared(&self) -> Vec<Declared> {
        let entries = self.storage.iter().map(|entry| (&entry.label, &entry.ty));
        let parts = self.types.values().flat_map(|ty| {
            let members = ty.members.iter().flatten();
            let ranges = ty.bitranges.iter().flatten();
            members
                .map(|member| (&member.label, &member.ty))
                .chain(ranges.map(|range| (&range.label, &range.ty)))
        });
        entries
            .chain(parts)
            .map(|(label, ty)| {
                let ty = self.types.get(ty);
                Declared {
                    label: label.clone(),
                    has_parts: ty.is_some_and(|ty| ty.members.is_some() || ty.bitranges.is_some()),
                    plain: ty.map_or(0, |ty| self.plain(ty)),
                }
            })
            .collect()
    }

    /// See [`Declared::plain`]. An array of arrays is as long as all of them.
    fn plain<'a>(&'a self, mut ty: &'a RawType) -> u64 {
        let mut elements = 1u64;
        while let Some(length) = ty.length {
            elements = elements.saturating_mul(length);
            let Some(of) = ty.value.as_ref().and_then(|of| self.types.get(of)) else {
                return 0;
            };
            ty = of;
        }
        match ty.decode_as.as_deref() {
            Some("uint" | "int" | "bytes") => elements,
            _ => 0,
        }
    }
}
