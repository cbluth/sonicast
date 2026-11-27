"""Serve www/ over HTTPS so phones on the LAN get a secure context (mic + AudioWorklet).
Usage: python3 tools/serve_https.py <cert.pem> <key.pem> [port]"""
import http.server, ssl, sys, functools, os
cert, key = sys.argv[1], sys.argv[2]
port = int(sys.argv[3]) if len(sys.argv) > 3 else 8443
root = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'www')
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=root)
srv = http.server.ThreadingHTTPServer(('0.0.0.0', port), handler)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain(cert, key)
srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
print(f'serving https://0.0.0.0:{port}/ (self-signed: accept the browser warning once)')
srv.serve_forever()
