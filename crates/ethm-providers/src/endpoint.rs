//! One HTTP endpoint, and what may be said about it.

use std::{
    io::Read,
    net::IpAddr,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;
use ureq::{
    config::ConfigBuilder, typestate::AgentScope, unversioned::transport::DefaultConnector,
};

use crate::hosts::{self, Noted, PublicOnly};

/// Why an endpoint gave no answer.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EndpointError {
    /// It answered that it does not have it.
    #[error("{0}")]
    NotFound(String),
    /// It keeps no state from so long ago, or takes longer to work it out than
    /// the caller waits. A node that keeps all state has it.
    #[error("{0}")]
    TooOld(String),
    /// It could not be reached, will not answer now, or gave an answer that is
    /// not one. Nothing follows from it about the chain.
    #[error("{endpoint}: {problem}")]
    Unreachable {
        /// The scheme and host asked. A URL's path and query can hold a key,
        /// so they are never here.
        endpoint: String,
        /// What went wrong.
        problem: String,
    },
}

const CONNECT: Duration = Duration::from_secs(5);
const ANSWER: Duration = Duration::from_secs(30);
/// The largest answer to read. A full mainnet block with its receipts is a
/// few megabytes.
const MAX_ANSWER: u64 = 128 << 20;
/// Open connections to keep for the next request, and for how long. A new
/// one takes three round trips, and somebody who works with a contract asks
/// again within a minute.
const IDLE: usize = 8;
const IDLE_AGE: Duration = Duration::from_secs(55);

/// How long to wait before a request is sent again.
const PAUSE: Duration = Duration::from_millis(400);

/// The connections of this process. Every endpoint uses them.
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let connector = DefaultConnector::default();
        ureq::Agent::with_parts(config().build(), connector, <Noted>::default())
    })
}

/// The connections to hosts that a contract names. They go to public
/// addresses only. A proxy would look the name up by itself and a redirect is
/// a second URL, so there is neither.
fn guarded_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let config = config().https_only(true).max_redirects(0).proxy(None);
        ureq::Agent::with_parts(config.build(), DefaultConnector::default(), PublicOnly)
    })
}

fn config() -> ConfigBuilder<AgentScope> {
    ureq::Agent::config_builder()
        .timeout_connect(Some(CONNECT))
        .http_status_as_error(false)
        .max_idle_connections(IDLE * 4)
        .max_idle_connections_per_host(IDLE)
        .max_idle_age(IDLE_AGE)
        .user_agent("ethm")
}

/// A URL reduced to what is safe to print. The path, the query and the user
/// part of an RPC URL often hold a key.
pub(crate) fn public_name(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if scheme.is_empty() {
        host.into()
    } else {
        format!("{scheme}://{host}")
    }
}

/// A part of a URL shorter than this is no key.
const LEAST_KEY: usize = 4;
/// A part this long is taken out wherever it stands, and a shorter one only
/// where it is a word of its own.
const SURELY_KEY: usize = 8;

/// The parts of a URL that may be a key, longest first: the user and the
/// password, each segment of the path and each value of the query, as they are
/// written and as they are read. One in hex can be written without its `0x`.
fn maybe_keys(url: &str) -> Vec<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let (authority, rest) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let user = authority.rsplit_once('@').map_or("", |(user, _)| user);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let values = query
        .split(['&', '#'])
        .map(|pair| pair.split_once('=').map_or(pair, |(_, value)| value));
    let parts = user.split(':').chain(path.split(['/', '#'])).chain(values);
    let mut keys: Vec<String> = parts
        .flat_map(|part| [part.to_owned(), percent_decoded(part)])
        .flat_map(|part| {
            let digits = part.strip_prefix("0x").map(str::to_owned);
            [Some(part), digits].into_iter().flatten()
        })
        .filter(|part| part.len() >= LEAST_KEY)
        .collect();
    keys.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    keys.dedup();
    keys
}

