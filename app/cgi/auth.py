"""Shared auth helpers for CGI scripts."""
import hashlib
import json
import os
import secrets

DATA_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'data')
USERS_FILE = os.path.join(DATA_DIR, 'users.json')
SESSIONS_FILE = os.path.join(DATA_DIR, 'sessions.json')


def _load_json(path):
    if not os.path.exists(path):
        return {}
    with open(path) as f:
        return json.load(f)


def _save_json(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, 'w') as f:
        json.dump(data, f, indent=2)


def hash_password(password):
    return hashlib.sha256(password.encode()).hexdigest()


def register_user(username, password):
    users = _load_json(USERS_FILE)
    if username in users:
        return False, "Username already taken"
    users[username] = hash_password(password)
    _save_json(USERS_FILE, users)
    return True, "OK"


def verify_user(username, password):
    users = _load_json(USERS_FILE)
    if username not in users:
        return False
    return users[username] == hash_password(password)


def create_session(username):
    sessions = _load_json(SESSIONS_FILE)
    token = secrets.token_hex(16)
    sessions[token] = username
    _save_json(SESSIONS_FILE, sessions)
    return token


def get_session_user(cookie_header):
    """Parse auth_token from cookie header and return username or None."""
    if not cookie_header:
        return None
    cookies = {}
    for pair in cookie_header.split(';'):
        pair = pair.strip()
        if '=' in pair:
            k, v = pair.split('=', 1)
            cookies[k.strip()] = v.strip()
    token = cookies.get('auth_token')
    if not token:
        return None
    sessions = _load_json(SESSIONS_FILE)
    return sessions.get(token)


def destroy_session(cookie_header):
    if not cookie_header:
        return
    cookies = {}
    for pair in cookie_header.split(';'):
        pair = pair.strip()
        if '=' in pair:
            k, v = pair.split('=', 1)
            cookies[k.strip()] = v.strip()
    token = cookies.get('auth_token')
    if not token:
        return
    sessions = _load_json(SESSIONS_FILE)
    sessions.pop(token, None)
    _save_json(SESSIONS_FILE, sessions)


def parse_form(body):
    """Parse application/x-www-form-urlencoded body."""
    from urllib.parse import unquote_plus
    params = {}
    for pair in body.split('&'):
        if '=' in pair:
            k, v = pair.split('=', 1)
            params[unquote_plus(k)] = unquote_plus(v)
    return params


def json_response(data, status="200 OK", extra_headers=None):
    """Print a JSON CGI response."""
    print(f"Status: {status}")
    print("Content-Type: application/json")
    if extra_headers:
        for h in extra_headers:
            print(h)
    print()
    print(json.dumps(data))
