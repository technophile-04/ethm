//! One HTTP endpoint, and what may be said about it.

use std::{
    io::Read,
    net::IpAddr,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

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
        ureq::Agent::config_builder()
            .timeout_connect(Some(CONNECT))
            .http_status_as_error(false)
            .max_idle_connections(IDLE * 4)
            .max_idle_connections_per_host(IDLE)
            .max_idle_age(IDLE_AGE)
            .user_agent("ethm")
            .build()
            .new_agent()
    })
}

/// A URL reduced to what is safe to print. The path, the query and the user
/// part of an RPC URL often hold a key.
fn public_name(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if scheme.is_empty() {
        host.into()
    } else {
        format!("{scheme}://{host}")
    }
}

/// One HTTP endpoint. What it says of itself and of its errors never has the
/// part of its URL that may be a key.
pub struct Endpoint {
    url: String,
    name: String,
    /// The largest answer to read.
    pub(crate) most: u64,
    /// How long to wait for one.
    longest: Duration,
}

impl Endpoint {
    /// The endpoint at `url`. Nothing is sent yet.
    pub fn new(url: &str) -> Self {
        Self {
            url: url.trim_end_matches('/').into(),
            name: public_name(url),
            most: MAX_ANSWER,
            longest: ANSWER,
        }
    }

    /// The same endpoint, waited for at most this long. For questions that
    /// make a node work.
    #[must_use]
    pub fn within(mut self, longest: Duration) -> Self {
        self.longest = longest;
        self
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

    /// The scheme and the host.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// An error that says this endpoint gave no answer of use.
    pub fn failed(&self, problem: impl ToString) -> EndpointError {
        EndpointError::Unreachable {
            endpoint: self.name.clone(),
            // The library may repeat the URL it was given.
            problem: self.without_key(&problem.to_string()),
        }
    }

    /// Text that somebody else wrote, without this endpoint's URL in it.
    pub(crate) fn without_key(&self, text: &str) -> String {
        text.replace(&self.url, &self.name)
    }

    /// Sends one request, a `POST` when there is a body. A connection that
    /// fails and an answer that says to come back are tried once more. An
    /// answer that is longer than what is read is `None`. With `patience`, the
    /// time starts when it is sent, and no answer after it is `TooOld`.
    pub(crate) fn send(
        &self,
        path: &str,
        body: Option<&Value>,
        patience: Option<Duration>,
    ) -> Result<Option<Served>, EndpointError> {
        let until = patience.map(|patience| Instant::now() + patience);
        let left = || until.map(|until| until.saturating_duration_since(Instant::now()));
        let url = format!("{}{path}", self.url);
        // An answer cannot send a reader on to a server that anyone in
        // between can speak for.
        let tls = url.starts_with("https://");
        let once = || -> Result<Served, ureq::Error> {
            let longest = left().map_or(self.longest, |left| left.min(self.longest));
            if longest.is_zero() {
                return Err(ureq::Error::Timeout(ureq::Timeout::Global));
            }
            let response = match body {
                Some(body) => agent()
                    .post(&url)
                    .config()
                    .https_only(tls)
                    .timeout_global(Some(longest))
                    .build()
                    .header("content-type", "application/json")
                    .send(body.to_string())?,
                None => agent()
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
        if !again || left().is_some_and(|left| left <= PAUSE) {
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
        self.send(path, body, patience)?.ok_or_else(|| {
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

    /// Nothing listens on port 1, and the error names the host alone.
    #[test]
    fn an_unreachable_endpoint_is_named_without_its_key() {
        let endpoint = Endpoint::new("http://127.0.0.1:1/v2/SECRET");
        let error = endpoint.get("/head").unwrap_err().to_string();
        assert!(error.starts_with("http://127.0.0.1:1: "), "{error}");
        assert!(!error.contains("SECRET"), "{error}");
    }
}
