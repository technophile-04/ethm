//! One line after another over the socket, each with a limit on its size and
//! on the time it takes.
//!
//! Both ends use it, so neither can be held up for ever by the other.

use std::{
    io::{self, BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

/// The longest request. It can hold Layout Files.
pub(crate) const MAX_REQUEST: usize = 64 << 20;
/// The longest reply. A whole mainnet block is some megabytes.
pub(crate) const MAX_REPLY: usize = 256 << 20;

/// One end of a connection.
#[derive(Debug)]
pub(crate) struct Wire(BufReader<UnixStream>);

fn late() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "the other end took too long")
}

/// The time left, or an error when there is none.
fn left(until: Instant) -> io::Result<Duration> {
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(late());
    }
    Ok(left)
}

/// A timeout of the socket is "would block" on some systems.
fn named(error: io::Error) -> io::Error {
    match error.kind() {
        io::ErrorKind::WouldBlock => late(),
        _ => error,
    }
}

impl Wire {
    pub(crate) fn new(stream: UnixStream) -> Self {
        Self(BufReader::new(stream))
    }

    /// The next line without its end, within `time`. `None` when the other
    /// end closed the connection, also in the middle of a line.
    pub(crate) fn read(&mut self, most: usize, time: Duration) -> io::Result<Option<Vec<u8>>> {
        let until = Instant::now() + time;
        let mut line = Vec::new();
        loop {
            if self.0.buffer().is_empty() {
                // This fails only on a closed connection, and reading from
                // one does not wait.
                let _ = self.0.get_ref().set_read_timeout(Some(left(until)?));
            }
            let some = match self.0.fill_buf() {
                Ok([]) => return Ok(None),
                Ok(some) => some,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(named(error)),
            };
            let end = some.iter().position(|byte| *byte == b'\n');
            let taken = end.unwrap_or(some.len());
            if line.len() + taken > most {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("a message is longer than {} MiB", most >> 20),
                ));
            }
            line.extend_from_slice(&some[..taken]);
            self.0.consume(taken + usize::from(end.is_some()));
            if end.is_some() {
                return Ok(Some(line));
            }
        }
    }

    /// Sends bytes that end a line, within `time`.
    pub(crate) fn write(&mut self, mut bytes: &[u8], time: Duration) -> io::Result<()> {
        let until = Instant::now() + time;
        while !bytes.is_empty() {
            let _ = self.0.get_ref().set_write_timeout(Some(left(until)?));
            match self.0.get_mut().write(bytes) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(sent) => bytes = &bytes[sent..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(named(error)),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    const SOON: Duration = Duration::from_millis(60);
    const LONG: Duration = Duration::from_secs(20);

    fn pair() -> (Wire, UnixStream) {
        let (one, other) = UnixStream::pair().unwrap();
        (Wire::new(one), other)
    }

    #[test]
    fn lines_come_whole_and_in_order() {
        let (mut wire, mut other) = pair();
        other.write_all(b"one\n\ntwo\nhal").unwrap();
        assert_eq!(wire.read(9, LONG).unwrap(), Some(b"one".to_vec()));
        assert_eq!(wire.read(9, LONG).unwrap(), Some(Vec::new()));
        assert_eq!(wire.read(9, LONG).unwrap(), Some(b"two".to_vec()));
        drop(other);
        assert_eq!(wire.read(9, LONG).unwrap(), None);
    }

    #[test]
    fn a_line_that_is_too_long_is_an_error_and_not_a_shorter_line() {
        let (mut wire, mut other) = pair();
        other.write_all(b"0123456789\n").unwrap();
        let error = wire.read(9, LONG).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    /// The time is for the whole line, so a byte now and then does not buy
    /// more of it.
    #[test]
    fn an_end_that_stalls_or_drips_runs_out_of_time() {
        let (mut wire, other) = pair();
        let error = wire.read(9, SOON).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);

        let mut drip = other.try_clone().unwrap();
        thread::spawn(move || {
            while drip.write_all(b".").is_ok() {
                thread::sleep(SOON / 6);
            }
        });
        let started = Instant::now();
        let error = wire.read(1_000_000, SOON).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < LONG);

        // Nobody reads what is sent.
        let (mut wire, _other) = pair();
        let error = wire.write(&vec![b'.'; 32 << 20], SOON).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
