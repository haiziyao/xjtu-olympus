"""macOS temporary OpenLife integration. Only the supervisor needs sudo."""
import errno
import hashlib
import secrets
import os
from pathlib import Path
import pwd
import re
import select
import signal
import socket
import subprocess as sp
import sys
import tempfile
import time
from contextlib import ExitStack

sys.path.append(str(Path(__file__).resolve().parent))
from macos_bypass import Bypass
from macos_recovery import locked

HOST = 'openlife.hub.xjtu.cn'
HUB_PATTERN = '*.hub.xjtu.cn'
SERVICE_HOST = re.compile(r'[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.hub\.xjtu\.cn')
SEC = '/usr/bin/security'
CHAIN = '/Library/Keychains/System.keychain'
SIGNALS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)


def stop(*_):
    raise KeyboardInterrupt


def close_server(server):
    if server.poll() is None:
        server.terminate()
        try:
            server.wait(timeout=4)
        except sp.TimeoutExpired:
            server.kill()
            server.wait()


def installed(fingerprint):
    result = sp.check_output([SEC, 'find-certificate', '-a', '-Z', CHAIN], timeout=15)
    return fingerprint.encode() in result.upper()


# Shell sessions already have an interactive audit session. A graphical
# administrator helper supplies the console bootstrap for trust operations.
ADMIN_PREFIX = []


def trust_command(*args):
    return sp.run([*ADMIN_PREFIX, SEC, *args], check=True, capture_output=True, timeout=90)


def no_admin_trust():
    query = sp.run([SEC, 'dump-trust-settings', '-d'], capture_output=True,
                   env={'LC_ALL': 'C', 'PATH': '/usr/bin:/bin'}, timeout=10)
    return (query.returncode == 1 and
            b'No Trust Settings were found' in query.stderr + query.stdout)


def untrust(cert, fingerprint, journal):
    if installed(fingerprint):
        # add-trusted-cert can add the leaf before authorization fails.
        # Missing trust is different from an authorization error.
        if not no_admin_trust():
            try:
                trust_command('remove-trusted-cert', '-d', cert)
            except sp.CalledProcessError as error:
                diagnostic = (error.stderr or b'') + (error.stdout or b'')
                if (b'-25300' not in diagnostic and
                        b'The specified item could not be found in the keychain' not in diagnostic):
                    raise
        if installed(fingerprint):
            sp.run([SEC, 'delete-certificate', '-Z', fingerprint, CHAIN], check=True)
    if journal:
        journal.set('cert')


def boot_session():
    return sp.check_output(['/usr/sbin/sysctl', '-n', 'kern.bootsessionuuid'],
                           text=True, timeout=5).strip()


def recover(journal):
    if not journal.data:
        return
    print('发现上次未完成的清理，尝试恢复 Charon 的临时设置。')
    # Attempt every independent cleanup even if one of them fails.
    with ExitStack() as cleanup:
        if 'alias' in journal.data:
            cleanup.callback(recover_alias, journal)
        if 'cert' in journal.data:
            cleanup.callback(recover_cert, journal)
        for host in journal.data.get('hosts', []):
            cleanup.callback(Bypass('Wi-Fi', host, journal, recovering=True).restore)


def recover_cert(journal):
    blob = bytes.fromhex(journal.data['cert'])
    with tempfile.TemporaryDirectory(dir=journal.directory) as tmp:
        path = Path(tmp) / 'session.der'
        path.write_bytes(blob)
        untrust(path, hashlib.sha256(blob).hexdigest().upper(), journal)


def recover_alias(journal):
    ip, boot = journal.data['alias']
    if ip not in {f'127.0.0.{i}' for i in range(2, 255)}:
        raise RuntimeError('无效的回环地址记录')
    if boot == boot_session() and addresses('lo0').get(ip) == '0xffffffff':
        # Never disconnect another listener or kill a process by a stale PID.
        with socket.socket() as probe:
            try:
                probe.bind((ip, 443))
            except OSError as exc:
                raise RuntimeError(f'{ip}:443 仍被占用，保留回环地址待下次恢复') from exc
            remove_alias(ip)
    journal.set('alias')


