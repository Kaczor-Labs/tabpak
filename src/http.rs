//! Fetching over HTTPS: one pooled client, gzip bodies unpacked, a size limit, and errors by kind.

use std::fmt;
use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

/// The largest body tabpak reads, packed or unpacked.
const MAX_BODY: u64 = 64 * 1024 * 1024;

/// Why a request failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpError {
    NotFound,
    Forbidden,
    Status(u16),
    /// The body is larger than tabpak reads.
    TooLarge,
    /// The connection or the transfer failed.
    Failed(String),
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HttpError::NotFound => f.write_str("not found"),
            HttpError::Forbidden => f.write_str("http status: 403"),
            HttpError::Status(code) => write!(f, "http status: {code}"),
            HttpError::TooLarge => write!(
                f,
                "the response body is larger than request limit: {MAX_BODY}"
            ),
            HttpError::Failed(why) => f.write_str(why),
        }
    }
}

/// Where tabpak's requests go: the network, or a stand-in in tests.
pub trait Transport: Sync {
    fn get(&self, url: &str) -> Result<Vec<u8>, HttpError>;
}

impl<F: Fn(&str) -> Result<Vec<u8>, HttpError> + Sync> Transport for F {
    fn get(&self, url: &str) -> Result<Vec<u8>, HttpError> {
        self(url)
    }
}

/// The network, through one pooled client.
pub struct Http;

fn read_error(error: std::io::Error) -> HttpError {
    let too_large = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ureq::Error>())
        .is_some_and(|inner| matches!(inner, ureq::Error::BodyExceedsLimit(_)));
    if too_large {
        HttpError::TooLarge
    } else {
        HttpError::Failed(error.to_string())
    }
}

impl Transport for Http {
    fn get(&self, url: &str) -> Result<Vec<u8>, HttpError> {
        static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
        let agent = AGENT.get_or_init(|| {
            ureq::Agent::config_builder()
                .timeout_connect(Some(Duration::from_secs(15)))
                .timeout_global(Some(Duration::from_secs(120)))
                .user_agent("Mozilla/5.0")
                .max_idle_connections_per_host(4)
                .build()
                .into()
        });
        let resp = agent.get(url).call().map_err(|e| match e {
            ureq::Error::StatusCode(404) => HttpError::NotFound,
            ureq::Error::StatusCode(403) => HttpError::Forbidden,
            ureq::Error::StatusCode(code) => HttpError::Status(code),
            ureq::Error::BodyExceedsLimit(_) => HttpError::TooLarge,
            e => HttpError::Failed(e.to_string()),
        })?;
        let mut data = Vec::new();
        resp.into_body()
            .into_with_config()
            .limit(MAX_BODY)
            .reader()
            .read_to_end(&mut data)
            .map_err(read_error)?;
        if data.starts_with(&[0x1f, 0x8b]) {
            let mut decoder = flate2::read::GzDecoder::new(&data[..]);
            let mut plain = Vec::new();
            decoder
                .by_ref()
                .take(MAX_BODY)
                .read_to_end(&mut plain)
                .map_err(read_error)?;
            if plain.len() as u64 == MAX_BODY && decoder.read(&mut [0]).map_err(read_error)? != 0 {
                return Err(HttpError::TooLarge);
            }
            return Ok(plain);
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_reuse_connections_and_tell_errors_apart() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::{self, BufRead, BufReader, Write};
        use std::net::TcpListener;

        let gzip = |size| {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
            io::copy(&mut io::repeat(b'x').take(size), &mut encoder).unwrap();
            encoder.finish().unwrap()
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let small = gzip(1);
            let oversized = gzip(MAX_BODY + 1);
            let mut responses = [
                ("200 OK", &b"x"[..]),
                ("200 OK", &b"x"[..]),
                ("200 OK", small.as_slice()),
                ("403 Forbidden", &b""[..]),
                ("404 Not Found", &b""[..]),
                ("500 Internal Server Error", &b""[..]),
                ("200 OK", oversized.as_slice()),
            ]
            .into_iter()
            .enumerate()
            .peekable();
            let mut accepted = 0;
            let mut connections_for_three = 0;
            while responses.peek().is_some() {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                accepted += 1;
                let mut reader = BufReader::new(socket);
                while let Some(&(index, (status, body))) = responses.peek() {
                    let mut lines = (&mut reader).lines();
                    let Some(request) = lines.next() else { break };
                    assert!(request.unwrap().starts_with("GET "));
                    assert!(lines.any(|line| line.unwrap().is_empty()));
                    responses.next();
                    if index == 2 {
                        connections_for_three = accepted;
                    }
                    let connection = if index < 2 { "keep-alive" } else { "close" };
                    let socket = reader.get_mut();
                    write!(
                        socket,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: {connection}\r\n\r\n",
                        body.len()
                    )
                    .unwrap();
                    socket.write_all(body).unwrap();
                    if connection == "close" {
                        break;
                    }
                }
            }
            connections_for_three
        });

        for _ in 0..3 {
            assert_eq!(Http.get(&url), Ok(b"x".to_vec()));
        }
        let errors = [(); 4].map(|_| Http.get(&url));
        assert_eq!(
            (server.join().unwrap(), errors),
            (
                1,
                [
                    Err(HttpError::Forbidden),
                    Err(HttpError::NotFound),
                    Err(HttpError::Status(500)),
                    Err(HttpError::TooLarge),
                ]
            )
        );
    }
}
