use std::net::SocketAddr;
use std::time::Instant;

use mio::net::TcpStream;
use mio::Token;

use crate::cgi::PendingCgi;
use crate::config::ServerConfig;
use crate::http::{ParserLimits, RequestParser, Response, ResponseWriter};

#[derive(Debug, PartialEq)]
pub enum ConnectionState {
    Reading,
    WaitingCgi,
    Writing,
    Closing,
}

#[allow(dead_code)]
pub struct Connection {
    pub stream: TcpStream,
    pub token: Token,
    pub state: ConnectionState,
    pub parser: RequestParser,
    pub writer: Option<ResponseWriter>,
    pub pending_cgi: Option<PendingCgi>,
    pub created_at: Instant,
    pub listener_token: Token,
    pub addr: SocketAddr,
    pub server_port: u16,
    /// Cached for building responses after CGI/async operations
    pub server_config: Option<ServerConfig>,
    pub session_id: Option<String>,
    pub is_new_session: bool,
}

impl Connection {
    pub fn new(
        stream: TcpStream,
        token: Token,
        listener_token: Token,
        addr: SocketAddr,
        server_port: u16,
        limits: ParserLimits,
    ) -> Self {
        Self {
            stream,
            token,
            state: ConnectionState::Reading,
            parser: RequestParser::new(limits),
            writer: None,
            pending_cgi: None,
            created_at: Instant::now(),
            listener_token,
            addr,
            server_port,
            server_config: None,
            session_id: None,
            is_new_session: false,
        }
    }

    pub fn start_response(&mut self, response: Response) {
        self.writer = Some(ResponseWriter::new(response));
        self.state = ConnectionState::Writing;
    }

    pub fn start_cgi(&mut self, pending: PendingCgi) {
        self.pending_cgi = Some(pending);
        self.state = ConnectionState::WaitingCgi;
    }
}
