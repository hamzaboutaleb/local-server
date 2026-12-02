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

content_type = os.environ.get('CONTENT_TYPE', '')
content_length = int(os.environ.get('CONTENT_LENGTH', '0'))
upload_dir = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'uploads')
os.makedirs(upload_dir, exist_ok=True)

body = sys.stdin.buffer.read(content_length) if content_length > 0 else sys.stdin.buffer.read()

if 'multipart/form-data' in content_type:
    # Parse multipart
    boundary = None
    for part in content_type.split(';'):
        part = part.strip()
        if part.startswith('boundary='):
            boundary = part[len('boundary='):]
            break

    if not boundary:
        auth.json_response({"ok": False, "error": "No boundary in multipart"}, "400 Bad Request")
        sys.exit(0)

    delimiter = ('--' + boundary).encode()
    parts = body.split(delimiter)
    filename = None

    for part in parts:
        if b'Content-Disposition' not in part:
            continue

        # Find headers end
        sep = part.find(b'\r\n\r\n')
        if sep == -1:
            continue

        headers_raw = part[:sep].decode('utf-8', errors='replace')
        file_data = part[sep + 4:]
        # Strip trailing \r\n
        if file_data.endswith(b'\r\n'):
            file_data = file_data[:-2]

        # Extract filename
        for line in headers_raw.split('\r\n'):
            if 'filename=' in line.lower():
                for segment in line.split(';'):
                    segment = segment.strip()
                    if segment.lower().startswith('filename='):
                        filename = segment.split('=', 1)[1].strip('"')
                        break

        if filename and file_data:
            # Sanitize
            safe_name = os.path.basename(filename)
            if not safe_name:
                safe_name = 'upload'
            filepath = os.path.join(upload_dir, safe_name)
            with open(filepath, 'wb') as f:
                f.write(file_data)
            auth.json_response({"ok": True, "filename": safe_name})
            sys.exit(0)

    auth.json_response({"ok": False, "error": "No file found in upload"}, "400 Bad Request")
else:
    # Raw body upload
    import time
    filename = f"upload_{int(time.time())}"
    filepath = os.path.join(upload_dir, filename)
    with open(filepath, 'wb') as f:
        f.write(body)
    auth.json_response({"ok": True, "filename": filename})
