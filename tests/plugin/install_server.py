"""Stands in for GitHub in the tests of `:Querent install`: serves a folder over HTTPS on a free
port of this computer, and the same over plain HTTP on another one, and prints both ports.

- A file with a file `<name>.cut` next to it is sent only halfway, with the length of the whole
  one, as when a download is cut off.
- With `<name>.stall` next to it, the first half is sent and then nothing any more.
- Over HTTPS, a path that begins with `/to-http/` is redirected to the plain server.

    python3 -I install_server.py <folder> <certificate> <key>
"""

import functools
import http.server
import os
import ssl
import sys
import threading


class Handler(http.server.SimpleHTTPRequestHandler):
    plain_port = None

    def do_GET(self):
        if self.plain_port and self.path.startswith("/to-http/"):
            self.send_response(302)
            self.send_header("Location", "http://localhost:%d/%s" % (self.plain_port, self.path[9:]))
            self.end_headers()
            return
        path = self.translate_path(self.path)
        stall = os.path.exists(path + ".stall")
        if not (stall or os.path.exists(path + ".cut")):
            return super().do_GET()
        with open(path, "rb") as file:
            content = file.read()
        self.send_response(200)
        self.send_header("Content-Length", str(len(content)))
        self.end_headers()
        self.wfile.write(content[: len(content) // 2])
        self.wfile.flush()
        if stall:
            threading.Event().wait()
        self.close_connection = True

    def log_message(self, *arguments):
        pass


def server(folder, plain_port):
    handler = type("Its", (Handler,), {"plain_port": plain_port})
    made = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(handler, directory=folder))
    made.daemon_threads = True
    return made


folder, certificate, key = sys.argv[1:]
plain = server(folder, None)
secure = server(folder, plain.server_address[1])
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(certificate, key)
secure.socket = context.wrap_socket(secure.socket, server_side=True)
threading.Thread(target=plain.serve_forever, daemon=True).start()
print(secure.server_address[1], plain.server_address[1], flush=True)
secure.serve_forever()
