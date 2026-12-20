import subprocess
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src" / "macos"))
from macos_bypass import Bypass, HOST


class BypassTests(unittest.TestCase):
    def setUp(self):
        self.domains = []
        self.writes = []
        self.bypass = Bypass("Wi-Fi")
        mock = patch("macos_bypass.subprocess.run", side_effect=self.networksetup)
        self.run = mock.start()
        self.addCleanup(mock.stop)

    def networksetup(self, args, **kwargs):
        executable, command, service, *values = args
        self.assertEqual((executable, service), ("/usr/sbin/networksetup", "Wi-Fi"))
        self.assertTrue(kwargs["check"])
        if command == "-getproxybypassdomains":
            result = "\n".join(self.domains) or "There aren't any bypass domains set on Wi-Fi."
        else:
            self.assertEqual(command, "-setproxybypassdomains")
            self.writes.append(values)
            self.domains = [] if values == ["Empty"] else values
            result = ""
        return subprocess.CompletedProcess(args, 0, stdout=result + "\n")

    def test_empty_and_idempotent(self):
        self.assertTrue(self.bypass.ensure())
        self.assertFalse(self.bypass.ensure())
        self.assertTrue(self.bypass.restore())
        self.assertFalse(self.bypass.restore())
        self.assertEqual(self.writes, [[HOST], ["Empty"]])

    def test_existing_preserved(self):
        self.domains = ["<local>", HOST]
        self.assertFalse(self.bypass.ensure())
        self.assertFalse(self.bypass.restore())
        self.assertEqual(self.writes, [])

    def test_reapply_and_keep_other_changes(self):
        self.domains = ["<local>", "*.local"]
        self.bypass.ensure()
        self.assertEqual(self.domains, ["<local>", "*.local", HOST])
        self.domains = ["localhost"]
        self.bypass.ensure()
        self.domains.append("*.example")
        self.bypass.restore()
        self.assertEqual(self.domains, ["localhost", "*.example"])

    def test_failed_read(self):
        self.run.side_effect = subprocess.CalledProcessError(1, "networksetup")
        with self.assertRaises(subprocess.CalledProcessError):
            self.bypass.ensure()
        self.assertFalse(self.bypass.restore())

    def test_no_write_on_unknown_output_or_concurrent_edit(self):
        self.domains = ["Error reading network preferences"]
        with self.assertRaises(RuntimeError):
            self.bypass.ensure()
        with patch.object(self.bypass, "_read", side_effect=[[], ["localhost"]]):
            with self.assertRaises(RuntimeError):
                self.bypass.ensure()
        self.assertEqual(self.writes, [])


if __name__ == "__main__":
    unittest.main()
