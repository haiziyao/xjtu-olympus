"""Local listener, certificate validation and crash recovery for Charon."""
import errno
import hashlib
import secrets
import os
from pathlib import Path
import re
import select
import signal
import socket
import subprocess as sp
import sys
import tempfile
import time
from contextlib import ExitStack

# The desktop embeds all helper sources together. Tests import modules directly.
if __name__ != '__main__':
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


def check_leaf(details, hosts):
    fields = re.findall(r'X509v3 Subject Alternative Name:[^\n]*\n[ \t]*([^\n]+)', details)
    expected = sorted('DNS:' + h for h in hosts)
    if ('CA:FALSE' not in details or 'TLS Web Server Authentication' not in details
            or len(fields) != 1 or sorted(fields[0].strip().split(', ')) != expected):
        raise RuntimeError('证书 SAN 或用途与已授权服务不符')
