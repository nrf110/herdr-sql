import os
import shutil
import subprocess
import sys
from pathlib import Path


def main():
    if sys.version_info < (3, 11):
        raise SystemExit('Python 3.11 or newer is required')
    root = Path(__file__).resolve().parents[1]
    home = Path(os.getenv('HERDR_APP_HOME', Path.home() / '.config/herdr-app')).expanduser().resolve()
    target = home / 'mods/sql'
    source = root / 'mods/sql'
    marker = target / '.source'
    if target.is_symlink() or (target.exists() and (not marker.is_file() or marker.read_text() != str(root))):
        raise SystemExit(f'Refusing to overwrite {target}')
    data = home / 'data/sql'
    data.mkdir(parents=True, exist_ok=True, mode=0o700)
    venv = data / 'venv'
    subprocess.run([sys.executable, '-m', 'venv', str(venv)], check=True)
    subprocess.run([str(venv / 'bin/python'), '-m', 'pip', 'install', '--only-binary=:all:', '-r', str(root / 'requirements.txt')], check=True)
    target.mkdir(parents=True, exist_ok=True)
    marker.write_text(str(root))
    shutil.copytree(source, target, dirs_exist_ok=True, ignore=shutil.ignore_patterns('__pycache__', '*.pyc', 'gpui-kit.d.ts', 'jsconfig.json'))
    print(f'SQL installed in {target}')


if __name__ == '__main__':
    main()
