# This test fixture runs in an unprivileged subprocess with temporary files only.
class TestSocket(socket.socket):
    def bind(self, address):
        assert address == ('127.0.0.2',443)
        return super().bind(('127.0.0.1',0))


def simulate_ifconfig(command, **kwargs):
    assert command[:4] == [IFCONFIG,'lo0','inet',PREFERRED]
    if command[-1] == 'alias':
        aliases[PREFERRED] = '0xffffffff'
    else:
        assert command[-1] == '-alias'
        del aliases[PREFERRED]
        seen.append('release')


def simulated_certificate(cert, hosts, journal, stack):
    assert hosts == ['*.hub.xjtu.cn']
    assert cert.read_bytes() == bytes.fromhex('1234')
    stack.callback(seen.append, 'untrust')


with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    journal = Journal(root)
    RESOLVER = root / 'resolver' / 'hub.xjtu.cn'
    with ExitStack() as stack:
        resolver(stack, journal)
        assert RESOLVER.read_bytes() == RESOLVER_CONTENT
        RESOLVER.write_text("external settings")
    assert RESOLVER.read_text() == "external settings"
    try:
        with ExitStack() as stack:
            resolver(stack, journal)
    except RuntimeError:
        pass
    else:
        raise AssertionError("unrelated resolver accepted")
    RESOLVER.unlink()
    with ExitStack() as stack:
        resolver(stack, journal)
        external = root / 'external'
        external.write_bytes(RESOLVER_CONTENT)
        external.replace(RESOLVER)
    assert RESOLVER.read_bytes() == RESOLVER_CONTENT
    RESOLVER.unlink()
    seen = []
    aliases = {}
    addresses = lambda iface: aliases.copy()
    real_run = sp.run
    sp.run = lambda command, **kw: simulate_ifconfig(command, **kw) if command[0] == IFCONFIG else real_run(command, **kw)
    socket.socket = TestSocket
    install_certificate = simulated_certificate
    domains = ['localhost', 'old.hub.xjtu.cn']
    def simulated_networksetup(self, command, *args):
        if command == '-getproxybypassdomains':
            return '\n'.join(domains)
        assert command == '-setproxybypassdomains'
        domains[:] = args
        seen.append(tuple(domains))

    def simulated_policy(hosts):
        assert hosts == ['*.hub.xjtu.cn']
        return True, hosts[0] in domains

    Bypass._run = simulated_networksetup
    policy = simulated_policy
    socket.gethostbyname_ex = lambda host: (host, [], [PREFERRED])
    with socket.socket(socket.AF_UNIX) as control:
        control.connect(sys.argv[1])
        desktop_session(control, journal, sys.argv[2], sys.argv[3])
    assert seen == [
        ('localhost', 'old.hub.xjtu.cn', '*.hub.xjtu.cn'),
        ('localhost', 'old.hub.xjtu.cn'),
        'untrust', 'release'
    ]
    assert not journal.data and not RESOLVER.exists()