def policy(hosts=(HOST,)):
    data = sp.check_output(['/usr/sbin/scutil', '--proxy'], text=True, timeout=5)
    if re.search(r'ProxyAuto(Config|Discovery)Enable : 1', data):
        raise RuntimeError('不覆盖 PAC 或自动代理发现')
    enabled = bool(re.search(r'(?:HTTPS?|SOCKS)Enable : 1', data))
    return enabled, set(hosts).issubset(data.lower().split())


IFCONFIG = '/sbin/ifconfig'


def addresses(interface):
    data = sp.check_output([IFCONFIG, interface], text=True, timeout=5)
    return dict(re.findall(r'^\s*inet ([0-9.]+) netmask (0x[0-9a-f]+)', data, re.M))


def remove_alias(ip, journal=None):
    if addresses('lo0').get(ip) == '0xffffffff':
        sp.run([IFCONFIG, 'lo0', 'inet', ip, '-alias'], check=True)
    if journal:
        journal.set('alias')


PREFERRED = '127.0.0.2'


def add_alias(stack, ip, journal=None):
    boot = boot_session() if journal else None
    # Defer interrupts until the successful addition has a cleanup callback.
    old = signal.pthread_sigmask(signal.SIG_BLOCK, SIGNALS)
    try:
        sp.run([IFCONFIG, 'lo0', 'inet', ip, 'netmask', '255.255.255.255', 'alias'], check=True)
        stack.callback(remove_alias, ip, journal)
        if journal:
            journal.set('alias', [ip, boot])
    finally:
        signal.pthread_sigmask(signal.SIG_SETMASK, old)
    if addresses('lo0').get(ip) != '0xffffffff':
        raise RuntimeError('未能确认独立回环地址')


def bind_entry(stack, journal=None):
    # Only one random alternative. A wildcard listener can block every alias.
    for fallback in (False, True):
        used = addresses('-a')
        if fallback:
            free = [f'127.0.0.{n}' for n in range(3, 255) if f'127.0.0.{n}' not in used]
            if not free:
                raise RuntimeError('没有可用的独立回环地址')
            ip = secrets.choice(free)
        else:
            ip = PREFERRED
            if ip in used:
                print(f'首选地址 {ip} 已分配，随机选择备用地址')
                continue
        with ExitStack() as attempt:
            add_alias(attempt, ip, journal)
            listener = attempt.enter_context(socket.socket())
            try:
                listener.bind((ip, 443))
                listener.listen(128)
            except OSError as exc:
                if exc.errno != errno.EADDRINUSE:
                    raise
                if fallback:
                    raise RuntimeError(f'备用入口 {ip}:443 也被占用，停止接入') from exc
                print(f'首选入口 {ip}:443 已被占用，随机选择备用地址')
                continue
            stack.enter_context(attempt.pop_all())
            print(f'Charon HTTPS 入口 {ip}:443')
            return ip, listener


def host_list(line, atlas):
    names = [part[6:] for part in line.split() if part.startswith('hosts=')]
    if not atlas and not names:
        return [HOST]
    if len(names) != 1:
        raise RuntimeError('域名列表缺失或重复')
    hosts = names[0].split(',')
    if (len(set(hosts)) != len(hosts) or any(not SERVICE_HOST.fullmatch(h) for h in hosts)
            or (not atlas and hosts != [HOST])):
        raise RuntimeError('域名未授权或重复')
    return hosts


def check_leaf(details, hosts):
    fields = re.findall(r'X509v3 Subject Alternative Name:[^\n]*\n[ \t]*([^\n]+)', details)
    expected = sorted('DNS:' + h for h in hosts)
    if ('CA:FALSE' not in details or 'TLS Web Server Authentication' not in details
            or len(fields) != 1 or sorted(fields[0].strip().split(', ')) != expected):
        raise RuntimeError('证书 SAN 或用途与已授权服务不符')


