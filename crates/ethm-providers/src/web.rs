//! What is fetched by its URL beside the node: a repository's answer, or the
//! answer of a gateway that a contract names.

use std::time::Duration;

use serde_json::Value;

use crate::endpoint::{Endpoint, EndpointError};

/// How long a built-in repository may take. A contract with all its source is
/// a megabyte.
const REPOSITORY: Duration = Duration::from_secs(10);

/// One thing to fetch: a `POST` when there is a body.
#[derive(Clone, Debug)]
pub struct Fetch {
    /// The whole URL.
    pub url: String,
    /// What is sent.
    pub body: Option<Value>,
    /// Whom the URL is from.
    pub from: FetchFrom,
}

/// Whom a URL is from, which decides how far it is followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchFrom {
    /// This crate wrote it.
    Us,
    /// A contract wrote it. It reaches public hosts alone, it is not sent on
    /// to another URL, and there is this much time and room for the answer.
    Contract {
        /// The longest to wait.
        within: Duration,
        /// The most bytes to read.
        most: u64,
    },
}

/// The seam under the repositories and the gateways, so that both can be
/// asked of a recording.
pub trait Web: Send + Sync {
    /// The status and the body of the answer.
    fn fetch(&self, fetch: &Fetch) -> Result<(u16, Vec<u8>), EndpointError>;
}

/// The web as it is now.
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveWeb;

impl Web for LiveWeb {
    fn fetch(&self, fetch: &Fetch) -> Result<(u16, Vec<u8>), EndpointError> {
        let body = fetch.body.as_ref();
        match fetch.from {
            FetchFrom::Us => Endpoint::exactly(&fetch.url)
                .within(REPOSITORY)
                .send_one("", body, None),
            FetchFrom::Contract { within, most } => {
                limited(&Endpoint::gateway(&fetch.url, most), body, within)
            }
        }
    }
}

/// Asks an endpoint for an answer that has to fit and to come in time.
fn limited(
    endpoint: &Endpoint,
    body: Option<&Value>,
    within: Duration,
) -> Result<(u16, Vec<u8>), EndpointError> {
    match endpoint.send("", body, Some(within)) {
        Ok(Some(answer)) => Ok(answer),
        Ok(None) => Err(endpoint.failed(format!(
            "the answer is over {} KB",
            endpoint.most.div_ceil(1024)
        ))),
        Err(EndpointError::TooOld(_)) => Err(endpoint.failed("no answer in time")),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;
    use crate::served::Served;

    #[test]
    fn an_answer_has_to_fit_and_to_come_in_time() {
        let server = Served::by(|path, _| {
            if path == "/slow" {
                thread::sleep(Duration::from_secs(2));
            }
            (200, "a".repeat(2048))
        });
        let ask = |path: &str, most| {
            let mut endpoint = Endpoint::exactly(&format!("{}{path}", server.url));
            endpoint.most = most;
            limited(&endpoint, None, Duration::from_millis(300))
        };
        assert_eq!(ask("/", 2048).unwrap().1.len(), 2048);
        let error = ask("/", 2047).unwrap_err().to_string();
        assert!(error.contains("over 2 KB"), "{error}");
        let error = ask("/slow", 2048).unwrap_err().to_string();
        assert!(error.contains("no answer in time"), "{error}");
    }
}