fn percent_decoded(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, after @ ..] = rest {
        let escaped = after
            .get(..2)
            .filter(|_| *first == b'%')
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        bytes.push(escaped.unwrap_or(*first));
        rest = if escaped.is_some() {
            &after[2..]
        } else {
            after
        };
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `text` with `…` where `key` was, in capitals or not.
fn without(text: &str, key: &str) -> String {
    let in_word = |it: char| it.is_alphanumeric() || it == '_' || it == '-';
    let mut kept = String::with_capacity(text.len());
    let mut from = 0;
    // Both keep their length, so a place in one is the same place in the other.
    let (lower, key) = (text.to_ascii_lowercase(), key.to_ascii_lowercase());
    for (at, _) in lower.match_indices(&key) {
        let end = at + key.len();
        let alone = !text[..at].ends_with(in_word) && !text[end..].starts_with(in_word);
        if alone || key.len() >= SURELY_KEY {
            kept.push_str(&text[from..at]);
            kept.push('…');
            from = end;
        }
    }
    kept + &text[from..]
}

/// One HTTP endpoint. What it says of itself and of its errors never has the
/// part of its URL that may be a key.
pub struct Endpoint {
    url: String,
    name: String,
    /// What is taken out of text that somebody else wrote.
    maybe_keys: Vec<String>,
    /// The largest answer to read.
    pub(crate) most: u64,
    /// How long to wait for one.
    longest: Duration,
    /// Whether it is asked once more after a failure.
    asks_again: bool,
    /// The connections it is reached over.
    pub(crate) agent: &'static ureq::Agent,
}

/// What is said of a question that was not sent for want of time.
pub(crate) const OUT_OF_TIME: &str = "the time for it ran out";

/// Whether nothing may start any more once this long has passed.
pub(crate) fn is_over_in(pause: Duration, last_start: Option<Instant>) -> bool {
    last_start.is_some_and(|last| Instant::now() + pause >= last)
}

impl Endpoint {
    /// The endpoint at `url`. Nothing is sent yet.
    pub fn new(url: &str) -> Self {
        Self::exactly(url.trim_end_matches('/'))
    }

    /// The same for a URL that nothing is added to and that is sent as it is.
    pub(crate) fn exactly(url: &str) -> Self {
        Self {
            url: url.into(),
            name: public_name(url),
            maybe_keys: maybe_keys(url),
            most: MAX_ANSWER,
            longest: ANSWER,
            asks_again: true,
            agent: agent(),
        }
    }

    /// A URL that a contract named, of which at most this much is read. It is
    /// asked once: a contract chose how many there are, and ERC-3668 ends the
    /// lookup at a status of 4xx. See [`guarded_agent`].
    pub(crate) fn gateway(url: &str, most: u64) -> Self {
        Self {
            most,
            asks_again: false,
            agent: guarded_agent(),
            ..Self::exactly(url)
        }
    }

    /// The same endpoint, waited for at most this long. For questions that
    /// make a node work.
    #[must_use]
    pub fn within(mut self, longest: Duration) -> Self {
        self.longest = longest;
        self
    }

    /// The same endpoint, asked once. For one that another can stand in for.
    #[must_use]
    pub(crate) fn once(self) -> Self {
        Self {
            asks_again: false,
            ..self
        }
    }

    /// Whether nobody between here and the server can read or change what is
    /// said: it is reached over TLS, or it is on this machine.
    pub fn is_private(&self) -> bool {
        let Ok(url) = self.url.parse::<ureq::http::Uri>() else {
            return false;
        };
        let host = url.host().unwrap_or_default();
        let address = host.trim_start_matches('[').trim_end_matches(']');
        url.scheme_str() == Some("https")
            || host == "localhost"
            || address
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    }

    /// Whether it is on the public internet, by its name and by every address
    /// that the name led to.
    pub(crate) fn is_public(&self) -> bool {
        let url = self.url.parse::<ureq::http::Uri>();
        url.is_ok_and(|url| hosts::is_public(&url))
    }

    /// The scheme and the host.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// An error that says this endpoint gave no answer of use.
    pub fn failed(&self, problem: impl ToString) -> EndpointError {
        EndpointError::Unreachable {
            endpoint: self.name.clone(),
            // The library and the server may repeat what they were given.
            problem: self.without_key(&problem.to_string()),
        }
    }

    /// Text that somebody else wrote, without this endpoint's URL or any part
    /// of it that may be a key. Text is cut only after this: half a key is no
    /// longer found.
    pub(crate) fn without_key(&self, text: &str) -> String {
        let text = text.replace(&self.url, &self.name);
        self.maybe_keys
            .iter()
            .fold(text, |text, key| without(&text, key))
    }

    /// Sends one request, a `POST` when there is a body. A connection that
    /// fails and an answer that says to come back are tried once more, but not
    /// at a gateway. An
    /// answer that is longer than what is read is `None`. With `patience`, the
    /// time starts when it is sent, and no answer after it is `TooOld`.
    pub(crate) fn send(
        &self,
        path: &str,
        body: Option<&Value>,
        patience: Option<Duration>,
    ) -> Result<Option<Served>, EndpointError> {
        self.send_until(path, body, patience, None)
    }

    /// The same, tried once more only when that can still start before
    /// `last_start`.
    pub(crate) fn send_until(
        &self,
        path: &str,
        body: Option<&Value>,
        patience: Option<Duration>,
        last_start: Option<Instant>,
    ) -> Result<Option<Served>, EndpointError> {
        let until = patience.map(|patience| Instant::now() + patience);
        let left = || until.map(|until| until.saturating_duration_since(Instant::now()));
        let url = format!("{}{path}", self.url);
        // An answer cannot send a reader on to a server that anyone in
        // between can speak for.
        let tls = url.starts_with("https://") || self.agent.config().https_only();
        let once = || -> Result<Served, ureq::Error> {
            let longest = left().map_or(self.longest, |left| left.min(self.longest));
            if longest.is_zero() {
                return Err(ureq::Error::Timeout(ureq::Timeout::Global));
            }
            let response = match body {
                Some(body) => self
                    .agent
                    .post(&url)
                    .config()
                    .https_only(tls)
                    .timeout_global(Some(longest))
                    .build()
                    .header("content-type", "application/json")
                    .send(body.to_string())?,
                None => self
                    .agent
                    .get(&url)
                    .config()
                    .https_only(tls)
                    .timeout_global(Some(longest))
                    .build()
                    .header("accept", "application/json")
                    .call()?,
            };
            let status = response.status().as_u16();
            let mut bytes = Vec::new();
            response
                .into_body()
                .into_reader()
                // One more says that there was more.
                .take(self.most + 1)
                .read_to_end(&mut bytes)?;
            Ok((status, bytes))
        };
        // A part of an answer is not one. The rest would not come the second
        // time, so it is not asked for again.
        let whole = |answer: Result<Served, ureq::Error>| match answer {
            Ok((_, bytes)) if bytes.len() as u64 > self.most => Ok(None),
            Err(_) if left().is_some_and(|left| left.is_zero()) => {
                Err(EndpointError::TooOld(format!(
                    "{} gave no proof of it in {:.1} s",
                    self.name,
                    patience.unwrap_or_default().as_secs_f32()
                )))
            }
            answer => answer.map(Some).map_err(|error| self.failed(error)),
        };
        let first = once();
        let again = match &first {
            Ok((status, _)) => *status == 429 || *status >= 500,
            Err(_) => true,
        };
        if !again
            || !self.asks_again
            || left().is_some_and(|left| left <= PAUSE)
            || is_over_in(PAUSE, last_start)
        {
            return whole(first);
        }
        thread::sleep(PAUSE);
        whole(once())
    }

    /// The same for one question, whose answer has to fit.
    pub(crate) fn send_one(
        &self,
        path: &str,
        body: Option<&Value>,
        patience: Option<Duration>,
    ) -> Result<Served, EndpointError> {
        self.fits(self.send(path, body, patience)?)
    }

    /// An answer that was short enough to be read.
    pub(crate) fn fits(&self, answer: Option<Served>) -> Result<Served, EndpointError> {
        answer.ok_or_else(|| {
            self.failed(format!(
                "the answer is over {} MB, which is the most that is read",
                self.most >> 20
            ))
        })
    }

    /// `GET`s a path. `None` is an answer of 404.
    pub fn get(&self, path: &str) -> Result<Option<Vec<u8>>, EndpointError> {
        match self.send_one(path, None, None)? {
            (200, body) => Ok(Some(body)),
            (404, _) => Ok(None),
            (status, _) => Err(self.failed(format!("answered {status}"))),
        }
    }
}

/// The status and the body of an answer.
type Served = (u16, Vec<u8>);

#[cfg(test)]
mod tests {
    use super::*;

    /// A key in the path, the query or the user part is never printed.
    #[test]
    fn a_url_is_printed_without_what_may_be_a_key() {
        for url in [
            "https://node.example/v2/SECRET",
            "https://node.example/?key=SECRET",
            "https://user:SECRET@node.example",
            "https://node.example?apikey=SECRET#SECRET",
        ] {
            assert_eq!(public_name(url), "https://node.example", "{url}");
        }
        assert_eq!(
            public_name("http://localhost:8545"),
            "http://localhost:8545"
        );
    }

    /// An answer that is too long is said to be, and its first part is not
    /// taken for all of it.
    #[test]
    fn an_answer_that_is_too_long_is_not_cut() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let _ = stream.read(&mut [0; 1024]).unwrap();
                let answer =
                    "HTTP/1.1 200 OK\r\ncontent-length: 9\r\nconnection: close\r\n\r\n123456789";
                std::io::Write::write_all(&mut stream, answer.as_bytes()).unwrap();
            }
        });
        let most = |most| Endpoint {
            most,
            ..Endpoint::new(&url)
        };
        assert_eq!(most(9).get("/").unwrap().unwrap(), b"123456789");
        let error = most(8).get("/").unwrap_err().to_string();
        assert!(error.contains("the answer is over"), "{error}");
    }

    #[test]
    fn only_tls_and_this_machine_are_private() {
        for url in [
            "https://registry.example/v1",
            "http://localhost:8080",
            "http://127.0.0.1/",
            "http://[::1]:80/x",
        ] {
            assert!(Endpoint::new(url).is_private(), "{url}");
        }
        for url in [
            "http://registry.example",
            "http://localhost@registry.example",
            "http://localhost.registry.example",
            "http://127.0.0.1.registry.example",
            "http://192.168.1.2",
        ] {
            assert!(!Endpoint::new(url).is_private(), "{url}");
        }
    }

    /// Any part of a URL can be the key. A short one is only taken out where
    /// it stands alone, so that it does not eat the words around it.
    #[test]
    fn what_may_be_a_key_is_taken_out_of_foreign_text() {
        let endpoint = Endpoint::new("https://user:pa55@node.example/eth/a%2Fb-c0d3f?key=SECRET");
        for (said, shown) in [
            ("user or pa55 is wrong", "… or … is wrong"),
            ("no key SECRET", "no key …"),
            ("/eth/a%2Fb-c0d3f?key=SECRET", "/eth/…?key=…"),
            ("a/b-c0d3f", "…"),
            ("users of eth_call: SECRETS", "users of eth_call: SECRETS"),
            (
                "https://user:pa55@node.example/eth/a%2Fb-c0d3f?key=SECRET/head",
                "https://node.example/head",
            ),
        ] {
            assert_eq!(endpoint.without_key(said), shown);
        }
        let plain = Endpoint::new("http://localhost:8545");
        assert_eq!(
            plain.without_key("chain 1 is not here"),
            "chain 1 is not here"
        );
    }

    /// Nothing listens on port 1, and the error names the host alone.
    #[test]
    fn an_unreachable_endpoint_is_named_without_its_key() {
        let endpoint = Endpoint::new("http://127.0.0.1:1/v2/SECRET");
        let error = endpoint.get("/head").unwrap_err().to_string();
        assert!(error.starts_with("http://127.0.0.1:1: "), "{error}");
        assert!(!error.contains("SECRET"), "{error}");
    }
}
