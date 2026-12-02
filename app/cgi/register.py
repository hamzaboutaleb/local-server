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
elif len(username) < 3:
    auth.json_response({"ok": False, "error": "Username must be at least 3 characters"}, "400 Bad Request")
elif len(password) < 4:
    auth.json_response({"ok": False, "error": "Password must be at least 4 characters"}, "400 Bad Request")
else:
    ok, msg = auth.register_user(username, password)
    if ok:
        auth.json_response({"ok": True})
    else:
        auth.json_response({"ok": False, "error": msg}, "409 Conflict")
