"""Hosted macOS only. Real resolver and HTTPS, trust scoped to the test client."""
from contextlib import ExitStack
from http.client import HTTPSConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import platform
import select
import signal
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
BASE = 'ci-initial.hub.xjtu.cn'
NEW = 'ci-added.hub.xjtu.cn'


class Atlas(BaseHTTPRequestHandler):
    port = None
    requests = 0

    def do_GET(self):
        assert self.path == '/api/v1/nodes?group=test'
        assert self.headers['X-XJTU-Atlas-Secret'] == 'X-XJTU-Atlas-Secret'
        Atlas.requests += 1
        services = {BASE: 8080}
        if self.port:
            services[NEW] = self.port
        node = dict(group='test', campus_ip='10.12.0.5', services=[
            dict(service_name=name.split('.')[0], port=port, protocol='http', healthy=True)
            for name, port in services.items()
        ])
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(dict(ttl=45, nodes=[node])).encode())


def until(predicate, message):
    for _ in range(60):
        if predicate():
            return
        time.sleep(0.2)
    raise RuntimeError(message)


def lookup(name):
    try:
        return set(socket.gethostbyname_ex(name)[2])
    except socket.gaierror:
        return set()


def close_server(server):
    if server.poll() is None:
        server.terminate()
        try:
            server.wait(timeout=4)
        except subprocess.TimeoutExpired:
            server.kill()
            server.wait()


def run(binary):
    # Load the same loopback and resolver primitives embedded by macos/mod.rs.
    helpers = ROOT / 'app/src/macos'
    sys.path.insert(0, str(helpers))
    import loopback as helper
    from macos_recovery import Journal
    source = ROOT / 'app/src/macos/session.py'
    exec(compile(source.read_text(), str(source), 'exec'), vars(helper))
    assert not helper.RESOLVER.exists() and not helper.RESOLVER.is_symlink()
    with tempfile.TemporaryDirectory(dir='/private/tmp') as tmp:
        journal = Journal(Path(tmp))
        with ExitStack() as stack:
            ip, listener = helper.bind_entry(stack, journal)
            atlas = stack.enter_context(HTTPServer(('127.0.0.1', 0), Atlas))
            # Drop root for the entire Rust process, including private key generation.
            child = subprocess.Popen([binary, str(atlas.server_port)], stdin=listener,
                                     stdout=subprocess.PIPE, user=int(os.environ['SUDO_UID']),
                                     group=int(os.environ['SUDO_GID']), extra_groups=[])
            stack.callback(close_server, child)
            threading.Thread(target=atlas.serve_forever, daemon=True).start()
            stack.callback(atlas.shutdown)
            assert select.select([child.stdout], [], [], 15)[0], 'No certificate'
            size = int.from_bytes(child.stdout.read(4), 'big')
            assert 0 < size < 16384
            der = child.stdout.read(size)
            details = subprocess.check_output(['/usr/bin/openssl', 'x509', '-inform', 'DER',
                                               '-noout', '-text'], input=der).decode()
            helper.check_leaf(details, [helper.HUB_PATTERN])
            # Apple Python uses LibreSSL, which requires a CA in its trust
            # store. Validate both names with Security.framework instead,
            # then pin those exact DER bytes before sending any HTTP data.
            cert = Path(tmp) / 'live.der'
            cert.write_bytes(der)
            for name in (BASE, NEW):
                subprocess.run(['/usr/bin/security', 'verify-cert', '-L', '-c', cert,
                                '-r', cert, '-p', 'ssl', '-n', name], check=True)
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
            ctx.check_hostname = False
            ctx.verify_mode = ssl.CERT_NONE
            helper.resolver(stack, journal)

            def endpoint(name, cached=False):
                if not cached and lookup(name) != {ip}:
                    return None
                connection = HTTPSConnection(name, context=ctx, timeout=3)
                try:
                    if cached:
                        raw = socket.create_connection((ip, 443), timeout=3)
                        connection.sock = ctx.wrap_socket(raw, server_hostname=name)
                    else:
                        connection.connect()
                    assert connection.sock.getpeername()[0] == ip
                    if connection.sock.getpeercert(binary_form=True) != der:
                        raise ssl.SSLCertVerificationError('Unexpected Charon leaf')
                    connection.request('GET', '/')
                    response = connection.getresponse()
                    return response.status if cached else response.read().decode()
                finally:
                    connection.close()

            until(lambda: endpoint(BASE) == '10.12.0.5:8080', 'Initial service unavailable')
            assert Atlas.requests == 1, 'Unexpected Atlas requests for a known service'
            Atlas.port = 8100
            until(lambda: endpoint(NEW) == '10.12.0.5:8100', 'DNS miss did not refresh')
            for _ in range(4):
                assert endpoint(NEW) == '10.12.0.5:8100'
            assert Atlas.requests == 2, 'Cache hit contacted Atlas'
            Atlas.port = 8200
            child.send_signal(signal.SIGUSR1)
            until(lambda: endpoint(NEW) == '10.12.0.5:8200', 'Manual refresh failed')
            Atlas.port = None
            child.send_signal(signal.SIGUSR1)
            until(lambda: Atlas.requests >= 4, 'Removal refresh did not reach Atlas')
            # OS and browser caches can outlive a TTL=0 response. Check the
            # actual DNS answer and independently exercise a stale connection.
            def withdrawn():
                reply = subprocess.check_output([
                    '/usr/bin/dig', '@127.0.0.1', '-p', '15353', NEW + '.', 'A',
                    '+noedns', '+tries=1', '+time=2', '+noall', '+comments'
                ], text=True, timeout=4)
                return 'status: NXDOMAIN' in reply and 'ANSWER: 0' in reply

            until(withdrawn, 'Removed service still published in Charon DNS')
            assert endpoint(NEW, cached=True) == 421, 'Cached IP still forwarded'
            print('System lookup after withdrawal:', lookup(NEW))
            assert endpoint(BASE) == '10.12.0.5:8080' and child.poll() is None
        assert not journal.data and not helper.RESOLVER.exists()
        assert ip not in helper.addresses('lo0')
    print('Verified live Atlas add, port change, withdrawal and cleanup with one TLS leaf')


if __name__ == '__main__':
    required = dict(GITHUB_ACTIONS='true', RUNNER_ENVIRONMENT='github-hosted',
                    RUNNER_OS='macOS', RUNNER_ARCH='ARM64')
    if (platform.system() != 'Darwin' or platform.machine() != 'arm64' or not __debug__
            or any(os.getenv(k) != v for k, v in required.items())):
        sys.exit('Only supported on disposable GitHub-hosted macOS ARM64 runners')
    if os.geteuid():
        subprocess.run(['/usr/bin/sudo', '-n', '/usr/bin/env',
                        *[f'{k}={v}' for k, v in required.items()],
                        '/usr/bin/python3', '-ISB', __file__, sys.argv[1]], check=True)
    elif int(os.environ['SUDO_UID']) > 0:
        run(Path(sys.argv[1]).resolve(strict=True))
    else:
        sys.exit('Expected a non-root runner user')
