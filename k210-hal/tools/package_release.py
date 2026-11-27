#!/usr/bin/env python3
"""Assemble already-verified source and RV64 SRAM ELF release artifacts.

Run check_release.py, cargo package, and the release example build first.
No serial access, Git mutation, registry publish, or GitHub API calls occur here.
"""
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
WORKSPACE = ROOT.parent
TARGET = 'riscv64imac-unknown-none-elf'


def git(*args):
    result = subprocess.run(['git', *args], cwd=ROOT, capture_output=True, text=True)
    return result.stdout.strip() if result.returncode == 0 else None


def package():
    manifest = tomllib.loads((ROOT / 'Cargo.toml').read_text())
    name = manifest['package']['name']
    version = manifest['package']['version']
    if os.environ.get('GITHUB_REF_TYPE') == 'tag':
        if os.environ.get('GITHUB_REF_NAME') != f'v{version}':
            raise ValueError('release tag must match Cargo.toml version')
    source = WORKSPACE / 'target/package' / f'{name}-{version}.crate'
    if not source.is_file():
        raise ValueError('verified source package missing; run cargo package first')
    entries = {}
    for example in manifest['example']:
        if 'hardware-examples' not in example.get('required-features', []):
            continue
        path = WORKSPACE / 'target' / TARGET / 'release/examples' / example['name']
        data = path.read_bytes()
        if data[:5] != b'\x7fELF\x02' or int.from_bytes(data[18:20], 'little') != 243:
            raise ValueError(f'expected an RV64 ELF: {example["name"]}')
        entries[f'firmware/{example["name"]}.elf'] = data
    for path in ['README.md', 'CHANGELOG.md', 'THIRD_PARTY.md', 'LICENSE-MIT',
                 'LICENSE-APACHE', 'models/LICENSE-sipeed', 'models/README.md',
                 'tests/data/README.md', 'tests/data/LICENSE-CC-BY-SA-3.0',
                 'assets.json', 'rust-toolchain.toml', '.cargo/config.toml',
                 'tools/run_sram.py', 'tools/requirements.txt']:
        entries[path] = (ROOT / path).read_bytes()
    # Use the tag/commit time in CI. An uncommitted local candidate uses epoch 0
    # and declares its missing revision explicitly in BUILD-INFO.json.
    epoch = int(os.environ.get('SOURCE_DATE_EPOCH') or git('log', '-1', '--format=%ct') or 0)
    build = {
        'package': name, 'version': version, 'target': TARGET,
        'git_revision': git('rev-parse', '--verify', 'HEAD'),
        'dirty': bool(git('status', '--porcelain')),
        'rustc': subprocess.check_output([os.environ.get('RUSTC', 'rustc'), '-Vv'], cwd=ROOT, text=True),
        'board': 'Sipeed Maix Dock', 'boot': 'bundled ELFs use SRAM loading; flash boot is supported through kprog',
        'hardware_retested': False,
    }
    entries['BUILD-INFO.json'] = (json.dumps(build, indent=2) + '\n').encode()
    entries['RUNNING.md'] = b"""# Maix Dock SRAM examples

These are prebuilt ELF images for a Sipeed Maix Dock with its standard LCD,
GC0328 camera and microphone. Boot them from SRAM using the bundled runner;
they are not flash images. Reset/power-cycle returns to the installed firmware.

For the live microphone FFT spectrum (replace PORT with your serial device):

```sh
python3 -m venv .venv
.venv/bin/python -m pip install -r tools/requirements.txt
.venv/bin/python tools/run_sram.py PORT firmware/maix_dock_spectrum.elf --spectrum
```

Other modes: maix_dock_face.elf --face; maix_dock_camera.elf --camera;
maix_dock_lcd.elf --lcd; maix_dock_dsp.elf --dsp; maix_dock_kpu.elf --kpu;
maix_dock_kmodel.elf --kmodel; maix_dock_interrupts.elf --interrupts;
maix_dock_buses.elf --buses; maix_dock_camera_layout.elf --camera-layout.
maix_dock_wifi.elf --wifi validates M1W firmware/scanning without credentials.
maix_dock_mmc.elf --mmc validates the microSD slot using read-only sector access.
maix_dock.elf uses the runner's default GPIO/UART smoke-test mode.
Read README and THIRD_PARTY before using or redistributing these images.
BUILD-INFO.json describes the build; it does not claim new hardware validation.
"""
    entries['SHA256SUMS'] = ''.join(f'{hashlib.sha256(data).hexdigest()}  {path}\n'
                                   for path, data in sorted(entries.items())).encode()
    dist = WORKSPACE / 'dist'
    dist.mkdir(exist_ok=True)
    archive = dist / f'{name}-{version}-maix-dock-sram.tar.gz'
    prefix = f'{name}-{version}-maix-dock-sram'
    with archive.open('wb') as output:
        with gzip.GzipFile(fileobj=output, mode='wb', filename='', mtime=epoch) as compressed:
            with tarfile.open(fileobj=compressed, mode='w') as tar:
                for path, data in sorted(entries.items()):
                    info = tarfile.TarInfo(f'{prefix}/{path}')
                    info.size, info.mtime, info.mode = len(data), epoch, 0o644
                    tar.addfile(info, io.BytesIO(data))
    copy = dist / source.name
    shutil.copyfile(source, copy)
    sums = ''.join(f'{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n'
                   for path in [copy, archive])
    (dist / 'SHA256SUMS').write_text(sums)
    print(f'Prepared {copy.name} and {archive.name}; checksums in dist/SHA256SUMS')


if __name__ == '__main__':
    package()