def verify_page(status, body, atlas):
    # API services may respond to GET / with 401, 404 or 405. System
    # integration checks HTTPS reachability separately from app health.
    if atlas and 200 <= status <= 599:
        print(f'HTTPS 已返回 HTTP {status}，响应 {len(body)} 字节')
        return
    if status != 200 or not body or b'Welcome to XJTU-Launcher' not in body:
        raise RuntimeError(f'HTTPS 页面检查失败 HTTP {status}，响应 {len(body)} 字节')
    print(f'HTTPS 页面检查成功 HTTP 200，响应 {len(body)} 字节')


def supervise(html, work, child, uid, gid, stack, journal=None):
    # The privileged process never handles web requests or receives a private key.
    options = sys.argv[2:]
    atlas = '--atlas' in options
    mode = [arg for arg in options if arg != '--atlas']
    executable = 'target/debug/charon-runtime' if atlas else 'target/debug/examples/openlife'
    ip, listener = bind_entry(stack, journal)
    with listener:
        out = work / 'public'
        out.mkdir()
        os.chown(out, uid, gid)
        os.chmod(work, 0o711)
        der = out / 'leaf.der'
        server = sp.Popen([executable, html, '15353', 'inherited', der],
                          stdin=listener, stdout=sp.PIPE, **child)
        stack.callback(close_server, server)
    if not select.select([server.stdout], [], [], 30)[0]:
        raise RuntimeError('等待 Charon 启动超时')
    line = server.stdout.readline()
    if not line.startswith(f'dns=127.0.0.1:15353 https={ip}:443 '.encode()):
        raise RuntimeError('Charon 启动失败，正在清理独立回环地址')
    hosts = host_list(line.decode(), atlas)
    primary = hosts[0]
    scope = [HUB_PATTERN] if atlas else hosts
    print('本次服务域名', ', '.join(hosts))
    # Drain access logs without executing any user-controlled code as root.
    import threading
    threading.Thread(target=lambda: drain(server.stdout), daemon=True).start()
    for host in hosts:
        if set(socket.gethostbyname_ex(host)[2]) != {ip}:
            raise RuntimeError(f'{host} 系统解析未命中独立回环')
    cert = work / 'session.der'
    with os.fdopen(os.open(der, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), 'rb') as f:
        blob = f.read(8192)
    if not 0 < len(blob) < 8192:
        raise RuntimeError('无效的证书长度')
    cert.write_bytes(blob)
    fingerprint = hashlib.sha256(blob).hexdigest().upper()
    print('临时证书 SHA256', fingerprint)
    sp.run([SEC, 'verify-cert', '-L', '-c', cert, '-r', cert, '-p', 'ssl', '-n', primary], check=True)
    if mode != ['--system-integration']:
        # One-shot check, no changes to proxy settings or keychain.
        import ssl
        import http.client
        ctx = ssl.create_default_context(cadata=blob)
        ctx.verify_flags |= getattr(ssl, 'VERIFY_X509_PARTIAL_CHAIN', 0x80000)
        conn = http.client.HTTPSConnection(primary, timeout=50, context=ctx)
        try:
            conn.connect()
            if conn.sock.getpeername() != (ip, 443):
                raise RuntimeError('连接未到达专用回环入口')
            conn.request('GET', '/')
            response = conn.getresponse()
            verify_page(response.status, response.read(), atlas)
            print('独立回环、系统 DNS、HTTPS 和页面已验证。')
        finally:
            conn.close()
        if mode != ['--interactive'] or not sys.stdin.isatty():
            return
        print('可选的日常浏览器验收将在系统钥匙串中临时信任本次非 CA 证书（本机所有用户），')
        print('并在系统代理启用时仅为以下域名增加 Wi-Fi 代理例外', ', '.join(scope))
        print('Ctrl+C 停止并清理，最长 12 小时。直接回车则清理退出。')
        try:
            answer = input('允许以上变更并继续验收请输入 YES：').strip()
        except EOFError:
            print('终端输入已关闭，结束自检，不更改系统信任和代理。')
            return
        if answer.upper() != 'YES':
            print('未确认系统接入，结束自检，不更改系统信任和代理。')
            return
        print('已确认系统接入，开始校验证书及代理配置。')
    bypasses = [Bypass('Wi-Fi', host, journal) for host in scope]
    policy()
    # Chromium ignores policy-string trust entries. Verify the leaf
    # before adding it, and restrict the temporary trust to SSL.
    details = sp.check_output(['/usr/bin/openssl', 'x509', '-inform', 'DER',
                               '-in', cert, '-noout', '-text'], text=True)
    check_leaf(details, scope)
    print('正在添加本次临时 SSL 信任。')
    if installed(fingerprint):
        raise RuntimeError('同一证书已存在，保留原有系统信任')
    if journal:
        journal.set('cert', blob.hex())
    stack.callback(untrust, cert, fingerprint, journal)
    sp.run([SEC, 'add-trusted-cert', '-d', '-p', 'ssl', '-r', 'trustRoot',
            '-k', CHAIN, cert], check=True)
    for bypass in bypasses:
        stack.callback(bypass.restore)
    last_write = None
    verified = None
    deadline = time.monotonic() + 12 * 3600
    while time.monotonic() < deadline:
        if server.poll() is not None:
            raise RuntimeError('Charon 已退出')
        active, exempt = policy(scope)
        if active and not exempt:
            if last_write is not None and time.monotonic() - last_write < 5:
                raise RuntimeError('代理例外遭覆盖，停止以避免反复改写')
            print('正在补充服务域名代理例外。')
            for bypass in bypasses:
                bypass.ensure()
            last_write = time.monotonic()
            time.sleep(1)
            if policy(scope) == (True, False):
                raise RuntimeError('Wi-Fi 例外未生效')
            verified = None
        if verified != active:
            page = sp.check_output(['/usr/bin/nscurl', '-i', '--ignore-location', '-o', '-',
                                    'https://' + primary + '/'], timeout=20, **child)
            headers, _, body = page.replace(b'\r\n', b'\n').partition(b'\n\n')
            verify_page(int(headers.split()[1]), body, atlas)
            print('系统 HTTPS 已通过，请在日常浏览器访问 https://' + primary + '/')
            verified = active
        time.sleep(1)


