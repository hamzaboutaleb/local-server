use std::path::{Path, PathBuf};

use crate::config::{CgiConfig, RouteConfig, ServerConfig};
use crate::http::{Request, Response, StatusCode};

pub enum RouteAction {
    ServeFile(PathBuf),
    DirectoryListing(PathBuf, String),
    Redirect(String, bool),
    Cgi(CgiConfig, PathBuf),
    UploadFile(PathBuf),
    MethodNotAllowed(Vec<String>),
    NotFound,
    Forbidden,
}

pub fn route(request: &Request, config: &ServerConfig) -> RouteAction {
    // Sort routes by path length descending (longest prefix match)
    let mut routes: Vec<&RouteConfig> = config.routes.iter().collect();
    routes.sort_by(|a, b| b.path.len().cmp(&a.path.len()));

    for route_config in routes {
        if !request.path.starts_with(&route_config.path) {
            continue;
        }

        // Check method
        if let Some(ref methods) = route_config.methods {
            let method_str = request.method.as_str();
            if !methods.iter().any(|m| m == method_str) {
                return RouteAction::MethodNotAllowed(methods.clone());
            }
        }

        // Handle redirect
        if let Some(ref redirect) = route_config.redirect {
            return RouteAction::Redirect(redirect.url.clone(), redirect.permanent);
        }

        // Handle CGI
        if let Some(ref cgi_config) = route_config.cgi {
            if let Some(ref root) = route_config.root {
                let relative = &request.path[route_config.path.len()..];
                let relative = relative.trim_start_matches('/');
                let script_path = Path::new(root).join(relative);
                if script_path.extension().map_or(false, |ext| {
                    format!(".{}", ext.to_string_lossy()) == cgi_config.extension
                }) {
                    return RouteAction::Cgi(cgi_config.clone(), script_path);
                }
            }
        }

        // Handle file upload
        if let Some(ref upload_dir) = route_config.upload_dir {
            if request.method == crate::http::Method::Post {
                return RouteAction::UploadFile(PathBuf::from(upload_dir));
            }
        }

        // Handle static files / directory
        if let Some(ref root) = route_config.root {
            let relative = &request.path[route_config.path.len()..];
            let relative = relative.trim_start_matches('/');
            let mut fs_path = PathBuf::from(root);
            if !relative.is_empty() {
                fs_path.push(relative);
            }

            // Path safety: canonicalize and verify it's under root
            let canonical_root = match std::fs::canonicalize(root) {
                Ok(p) => p,
                Err(_) => return RouteAction::NotFound,
            };

            if fs_path.is_dir() {
                // Try index file
                if let Some(ref index) = route_config.index {
                    let index_path = fs_path.join(index);
                    if index_path.is_file() {
                        if let Ok(canonical) = std::fs::canonicalize(&index_path) {
                            if canonical.starts_with(&canonical_root) {
                                return RouteAction::ServeFile(canonical);
                            }
                        }
                        return RouteAction::Forbidden;
                    }
                }
                // Directory listing
                if route_config.directory_listing {
                    if let Ok(canonical) = std::fs::canonicalize(&fs_path) {
                        if canonical.starts_with(&canonical_root) {
                            return RouteAction::DirectoryListing(canonical, request.path.clone());
                        }
                    }
                    return RouteAction::Forbidden;
                }
                return RouteAction::Forbidden;
            }

            if fs_path.is_file() {
                if let Ok(canonical) = std::fs::canonicalize(&fs_path) {
                    if canonical.starts_with(&canonical_root) {
                        return RouteAction::ServeFile(canonical);
                    }
                }
                return RouteAction::Forbidden;
            }
        }

        return RouteAction::NotFound;
    }

    RouteAction::NotFound
}

pub fn resolve_server_config<'a>(
    host_header: Option<&str>,
    port: u16,
    configs: &'a [ServerConfig],
) -> &'a ServerConfig {
    let host = host_header.map(|h| {
        // Strip port from Host header if present
        h.split(':').next().unwrap_or(h)
    });

    // Find matching server by name and port
    let candidates: Vec<&ServerConfig> = configs
        .iter()
        .filter(|c| c.ports.contains(&port))
        .collect();

    if let Some(host) = host {
        if let Some(matched) = candidates.iter().find(|c| {
            c.server_name
                .as_deref()
                .map_or(false, |name| name == host)
        }) {
            return matched;
        }
    }

    // Fall back to default server for this port
    if let Some(default) = candidates.iter().find(|c| c.is_default) {
        return default;
    }

    // Fall back to first server on this port, or first server overall
    candidates.first().copied().unwrap_or(&configs[0])
}

pub fn serve_file(path: &Path) -> Response {
    match std::fs::read(path) {
        Ok(content) => {
            let mime = guess_mime(path);
            Response::new(StatusCode::Ok)
                .content_type(mime)
                .body(content)
        }
        Err(_) => Response::new(StatusCode::InternalServerError)
            .content_type("text/html")
            .body(b"<h1>500 Internal Server Error</h1>".to_vec()),
    }
}

