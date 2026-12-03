//! Reading one HTTP/1 head (a request from a client, or a response from an upstream server)
//! from a peer that may be hostile: a bounded buffer, a bounded number of headers, a deadline
//! for the whole head (a peer that sends a byte at a time is cut off when the deadline passes,
//! not when it stops sending), and one parse, once the blank line that ends the head arrived.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};

/// Most headers a request head may have.
pub const MAX_HEADERS: usize = 64;
/// Most headers a response head may have.
pub const MAX_RESPONSE_HEADERS: usize = 128;

/// A request head as read.
#[derive(Debug, Clone)]
pub struct RequestHead {
    pub method: String,
    /// The request target as sent (`host:port` for CONNECT, an absolute URL for a proxied
    /// `http://` request, a path for the relay).
    pub target: String,
    /// Header names and values in order, as sent.
    pub headers: Vec<(String, Vec<u8>)>,
    /// Bytes the client sent after the head (a request body, or the start of a tunnel).
    pub rest: Vec<u8>,
}

impl RequestHead {
    /// The first header named `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&[u8]> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_slice())
    }
}

/// Why no head was read.
#[derive(Debug, thiserror::Error)]
pub enum HeadError {
    #[error("the head did not arrive in time")]
    Timeout,
    #[error("the head is too large")]
    TooLarge,
    #[error("not an HTTP/1 request")]
    Malformed,
    #[error("the client closed the connection")]
    Closed,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Reads a request head of at most `max` bytes within `deadline`.
pub async fn read_head<S: AsyncRead + Unpin>(
    stream: &mut S,
    max: usize,
    deadline: Duration,
) -> Result<RequestHead, HeadError> {
    tokio::time::timeout(deadline, read_head_inner(stream, max))
        .await
        .map_err(|_| HeadError::Timeout)?
}

/// Reads into `buf` until the blank line that ends a head, and returns the bytes read. The
/// buffer is searched only where new bytes arrived (a client that sends a byte at a time costs
/// one short search per byte, not a parse of everything so far).
async fn fill_head<S: AsyncRead + Unpin>(
    stream: &mut S,
    buf: &mut [u8],
) -> Result<(usize, usize), HeadError> {
    let max = buf.len();
    let mut len = 0;
    loop {
        if len == max {
            return Err(HeadError::TooLarge);
        }
        let n = stream.read(&mut buf[len..]).await?;
        if n == 0 {
            return Err(HeadError::Closed);
        }
        let from = len.saturating_sub(3);
        len += n;
        if let Some(at) = buf[from..len].windows(4).position(|w| w == b"\r\n\r\n") {
            return Ok((len, from + at + 4));
        }
    }
}

async fn read_head_inner<S: AsyncRead + Unpin>(
    stream: &mut S,
    max: usize,
) -> Result<RequestHead, HeadError> {
    let mut buf = vec![0u8; max];
    let (len, end) = fill_head(stream, &mut buf).await?;
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut req = httparse::Request::new(&mut headers);
    match req.parse(&buf[..end]) {
        Ok(httparse::Status::Complete(at)) if at == end => {
            if req.version != Some(1) && req.version != Some(0) {
                return Err(HeadError::Malformed);
            }
            Ok(RequestHead {
                method: req.method.ok_or(HeadError::Malformed)?.to_owned(),
                target: req.path.ok_or(HeadError::Malformed)?.to_owned(),
                headers: req
                    .headers
                    .iter()
                    .map(|h| (h.name.to_owned(), h.value.to_vec()))
                    .collect(),
                rest: buf[end..len].to_vec(),
            })
        }
        Err(httparse::Error::TooManyHeaders) => Err(HeadError::TooLarge),
        _ => Err(HeadError::Malformed),
    }
}

/// A response head as read from an upstream server.
#[derive(Debug, Clone)]
pub struct ResponseHead {
    pub code: u16,
    pub reason: String,
    pub headers: Vec<(String, Vec<u8>)>,
    /// Bytes after the head (the start of the body).
    pub rest: Vec<u8>,
}

impl ResponseHead {
    /// The first header named `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&[u8]> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_slice())
    }
}