def drain(stream):
    for line in stream:
        if line.startswith(b'upstream GET '):
            print(ascii(line.strip().decode(errors='replace')))


def main():
    uid = int(os.environ['SUDO_UID'])
    user = pwd.getpwuid(uid)
    if os.getuid() != 0 or uid == 0:
        raise RuntimeError('需要从普通用户运行启动脚本')
    with locked() as journal:
        recover(journal)
        if sys.argv[2:] == ['--recover']:
            return
        run_session(uid, user, journal)


def run_session(uid, user, journal):
    config = Path('/etc/resolver/hub.xjtu.cn').read_text().splitlines()
    if not {'nameserver 127.0.0.1', 'port 15353'} <= set(config):
        raise RuntimeError('现有分域解析配置不匹配，不自动覆盖')
    child = dict(user=uid, group=user.pw_gid, extra_groups=[], umask=0o077,
                 env={'HOME': user.pw_dir, 'PATH': '/usr/bin:/bin:/usr/sbin:/sbin'})
    for sig in SIGNALS:
        signal.signal(sig, stop)
    with tempfile.TemporaryDirectory(dir='/private/tmp', prefix='charon-') as work, ExitStack() as stack:
        try:
            supervise(sys.argv[1], Path(work), child, uid, user.pw_gid, stack, journal)
        except KeyboardInterrupt:
            print('正在停止验收')
        finally:
            for sig in SIGNALS:
                signal.signal(sig, signal.SIG_IGN)


if __name__ == '__main__':
    try:
        main()
    except Exception as exc:
        print(f'验收未完成，未清理的记录将保留到下次启动。{type(exc).__name__} {exc}')
        raise
    print('验收已退出。')
