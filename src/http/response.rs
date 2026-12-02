use crate::http::StatusCode;

#[derive(Debug)]
pub struct Response {
    pub status: StatusCode,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[allow(dead_code)]
impl Response {
    pub fn new(status: StatusCode) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn header(mut self, key: &str, value: &str) -> Self {
        self.headers.push((key.to_string(), value.to_string()));
        self
    }

    pub fn body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }

    pub fn content_type(self, ct: &str) -> Self {
        self.header("Content-Type", ct)
    }
}

/// State-based response writer that serializes a Response incrementally.
///
/// Phases: StatusLine → Headers → Body → Done
///
/// On each `write_to()` call, the writer generates the next chunk of bytes
/// into an internal buffer and flushes as much as the socket will accept.
/// Returns `WriteResult` indicating whether more writes are needed.
#[derive(Debug)]
pub struct ResponseWriter {
    phase: WritePhase,
    buffer: Vec<u8>,
    buf_pos: usize,
    status: StatusCode,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    header_index: usize,
    body_pos: usize,
    has_content_length: bool,
}

#[derive(Debug, PartialEq)]
enum WritePhase {
    StatusLine,
    Headers,
    HeaderEnd,
    Body,
    Done,
}

pub enum WriteResult {
    WouldBlock,
    Done,
    Error(std::io::Error),
}

#[allow(dead_code)]
impl ResponseWriter {
    pub fn new(response: Response) -> Self {
        let has_content_length = response
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-length"));

        Self {
            phase: WritePhase::StatusLine,
            buffer: Vec::with_capacity(512),
            buf_pos: 0,
            status: response.status,
            headers: response.headers,
            body: response.body,
            header_index: 0,
            body_pos: 0,
            has_content_length,
        }
    }

    pub fn is_done(&self) -> bool {
        self.phase == WritePhase::Done
    }

