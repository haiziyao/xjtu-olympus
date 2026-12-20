"""Single-writer journal of resources created by the macOS supervisor."""
import fcntl
import json
import os
from pathlib import Path
import re
import stat
from contextlib import contextmanager


class Journal:
    def __init__(self, directory):
        self.directory = directory
        self.path = directory / 'session.json'
        self.data = json.loads(self.path.read_text()) if self.path.exists() else {}
        if not isinstance(self.data, dict) or self.data.keys() - {'alias', 'cert', 'hosts', 'resolver'}:
            raise RuntimeError('无法识别 Charon 恢复记录')
        for host in self.data.get('hosts', []):
            if host != '*.hub.xjtu.cn' and not re.fullmatch(
                    r'[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.hub\.xjtu\.cn', host):
                raise RuntimeError('无效的恢复域名')

    def set(self, key, value=None):
        data = self.data.copy()
        if value:
            data[key] = value
        else:
            data.pop(key, None)
        if data:
            tmp = self.directory / 'session.tmp'
            with tmp.open('w') as f:
                json.dump(data, f)
                f.flush()
                os.fsync(f.fileno())
            os.replace(tmp, self.path)
        else:
            self.path.unlink(missing_ok=True)
        self.data = data

    def bypass(self, host, owned):
        hosts = set(self.data.get('hosts', []))
        if owned:
            hosts.add(host)
        else:
            hosts.discard(host)
        self.set('hosts', sorted(hosts))


@contextmanager
def locked(directory=Path('/private/var/db/charon-openlife')):
    directory.mkdir(mode=0o700, exist_ok=True)
    info = directory.lstat()
    if (not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid()
            or info.st_mode & 0o077):
        raise RuntimeError('恢复目录权限异常，停止启动')
    with (directory / 'lock').open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as exc:
            raise RuntimeError('Charon 已在运行，保留现有配置') from exc
        yield Journal(directory)
