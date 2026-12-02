use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub servers: Vec<ServerConfig>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub ports: Vec<u16>,
    #[serde(default)]
    pub server_name: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default = "default_max_body_size")]
    pub client_max_body_size: usize,
    #[serde(default = "default_max_header_size")]
    pub max_header_size: usize,
    #[serde(default = "default_max_uri_size")]
    pub max_uri_size: usize,
    #[serde(default)]
    pub error_pages: HashMap<u16, String>,
    #[serde(default)]
    pub routes: Vec<RouteConfig>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct RouteConfig {
    pub path: String,
    #[serde(default)]
    pub methods: Option<Vec<String>>,
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub index: Option<String>,
    #[serde(default)]
    pub redirect: Option<RedirectConfig>,
    #[serde(default)]
    pub cgi: Option<CgiConfig>,
    #[serde(default)]
    pub directory_listing: bool,
    #[serde(default)]
    pub upload_dir: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct RedirectConfig {
    pub url: String,
    #[serde(default)]
    pub permanent: bool,
}

#[derive(Debug, Deserialize, Clone)]
pub struct CgiConfig {
    pub extension: String,
    pub interpreter: String,
}

fn default_max_body_size() -> usize {
    1_048_576 // 1 MB
}

fn default_max_header_size() -> usize {
    8_192 // 8 KB
}

fn default_max_uri_size() -> usize {
    4_096 // 4 KB
}

impl Config {
    pub fn load(path: &str) -> Result<Self, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("Failed to read config file '{path}': {e}"))?;
        let config: Config = serde_yaml::from_str(&content)
            .map_err(|e| format!("Failed to parse config: {e}"))?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();

        if self.servers.is_empty() {
            errors.push("At least one server must be defined".to_string());
        }

        for (i, server) in self.servers.iter().enumerate() {
            if server.ports.is_empty() {
                errors.push(format!("Server {i}: at least one port must be specified"));
            }

            for route in &server.routes {
                if !route.path.starts_with('/') {
                    errors.push(format!(
                        "Server {i}: route path '{}' must start with '/'",
                        route.path
                    ));
                }
            }

            for (code, page_path) in &server.error_pages {
                if !Path::new(page_path).exists() {
                    errors.push(format!(
                        "Server {i}: error page for {code} not found: {page_path}"
                    ));
                }
            }

            if server.client_max_body_size == 0 {
                errors.push(format!("Server {i}: client_max_body_size must be > 0"));
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}
