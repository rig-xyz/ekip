"""Exercise the guard on disposable repositories. Never use real identities or credentials."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().with_name('release_guard.py')


class Guard(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.env = dict(PATH=os.environ['PATH'], HOME=folder.name, GIT_CONFIG_NOSYSTEM='1')
        self.git('init', '-q')
        self.git('config', 'user.name', 'Test')
        self.git('config', 'user.email', 'test@users.noreply.github.com')
        self.commit('safe')

    def git(self, *args):
        return subprocess.check_output(['git', *args], cwd=self.root, env=self.env).strip()

    def commit(self, content, name='test.txt'):
        (self.root / name).write_text(content)
        self.git('add', '-A')
        self.git('commit', '-qm', 'fixture')

    def guard(self, ref='HEAD', bad=None):
        oid = self.git('rev-parse', ref)
        run = subprocess.run([sys.executable, '-I', str(SCRIPT), '--pre-push'],
                             cwd=self.root, env=self.env, capture_output=True,
                             input=b'HEAD ' + oid + b' refs/heads/demo ' + b'0'*40 + b'\n')
        if bad:
            self.assertNotEqual(run.returncode, 0)
            self.assertIn(bad, run.stderr)
        else:
            self.assertEqual(run.returncode, 0, run.stderr)
        return run.stderr

    def test_clean(self):
        self.guard()

    def test_deleted_cache(self):
        self.commit('cache', 'cache.pyc')
        (self.root / 'cache.pyc').unlink()
        self.commit('fixed')
        self.guard(bad=b'restricted filename')

    def test_hidden_author(self):
        self.git('config', 'user.email', 'private' + '@' + 'invalid.test')
        self.commit('draft')
        self.git('config', 'user.email', 'test@users.noreply.github.com')
        self.commit('ready')
        self.guard(bad=b'email')

    def test_tagger(self):
        self.git('config', 'user.email', 'private' + '@' + 'invalid.test')
        self.git('tag', '-a', 'v1', '-m', 'test')
        self.guard('v1', b'email')

    def test_secret_redacted(self):
        value = 'ghp_' + 'x'*36
        self.commit(value)
        self.assertNotIn(value.encode(), self.guard(bad=b'possible credential'))

    def test_local_path(self):
        self.commit('/Users/' + 'fixture/project')
        self.guard(bad=b'local path')

    def test_unapproved_blob(self):
        self.commit('x\x00y')
        self.guard(bad=b'binary content')
