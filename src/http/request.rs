use std::collections::HashMap;

use crate::http::StatusCode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Delete,
}

impl Method {
    pub fn from_str(s: &str) -> Option<Method> {
        match s {
            "GET" => Some(Method::Get),
            "POST" => Some(Method::Post),
            "DELETE" => Some(Method::Delete),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Delete => "DELETE",
        }
    }
}

#[derive(Debug)]
#[allow(dead_code)]
pub struct Request {
    pub method: Method,
    pub uri: String,
    pub path: String,
    pub query_string: String,
    pub version: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

pub enum ParseResult {
    Complete(Request),
    Incomplete,
    Error(StatusCode),
}

#[derive(Debug)]
enum ParsePhase {
    RequestLine,
    Headers,
    Body { remaining: usize },
    ChunkedBody { state: ChunkState },
    Complete,
}

#[derive(Debug)]
enum ChunkState {
    Size,
    Data { remaining: usize },
    DataTrailer,
}

/// Configurable limits for the parser.
pub struct ParserLimits {
    pub max_request_line: usize,
    pub max_headers: usize,
    pub max_body: usize,
}

impl Default for ParserLimits {
    fn default() -> Self {
        Self {
            max_request_line: 4_096,
            max_headers: 8_192,
            max_body: 1_048_576,
        }
    }
}

pub struct RequestParser {
    phase: ParsePhase,
    buffer: Vec<u8>,
    method: Option<Method>,
    uri: String,
    path: String,
    query_string: String,
    version: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
    limits: ParserLimits,
    /// Tracks total header bytes accumulated (including across multiple feeds)
    header_bytes_read: usize,
}

impl RequestParser {
    pub fn new(limits: ParserLimits) -> Self {
        Self {
            phase: ParsePhase::RequestLine,
            buffer: Vec::with_capacity(4096),
            method: None,
            uri: String::new(),
            path: String::new(),
            query_string: String::new(),
            version: String::new(),
            headers: HashMap::new(),
            body: Vec::new(),
            limits,
            header_bytes_read: 0,
        }
    }

