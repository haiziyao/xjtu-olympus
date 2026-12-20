import errno
import subprocess
import sys
import unittest
from contextlib import ExitStack
from pathlib import Path
from unittest.mock import call, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'examples'))
import openlife_macos as demo


class LoopbackTests(unittest.TestCase):
    def setUp(self):
        self.current = {'127.0.0.1': '0xff000000', '127.0.0.3': '0xffffffff'}
        mocks = ExitStack()
        self.addCleanup(mocks.close)
        mocks.enter_context(patch.object(demo, 'addresses', lambda _: self.current.copy()))
        self.run = mocks.enter_context(patch.object(demo.sp, 'run', side_effect=self.command))
        self.random = mocks.enter_context(patch.object(demo.secrets, 'choice', return_value='127.0.0.42'))
        self.sock = mocks.enter_context(patch.object(demo.socket, 'socket')).return_value.__enter__.return_value

    def command(self, args, check):
        self.assertTrue(check)
        self.assertEqual(args[:3], ['/sbin/ifconfig', 'lo0', 'inet'])
        ip = args[3]
        self.assertIn(ip, ('127.0.0.2', '127.0.0.42'))
        if args[4:] == ['-alias']:
            del self.current[ip]
        else:
            self.assertNotIn(ip, self.current)
            self.assertEqual(args[4:], ['netmask', '255.255.255.255', 'alias'])
            self.current[ip] = '0xffffffff'

    def test_preferred(self):
        with ExitStack() as stack:
            self.assertEqual(demo.bind_entry(stack)[0], '127.0.0.2')
            self.random.assert_not_called()
            self.sock.bind.assert_called_once_with(('127.0.0.2', 443))

    def test_existing_alias(self):
        self.current['127.0.0.2'] = '0xffffffff'
        old = self.current.copy()
        with ExitStack() as stack:
            self.assertEqual(demo.bind_entry(stack)[0], '127.0.0.42')
            pool = self.random.call_args.args[0]
            self.assertFalse(set(pool) & set(old))
        self.assertEqual(self.current, old)

    def test_busy_port(self):
        old = self.current.copy()
        self.sock.bind.side_effect = [OSError(errno.EADDRINUSE, 'busy'), None]
        with ExitStack() as stack:
            self.assertEqual(demo.bind_entry(stack)[0], '127.0.0.42')
            self.assertNotIn('127.0.0.2', self.current)
            self.assertEqual(self.sock.bind.call_args_list,
                             [call(('127.0.0.2', 443)), call(('127.0.0.42', 443))])
        self.assertEqual(self.current, old)

    def test_wildcard_busy_stops(self):
        old = self.current.copy()
        self.sock.bind.side_effect = OSError(errno.EADDRINUSE, 'busy')
        with self.assertRaisesRegex(RuntimeError, '停止接入'), ExitStack() as stack:
            demo.bind_entry(stack)
        self.assertEqual(self.sock.bind.call_count, 2)
        self.assertEqual(self.current, old)

    def test_permission_denied_never_retries(self):
        old = self.current.copy()
        self.sock.bind.side_effect = PermissionError(errno.EACCES, 'denied')
        with self.assertRaises(PermissionError), ExitStack() as stack:
            demo.bind_entry(stack)
        self.random.assert_not_called()
        self.assertEqual(self.current, old)

    def test_do_not_delete_on_add_failure(self):
        self.run.side_effect = subprocess.CalledProcessError(1, 'ifconfig')
        with self.assertRaises(subprocess.CalledProcessError), ExitStack() as stack:
            demo.bind_entry(stack)
        self.assertEqual(self.run.call_count, 1)

    def test_no_default_fallback(self):
        self.current.update({f'127.0.0.{i}': '0xffffffff' for i in range(1, 255)})
        with self.assertRaisesRegex(RuntimeError, '没有可用'), ExitStack() as stack:
            demo.bind_entry(stack)
        self.run.assert_not_called()
