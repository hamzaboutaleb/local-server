#!/usr/bin/env python3
import os
import sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import auth

cookie = os.environ.get('HTTP_COOKIE', '')
auth.destroy_session(cookie)
auth.json_response(
    {"ok": True},
    extra_headers=["Set-Cookie: auth_token=; Path=/; HttpOnly; Max-Age=0"]
)
