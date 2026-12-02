#!/usr/bin/env python3
import os
import sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import auth

cookie = os.environ.get('HTTP_COOKIE', '')
username = auth.get_session_user(cookie)

if username:
    auth.json_response({"ok": True, "username": username})
else:
    auth.json_response({"ok": False, "error": "Not authenticated"}, "401 Unauthorized")