/// Reads a response head of at most `max` bytes within `deadline`.
pub async fn read_response_head<S: AsyncRead + Unpin>(
    stream: &mut S,
    max: usize,
    deadline: Duration,
) -> Result<ResponseHead, HeadError> {
    let read = async {
        let mut buf = vec![0u8; max];
        let (len, end) = fill_head(stream, &mut buf).await?;
        let mut headers = [httparse::EMPTY_HEADER; MAX_RESPONSE_HEADERS];
        let mut res = httparse::Response::new(&mut headers);
        match res.parse(&buf[..end]) {
            Ok(httparse::Status::Complete(at)) if at == end => Ok(ResponseHead {
                code: res.code.ok_or(HeadError::Malformed)?,
                reason: res.reason.unwrap_or("").to_owned(),
                headers: res
                    .headers
                    .iter()
                    .map(|h| (h.name.to_owned(), h.value.to_vec()))
                    .collect(),
                rest: buf[end..len].to_vec(),
            }),
            Err(httparse::Error::TooManyHeaders) => Err(HeadError::TooLarge),
            _ => Err(HeadError::Malformed),
        }
    };
    tokio::time::timeout(deadline, read)
        .await
        .map_err(|_| HeadError::Timeout)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_head_and_what_follows_it() {
        let mut input: &[u8] = b"CONNECT a.com:443 HTTP/1.1\r\nHost: a.com:443\r\n\r\nHELLO";
        let h = read_head(&mut input, 1024, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(h.method, "CONNECT");
        assert_eq!(h.target, "a.com:443");
        assert_eq!(h.header("host"), Some(&b"a.com:443"[..]));
        assert_eq!(h.rest, b"HELLO");
    }

    #[tokio::test]
    async fn oversized_heads_and_too_many_headers_are_refused() {
        let big = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(5000));
        let mut input = big.as_bytes();
        assert!(matches!(
            read_head(&mut input, 4096, Duration::from_secs(1)).await,
            Err(HeadError::TooLarge)
        ));
        let many: String = (0..100).map(|i| format!("H{i}: v\r\n")).collect();
        let req = format!("GET / HTTP/1.1\r\n{many}\r\n");
        let mut input = req.as_bytes();
        assert!(matches!(
            read_head(&mut input, 16_384, Duration::from_secs(1)).await,
            Err(HeadError::TooLarge)
        ));
        let mut junk: &[u8] = b"\x16\x03\x01garbage\r\n\r\n";
        assert!(matches!(
            read_head(&mut junk, 1024, Duration::from_secs(1)).await,
            Err(HeadError::Malformed)
        ));
    }

    #[tokio::test]
    async fn a_response_head_and_its_body_start() {
        let mut input: &[u8] =
            b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic\r\n\r\nbody";
        let h = read_response_head(&mut input, 1024, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(h.code, 407);
        assert_eq!(h.header("proxy-authenticate"), Some(&b"Basic"[..]));
        assert_eq!(h.rest, b"body");
        let mut bad: &[u8] = b"NOT HTTP\r\n\r\n";
        assert!(matches!(
            read_response_head(&mut bad, 1024, Duration::from_secs(1)).await,
            Err(HeadError::Malformed)
        ));
    }

    #[tokio::test]
    async fn the_end_of_a_head_split_across_reads_is_found() {
        let (mut client, mut server) = tokio::io::duplex(64);
        let writer = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            for part in [&b"GET / HTTP/1.1\r\nHost: x\r"[..], b"\n", b"\r", b"\nREST"] {
                client.write_all(part).await.unwrap();
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            client
        });
        let h = read_head(&mut server, 1024, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(h.target, "/");
        let _ = writer.await;
    }

    #[tokio::test]
    async fn a_client_that_trickles_is_cut_off_at_the_deadline() {
        let (mut client, mut server) = tokio::io::duplex(64);
        let writer = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            for b in b"GET / HTTP/1.1\r\nHost: x\r\n" {
                if client.write_all(&[*b]).await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let started = std::time::Instant::now();
        let r = read_head(&mut server, 1024, Duration::from_millis(200)).await;
        assert!(matches!(r, Err(HeadError::Timeout)));
        assert!(started.elapsed() < Duration::from_secs(1));
        writer.abort();
    }
}
