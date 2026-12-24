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
        target = self.root / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content)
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

    def test_audited_fixtures_pass_in_exact_paths(self):
        self.commit('"' + 'https://' + 'user' + ':pw' + '@example.com/r"', 'ekip/src/registry.rs')
        self.commit(
            '"' + 'https://' + 'user' + ':pass' + '@evil.example/token"\n'
            '"' + 'http://' + '127.0.0.1' + ':80' + '@evil.example/token"\n',
            'ekip/tests/model_permissions.rs',
        )
        self.commit('"' + 'sk-' + 'live-last-words-secret-987654"', 'ekip/tests/node_loop_rules.rs')
        self.commit('user.email=' + 'test' + '@' + 'example.org', 'examples/playbook/test_playbook.py')
        self.commit('user.email=' + 'test' + '@' + 'example.org', 'examples/playbook/test_wake_recovery.py')
        self.guard()

    def test_fixture_url_different_host_fails(self):
        cases = [
            ('ekip/src/registry.rs', '"' + 'https://' + 'user' + ':pw' + '@other.example/r"'),
            ('ekip/src/registry.rs', '"' + 'https://' + 'user' + ':pw' + '@example.com.other/r"'),
            ('ekip/tests/model_permissions.rs', '"' + 'https://' + 'user' + ':pass' + '@other.example/token"'),
            ('ekip/tests/model_permissions.rs', '"' + 'http://' + '127.0.0.1' + ':80' + '@other.example/token"'),
        ]
        for path, content in cases:
            with self.subTest(path=path, content=content):
                self.setUp()
                self.commit(content, path)
                self.guard(bad=b'possible credential')

    def test_fixture_in_wrong_path_fails(self):
        cases = [
            ('ekip/src/other.rs', '"' + 'https://' + 'user' + ':pw' + '@example.com/r"', b'possible credential'),
            ('ekip/tests/other.rs', '"' + 'https://' + 'user' + ':pass' + '@evil.example/token"', b'possible credential'),
            ('ekip/tests/other.rs', '"' + 'http://' + '127.0.0.1' + ':80' + '@evil.example/token"', b'possible credential'),
            ('ekip/tests/other.rs', '"' + 'sk-' + 'live-last-words-secret-987654"', b'possible credential'),
            ('examples/playbook/other.py', 'user.email=' + 'test' + '@' + 'example.org', b'email'),
        ]
        for path, content, expected in cases:
            with self.subTest(path=path):
                self.setUp()
                self.commit(content, path)
                self.guard(bad=expected)

    def test_same_blob_in_allowed_and_other_path_fails(self):
        body = 'user.email=' + 'test' + '@' + 'example.org'
        self.commit(body, 'examples/playbook/test_playbook.py')
        self.commit(body, 'examples/playbook/copied.py')
        self.guard(bad=b'email')

    def test_fixture_with_extra_match_fails(self):
        cases = [
            (
                'ekip/src/registry.rs',
                '"' + 'https://' + 'user' + ':pw' + '@example.com/r"\n' + 'ghp_' + 'x' * 36,
                b'possible credential',
            ),
            (
                'ekip/tests/node_loop_rules.rs',
                '"' + 'sk-' + 'live-last-words-secret-987654"\n"' + 'sk-' + 'unrelated-secret-0123456789"',
                b'possible credential',
            ),
            (
                'examples/playbook/test_playbook.py',
                'user.email=' + 'test' + '@' + 'example.org\n' + 'other' + '@' + 'example.org',
                b'email',
            ),
        ]
        for path, content, expected in cases:
            with self.subTest(path=path):
                self.setUp()
                self.commit(content, path)
                self.guard(bad=expected)


class Archive(unittest.TestCase):
    def test_metadata(self):
        import tarfile
        import pack_release
        import release_guard
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp) / 'sample'
            folder.mkdir()
            binary = folder / 'ekip'
            binary.write_bytes(b'hello')
            binary.chmod(0o755)
            pack_release.pack(folder)
            dest = folder.with_suffix('.tar.gz')
            before = dest.read_bytes()
            os.utime(binary, (50, 50))
            pack_release.pack(folder)
            self.assertEqual(before, dest.read_bytes())
            with tarfile.open(dest) as tar:
                member = tar.getmember('sample/ekip')
                release_guard.header(member)
                self.assertEqual(member.mode, 0o755)
                self.assertEqual(tar.extractfile(member).read(), b'hello')
                member.uname = 'builder'
                with self.assertRaises(ValueError):
                    release_guard.header(member)
                member.uname = ''
                member.pax_headers['LIBARCHIVE.xattr.test'] = 'unknown'
                with self.assertRaises(ValueError):
                    release_guard.header(member)
