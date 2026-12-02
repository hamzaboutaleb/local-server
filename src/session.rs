use std::collections::HashMap;
use std::io::Read;
use std::time::{Duration, Instant};

#[allow(dead_code)]
pub struct Session {
    pub id: String,
    pub data: HashMap<String, String>,
    pub created_at: Instant,
    pub last_accessed: Instant,
}

pub struct SessionStore {
    sessions: HashMap<String, Session>,
    ttl: Duration,
}

impl SessionStore {
    pub fn new(ttl: Duration) -> Self {
        Self {
            sessions: HashMap::new(),
            ttl,
        }
    }

    pub fn get_or_create(&mut self, cookie_header: Option<&str>) -> (&Session, bool) {
        if let Some(header) = cookie_header {
            let cookies = parse_cookies(header);
            if let Some(sid) = cookies.get("session_id") {
                if self.sessions.contains_key(sid) {
                    let session = self.sessions.get_mut(sid).unwrap();
                    if session.last_accessed.elapsed() < self.ttl {
                        session.last_accessed = Instant::now();
                        let session = self.sessions.get(sid).unwrap();
                        return (session, false);
                    } else {
                        self.sessions.remove(sid);
                    }
                }
            }
        }

        let id = generate_session_id();
        let session = Session {
            id: id.clone(),
            data: HashMap::new(),
            created_at: Instant::now(),
            last_accessed: Instant::now(),
        };
        self.sessions.insert(id.clone(), session);
        (self.sessions.get(&id).unwrap(), true)
    }

    pub fn cleanup(&mut self) {
        let ttl = self.ttl;
        self.sessions
            .retain(|_, s| s.last_accessed.elapsed() < ttl);
    }
}

pub fn parse_cookies(header: &str) -> HashMap<String, String> {
    header
        .split(';')
        .filter_map(|pair| {
            let mut parts = pair.trim().splitn(2, '=');
            let key = parts.next()?.to_string();
            let value = parts.next()?.to_string();
            Some((key, value))
        })
        .collect()
}

fn generate_session_id() -> String {
    let mut buf = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    } else {
        // Fallback: use timestamp-based ID
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let bytes = now.as_nanos().to_le_bytes();
        buf[..bytes.len()].copy_from_slice(&bytes);
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}
