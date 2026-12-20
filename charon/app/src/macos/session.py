# This suffix is embedded alongside the audited loopback, recovery and bypass
# primitives. No modules, credentials or private keys are loaded from the app.
import array

# No traceback, network configuration, certificate bytes or command arguments
# cross the control channel. Single-byte stage codes are decoded in Rust.
stage = b'J'

def phase(code):
    global stage
    stage = code


RESOLVER = Path('/etc/resolver/hub.xjtu.cn')
RESOLVER_CONTENT = b'# Charon desktop temporary resolver\nnameserver 127.0.0.1\nport 15353\ntimeout 2\n'


def undo_resolver(journal):
    if RESOLVER.is_file() and not RESOLVER.is_symlink():
        info = RESOLVER.stat()
        owner = journal.data.get('resolver')
        if owner == [info.st_dev, info.st_ino] and RESOLVER.read_bytes() == RESOLVER_CONTENT:
            RESOLVER.unlink()
    journal.set('resolver')


def resolver(stack, journal):
    if RESOLVER.is_symlink():
        raise RuntimeError('已有分域解析链接，停止接入')
    if RESOLVER.exists():
        fields = [line.split() for line in RESOLVER.read_text().splitlines()
                  if line.strip() and not line.lstrip().startswith('#')]
        if ([x for x in fields if x[0] == 'nameserver'] != [['nameserver','127.0.0.1']]
                or [x for x in fields if x[0] == 'port'] != [['port','15353']]):
            raise RuntimeError('现有分域解析配置冲突，未覆盖')
        return
    RESOLVER.parent.mkdir(exist_ok=True, mode=0o755)
    # Publish complete contents atomically. A concurrent resolver owner
    # always wins and rollback checks both file identity and content.
    with tempfile.NamedTemporaryFile(dir=journal.directory) as staged:
        staged.write(RESOLVER_CONTENT)
        staged.flush()
        os.fchmod(staged.fileno(), 0o644)
        info = os.fstat(staged.fileno())
        journal.set('resolver', [info.st_dev, info.st_ino])
        stack.callback(undo_resolver, journal)
        os.link(staged.name, RESOLVER)


def install_certificate(cert, hosts, journal, stack):
    blob = cert.read_bytes()
    details = sp.check_output(['/usr/bin/openssl','x509','-inform','DER','-in',cert,
                               '-noout','-text'], text=True, timeout=8)
    check_leaf(details, hosts)
    fingerprint = hashlib.sha256(blob).hexdigest().upper()
    if installed(fingerprint):
        raise RuntimeError('证书已存在，未修改原有信任')
    journal.set('cert', blob.hex())
    stack.callback(untrust, cert, fingerprint, journal)
    trust_command('add-trusted-cert', '-d', '-p', 'ssl', '-r', 'trustRoot',
                  '-k', CHAIN, cert)


def disconnected(control):
    # After the single handshake byte the only expected event is shutdown.
    return bool(select.select([control], [], [], 0)[0])


def desktop_session(control, journal, probe, blob):
    phase(b'H')
    if not SERVICE_HOST.fullmatch(probe):
        raise RuntimeError('自检域名不属于服务域')
    # Lease the suffix once. The Rust directory gates each live service.
    scope = [HUB_PATTERN]
    phase(b'P')
    policy(scope)
    with ExitStack() as stack:
        if disconnected(control):
            return
        phase(b'B')
        ip, listener = bind_entry(stack, journal)
        phase(b'F')
        with listener:
            control.sendmsg([b'L'], [(socket.SOL_SOCKET, socket.SCM_RIGHTS,
                                      array.array('i', [listener.fileno()]))])
        control.settimeout(20)
        if control.recv(1) != b'S':
            return
        phase(b'D')
        resolver(stack, journal)
        phase(b'N')
        # Give the system resolver time to notice a newly created file.
        for _ in range(5):
            if disconnected(control):
                return
            try:
                if set(socket.gethostbyname_ex(probe)[2]) == {ip}:
                    break
            except socket.gaierror:
                pass
            time.sleep(0.4)
        else:
            raise RuntimeError('系统 DNS 未命中独立回环')
        with tempfile.TemporaryDirectory(dir=journal.directory) as tmp:
            cert = Path(tmp) / 'leaf.der'
            cert.write_bytes(bytes.fromhex(blob))
            # The certificate file must outlive the cleanup callback.
            with ExitStack() as trust:
                if disconnected(control):
                    return
                phase(b'C')
                install_certificate(cert, scope, journal, trust)
                phase(b'W')
                bypass = Bypass('Wi-Fi', HUB_PATTERN, journal)
                trust.callback(bypass.restore)
                deadline = time.monotonic() + 12 * 3600
                ready = False
                last = None
                while not disconnected(control) and time.monotonic() < deadline:
                    active, exempt = policy(scope)
                    if active and not exempt:
                        if last is not None and time.monotonic() - last < 5:
                            raise RuntimeError('代理例外被其他程序覆盖，已停止接入')
                        if disconnected(control):
                            return
                        bypass.ensure()
                        last = time.monotonic()
                        time.sleep(1)
                        if policy(scope) == (True, False):
                            raise RuntimeError('Wi-Fi 代理例外未生效')
                    if not ready:
                        control.sendall(b'R')
                        ready = True
                    if select.select([control], [], [], 1)[0]:
                        return


def desktop_main():
    if os.geteuid() != 0:
        raise RuntimeError('需要系统授权')
    for sig in SIGNALS:
        signal.signal(sig, stop)
    with socket.socket(socket.AF_UNIX) as control:
        os.chdir('/')
        control.connect(sys.argv[1])
        try:
            # osascript's root child has no UI audit session. trustd needs
            # the console session to show its own approval dialog (-60007).
            # launchctl asuser keeps the original authorization/UID.
            owner = os.stat(sys.argv[1]).st_uid
            if owner == 0 or owner != os.stat('/dev/console').st_uid:
                phase(b'G')
                raise RuntimeError('当前用户不是控制台用户')
            ADMIN_PREFIX[:] = ['/bin/launchctl', 'asuser', str(owner)]
            with locked() as journal:
                phase(b'V')
                if journal.data.get('resolver'):
                    undo_resolver(journal)
                recover(journal)
                desktop_session(control, journal, sys.argv[2], sys.argv[3])
        except Exception as error:
            code = stage
            if isinstance(error, UnicodeError):
                code = b'U'
            elif isinstance(error, OSError) and error.errno == errno.EADDRINUSE:
                code = b'A'
            elif isinstance(error, PermissionError):
                code = b'Q'
            elif isinstance(error, sp.CalledProcessError):
                if error.cmd[0] == IFCONFIG:
                    code = b'I'
                elif SEC in error.cmd:
                    output = (error.stderr or b'') + (error.stdout or b'')
                    if b'-60007' in output or b'no user interaction' in output.lower():
                        code = b'G'
                    elif 'add-trusted-cert' in error.cmd:
                        code = b'T'
                    elif 'remove-trusted-cert' in error.cmd or 'delete-certificate' in error.cmd:
                        code = b'Y'
                    else:
                        code = b'K'
            elif isinstance(error, RuntimeError) and 'Charon 已在运行' in str(error):
                code = b'M'
            try:
                control.sendall(code)
                control.settimeout(2)
                control.recv(1)
            except OSError:
                pass
            raise SystemExit(1) from None
        try:
            control.sendall(b'X')
        except (BrokenPipeError, ConnectionResetError):
            pass


if __name__ == '__main__':
    desktop_main()
