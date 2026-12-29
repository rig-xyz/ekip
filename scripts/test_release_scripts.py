"""Run scripts/gate.sh and scripts/dist.sh on a small stand-in repository, with a stand-in for each
tool that is slow or may be absent. Nothing is compiled, and neither Docker nor Rosetta is used."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
MAC, LINUX = 'aarch64-apple-darwin', 'x86_64-unknown-linux-musl'

# It "builds" programs that print the right words. FAKE_FAILS names one that then exits with 42.
CARGO = '''#!/bin/sh
[ -z "${CARGO_TARGET_DIR:-}" ] || { echo "CARGO_TARGET_DIR reached cargo"; exit 1; }
[ "$1" != clippy ] || [ "$2" != --version ] || { echo clippy; exit; }
out= target= profile=debug
while [ $# -gt 0 ]; do
  case "$1" in --target-dir) out="$2"; shift ;; --target) target="/$2"; shift ;; --release) profile=release ;; esac
  shift
done
[ -n "$out" ] || { echo "no --target-dir"; exit 1; }
[ -z "${FAKE_NO_PROGRAM:-}" ] || exit 0
mkdir -p "$out$target/$profile"
for p in ekip ekip-bridge; do
  printf '#!/bin/sh\\necho "%s 9.8.7 (%s, format 4)"\\n[ "${FAKE_FAILS:-}" != %s ] || exit 42\\n' $p "${EKIP_COMMIT:-dev}" $p > "$out$target/$profile/$p"
  chmod 755 "$out$target/$profile/$p"
done
'''
RUSTC = '''#!/bin/sh
case "$*" in
  --version) echo "rustc 1.2.3 (stand-in)" ;;
  "--print sysroot") echo "$FAKE_RUST" ;;
  "--print target-libdir"*) echo "$FAKE_RUST" ;;
esac
'''
# `docker run ... <image> /built/<program> --version` runs the program here.
DOCKER = '''#!/bin/sh
[ "$1" != info ] || exit "${FAKE_NO_DOCKER:-0}"
for a in "$@"; do case "$a" in *:/built:ro) dir="${a%:/built:ro}" ;; /built/*) p="${a#/built/}" ;; esac; done
exec "$dir/$p" --version
'''
FILE = '''#!/bin/sh
case "$2" in *aarch64*) echo "${FAKE_KIND:-ELF 64-bit LSB executable, ARM aarch64, statically linked}" ;;
*) echo "${FAKE_KIND:-ELF 64-bit LSB pie executable, x86-64, static-pie linked}" ;; esac
'''
UNAME = '#!/bin/sh\ncase "$1" in -m) echo arm64 ;; *) echo Darwin ;; esac\n'
FACTORY = '''import os, sys, unittest
print("trial with", os.environ["EKIP_BIN"], file=sys.stderr)
@unittest.skipIf(os.environ.get("FACTORY_SKIP_TRIAL") == "1" or os.path.exists("skip-it"), "left out")
class EndToEnd(unittest.TestCase):
    def test_trial(self):
        print("THE TRIAL RAN", file=sys.stderr)
unittest.main()
'''


class Scripts(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        base = Path(folder.name).resolve()
        self.root, self.bin, rust = base / 'repo', base / 'bin', base / 'rust'
        for name in ('scripts/gate.sh', 'scripts/dist.sh', 'scripts/install.sh', 'scripts/pack_release.py',
                     'scripts/release_guard.py', 'ekip/connectors/gh_pr.py'):
            self.write(self.root / name, (ROOT / name).read_text())
            shutil.copymode(ROOT / name, self.root / name)
        for name, text in {
            '.gitignore': '/target/\n/dist/\n',
            'ekip/Cargo.toml': 'version = "9.8.7"\n',
            'CHANGELOG.md': '## [9.8.7] - today\n\nWords.\n',
            'README.md': 'Words.\n',
            'LICENSE': 'Words.\n',
            'THIRD-PARTY-NOTICES.txt': 'musl libc 1.2.5 (static Linux builds)\n',
            'rust-toolchain.toml': 'channel = "1.2.3"\n',
            'scripts/test_one.py': 'import unittest\nclass One(unittest.TestCase):\n    def test_one(self): pass\n',
            'examples/factory/test_factory.py': FACTORY,
            'teams/one/team.json': '{}\n',
            'teams/check/selftest.py': '', 'teams/check/guards.py': '', 'teams/check/conform.py': '',
            'teams/check/cases.py': 'CASES = ["one"]\n',
        }.items():
            self.write(self.root / name, text)
        self.write(rust / 'share/doc/rust/COPYRIGHT-library.html', 'Rust Standard Library')
        self.libc = rust / 'self-contained/libc.a'
        self.write(self.libc, '\0GCC: (GNU) 9.4.0\0' + '\0001.2.5\0')
        for name, text in {'cargo': CARGO, 'rustc': RUSTC, 'docker': DOCKER, 'file': FILE, 'uname': UNAME,
                           'rustup': '#!/bin/sh\n', 'cargo-zigbuild': '#!/bin/sh\n', 'arch': '#!/bin/sh\nexit 1\n'}.items():
            self.write(self.bin / name, text)
            (self.bin / name).chmod(0o755)
        self.env = dict(PATH=f'{self.bin}:{os.environ["PATH"]}', HOME=str(base), GIT_CONFIG_NOSYSTEM='1', FAKE_RUST=str(rust))
        self.git('init', '-q')
        self.git('config', 'user.name', 'Test')
        self.git('config', 'user.email', 'test@users.noreply.github.com')
        self.commit()

    def write(self, path, text):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def git(self, *args):
        return subprocess.check_output(['git', *args], cwd=self.root, env=self.env, text=True).strip()

    def commit(self):
        self.git('add', '-A')
        self.git('commit', '-qm', 'stand-in')

    def run_script(self, *args, bad=None, **env):
        run = subprocess.run(args, cwd=self.root, env={**self.env, **env}, text=True,
                             stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        if bad is None:
            self.assertEqual(run.returncode, 0, run.stdout)
        else:
            self.assertNotEqual(run.returncode, 0, run.stdout)
            self.assertIn(bad, run.stdout)
        return run.stdout

    # The gate

    def test_the_gate_runs_the_trial_whatever_the_shell_exports(self):
        elsewhere = self.root.parent / 'elsewhere'
        self.run_script('scripts/gate.sh', FACTORY_SKIP_TRIAL='1', CARGO_TARGET_DIR=str(elsewhere), EKIP_BIN='/nowhere')
        log = (self.root / 'target/gate/factory.log').read_text()
        self.assertIn('THE TRIAL RAN', log)
        self.assertIn(f'trial with {self.root}/target/debug/ekip', log)
        self.assertFalse(elsewhere.exists())

    def test_the_gate_fails_when_the_trial_is_skipped(self):
        self.write(self.root / 'skip-it', '')
        self.run_script('scripts/gate.sh', bad='NOT RUN: a test of the factory was skipped')

    def test_the_gate_fails_without_a_program(self):
        self.run_script('scripts/gate.sh', bad='no program at', FAKE_NO_PROGRAM='1')

    def test_the_gate_fails_when_rust_brings_another_musl(self):
        self.write(self.libc, '\0GCC: (GNU) 9.4.0\0' + '\0001.2.6\0')
        self.run_script('scripts/gate.sh', '--skip-slow', bad='the notices name musl 1.2.5 and Rust links 1.2.6')

    # The archives

    def test_a_program_that_prints_the_right_words_and_fails(self):
        for target in (MAC, LINUX):
            for program in ('ekip', 'ekip-bridge'):
                with self.subTest(target=target, program=program):
                    self.run_script('scripts/dist.sh', 'build', target, bad=f'{program} --version failed', FAKE_FAILS=program)

    def test_an_installed_bridge_that_prints_the_right_words_and_fails(self):
        self.run_script('scripts/dist.sh', 'build', MAC)
        self.run_script('scripts/dist.sh', 'install-test')
        self.run_script('scripts/dist.sh', 'install-test', bad='ekip-bridge in latest fails', FAKE_FAILS='ekip-bridge')

    def test_a_linux_program_that_is_not_static(self):
        self.run_script('scripts/dist.sh', 'build', LINUX, bad='is not the static program expected',
                        FAKE_KIND='ELF 64-bit LSB pie executable, x86-64, dynamically linked')

    def release(self, **kwargs):
        self.git('tag', '-a', 'v9.8.7', '-m', 'stand-in')
        return self.run_script('scripts/dist.sh', 'release', 'v9.8.7', FAKE_NO_DOCKER='1', **kwargs)

    def test_a_release_says_what_it_did_not_run(self):
        said = self.release(FACTORY_SKIP_TRIAL='1', CARGO_TARGET_DIR='/nowhere', EKIP_COMMIT='0000000')
        self.assertIn('every packaged program holds ' + self.git('rev-parse', '--short=7', 'HEAD'), said)
        last = said.split('is ready in')[1]
        for target in ('x86_64-apple-darwin', 'aarch64-unknown-linux-musl', LINUX):
            self.assertIn(f'NOT RUN: this machine cannot run a {target} program', last)
            self.assertIn(f'NOT RUN: the install test for {target} needs', last)

    def test_a_release_stops_when_the_gate_leaves_changes(self):
        self.write(self.root / 'teams/check/selftest.py', 'open("left-behind", "w")\n')
        self.commit()
        self.release(bad='the tree has changes')

    def test_a_release_stops_at_a_program_from_a_changed_tree(self):
        self.write(self.bin / 'cargo', CARGO.replace('format 4', 'format 4) # %s-dirty').replace(
            "' $p \"${EKIP_COMMIT:-dev}\" $p", "' $p \"${EKIP_COMMIT:-dev}\" \"${EKIP_COMMIT:-dev}\" $p"))
        self.release(bad='was built from a tree with changes')


if __name__ == '__main__':
    unittest.main()
