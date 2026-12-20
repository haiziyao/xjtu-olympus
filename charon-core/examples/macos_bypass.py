"""Manage one temporary macOS proxy exception during the OpenLife demo."""
import subprocess

HOST = "openlife.hub.xjtu.cn"


class Bypass:
    """Keep this instance for the whole session and call restore() in finally."""

    def __init__(self, service, host=HOST, journal=None, recovering=False):
        self.host = host
        self.journal = journal
        self.service = service
        self._preexisting = None
        self._added = recovering

    def _run(self, command, *domains):
        return subprocess.run(
            ["/usr/sbin/networksetup", command, self.service, *domains],
            check=True, stdout=subprocess.PIPE, text=True, timeout=10,
        ).stdout

    def _read(self):
        text = self._run("-getproxybypassdomains").rstrip("\n")
        if text == f"There aren't any bypass domains set on {self.service}.":
            return []
        domains = text.splitlines()
        # Do not feed diagnostics or the reserved clear command back to the setter.
        if not domains or any(
            not d or d.lower() == "empty" or d.startswith("-") or
            any(c.isspace() for c in d) for d in domains
        ):
            raise RuntimeError("无法识别代理例外列表，停止修改")
        return domains

    def _write(self, before, after):
        # networksetup can only replace the entire list. Detect concurrent edits
        # before writing, and never retry a failed write with a stale snapshot.
        if self._read() != before:
            raise RuntimeError("代理例外已变化，停止写入")
        if self.host not in before and self.host in after:
            # A timeout may occur after the system applied the edit.
            if self.journal and not self._preexisting:
                self.journal.bypass(self.host, True)
            self._added = True
        self._run("-setproxybypassdomains", *(after or ["Empty"]))
        if self._read() != after:
            raise RuntimeError("代理例外写入后核对失败")

    def ensure(self):
        domains = self._read()
        present = any(d.lower().rstrip(".") == self.host for d in domains)
        if self._preexisting is None:
            self._preexisting = present
        if present:
            return False
        self._write(domains, domains + [self.host])
        return True

    def restore(self):
        if not self._added or self._preexisting:
            return False
        domains = self._read()
        if self.host not in domains:
            self._release()
            return False
        remaining = domains.copy()
        remaining.remove(self.host)
        self._write(domains, remaining)
        self._release()
        return True

    def _release(self):
        if self.journal:
            self.journal.bypass(self.host, False)
        self._added = False