    /// Drive the state machine: fill the internal buffer from the current phase,
    /// flush to the writer, and advance phases when each is fully written.
    pub fn write_to<W: std::io::Write>(&mut self, writer: &mut W) -> WriteResult {
        loop {
            // If buffer has pending data, flush it first
            if self.buf_pos < self.buffer.len() {
                match writer.write(&self.buffer[self.buf_pos..]) {
                    Ok(0) => return WriteResult::Error(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "write returned 0",
                    )),
                    Ok(n) => {
                        self.buf_pos += n;
                        if self.buf_pos < self.buffer.len() {
                            // Couldn't flush everything, will retry next call
                            return WriteResult::WouldBlock;
                        }
                        // Buffer fully flushed, clear it
                        self.buffer.clear();
                        self.buf_pos = 0;
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        return WriteResult::WouldBlock;
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return WriteResult::Error(e),
                }
            }

            // Buffer is empty — generate next chunk based on current phase
            match self.phase {
                WritePhase::StatusLine => {
                    self.buffer.extend_from_slice(
                        format!(
                            "HTTP/1.1 {} {}\r\n",
                            self.status.code(),
                            self.status.reason()
                        )
                        .as_bytes(),
                    );
                    self.buf_pos = 0;
                    self.phase = WritePhase::Headers;
                }
                WritePhase::Headers => {
                    if self.header_index < self.headers.len() {
                        let (ref key, ref value) = self.headers[self.header_index];
                        self.buffer
                            .extend_from_slice(format!("{key}: {value}\r\n").as_bytes());
                        self.buf_pos = 0;
                        self.header_index += 1;
                    } else {
                        self.phase = WritePhase::HeaderEnd;
                    }
                }
                WritePhase::HeaderEnd => {
                    if !self.has_content_length {
                        self.buffer.extend_from_slice(
                            format!("Content-Length: {}\r\n", self.body.len()).as_bytes(),
                        );
                    }
                    self.buffer.extend_from_slice(b"\r\n");
                    self.buf_pos = 0;
                    self.phase = WritePhase::Body;
                }
                WritePhase::Body => {
                    if self.body_pos >= self.body.len() {
                        self.phase = WritePhase::Done;
                        return WriteResult::Done;
                    }
                    // Write body directly without copying into buffer
                    match writer.write(&self.body[self.body_pos..]) {
                        Ok(0) => {
                            return WriteResult::Error(std::io::Error::new(
                                std::io::ErrorKind::WriteZero,
                                "write returned 0",
                            ));
                        }
                        Ok(n) => {
                            self.body_pos += n;
                            if self.body_pos >= self.body.len() {
                                self.phase = WritePhase::Done;
                                return WriteResult::Done;
                            }
                            // Partial write on body — socket buffer full
                            return WriteResult::WouldBlock;
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            return WriteResult::WouldBlock;
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => return WriteResult::Error(e),
                    }
                }
                WritePhase::Done => {
                    return WriteResult::Done;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn test_response_writer_simple() {
        let resp = Response::new(StatusCode::Ok)
            .content_type("text/html")
            .body(b"Hello".to_vec());
        let mut writer = ResponseWriter::new(resp);
        let mut output = Vec::new();

        match writer.write_to(&mut output) {
            WriteResult::Done => {}
            _ => panic!("Expected Done"),
        }

        let text = String::from_utf8_lossy(&output);
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(text.contains("Content-Type: text/html\r\n"));
        assert!(text.contains("Content-Length: 5\r\n"));
        assert!(text.ends_with("\r\n\r\nHello"));
        assert!(writer.is_done());
    }

    #[test]
    fn test_response_writer_empty_body() {
        let resp = Response::new(StatusCode::NotFound);
        let mut writer = ResponseWriter::new(resp);
        let mut output = Vec::new();

        match writer.write_to(&mut output) {
            WriteResult::Done => {}
            _ => panic!("Expected Done"),
        }

        let text = String::from_utf8_lossy(&output);
        assert!(text.contains("Content-Length: 0\r\n"));
        assert!(text.contains("404 Not Found"));
    }

    /// A writer that only accepts `limit` bytes per write call,
    /// simulating a non-blocking socket with a small buffer.
    struct ThrottledWriter {
        inner: Vec<u8>,
        limit: usize,
    }

    impl io::Write for ThrottledWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = buf.len().min(self.limit);
            self.inner.extend_from_slice(&buf[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn test_response_writer_throttled() {
        let resp = Response::new(StatusCode::Ok)
            .content_type("text/plain")
            .body(b"Hello, World!".to_vec());
        let mut writer = ResponseWriter::new(resp);
        let mut output = ThrottledWriter {
            inner: Vec::new(),
            limit: 5, // only 5 bytes at a time
        };

        // Drive to completion — with throttling it takes multiple iterations
        loop {
            match writer.write_to(&mut output) {
                WriteResult::Done => break,
                WriteResult::WouldBlock => continue,
                WriteResult::Error(e) => panic!("Unexpected error: {e}"),
            }
        }

        let text = String::from_utf8_lossy(&output.inner);
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(text.contains("Content-Length: 13\r\n"));
        assert!(text.ends_with("Hello, World!"));
    }

    /// A writer that returns WouldBlock on every other call,
    /// simulating a non-blocking socket.
    struct WouldBlockWriter {
        inner: Vec<u8>,
        call_count: usize,
    }

    impl io::Write for WouldBlockWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.call_count += 1;
            if self.call_count % 2 == 0 {
                Err(io::Error::new(io::ErrorKind::WouldBlock, "would block"))
            } else {
                let n = buf.len().min(10);
                self.inner.extend_from_slice(&buf[..n]);
                Ok(n)
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn test_response_writer_with_wouldblock() {
        let resp = Response::new(StatusCode::Ok)
            .header("X-Custom", "test")
            .body(b"Response body content here".to_vec());
        let mut writer = ResponseWriter::new(resp);
        let mut output = WouldBlockWriter {
            inner: Vec::new(),
            call_count: 0,
        };

        let mut iterations = 0;
        loop {
            iterations += 1;
            if iterations > 100 {
                panic!("Too many iterations");
            }
            match writer.write_to(&mut output) {
                WriteResult::Done => break,
                WriteResult::WouldBlock => continue,
                WriteResult::Error(e) => panic!("Unexpected error: {e}"),
            }
        }

        let text = String::from_utf8_lossy(&output.inner);
        assert!(text.contains("HTTP/1.1 200 OK"));
        assert!(text.contains("X-Custom: test"));
        assert!(text.contains("Response body content here"));
        assert!(iterations > 1, "Should have taken multiple iterations");
    }

    #[test]
    fn test_response_writer_multiple_headers() {
        let resp = Response::new(StatusCode::MovedPermanently)
            .header("Location", "https://example.com")
            .header("Server", "test")
            .header("Connection", "close");
        let mut writer = ResponseWriter::new(resp);
        let mut output = Vec::new();

        match writer.write_to(&mut output) {
            WriteResult::Done => {}
            _ => panic!("Expected Done"),
        }

        let text = String::from_utf8_lossy(&output);
        assert!(text.starts_with("HTTP/1.1 301 Moved Permanently\r\n"));
        assert!(text.contains("Location: https://example.com\r\n"));
        assert!(text.contains("Server: test\r\n"));
        assert!(text.contains("Connection: close\r\n"));
        assert!(text.contains("Content-Length: 0\r\n"));
    }
}
