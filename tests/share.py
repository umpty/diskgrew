"""Serves a directory with one file over WebDAV, on the port that is asked for."""

import http.server
import sys

CONTENT = b"content\n"
ENTRY = """<D:response><D:href>{}</D:href><D:propstat><D:prop>
<D:getlastmodified>Sun, 27 Dec 2026 12:00:00 GMT</D:getlastmodified>
<D:creationdate>2026-12-27T12:00:00Z</D:creationdate>
<D:getcontentlength>{}</D:getcontentlength><D:resourcetype>{}</D:resourcetype>
</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"""


class Share(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def answer(self, code, body=b"", kind="text/plain"):
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        self.send_response(code)
        self.send_header("DAV", "1, 2")
        self.send_header("Allow", "OPTIONS, GET, HEAD, PROPFIND")
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def do_OPTIONS(self):
        self.answer(200)

    def do_GET(self):
        is_file = self.path == "/file"
        self.answer(200 if is_file else 404, CONTENT if is_file else b"")

    do_HEAD = do_GET

    def do_PROPFIND(self):
        if self.path not in ("/", "/file"):
            self.answer(404)
            return
        file = ENTRY.format("/file", len(CONTENT), "")
        root = ENTRY.format("/", 0, "<D:collection/>")
        entries = file if self.path == "/file" else root
        if self.path == "/" and self.headers.get("Depth") != "0":
            entries += file
        body = f'<?xml version="1.0"?><D:multistatus xmlns:D="DAV:">{entries}</D:multistatus>'
        self.answer(207, body.encode(), "application/xml")


http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Share).serve_forever()
