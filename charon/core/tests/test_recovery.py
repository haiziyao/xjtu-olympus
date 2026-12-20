import hashlib
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'examples'))
import openlife_macos as demo
from macos_recovery import locked


class RecoveryTests(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.directory = Path(work.name)

    def test_lock_and_unsafe_directory(self):
        with locked(self.directory):
            with self.assertRaises(RuntimeError), locked(self.directory):
                pass
        self.directory.chmod(0o755)
        with self.assertRaises(RuntimeError), locked(self.directory):
            pass

    def test_crash_and_recover_bypasses(self):
        existing = ['localhost', 'welcome.hub.xjtu.cn']
        domains = existing.copy()

        def run(cmd, *args):
            if cmd == '-getproxybypassdomains':
                return '\n'.join(domains)
            self.assertEqual(cmd, '-setproxybypassdomains')
            domains[:] = args

        with patch.object(demo.Bypass, '_run', side_effect=run):
            with locked(self.directory) as journal:
                for host in [demo.HOST, 'welcome.hub.xjtu.cn', demo.HUB_PATTERN]:
                    demo.Bypass('Wi-Fi', host, journal).ensure()
                self.assertNotIn('welcome.hub.xjtu.cn', journal.data['hosts'])
            domains.append('new.example')
            with locked(self.directory) as journal:
                demo.recover(journal)
                demo.recover(journal)
                self.assertFalse(journal.path.exists())
            self.assertEqual(domains, existing + ['new.example'])

    def test_partial_failure_preserves_only_failed_record(self):
        der = b'example'
        with locked(self.directory) as journal:
            journal.set('cert', der.hex())
            journal.set('alias', ['127.0.0.2', 'previous-boot'])
        with locked(self.directory) as journal, patch.object(demo, 'boot_session', return_value='new'), \
                patch.object(demo, 'remove_alias') as remove, patch.object(demo, 'installed', return_value=True), \
                patch.object(demo.sp, 'run', side_effect=RuntimeError('failure')):
            with self.assertRaises(RuntimeError):
                demo.recover(journal)
            remove.assert_not_called()
            self.assertEqual(journal.data, {'cert': der.hex()})
        with locked(self.directory) as journal, patch.object(demo, 'installed', return_value=True), \
                patch.object(demo.sp, 'run') as run:
            demo.recover(journal)
            self.assertIn(hashlib.sha256(der).hexdigest().upper(), run.call_args.args[0])
            self.assertEqual(journal.data, {})

    def test_orphaned_leaf_is_removed_by_exact_hash(self):
        der = b'orphan'
        digest = hashlib.sha256(der).hexdigest().upper()
        with locked(self.directory) as journal, patch.object(demo,'installed',return_value=True), \
                patch.object(demo,'no_admin_trust',return_value=True), patch.object(demo.sp,'run') as run:
            journal.set('cert',der.hex())
            demo.recover(journal)
            run.assert_called_once_with([demo.SEC,'delete-certificate','-Z',digest,demo.CHAIN],check=True)
            self.assertFalse(journal.data)

    def test_untrust_denied_keeps_recovery_record(self):
        with locked(self.directory) as journal, patch.object(demo,'installed',return_value=True), \
                patch.object(demo,'no_admin_trust',return_value=False), patch.object(demo.sp,'run') as run:
            journal.set('cert',b'unrelated'.hex())
            run.side_effect=demo.sp.CalledProcessError(1,['security'],stderr=b'-60007')
            with self.assertRaises(demo.sp.CalledProcessError):
                demo.recover(journal)
            self.assertEqual(run.call_count,1)
            self.assertIn('cert',journal.data)

    def test_busy_alias_preserved(self):
        with locked(self.directory) as journal, patch.object(demo, 'boot_session', return_value='boot'), \
                patch.object(demo, 'addresses', return_value={'127.0.0.2': '0xffffffff'}), \
                patch.object(demo.socket, 'socket') as listener, patch.object(demo, 'remove_alias') as remove:
            journal.set('alias', ['127.0.0.2', 'boot'])
            listener.return_value.__enter__.return_value.bind.side_effect = OSError('busy')
            with self.assertRaises(RuntimeError):
                demo.recover(journal)
            self.assertIn('alias', journal.data)
            remove.assert_not_called()

    def test_hosts_and_san(self):
        line = 'upstream=atlas hosts=web-42.hub.xjtu.cn,x.hub.xjtu.cn'
        hosts = demo.host_list(line, True)
        self.assertEqual(hosts, ['web-42.hub.xjtu.cn', 'x.hub.xjtu.cn'])
        for malformed in ['hosts=*.hub.xjtu.cn', 'hosts=', 'hosts=evil.example', 'hosts=a.b.hub.xjtu.cn',
                          'hosts=bad-.hub.xjtu.cn', 'hosts=-bad.hub.xjtu.cn', line + ' ' + line]:
            with self.assertRaises(RuntimeError):
                demo.host_list(malformed, True)
        details = ('CA:FALSE\nTLS Web Server Authentication\nX509v3 Subject Alternative Name:\n   '
                   + ', '.join('DNS:' + h for h in sorted(hosts)))
        demo.check_leaf(details, hosts)
        with self.assertRaises(RuntimeError):
            demo.check_leaf(details + ', DNS:*.hub.xjtu.cn', hosts)

    def test_wildcard_trust_stays_under_hub(self):
        text = ('CA:FALSE\nTLS Web Server Authentication\n'
                'X509v3 Subject Alternative Name:\n   DNS:*.hub.xjtu.cn')
        demo.check_leaf(text, [demo.HUB_PATTERN])
        for other in ['*.xjtu.cn', 'web.hub.xjtu.cn', '*.hub.xjtu.cn, DNS:evil.example']:
            with self.assertRaises(RuntimeError):
                demo.check_leaf(text.replace(demo.HUB_PATTERN, other), [demo.HUB_PATTERN])
        with locked(self.directory) as journal:
            journal.bypass('*.xjtu.cn', True)
        with self.assertRaises(RuntimeError), locked(self.directory):
            pass
