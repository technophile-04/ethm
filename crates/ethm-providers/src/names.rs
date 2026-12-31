//! Names for addresses, and addresses for names.

mod ccip;
mod ens;
mod labels;

use alloy_primitives::Address;

pub use ens::{EnsUniversal, UNIVERSAL_RESOLVER};
pub use labels::{Label, LabelKind, Labels, LabelsError};

use crate::{ProviderError, answers::BlockRef};

/// An address that a name stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// The name as it was looked up.
    pub name: String,
    /// The address.
    pub address: Address,
    /// Who says so.
    pub by: ResolvedBy,
}

/// Who says which address a name is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedBy {
    /// A [`Label`].
    Label,
    /// ENS.
    Ens {
        /// The resolver contract that answered.
        resolver: Address,
        /// The hosts of the gateways that were asked, when the resolver has
        /// the name elsewhere than on the chain.
        gateways: Vec<String>,
    },
}

/// What a lookup of a name came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// It is this address.
    Found(Resolved),
    /// It is none, and this is the step that gave nothing.
    Nothing(&'static str),
}

/// A naming system.
pub trait NameProvider: Send + Sync {
    /// Which one that is.
    fn name(&self) -> &str;

    /// The address of a name at a block.
    fn resolve(&self, name: &str, at: BlockRef) -> Result<Resolution, ProviderError>;

    /// The name of each address, in their order.
    fn reverse(
        &self,
        addresses: &[Address],
        at: BlockRef,
    ) -> Result<Vec<Option<String>>, ProviderError>;
}
