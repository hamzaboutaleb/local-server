use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::{CgiConfig, ServerConfig};
use crate::http::{Request, Response, StatusCode};

pub const CGI_TIMEOUT: Duration = Duration::from_secs(10);

/// A pending CGI process that hasn't finished yet.
/// Stored in the connection and polled non-blockingly each event loop cycle.
pub struct PendingCgi {
    pub child: Child,
    pub stdout_buf: Vec<u8>,
    pub deadline: Instant,
    pub server_config: ServerConfig,
}

/// Result of polling a pending CGI process.
pub enum CgiPollResult {
    /// Still running, check again next cycle.
    Pending,
    /// Finished — here's the response.
    Done(Response),
    /// Timed out or errored — here's an error response.
    Error(Response),
}

/// Spawn a CGI child process and return it as a PendingCgi.
/// The child's stdin is written and closed immediately (non-blocking-safe
/// since request body is already fully buffered).
/// The caller stores the PendingCgi and polls it each event loop cycle.
pub fn spawn(
    cgi_config: &CgiConfig,
    script_path: &Path,
    request: &Request,
    server_config: &ServerConfig,
    remote_addr: &str,
    server_port: u16,
) -> Result<PendingCgi, String> {
    let mut cmd = Command::new(&cgi_config.interpreter);
    cmd.arg(script_path);
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    // CGI environment variables (RFC 3875)
    cmd.env("REQUEST_METHOD", request.method.as_str());
    cmd.env("PATH_INFO", &request.path);
    cmd.env("QUERY_STRING", &request.query_string);
    cmd.env("CONTENT_LENGTH", request.body.len().to_string());
    cmd.env(
        "CONTENT_TYPE",
        request
            .headers
            .get("content-type")
            .map(|s| s.as_str())
            .unwrap_or(""),
    );
    cmd.env(
        "SERVER_NAME",
        server_config
            .server_name
            .as_deref()
            .unwrap_or("localhost"),
    );
    cmd.env("SERVER_PORT", server_port.to_string());
    cmd.env("SERVER_PROTOCOL", "HTTP/1.1");
    cmd.env("GATEWAY_INTERFACE", "CGI/1.1");
    cmd.env("SCRIPT_NAME", script_path.to_string_lossy().as_ref());
    cmd.env("REMOTE_ADDR", remote_addr);
    cmd.env("REMOTE_HOST", remote_addr);
    cmd.env("SERVER_SOFTWARE", "rust-localserver/0.1");

    // Pass HTTP_* headers
    for (key, value) in &request.headers {
        if key == "content-type" || key == "content-length" {
            continue;
        }
        let env_key = format!("HTTP_{}", key.replace('-', "_").to_uppercase());
        cmd.env(&env_key, value);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn CGI process: {e}"))?;

    // Write request body to stdin and close it
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&request.body);
        // stdin is dropped here, closing the pipe
    }

    Ok(PendingCgi {
        child,
        stdout_buf: Vec::new(),
        deadline: Instant::now() + CGI_TIMEOUT,
        server_config: server_config.clone(),
    })
}

/// Poll a pending CGI process. Non-blocking — returns immediately.
/// Call this once per event loop cycle for each connection in WaitingCgi state.
pub fn poll_cgi(pending: &mut PendingCgi) -> CgiPollResult {
    // Check timeout first
    if Instant::now() > pending.deadline {
        let _ = pending.child.kill();
        let _ = pending.child.wait(); // reap zombie
        log::error!("CGI process timed out");
        let resp = crate::error::error_response(
            StatusCode::InternalServerError,
            &pending.server_config,
        );
        return CgiPollResult::Error(resp);
    }

    // Check if child has exited
    match pending.child.try_wait() {
        Ok(Some(_status)) => {
            // Child finished — read all remaining stdout
            if let Some(ref mut stdout) = pending.child.stdout {
                let _ = stdout.read_to_end(&mut pending.stdout_buf);
            }
            let resp = parse_cgi_output(&pending.stdout_buf);
            CgiPollResult::Done(resp)
        }
        Ok(None) => {
            // Still running — try to read any available stdout
            // (won't block since child is still running and pipe may have data)
            CgiPollResult::Pending
        }
        Err(e) => {
            log::error!("CGI try_wait error: {e}");
            let resp = crate::error::error_response(
                StatusCode::InternalServerError,
                &pending.server_config,
            );
            CgiPollResult::Error(resp)
        }
    }
}

fn parse_cgi_output(output: &[u8]) -> Response {
    // Find header/body separator
    let separator = find_separator(output);
    let (header_bytes, body) = match separator {
        Some((pos, sep_len)) => (&output[..pos], &output[pos + sep_len..]),
        None => {
            // No headers, treat entire output as body
            return Response::new(StatusCode::Ok)
                .content_type("text/html")
                .body(output.to_vec());
        }
    };

    let header_str = String::from_utf8_lossy(header_bytes);
    let mut status = StatusCode::Ok;
    let mut headers = Vec::new();

    for line in header_str.lines() {
        if let Some(colon_pos) = line.find(':') {
            let key = line[..colon_pos].trim();
            let value = line[colon_pos + 1..].trim();
            if key.eq_ignore_ascii_case("Status") {
                let code_str = value.split_whitespace().next().unwrap_or("200");
                if let Ok(code) = code_str.parse::<u16>() {
                    if let Some(sc) = StatusCode::from_u16(code) {
                        status = sc;
                    }
                }
            } else {
                headers.push((key.to_string(), value.to_string()));
            }
        }
    }

    let mut response = Response::new(status).body(body.to_vec());
    for (k, v) in headers {
        response = response.header(&k, &v);
    }

    response
}

fn find_separator(data: &[u8]) -> Option<(usize, usize)> {
    if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some((pos, 4));
    }
    if let Some(pos) = data.windows(2).position(|w| w == b"\n\n") {
        return Some((pos, 2));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_cgi_output_with_status() {
        let output = b"Status: 404 Not Found\r\nContent-Type: text/html\r\n\r\nNot Found";
        let resp = parse_cgi_output(output);
        assert_eq!(resp.status, StatusCode::NotFound);
        assert_eq!(resp.body, b"Not Found");
    }

    #[test]
    fn test_parse_cgi_output_default_200() {
        let output = b"Content-Type: text/plain\r\n\r\nHello";
        let resp = parse_cgi_output(output);
        assert_eq!(resp.status, StatusCode::Ok);
        assert_eq!(resp.body, b"Hello");
    }

    #[test]
    fn test_parse_cgi_output_no_headers() {
        let output = b"Just raw output";
        let resp = parse_cgi_output(output);
        assert_eq!(resp.status, StatusCode::Ok);
        assert_eq!(resp.body, b"Just raw output");
    }
}