pub fn directory_listing(dir: &Path, uri_path: &str) -> Response {
    let mut html = format!(
        "<!DOCTYPE html>\n<html>\n<head><title>Index of {uri_path}</title></head>\n\
         <body>\n<h1>Index of {uri_path}</h1>\n<ul>\n"
    );

    if uri_path != "/" {
        html.push_str("<li><a href=\"../\">../</a></li>\n");
    }

    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut items: Vec<_> = entries.filter_map(|e| e.ok()).collect();
        items.sort_by_key(|e| e.file_name());
        for entry in items {
            let name = entry.file_name().to_string_lossy().to_string();
            let suffix = if entry.file_type().map_or(false, |t| t.is_dir()) {
                "/"
            } else {
                ""
            };
            html.push_str(&format!(
                "<li><a href=\"{name}{suffix}\">{name}{suffix}</a></li>\n"
            ));
        }
    }

    html.push_str("</ul>\n</body>\n</html>\n");

    Response::new(StatusCode::Ok)
        .content_type("text/html")
        .body(html.into_bytes())
}

pub fn handle_upload(request: &Request, upload_dir: &Path) -> Result<Response, String> {
    // Create upload directory if it doesn't exist
    std::fs::create_dir_all(upload_dir)
        .map_err(|e| format!("Failed to create upload dir: {e}"))?;

    let content_type = request
        .headers
        .get("content-type")
        .map(|s| s.as_str())
        .unwrap_or("");

    if content_type.starts_with("multipart/form-data") {
        // Parse multipart
        let boundary = content_type
            .split("boundary=")
            .nth(1)
            .ok_or("Missing boundary")?
            .trim();
        parse_multipart(&request.body, boundary, upload_dir)
    } else {
        // Raw upload - use a generated filename
        let filename = format!(
            "upload_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );
        let file_path = upload_dir.join(&filename);
        std::fs::write(&file_path, &request.body)
            .map_err(|e| format!("Failed to write file: {e}"))?;
        Ok(Response::new(StatusCode::Created)
            .content_type("text/plain")
            .body(format!("File uploaded: {filename}").into_bytes()))
    }
}

fn parse_multipart(body: &[u8], boundary: &str, upload_dir: &Path) -> Result<Response, String> {
    let delimiter = format!("--{boundary}");
    let body_str = String::from_utf8_lossy(body);
    let parts: Vec<&str> = body_str.split(&delimiter).collect();

    let mut uploaded = Vec::new();

    for part in parts {
        let part = part.trim_start_matches("\r\n");
        if part.is_empty() || part.starts_with("--") {
            continue;
        }

        // Find header/body separator
        let sep_pos = if let Some(pos) = part.find("\r\n\r\n") {
            pos
        } else {
            continue;
        };

        let headers = &part[..sep_pos];
        let content = &part[sep_pos + 4..];
        let content = content.trim_end_matches("\r\n");

        // Extract filename from Content-Disposition
        let filename = headers
            .lines()
            .find(|l| l.to_lowercase().contains("content-disposition"))
            .and_then(|l| {
                l.split(';')
                    .find(|p| p.trim().starts_with("filename="))
                    .map(|p| {
                        p.trim()
                            .trim_start_matches("filename=")
                            .trim_matches('"')
                            .to_string()
                    })
            });

        if let Some(filename) = filename {
            if filename.is_empty() {
                continue;
            }
            // Sanitize filename
            let safe_name = Path::new(&filename)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "upload".to_string());
            let file_path = upload_dir.join(&safe_name);
            std::fs::write(&file_path, content.as_bytes())
                .map_err(|e| format!("Failed to write {safe_name}: {e}"))?;
            uploaded.push(safe_name);
        }
    }

    if uploaded.is_empty() {
        Ok(Response::new(StatusCode::BadRequest)
            .content_type("text/plain")
            .body(b"No files uploaded".to_vec()))
    } else {
        Ok(Response::new(StatusCode::Created)
            .content_type("text/plain")
            .body(format!("Uploaded: {}", uploaded.join(", ")).into_bytes()))
    }
}

fn guess_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
    {
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" => "application/javascript",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "txt" => "text/plain",
        "pdf" => "application/pdf",
        "xml" => "application/xml",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn test_guess_mime() {
        assert_eq!(guess_mime(Path::new("file.html")), "text/html");
        assert_eq!(guess_mime(Path::new("style.css")), "text/css");
        assert_eq!(guess_mime(Path::new("image.png")), "image/png");
        assert_eq!(guess_mime(Path::new("unknown.xyz")), "application/octet-stream");
    }

    #[test]
    fn test_resolve_server_config_by_name() {
        let configs = vec![
            ServerConfig {
                host: "127.0.0.1".to_string(),
                ports: vec![8080],
                server_name: Some("api.local".to_string()),
                is_default: false,
                client_max_body_size: 1024,
                max_header_size: 8192,
                max_uri_size: 4096,
                error_pages: HashMap::new(),
                routes: vec![],
            },
            ServerConfig {
                host: "127.0.0.1".to_string(),
                ports: vec![8080],
                server_name: Some("web.local".to_string()),
                is_default: true,
                client_max_body_size: 1024,
                max_header_size: 8192,
                max_uri_size: 4096,
                error_pages: HashMap::new(),
                routes: vec![],
            },
        ];

        let resolved = resolve_server_config(Some("api.local"), 8080, &configs);
        assert_eq!(resolved.server_name.as_deref(), Some("api.local"));

        let resolved = resolve_server_config(Some("unknown.local"), 8080, &configs);
        assert_eq!(resolved.server_name.as_deref(), Some("web.local")); // default

        let resolved = resolve_server_config(None, 8080, &configs);
        assert_eq!(resolved.server_name.as_deref(), Some("web.local")); // default
    }
}