    pub fn feed(&mut self, data: &[u8]) -> ParseResult {
        self.buffer.extend_from_slice(data);

        loop {
            match self.phase {
                ParsePhase::RequestLine => {
                    // Enforce request line limit BEFORE finding CRLF
                    // (prevents buffering a gigabyte-long URI)
                    if self.buffer.len() > self.limits.max_request_line {
                        // Check if there's a CRLF within the limit — if not, line is too long
                        match find_crlf(&self.buffer) {
                            Some(pos) if pos <= self.limits.max_request_line => {
                                // CRLF found within limit, parse it
                            }
                            _ => {
                                return ParseResult::Error(StatusCode::BadRequest);
                            }
                        }
                    }

                    if let Some(pos) = find_crlf(&self.buffer) {
                        if pos > self.limits.max_request_line {
                            return ParseResult::Error(StatusCode::BadRequest);
                        }
                        let line: Vec<u8> = self.buffer.drain(..pos + 2).collect();
                        let line_str = match std::str::from_utf8(&line[..line.len() - 2]) {
                            Ok(s) => s,
                            Err(_) => return ParseResult::Error(StatusCode::BadRequest),
                        };
                        if let Err(status) = self.parse_request_line(line_str) {
                            return ParseResult::Error(status);
                        }
                        self.phase = ParsePhase::Headers;
                    } else {
                        return ParseResult::Incomplete;
                    }
                }
                ParsePhase::Headers => {
                    // Track total header bytes to enforce limit before finding \r\n\r\n
                    self.header_bytes_read = self.buffer.len();
                    if self.header_bytes_read > self.limits.max_headers {
                        // Check if there's a double-CRLF within the limit
                        match find_double_crlf(&self.buffer) {
                            Some(pos) if pos <= self.limits.max_headers => {
                                // Headers end within limit, proceed
                            }
                            _ => {
                                return ParseResult::Error(StatusCode::BadRequest);
                            }
                        }
                    }

                    if let Some(pos) = find_double_crlf(&self.buffer) {
                        if pos > self.limits.max_headers {
                            return ParseResult::Error(StatusCode::BadRequest);
                        }
                        let header_bytes: Vec<u8> = self.buffer.drain(..pos + 4).collect();
                        let header_str =
                            match std::str::from_utf8(&header_bytes[..header_bytes.len() - 4]) {
                                Ok(s) => s.to_string(),
                                Err(_) => return ParseResult::Error(StatusCode::BadRequest),
                            };
                        if let Err(status) = self.parse_headers(&header_str) {
                            return ParseResult::Error(status);
                        }
                        // Early reject: if Content-Length exceeds max_body, reject before reading
                        if let Err(status) = self.validate_body_size() {
                            return ParseResult::Error(status);
                        }
                        self.phase = self.determine_body_phase();
                    } else {
                        return ParseResult::Incomplete;
                    }
                }
                ParsePhase::Body { remaining } => {
                    let to_take = remaining.min(self.buffer.len());
                    let chunk: Vec<u8> = self.buffer.drain(..to_take).collect();
                    self.body.extend_from_slice(&chunk);
                    let new_remaining = remaining - to_take;
                    if self.body.len() > self.limits.max_body {
                        return ParseResult::Error(StatusCode::PayloadTooLarge);
                    }
                    if new_remaining == 0 {
                        self.phase = ParsePhase::Complete;
                    } else {
                        self.phase = ParsePhase::Body {
                            remaining: new_remaining,
                        };
                        return ParseResult::Incomplete;
                    }
                }
                ParsePhase::ChunkedBody { ref state } => {
                    match state {
                        ChunkState::Size => {
                            if let Some(pos) = find_crlf(&self.buffer) {
                                let size_line: Vec<u8> =
                                    self.buffer.drain(..pos + 2).collect();
                                let size_str = match std::str::from_utf8(
                                    &size_line[..size_line.len() - 2],
                                ) {
                                    Ok(s) => s,
                                    Err(_) => {
                                        return ParseResult::Error(StatusCode::BadRequest)
                                    }
                                };
                                let size_str =
                                    size_str.split(';').next().unwrap_or("").trim();
                                let chunk_size = match usize::from_str_radix(size_str, 16) {
                                    Ok(s) => s,
                                    Err(_) => {
                                        return ParseResult::Error(StatusCode::BadRequest)
                                    }
                                };
                                if chunk_size == 0 {
                                    if self.buffer.len() >= 2 {
                                        self.buffer.drain(..2);
                                    }
                                    self.phase = ParsePhase::Complete;
                                } else {
                                    if self.body.len() + chunk_size > self.limits.max_body {
                                        return ParseResult::Error(
                                            StatusCode::PayloadTooLarge,
                                        );
                                    }
                                    self.phase = ParsePhase::ChunkedBody {
                                        state: ChunkState::Data {
                                            remaining: chunk_size,
                                        },
                                    };
                                }
                            } else {
                                return ParseResult::Incomplete;
                            }
                        }
                        ChunkState::Data { remaining } => {
                            let remaining = *remaining;
                            let to_take = remaining.min(self.buffer.len());
                            let chunk: Vec<u8> = self.buffer.drain(..to_take).collect();
                            self.body.extend_from_slice(&chunk);
                            let new_remaining = remaining - to_take;
                            if new_remaining == 0 {
                                self.phase = ParsePhase::ChunkedBody {
                                    state: ChunkState::DataTrailer,
                                };
                            } else {
                                self.phase = ParsePhase::ChunkedBody {
                                    state: ChunkState::Data {
                                        remaining: new_remaining,
                                    },
                                };
                                return ParseResult::Incomplete;
                            }
                        }
                        ChunkState::DataTrailer => {
                            if self.buffer.len() >= 2 {
                                self.buffer.drain(..2);
                                self.phase = ParsePhase::ChunkedBody {
                                    state: ChunkState::Size,
                                };
                            } else {
                                return ParseResult::Incomplete;
                            }
                        }
                    }
                }
                ParsePhase::Complete => {
                    return ParseResult::Complete(Request {
                        method: self.method.take().unwrap(),
                        uri: std::mem::take(&mut self.uri),
                        path: std::mem::take(&mut self.path),
                        query_string: std::mem::take(&mut self.query_string),
                        version: std::mem::take(&mut self.version),
                        headers: std::mem::take(&mut self.headers),
                        body: std::mem::take(&mut self.body),
                    });
                }
            }
        }
    }

    fn parse_request_line(&mut self, line: &str) -> Result<(), StatusCode> {
        let parts: Vec<&str> = line.split(' ').collect();
        if parts.len() != 3 {
            return Err(StatusCode::BadRequest);
        }

        self.method = match Method::from_str(parts[0]) {
            Some(m) => Some(m),
            None => return Err(StatusCode::MethodNotAllowed),
        };

        self.uri = parts[1].to_string();
        if let Some(qpos) = parts[1].find('?') {
            self.path = percent_decode(&parts[1][..qpos]);
            self.query_string = parts[1][qpos + 1..].to_string();
        } else {
            self.path = percent_decode(parts[1]);
        }

        if !parts[2].starts_with("HTTP/") {
            return Err(StatusCode::BadRequest);
        }
        self.version = parts[2].to_string();

        Ok(())
    }

    fn parse_headers(&mut self, header_block: &str) -> Result<(), StatusCode> {
        for line in header_block.split("\r\n") {
            if line.is_empty() {
                continue;
            }
            let colon_pos = match line.find(':') {
                Some(p) => p,
                None => return Err(StatusCode::BadRequest),
            };
            let key = line[..colon_pos].trim().to_lowercase();
            let value = line[colon_pos + 1..].trim().to_string();
            self.headers.insert(key, value);
        }
        Ok(())
    }

