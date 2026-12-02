use std::collections::HashMap;
use std::io::{self, Read};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use mio::net::TcpListener;
use mio::{Events, Interest, Poll, Token};

use crate::cgi;
use crate::config::Config;
use crate::connection::{Connection, ConnectionState};
use crate::error;
use crate::http::{ParseResult, ParserLimits, Response, StatusCode};
use crate::router::{self, RouteAction};
use crate::session::SessionStore;

const EVENTS_CAPACITY: usize = 1024;
const READ_BUF_SIZE: usize = 8192;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(120);
const SESSION_CLEANUP_INTERVAL: Duration = Duration::from_secs(60);
const MAX_CONNECTIONS: usize = 1024;

struct ListenerInfo {
    listener: TcpListener,
    token: Token,
    port: u16,
}

pub struct Server {
    poll: Poll,
    listeners: Vec<ListenerInfo>,
    connections: HashMap<Token, Connection>,
    next_token: usize,
    config: Config,
    session_store: SessionStore,
    last_session_cleanup: Instant,
}

impl Server {
    pub fn new(config: Config) -> Result<Self, io::Error> {
        let poll = Poll::new()?;
        let mut listeners = Vec::new();
        let mut token_counter = 0;

        for server_config in &config.servers {
            for &port in &server_config.ports {
                let addr: SocketAddr = format!("{}:{}", server_config.host, port)
                    .parse()
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{e}")))?;

                let already_bound = listeners.iter().any(|l: &ListenerInfo| {
                    l.listener.local_addr().map_or(false, |a| a == addr)
                });
                if already_bound {
                    continue;
                }

                let mut listener = TcpListener::bind(addr)?;
                let token = Token(token_counter);
                poll.registry()
                    .register(&mut listener, token, Interest::READABLE)?;

                log::info!("Listening on {addr}");

                listeners.push(ListenerInfo {
                    listener,
                    token,
                    port,
                });
                token_counter += 1;
            }
        }

        if listeners.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "No listeners created",
            ));
        }

        Ok(Self {
            poll,
            listeners,
            connections: HashMap::new(),
            next_token: token_counter,
            config,
            session_store: SessionStore::new(Duration::from_secs(1800)),
            last_session_cleanup: Instant::now(),
        })
    }

    pub fn run(&mut self) {
        let mut events = Events::with_capacity(EVENTS_CAPACITY);

        loop {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.poll_cycle(&mut events);
            }));

            if let Err(e) = result {
                log::error!("Panic caught in event loop: {e:?}");
            }
        }
    }

    fn poll_cycle(&mut self, events: &mut Events) {
        // Use a short timeout when CGI processes are pending so we poll them promptly
        let has_pending_cgi = self
            .connections
            .values()
            .any(|c| c.state == ConnectionState::WaitingCgi);
        let poll_timeout = if has_pending_cgi {
            Some(Duration::from_millis(50))
        } else {
            Some(Duration::from_secs(1))
        };

        if let Err(e) = self.poll.poll(events, poll_timeout) {
            if e.kind() != io::ErrorKind::Interrupted {
                log::error!("Poll error: {e}");
            }
            return;
        }

        // Collect events to avoid borrow issues
        let event_data: Vec<(Token, bool, bool)> = events
            .iter()
            .map(|e| (e.token(), e.is_readable(), e.is_writable()))
            .collect();

        for (token, readable, writable) in event_data {
            if self.is_listener_token(token) {
                self.accept(token);
            } else {
                if readable {
                    self.handle_read(token);
                }
                if writable {
                    self.handle_write(token);
                }
            }
        }

        // Poll all pending CGI processes (non-blocking)
        self.poll_pending_cgi();

        self.reap_timed_out();
        self.reap_closing();

        if self.last_session_cleanup.elapsed() > SESSION_CLEANUP_INTERVAL {
            self.session_store.cleanup();
            self.last_session_cleanup = Instant::now();
        }
    }

    fn is_listener_token(&self, token: Token) -> bool {
        self.listeners.iter().any(|l| l.token == token)
    }

    fn get_listener_port(&self, token: Token) -> u16 {
        self.listeners
            .iter()
            .find(|l| l.token == token)
            .map(|l| l.port)
            .unwrap_or(0)
    }

    fn accept(&mut self, listener_token: Token) {
        let listener = match self.listeners.iter().find(|l| l.token == listener_token) {
            Some(l) => &l.listener,
            None => return,
        };
        let port = self.get_listener_port(listener_token);

        loop {
            match listener.accept() {
                Ok((mut stream, addr)) => {
                    if self.connections.len() >= MAX_CONNECTIONS {
                        log::warn!("Max connections reached, rejecting {addr}");
                        drop(stream);
                        continue;
                    }

                    let token = Token(self.next_token);
                    self.next_token += 1;

                    if let Err(e) = self.poll.registry().register(
                        &mut stream,
                        token,
                        Interest::READABLE,
                    ) {
                        log::error!("Failed to register connection: {e}");
                        continue;
                    }

                    let server_cfg = self
                        .config
                        .servers
                        .iter()
                        .find(|s| s.ports.contains(&port));
                    let limits = ParserLimits {
                        max_request_line: server_cfg.map_or(4096, |s| s.max_uri_size),
                        max_headers: server_cfg.map_or(8192, |s| s.max_header_size),
                        max_body: server_cfg.map_or(1_048_576, |s| s.client_max_body_size),
                    };

                    let conn = Connection::new(stream, token, listener_token, addr, port, limits);
                    self.connections.insert(token, conn);
                    log::debug!("Accepted connection from {addr} (token={token:?})");
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    log::error!("Accept error: {e}");
                    break;
                }
            }
        }
    }

    fn handle_read(&mut self, token: Token) {
        let mut buf = [0u8; READ_BUF_SIZE];

        let conn = match self.connections.get_mut(&token) {
            Some(c) if c.state == ConnectionState::Reading => c,
            _ => return,
        };

        loop {
            match conn.stream.read(&mut buf) {
                Ok(0) => {
                    conn.state = ConnectionState::Closing;
                    return;
                }
                Ok(n) => {
                    match conn.parser.feed(&buf[..n]) {
                        ParseResult::Complete(request) => {
                            let addr_str = conn.addr.ip().to_string();
                            let port = conn.server_port;
                            let server_config = router::resolve_server_config(
                                request.headers.get("host").map(|s| s.as_str()),
                                port,
                                &self.config.servers,
                            )
                            .clone();

                            // Check body size
                            if request.body.len() > server_config.client_max_body_size {
                                let resp = error::error_response(
                                    StatusCode::PayloadTooLarge,
                                    &server_config,
                                );
                                self.start_writing(token, resp);
                                return;
                            }

                            // Session management
                            let cookie_header =
                                request.headers.get("cookie").map(|s| s.as_str());
                            let (session, is_new) =
                                self.session_store.get_or_create(cookie_header);
                            let session_id = session.id.clone();
                            let is_new_session = is_new;

                            // Route request
                            let action = router::route(&request, &server_config);

                            // Handle CGI separately — it's non-blocking
                            if let RouteAction::Cgi(cgi_config, script_path) = action {
                                match cgi::spawn(
                                    &cgi_config,
                                    &script_path,
                                    &request,
                                    &server_config,
                                    &addr_str,
                                    port,
                                ) {
                                    Ok(pending) => {
                                        let conn = self.connections.get_mut(&token).unwrap();
                                        conn.server_config = Some(server_config);
                                        conn.session_id = Some(session_id);
                                        conn.is_new_session = is_new_session;
                                        conn.start_cgi(pending);

                                        log::info!(
                                            "{} {} {} -> CGI started",
                                            addr_str,
                                            request.method.as_str(),
                                            request.uri,
                                        );
                                    }
                                    Err(e) => {
                                        log::error!("CGI spawn error: {e}");
                                        let resp = error::error_response(
                                            StatusCode::InternalServerError,
                                            &server_config,
                                        );
                                        self.finalize_response(
                                            token,
                                            resp,
                                            &server_config,
                                            &session_id,
                                            is_new_session,
                                            &addr_str,
                                            request.method.as_str(),
                                            &request.uri,
                                        );
                                    }
                                }
                                return;
                            }

                            let response = match action {
                                RouteAction::ServeFile(path) => router::serve_file(&path),
                                RouteAction::DirectoryListing(path, uri) => {
                                    router::directory_listing(&path, &uri)
                                }
                                RouteAction::Redirect(url, permanent) => {
                                    let status = if permanent {
                                        StatusCode::MovedPermanently
                                    } else {
                                        StatusCode::Found
                                    };
                                    Response::new(status)
                                        .header("Location", &url)
                                        .body(Vec::new())
                                }
                                RouteAction::UploadFile(dir) => {
                                    match router::handle_upload(&request, &dir) {
                                        Ok(resp) => resp,
                                        Err(e) => {
                                            log::error!("Upload error: {e}");
                                            error::error_response(
                                                StatusCode::InternalServerError,
                                                &server_config,
                                            )
                                        }
                                    }
                                }
                                RouteAction::MethodNotAllowed(methods) => {
                                    error::error_response(
                                        StatusCode::MethodNotAllowed,
                                        &server_config,
                                    )
                                    .header("Allow", &methods.join(", "))
                                }
                                RouteAction::NotFound => {
                                    error::error_response(StatusCode::NotFound, &server_config)
                                }
                                RouteAction::Forbidden => {
                                    error::error_response(StatusCode::Forbidden, &server_config)
                                }
                                // CGI already handled above
                                RouteAction::Cgi(..) => unreachable!(),
                            };

                            self.finalize_response(
                                token,
                                response,
                                &server_config,
                                &session_id,
                                is_new_session,
                                &addr_str,
                                request.method.as_str(),
                                &request.uri,
                            );
                            return;
                        }
                        ParseResult::Incomplete => {
                            // Need more data
                        }
                        ParseResult::Error(status) => {
                            let port = conn.server_port;
                            let server_config = self
                                .config
                                .servers
                                .iter()
                                .find(|s| s.ports.contains(&port))
                                .cloned()
                                .unwrap_or_else(|| self.config.servers[0].clone());
                            let resp = error::error_response(status, &server_config);
                            self.start_writing(token, resp);
                            return;
                        }
                    }
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    log::debug!("Read error on {token:?}: {e}");
                    if let Some(conn) = self.connections.get_mut(&token) {
                        conn.state = ConnectionState::Closing;
                    }
                    return;
                }
            }
        }
    }

    /// Poll all connections waiting on CGI processes.
    /// Called once per event loop cycle — never blocks.
    fn poll_pending_cgi(&mut self) {
        let waiting: Vec<Token> = self
            .connections
            .iter()
            .filter(|(_, c)| c.state == ConnectionState::WaitingCgi)
            .map(|(&t, _)| t)
            .collect();

        for token in waiting {
            let conn = match self.connections.get_mut(&token) {
                Some(c) => c,
                None => continue,
            };

            let pending = match conn.pending_cgi.as_mut() {
                Some(p) => p,
                None => {
                    conn.state = ConnectionState::Closing;
                    continue;
                }
            };

            match cgi::poll_cgi(pending) {
                cgi::CgiPollResult::Pending => {
                    // Still running, will check again next cycle
                }
                cgi::CgiPollResult::Done(resp) | cgi::CgiPollResult::Error(resp) => {
                    conn.pending_cgi = None;

                    // Add session/common headers and start writing
                    let _server_config = conn.server_config.take();
                    let session_id = conn.session_id.take().unwrap_or_default();
                    let is_new_session = conn.is_new_session;
                    let addr_str = conn.addr.ip().to_string();

                    let mut response = resp;

                    if is_new_session {
                        response = response.header(
                            "Set-Cookie",
                            &format!("session_id={session_id}; Path=/; HttpOnly"),
                        );
                    }
                    response = response
                        .header("Server", "rust-localserver/0.1")
                        .header("Connection", "close");

                    log::info!("{} CGI -> {}", addr_str, response.status.code());

                    conn.start_response(response);

                    let _ = self.poll.registry().reregister(
                        &mut conn.stream,
                        conn.token,
                        Interest::WRITABLE,
                    );
                }
            }
        }
    }

    fn handle_write(&mut self, token: Token) {
        let conn = match self.connections.get_mut(&token) {
            Some(c) if c.state == ConnectionState::Writing => c,
            _ => return,
        };

        let writer = match conn.writer.as_mut() {
            Some(w) => w,
            None => {
                conn.state = ConnectionState::Closing;
                return;
            }
        };

        match writer.write_to(&mut conn.stream) {
            crate::http::WriteResult::Done => {
                conn.state = ConnectionState::Closing;
            }
            crate::http::WriteResult::WouldBlock => {
                // Will retry on next writable event
            }
            crate::http::WriteResult::Error(e) => {
                log::debug!("Write error on {token:?}: {e}");
                conn.state = ConnectionState::Closing;
            }
        }
    }

    /// Add common headers (session, server, connection) and start writing.
    fn finalize_response(
        &mut self,
        token: Token,
        response: Response,
        _server_config: &crate::config::ServerConfig,
        session_id: &str,
        is_new_session: bool,
        addr: &str,
        method: &str,
        uri: &str,
    ) {
        let mut response = response;

        if is_new_session {
            response = response.header(
                "Set-Cookie",
                &format!("session_id={session_id}; Path=/; HttpOnly"),
            );
        }
        response = response
            .header("Server", "rust-localserver/0.1")
            .header("Connection", "close");

        log::info!("{} {} {} -> {}", addr, method, uri, response.status.code());

        self.start_writing(token, response);
    }

    fn start_writing(&mut self, token: Token, response: Response) {
        let conn = match self.connections.get_mut(&token) {
            Some(c) => c,
            None => return,
        };

        conn.start_response(response);

        let _ = self.poll.registry().reregister(
            &mut conn.stream,
            conn.token,
            Interest::WRITABLE,
        );
    }

    fn reap_timed_out(&mut self) {
        let now = Instant::now();
        let mut timed_out = Vec::new();

        for (&token, conn) in &self.connections {
            match conn.state {
                ConnectionState::Reading => {
                    if now.duration_since(conn.created_at) > REQUEST_TIMEOUT {
                        timed_out.push(token);
                    }
                }
                ConnectionState::WaitingCgi => {
                    // CGI has its own deadline checked in poll_cgi,
                    // but also enforce the global write timeout as a safety net
                    if now.duration_since(conn.created_at) > WRITE_TIMEOUT {
                        timed_out.push(token);
                    }
                }
                ConnectionState::Writing => {
                    if now.duration_since(conn.created_at) > WRITE_TIMEOUT {
                        timed_out.push(token);
                    }
                }
                _ => {}
            }
        }

        for token in timed_out {
            if let Some(conn) = self.connections.get_mut(&token) {
                if conn.state == ConnectionState::Reading {
                    let port = conn.server_port;
                    let server_config = self
                        .config
                        .servers
                        .iter()
                        .find(|s| s.ports.contains(&port))
                        .cloned()
                        .unwrap_or_else(|| self.config.servers[0].clone());
                    let resp = error::error_response(StatusCode::RequestTimeout, &server_config);
                    log::debug!("Timeout for {token:?}");
                    self.start_writing(token, resp);
                } else if conn.state == ConnectionState::WaitingCgi {
                    // Kill CGI child if still running
                    if let Some(ref mut pending) = conn.pending_cgi {
                        let _ = pending.child.kill();
                        let _ = pending.child.wait();
                    }
                    conn.pending_cgi = None;
                    conn.state = ConnectionState::Closing;
                    log::debug!("CGI timeout for {token:?}");
                } else {
                    conn.state = ConnectionState::Closing;
                }
            }
        }
    }

    fn reap_closing(&mut self) {
        let closing: Vec<Token> = self
            .connections
            .iter()
            .filter(|(_, c)| c.state == ConnectionState::Closing)
            .map(|(&t, _)| t)
            .collect();

        for token in closing {
            if let Some(mut conn) = self.connections.remove(&token) {
                // Kill any lingering CGI child
                if let Some(ref mut pending) = conn.pending_cgi {
                    let _ = pending.child.kill();
                    let _ = pending.child.wait();
                }
                let _ = self.poll.registry().deregister(&mut conn.stream);
                log::debug!("Closed connection {token:?}");
            }
        }
    }
}
