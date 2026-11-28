import json
from pathlib import Path
import shutil
import subprocess
import sys

root = Path(__file__).resolve().parents[1]
out = Path(sys.argv[1])
out.mkdir(parents=True, exist_ok=True)
metadata = json.loads(subprocess.check_output(['cargo', 'metadata', '--locked', '--format-version', '1', '--manifest-path', str(root / 'helper/Cargo.toml')]))
lines = []
for package in sorted(metadata['packages'], key=lambda p: (p['name'], p['version'])):
    if not package['source']:
        continue
    name = f"{package['name']}-{package['version']}"
    lines.append(f"{name}: {package['license'] or package['license_file'] or 'See bundled license files'}")
    directory = Path(package['manifest_path']).parent
    dest = out / name
    for file in directory.rglob('*'):
        if file.is_file() and file.name.upper().startswith(('LICENSE', 'LICENCE', 'COPYING', 'NOTICE', 'COPYRIGHT')):
            target = dest / file.relative_to(directory)
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(file, target)
(out / 'DEPENDENCIES.txt').write_text('\n'.join(lines) + '\n')