    /// Reject early if Content-Length declares a body larger than the limit.
    /// This prevents the client from streaming gigabytes before we reject.
    fn validate_body_size(&self) -> Result<(), StatusCode> {
        if let Some(cl) = self.headers.get("content-length") {
            if let Ok(len) = cl.parse::<usize>() {
                if len > self.limits.max_body {
                    return Err(StatusCode::PayloadTooLarge);
                }
            } else {
                // Non-numeric Content-Length is a bad request
                return Err(StatusCode::BadRequest);
            }
        }
        Ok(())
    }

    fn determine_body_phase(&self) -> ParsePhase {
        if let Some(te) = self.headers.get("transfer-encoding") {
            if te.to_lowercase().contains("chunked") {
                return ParsePhase::ChunkedBody {
                    state: ChunkState::Size,
                };
            }
        }
        if let Some(cl) = self.headers.get("content-length") {
            if let Ok(len) = cl.parse::<usize>() {
                if len > 0 {
                    return ParsePhase::Body { remaining: len };
                }
            }
        }
        ParsePhase::Complete
    }
}

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\r\n")
}

fn find_double_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

pub fn percent_decode(input: &str) -> String {
    let mut result = Vec::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(val) = u8::from_str_radix(
                std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""),
                16,
            ) {
                result.push(val);
                i += 3;
                continue;
            }
        }
        result.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&result).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_parser() -> RequestParser {
        RequestParser::new(ParserLimits::default())
    }

    fn parser_with_limits(uri: usize, headers: usize, body: usize) -> RequestParser {
        RequestParser::new(ParserLimits {
            max_request_line: uri,
            max_headers: headers,
            max_body: body,
        })
    }

    #[test]
    fn test_parse_simple_get() {
        let mut parser = default_parser();
        let raw = b"GET /index.html HTTP/1.1\r\nHost: localhost\r\n\r\n";
        match parser.feed(raw) {
            ParseResult::Complete(req) => {
                assert_eq!(req.method, Method::Get);
                assert_eq!(req.path, "/index.html");
                assert_eq!(req.version, "HTTP/1.1");
                assert_eq!(req.headers.get("host").unwrap(), "localhost");
                assert!(req.body.is_empty());
            }
            _ => panic!("Expected Complete"),
        }
    }

    #[test]
    fn test_parse_post_with_body() {
        let mut parser = default_parser();
        let raw = b"POST /data HTTP/1.1\r\nHost: localhost\r\nContent-Length: 13\r\n\r\nHello, World!";
        match parser.feed(raw) {
            ParseResult::Complete(req) => {
                assert_eq!(req.method, Method::Post);
                assert_eq!(req.body, b"Hello, World!");
            }
            _ => panic!("Expected Complete"),
        }
    }

    #[test]
    fn test_parse_incremental() {
        let mut parser = default_parser();
        match parser.feed(b"GET /index") {
            ParseResult::Incomplete => {}
            _ => panic!("Expected Incomplete"),
        }
        match parser.feed(b".html HTTP/1.1\r\nHost: localhost\r\n\r\n") {
            ParseResult::Complete(req) => {
                assert_eq!(req.method, Method::Get);
                assert_eq!(req.path, "/index.html");
            }
            _ => panic!("Expected Complete"),
        }
    }

    #[test]
    fn test_parse_chunked_body() {
        let mut parser = default_parser();
        let raw = b"POST /data HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nHello\r\n6\r\n World\r\n0\r\n\r\n";
        match parser.feed(raw) {
            ParseResult::Complete(req) => {
                assert_eq!(req.body, b"Hello World");
            }
            _ => panic!("Expected Complete"),
        }
    }

    #[test]
    fn test_reject_oversized_body() {
        let mut parser = parser_with_limits(4096, 8192, 5);
        let raw = b"POST /data HTTP/1.1\r\nHost: localhost\r\nContent-Length: 10\r\n\r\n0123456789";
        match parser.feed(raw) {
            ParseResult::Error(status) => {
                assert_eq!(status, StatusCode::PayloadTooLarge);
            }
            _ => panic!("Expected Error"),
        }
    }

    #[test]
    fn test_reject_unknown_method() {
        let mut parser = default_parser();
        let raw = b"PATCH /data HTTP/1.1\r\nHost: localhost\r\n\r\n";
        match parser.feed(raw) {
            ParseResult::Error(status) => {
                assert_eq!(status, StatusCode::MethodNotAllowed);
            }
            _ => panic!("Expected Error"),
        }
    }

    #[test]
    fn test_query_string_parsing() {
        let mut parser = default_parser();
        let raw = b"GET /search?q=rust&page=1 HTTP/1.1\r\nHost: localhost\r\n\r\n";
        match parser.feed(raw) {
            ParseResult::Complete(req) => {
                assert_eq!(req.path, "/search");
                assert_eq!(req.query_string, "q=rust&page=1");
            }
            _ => panic!("Expected Complete"),
        }
    }

    #[test]
    fn test_percent_decode() {
        assert_eq!(percent_decode("/my%20file.html"), "/my file.html");
        assert_eq!(percent_decode("/path%2Fto%2Ffile"), "/path/to/file");
        assert_eq!(percent_decode("/normal"), "/normal");
    }

    // --- New limit enforcement tests ---

    #[test]
    fn test_reject_request_line_too_long() {
        let mut parser = parser_with_limits(30, 8192, 1_048_576);
        // "GET / HTTP/1.1" is 14 chars, but we'll make a URI that exceeds 30
        let long_uri = "a".repeat(50);
        let raw = format!("GET /{long_uri} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        match parser.feed(raw.as_bytes()) {
            ParseResult::Error(status) => {
                assert_eq!(status, StatusCode::BadRequest);
            }
            _ => panic!("Expected BadRequest for oversized request line"),
        }
    }

    #[test]
    fn test_reject_request_line_too_long_incremental() {
        // Limit is 20 bytes for request line
        let mut parser = parser_with_limits(20, 8192, 1_048_576);
        // Send 30 bytes without a CRLF — parser should reject when buffer exceeds limit
        match parser.feed(b"GET /this-is-a-very-long-path") {
            ParseResult::Error(status) => {
                assert_eq!(status, StatusCode::BadRequest);
            }
            _ => panic!("Expected BadRequest for oversized request line"),
        }
    }

    #[test]
    fn test_reject_headers_too_large() {
        let mut parser = parser_with_limits(4096, 50, 1_048_576);
        // Headers that exceed 50 bytes
        let raw = b"GET / HTTP/1.1\r\nHost: localhost\r\nX-Big: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\r\n\r\n";
        match parser.feed(raw) {
            ParseResult::Error(status) => {
                assert_eq!(status, StatusCode::BadRequest);
            }
            _ => panic!("Expected BadRequest for oversized headers"),
        }
    }

    #[test]
    fn test_reject_headers_too_large_incremental() {
        // Limit is 30 bytes for headers
        let mut parser = parser_with_limits(4096, 30, 1_048_576);
        // First feed the request line
        match parser.feed(b"GET / HTTP/1.1\r\n") {
            ParseResult::Incomplete => {}
            _ => panic!("Expected Incomplete after request line"),
        }
        // Now send headers that exceed 30 bytes without double-CRLF
        match parser.feed(b"Host: localhost\r\nX-Big: aaaaaaaaaaaaaaaaaa") {
            ParseResult::Error(status) => {
                assert_eq!(status, StatusCode::BadRequest);
            }
            _ => panic!("Expected BadRequest for oversized headers"),
        }
    }

    #[test]
    fn test_content_length_rejected_early() {
        // Body limit is 10 but Content-Length declares 1000
        let mut parser = parser_with_limits(4096, 8192, 10);
        let raw = b"POST /data HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1000\r\n\r\n";
        match parser.feed(raw) {
            ParseResult::Error(status) => {
                assert_eq!(status, StatusCode::PayloadTooLarge);
            }
            _ => panic!("Expected PayloadTooLarge from Content-Length validation"),
        }
    }

    #[test]
    fn test_invalid_content_length_rejected() {
        let mut parser = default_parser();
        let raw = b"POST /data HTTP/1.1\r\nHost: localhost\r\nContent-Length: abc\r\n\r\n";
        match parser.feed(raw) {
            ParseResult::Error(status) => {
                assert_eq!(status, StatusCode::BadRequest);
            }
            _ => panic!("Expected BadRequest for non-numeric Content-Length"),
        }
    }

    #[test]
    fn test_chunked_body_exceeds_limit() {
        let mut parser = parser_with_limits(4096, 8192, 5);
        let raw = b"POST /data HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\na\r\n0123456789\r\n0\r\n\r\n";
        match parser.feed(raw) {
            ParseResult::Error(status) => {
                assert_eq!(status, StatusCode::PayloadTooLarge);
            }
            _ => panic!("Expected PayloadTooLarge for chunked body exceeding limit"),
        }
    }

    #[test]
    fn test_within_limits_passes() {
        let mut parser = parser_with_limits(100, 200, 50);
        let raw = b"GET /ok HTTP/1.1\r\nHost: localhost\r\n\r\n";
        match parser.feed(raw) {
            ParseResult::Complete(req) => {
                assert_eq!(req.path, "/ok");
            }
            _ => panic!("Expected Complete"),
        }
    }
}
