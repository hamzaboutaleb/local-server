#!/usr/bin/env python3
import os
import sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import auth

body = sys.stdin.read()
params = auth.parse_form(body)

username = params.get('username', '').strip()
password = params.get('password', '')

if not username or not password:
    auth.json_response({"ok": False, "error": "Username and password required"}, "400 Bad Request")
elif auth.verify_user(username, password):
    token = auth.create_session(username)
    auth.json_response(
        {"ok": True, "username": username},
        extra_headers=[f"Set-Cookie: auth_token={token}; Path=/; HttpOnly"]
    )
else:
    auth.json_response({"ok": False, "error": "Invalid username or password"}, "401 Unauthorized")
