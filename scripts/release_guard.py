"""Check reachable source and release packages without printing matched data."""
import argparse
import hashlib
from pathlib import Path
import re
import subprocess
import sys
import tarfile

BAD_PATH = re.compile(rb'(?i)(?:^|/)(?:\.env[^/]*|\.ekip|__pycache__|\.DS_Store|node_modules|target|dist|\.ssh)(?:/|$)|\.(?:pyc|db|sqlite[0-9]*(?:-wal|-shm)?|log|jsonl|key|pem|p12|bundle|zip|tgz|mp4|png|jpe?g)$')
PRIVATE = re.compile(rb'(?i)/Users/[a-z0-9_.-]+/|/home/(?!runner/)[a-z0-9_.-]+/|[a-z]:\\Users\\|codex[:]//threads/')
TOKEN = re.compile(rb'-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----|(?:gh[pousr]_|github_pat_|sk-|xox[baprs]-)[A-Za-z0-9_-]{20,}|AKIA[A-Z0-9]{16}|https?://[^/\s:]+:[^/\s@]+@')
EMAIL = re.compile(rb'[a-zA-Z0-9_.+%-]{1,80}@[a-zA-Z0-9.-]{1,100}\.[a-zA-Z]{2,}')
NOREPLY = re.compile(rb'(?i)(?:[\w.+-]+@users\.noreply\.github\.com|noreply@github\.com)')
URL_REST = re.compile(rb'[^\s"\'<>]*')
# Exact synthetic fixtures in the Rust credential-handling tests.
FIXTURES = {
    '1f67af9b30228324abbfab02e9374cd5472cfed3a917d5349bf2ee459ddf7912',
    '25cc5be2536bc54196427f67577883a5b71e4d7932349d1bf0e0c36019c16223',
    '2601e7bf8aab6c69ecfe274c2274dbb16dd297eab07ea64c89ab56b4a11f4ea9',
    '2a03aebedfd3d0e83e7a037f1fc2605e0d23e6334fbf322c23bef40a1c743715',
    '3021d90eb9437b2d8f30e8363695c4418b5e5f1870801b5c317e9398ee0f572d',
    '34e2ea4f6c136c000194d740d9b177a28911df80123dea532b0aecd6269916e8',
    '691e78d546b0c9f7305dbc7e9f85ddb24aaaba7e6cceada7db611b5fe20e63da',
}
# Audited synthetic fixtures bound to their exact repository path.
# URL matches are hashed over the full URL including host and path.
TOKEN_FIXTURES = {
    b'ekip/src/registry.rs': {
        'cffc14712252478f1f977a0a401c89fdd57e8edbe6c961adde13cae867d08124',
    },
    b'ekip/tests/model_permissions.rs': {
        '19e83bf1626a170690e20a1583ec7ae5309992cf04854a9c40e601638621d075',
        'db5991f50450aa6cdca6f69f0aaaabe634fb0c3283d59d1f815944d1cb21d6f2',
    },
    b'ekip/tests/node_loop_rules.rs': {
        'dadb2e0b43eb16dbeff007962ed38af32049c3b04e7f59370dd01bd5f890b879',
    },
}
EMAIL_FIXTURES = {
    b'examples/playbook/test_playbook.py': {
        '388c735eec8225c4ad7a507944dd0a975296baea383198aa87177f29af2c6f69',
    },
    b'examples/playbook/test_wake_recovery.py': {
        '388c735eec8225c4ad7a507944dd0a975296baea383198aa87177f29af2c6f69',
    },
}
TARGETS = [a + '-' + os for a in ('aarch64', 'x86_64') for os in ('apple-darwin', 'unknown-linux-musl')]


def git(*args):
    return subprocess.check_output(['git', '--no-replace-objects', *args])


def check(ok, why):
    if not ok:
        raise ValueError(why)


def matched_token(data, match):
    value = match[0]
    if value.startswith((b'http://', b'https://')):
        return data[match.start():URL_REST.match(data, match.end()).end()]
    return value


def inspect(data, where, attribution=False, executable=False, fixture=False, path=None):
    check(not PRIVATE.search(data.replace(b'/Users/' + b'Applications/', b'') if executable else data), where + ' local path')
    allowed_tokens = TOKEN_FIXTURES.get(path, ())
    for match in TOKEN.finditer(data):
        digest = hashlib.sha256(matched_token(data, match)).hexdigest()
        check(digest in allowed_tokens or (fixture and digest in FIXTURES),
              where + ' possible credential')
    if not executable:
        check(b'\0' not in data, where + ' binary content')
        if not attribution:
            allowed_emails = EMAIL_FIXTURES.get(path, ())
            for addr in EMAIL.findall(data.lower()):
                check(NOREPLY.fullmatch(addr) or addr.endswith((b'@example.com', b'.example'))
                      or addr == b'git@github.com'
                      or hashlib.sha256(addr).hexdigest() in allowed_emails,
                      where + ' email')


