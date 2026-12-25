//! The little HTTP the kiosk needs. Requests are HTTP/1.0 so that the server
//! never uses chunked encoding: a body simply ends when the connection does.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// Photos are capped at 50 MiB by the backend.
const MAX_BODY: u64 = 50 << 20;

/// The backend's address, as `host:port`.
#[derive(Clone)]
pub struct Server(pub String);

impl Server {
    pub fn get(&self, path: &str, timeout: Duration) -> io::Result<BufReader<TcpStream>> {
        self.request("GET", path, timeout)
    }

    pub fn get_bytes(&self, path: &str, timeout: Duration) -> io::Result<Vec<u8>> {
        let mut body = Vec::new();
        self.get(path, timeout)?.take(MAX_BODY).read_to_end(&mut body)?;
        Ok(body)
    }

    pub fn post(&self, path: &str) -> io::Result<()> {
        self.request("POST", path, Duration::from_secs(10)).map(drop)
    }

    /// Sends a request and returns the body once the headers have been read.
    /// `timeout` applies to each read, not to the whole response.
    fn request(&self, method: &str, path: &str, timeout: Duration) -> io::Result<BufReader<TcpStream>> {
        let mut stream = TcpStream::connect(&self.0)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        // One write, so that the request isn't split over several packets.
        let request = format!("{method} {path} HTTP/1.0\r\nHost: {}\r\nContent-Length: 0\r\n\r\n", self.0);
        stream.write_all(request.as_bytes())?;

        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let status = line.split(' ').nth(1).unwrap_or_default().to_owned();
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if line.trim_end().is_empty() {
                break;
            }
        }
        if status.starts_with('2') {
            Ok(reader)
        } else {
            Err(io::Error::other(format!("{method} {path}: status {status}")))
        }
    }
}
