#!/usr/bin/env python3
import os
import sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import auth

# Check auth
cookie = os.environ.get('HTTP_COOKIE', '')
username = auth.get_session_user(cookie)
if not username:
    auth.json_response({"ok": False, "error": "Not authenticated"}, "401 Unauthorized")
    sys.exit(0)

upload_dir = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'uploads')
files = []

if os.path.isdir(upload_dir):
    for name in sorted(os.listdir(upload_dir)):
        filepath = os.path.join(upload_dir, name)
        if os.path.isfile(filepath):
            files.append({
                "name": name,
                "size": os.path.getsize(filepath)
            })

auth.json_response({"ok": True, "files": files})