def history(refs):
    check(git('rev-parse', '--is-shallow-repository').strip() == b'false', 'full clone required')
    commits, trees, blobs = set(), set(), set()
    for ref in refs:
        oid = git('rev-parse', '--verify', '--end-of-options', ref).strip().decode()
        while git('cat-file', '-t', oid).strip() == b'tag':
            obj = git('cat-file', 'tag', oid)
            metadata(obj, oid, [b'tagger'])
            oid = obj.splitlines()[0].split()[1].decode()
        check(git('cat-file', '-t', oid).strip() == b'commit', 'expected a commit')
        commits.update(git('rev-list', oid).decode().splitlines())
    for oid in sorted(commits):
        obj = git('cat-file', 'commit', oid)
        metadata(obj, oid, [b'author', b'committer'])
        tree = obj.splitlines()[0].split()[1].decode()
        if tree in trees:
            continue
        trees.add(tree)
        for row in git('ls-tree', '-rz', tree).split(b'\0')[:-1]:
            info, name = row.split(b'\t', 1)
            mode, kind, key = info.split()
            where = oid[:10] + ' blob ' + key[:10].decode()
            check(mode in (b'100644', b'100755') and kind == b'blob', where + ' link or submodule')
            check(not BAD_PATH.search(name), where + ' restricted filename')
            inspect(name, where)
            notice = name == b'THIRD-PARTY-NOTICES.txt'
            fixture = name.startswith(b'ekip/tests/') and name.endswith(b'.rs')
            if (key, name) not in blobs:
                inspect(git('cat-file', 'blob', key.decode()), where, notice, fixture=fixture, path=name)
                blobs.add((key, name))
    print(f'Checked {len(commits)} commits and {len(blobs)} file revisions')


def metadata(obj, oid, fields):
    inspect(obj, oid[:10])
    headers = obj.split(b'\n\n', 1)[0].splitlines()
    for key in fields:
        ids = [re.search(rb'<([^<>]+)> -?\d+ [+-]\d{4}$', h)
               for h in headers if h.startswith(key + b' ')]
        check(len(ids) == 1 and ids[0] and NOREPLY.fullmatch(ids[0][1]),
              oid[:10] + ' expected GitHub noreply identity')


def header(member):
    check(not (member.uname or member.gname or member.uid or member.gid or member.pax_headers
               or member.mtime), 'host metadata in package')


def package(path):
    folder = path.name.removesuffix('.tar.gz')
    docs = {'LICENSE', 'THIRD-PARTY-NOTICES.txt', 'README.md', 'CHANGELOG.md', 'connectors/gh_pr.py'}
    bins = {'ekip', 'ekip-bridge'}
    expected = docs | bins | {'COPYRIGHT-library.html'}
    seen = set()
    with tarfile.open(path, 'r:gz') as tar:
        for member in tar:
            header(member)
            if member.isdir() and member.name in (folder, folder + '/connectors'):
                continue
            name = member.name.removeprefix(folder + '/')
            check(member.name == folder + '/' + name and member.isfile()
                  and name in expected and name not in seen, 'unexpected package member')
            seen.add(name)
            data = tar.extractfile(member).read()
            inspect(data, name, name in ('THIRD-PARTY-NOTICES.txt', 'COPYRIGHT-library.html'), name in bins)
            if name in docs:
                src = Path('ekip') / name if name.startswith('connectors/') else Path(name)
                check(data == src.read_bytes(), 'packaged file differs from source')
            elif name in bins:
                check(member.mode & 0o111 and data, 'missing executable')
            else:
                check(b'Rust Standard Library' in data, 'missing Rust attribution')
    check(seen == expected, 'incomplete package')


def runtime(libc):
    """The notices name the musl version of this libc.a, the one a static program is linked with."""
    noted = re.findall(rb'(?m)^musl libc (\S+) ', Path('THIRD-PARTY-NOTICES.txt').read_bytes())
    found = sorted(set(re.findall(rb'(?<![ -~])(\d+\.\d+\.\d+)\0', libc.read_bytes())))
    check(len(found) == 1 and found == noted, 'the notices name musl %s and Rust links %s: review THIRD-PARTY-NOTICES.txt'
          % tuple(b', '.join(v).decode() or 'none' for v in (noted, found)))
    print('Verified the musl notices: ' + found[0].decode())


def distribution(root):
    version = re.search(r'(?m)^version = "([^"]+)"', Path('ekip/Cargo.toml').read_text())[1]
    names = {f'ekip-{version}-{target}.tar.gz' for target in TARGETS}
    rows = [line.split() for line in (root / 'SHA256SUMS').read_text().splitlines()]
    check(len(rows) == 4 and {name for _, name in rows} == names and
          {p.name for p in root.glob('*.tar.gz')} == names, 'incorrect target set')
    for digest, name in rows:
        path = root / name
        check(hashlib.sha256(path.read_bytes()).hexdigest() == digest, 'incorrect checksum')
        package(path)
    print('Verified four archives, checksums and notices')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--pre-push', action='store_true')
    mode.add_argument('--dist', type=Path)
    mode.add_argument('--runtime', type=Path, metavar='LIBC_A')
    mode.add_argument('--ref', default='HEAD')
    args = parser.parse_args()
    if args.dist:
        distribution(args.dist)
    elif args.runtime:
        runtime(args.runtime)
    elif args.pre_push:
        refs = []
        for line in sys.stdin.buffer:
            _, local, remote, _ = line.split()
            inspect(remote, 'ref name')
            if local.strip(b'0'):
                refs.append(local.decode())
        history(refs)
    else:
        history([args.ref])


if __name__ == '__main__':
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError, tarfile.TarError) as exc:
        sys.exit('Release guard failed: ' + (str(exc) if type(exc) is ValueError else type(exc).__name__))
