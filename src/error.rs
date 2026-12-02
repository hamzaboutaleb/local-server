use crate::config::ServerConfig;
use crate::http::{Response, StatusCode};
use std::fmt;

#[derive(Debug)]
#[allow(dead_code)]
pub enum ServerError {
    Io(std::io::Error),
    Config(String),
    Parse(StatusCode),
    Timeout,
    Internal(String),
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "IO error: {e}"),
            Self::Config(s) => write!(f, "Config error: {s}"),
            Self::Parse(status) => write!(f, "Parse error: {} {}", status.code(), status.reason()),
            Self::Timeout => write!(f, "Request timeout"),
            Self::Internal(s) => write!(f, "Internal error: {s}"),
        }
    }
}

impl From<std::io::Error> for ServerError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

pub fn error_response(status: StatusCode, config: &ServerConfig) -> Response {
    let body = error_page(status, config);
    Response::new(status)
        .header("Content-Type", "text/html")
        .body(body)
}

pub fn error_page(status: StatusCode, config: &ServerConfig) -> Vec<u8> {
    if let Some(path) = config.error_pages.get(&status.code()) {
        if let Ok(content) = std::fs::read(path) {
            return content;
        }
    }
    default_error_page(status)
}

pub fn default_error_page(status: StatusCode) -> Vec<u8> {
    format!(
        "<!DOCTYPE html>\n<html>\n<head><title>{code} {reason}</title></head>\n\
         <body>\n<h1>{code} {reason}</h1>\n</body>\n</html>\n",
        code = status.code(),
        reason = status.reason()
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn test_config() -> ServerConfig {
        ServerConfig {
            host: "127.0.0.1".to_string(),
            ports: vec![8080],
            server_name: None,
            is_default: true,
            client_max_body_size: 1_048_576,
            max_header_size: 8_192,
            max_uri_size: 4_096,
            error_pages: HashMap::new(),
            routes: vec![],
        }
    }

    #[test]
    fn test_default_error_page_contains_status() {
        let page = default_error_page(StatusCode::NotFound);
        let text = String::from_utf8(page).unwrap();
        assert!(text.contains("404"));
        assert!(text.contains("Not Found"));
    }

    #[test]
    fn test_error_response_has_correct_status() {
        let config = test_config();
        let resp = error_response(StatusCode::Forbidden, &config);
        assert_eq!(resp.status, StatusCode::Forbidden);
        assert!(!resp.body.is_empty());
    }
}
