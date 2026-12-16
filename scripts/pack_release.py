"""Write portable release archives without host ownership or filesystem metadata."""
import gzip
from pathlib import Path
import sys
import tarfile


def pack(folder):
    with (folder.parent / (folder.name + '.tar.gz')).open('wb') as output:
        with gzip.GzipFile(filename='', mode='wb', fileobj=output, mtime=0, compresslevel=6) as gz:
            with tarfile.open(fileobj=gz, mode='w', format=tarfile.USTAR_FORMAT) as tar:
                for path in sorted(folder.rglob('*')):
                    if path.is_symlink():
                        raise ValueError('symlink in package')
                    if path.is_dir():
                        continue
                    if not path.is_file():
                        raise ValueError('unexpected file type in package')
                    item = tarfile.TarInfo(path.relative_to(folder.parent).as_posix())
                    item.size = path.stat().st_size
                    item.mode = 0o755 if path.stat().st_mode & 0o111 else 0o644
                    with path.open('rb') as src:
                        tar.addfile(item, src)


if __name__ == '__main__':
    pack(Path(sys.argv[1]))
