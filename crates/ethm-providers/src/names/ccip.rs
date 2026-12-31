//! Calls whose answer is not on the chain, by
//! [ERC-3668](https://eips.ethereum.org/EIPS/eip-3668).
//!
//! A contract says which gateway has the answer and checks what it gives. The
//! URL is the contract's, so a request to it is one that anybody can make this
//! machine send. That is why it is `https` to public hosts alone, and why
//! there is a limit to how often, how long and how much.

use std::time::{Duration, Instant};

use alloy_primitives::{Address, Bytes, hex};
use alloy_sol_types::{SolError, SolValue, sol};
use serde::Deserialize;
use serde_json::json;

use crate::{
    ProviderError,
    answers::Pinned,
    hosts,
    rpc::{Called, ContractCall, Rpc},
    web::{Fetch, FetchFrom, Web},
};

/// How often one call may be sent on to a gateway.
const HOPS: usize = 4;
/// How long all gateways of one call may take together.
const TIME: Duration = Duration::from_secs(3);
/// The most to read of an answer.
const ANSWER: u64 = 64 << 10;

sol! {
    error OffchainLookup(
        address sender,
        string[] urls,
        bytes callData,
        bytes4 callbackFunction,
        bytes extraData
    );
}

/// What a call came to, and the hosts of the gateways it took.
pub(super) struct Followed {
    pub(super) called: Called,
    pub(super) gateways: Vec<String>,
}

/// Follows the answer of a call of `to` for as long as it is that a gateway
/// has it.
pub(super) fn follow(
    rpc: &Rpc,
    web: &dyn Web,
    to: Address,
    mut called: Called,
    at: Pinned,
) -> Result<Followed, ProviderError> {
    let until = Instant::now() + TIME;
    let mut gateways = Vec::new();
    loop {
        let lookup = match &called {
            Called::Reverted(why) => OffchainLookup::abi_decode(why).ok(),
            Called::Returned(_) => None,
        };
        let Some(lookup) = lookup else {
            return Ok(Followed { called, gateways });
        };
        // Else any contract that was called on the way could have this one
        // called back with what it likes.
        if lookup.sender != to {
            return Err(refused("the lookup is another contract's".into()));
        }
        if gateways.len() == HOPS {
            return Err(refused(format!("over {HOPS} gateways, one after another")));
        }
        let (host, answer) = ask(web, &lookup, until)?;
        gateways.push(host);
        let arguments = (answer, lookup.extraData).abi_encode_params();
        let data = [&lookup.callbackFunction[..], &arguments].concat();
        called = rpc.call(&ContractCall::new(to, data), at)?;
    }
}

/// Asks the gateways of a lookup one after another, until one answers.
fn ask(
    web: &dyn Web,
    lookup: &OffchainLookup,
    until: Instant,
) -> Result<(String, Bytes), ProviderError> {
    let mut last = refused("it names no gateway".into());
    let sender = lookup.sender.to_string().to_lowercase();
    let data = lookup.callData.to_string();
    for template in &lookup.urls {
        // Another scheme is for a client that has its own way to do it.
        if !template.starts_with("https://") {
            continue;
        }
        let host = host(template);
        if !hosts::url_may_be_public(template) {
            last = refused(format!("{host} is not on the public internet"));
            continue;
        }
        let within = until.saturating_duration_since(Instant::now());
        if within.is_zero() {
            return Err(refused(format!("no answer in {} s", TIME.as_secs())));
        }
        let is_get = template.contains("{data}");
        let url = template
            .replace("{sender}", &sender)
            .replace("{data}", &data);
        let fetch = Fetch {
            url,
            body: (!is_get).then(|| json!({ "data": data, "sender": sender })),
            from: FetchFrom::Contract {
                within,
                most: ANSWER,
            },
        };
        match web.fetch(&fetch) {
            Ok((200..=299, answer)) => {
                #[derive(Deserialize)]
                struct Answer {
                    data: String,
                }
                let answer = serde_json::from_slice::<Answer>(&answer).ok();
                match answer.and_then(|answer| hex::decode(answer.data).ok()) {
                    Some(answer) => return Ok((host, answer.into())),
                    None => last = refused(format!("{host} gave no data")),
                }
            }
            // The standard has it that nobody else is asked after this.
            Ok((status @ 400..=499, _)) => {
                return Err(refused(format!("{host} answered {status}")));
            }
            Ok((status, _)) => last = refused(format!("{host} answered {status}")),
            Err(error) => last = error.into(),
        }
    }
    Err(last)
}

fn refused(problem: String) -> ProviderError {
    ProviderError::Odd {
        provider: "the ENS gateway".into(),
        problem,
    }
}

/// The host of a URL that a contract wrote, for a message.
fn host(url: &str) -> String {
    crate::Endpoint::new(url).name().into()
}
