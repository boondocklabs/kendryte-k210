#!/usr/bin/env python3
"""Offline source/asset/package checks. Python 3.11+ and the pinned Cargo required.

This is a focused release hygiene check, not a comprehensive secret scanner.
It never opens a serial port, changes Git state, or publishes artifacts.
"""
import ast
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
SKIP_DIRS = {'.git', 'target', 'dist', '.venv', 'venv', '__pycache__'}
REQUIRED = {
    'Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', 'build.rs', 'boards/maix-dock.x',
    '.cargo/config.toml', 'README.md', 'CHANGELOG.md', 'THIRD_PARTY.md',
    'LICENSE-MIT', 'LICENSE-APACHE', 'assets.json',
    'src/lib.rs', 'examples/support/startup.rs',
    'models/README.md', 'models/LICENSE-sipeed',
    'tests/data/README.md', 'tests/data/LICENSE-CC-BY-SA-3.0',
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def check():
    for name in ['rust-toolchain.toml', '.cargo/config.toml']:
        require((ROOT / name).read_bytes() == (ROOT.parent / name).read_bytes(),
                f'standalone and workspace configuration differ: {name}')
    manifest = tomllib.loads((ROOT / 'Cargo.toml').read_text())
    require(manifest['package']['repository'] == 'https://github.com/boondocklabs/kendryte-k210',
            'unexpected repository metadata')
    require(manifest['package']['name'] == 'kendryte-k210', 'unexpected package name')
    require('include' in manifest['package'], 'package must have an explicit file allowlist')
    toolchain = tomllib.loads((ROOT / 'rust-toolchain.toml').read_text())['toolchain']
    require(re.fullmatch(r'\d+\.\d+\.\d+', toolchain['channel']), 'pin a concrete firmware toolchain')
    config = tomllib.loads((ROOT / '.cargo/config.toml').read_text())
    require(config['target']['riscv64imac-unknown-none-elf']['rustflags'] ==
            ['-C', 'target-feature=+f,+d'], 'review K210 F/D and PAC LP64 compatibility before changing flags')

    assets = json.loads((ROOT / 'assets.json').read_text())
    require(assets['schema'] == 1, 'unknown asset manifest schema')
    seen = set()
    for asset in assets['assets']:
        path = asset['path']
        require(path not in seen, f'duplicate asset: {path}')
        require(not Path(path).is_absolute() and '..' not in Path(path).parts, 'invalid asset path')
        seen.add(path)
        data = (ROOT / path).read_bytes()
        require(len(data) == asset['size'], f'asset size mismatch: {path}')
        require(hashlib.sha256(data).hexdigest() == asset['sha256'], f'asset hash mismatch: {path}')
        for notice in [asset['notice'], asset['license_file']]:
            require((ROOT / notice).is_file(), f'missing asset notice: {notice}')
            REQUIRED.add(notice)
        require(asset['source'].startswith('https://') and asset['license'], f'missing provenance: {path}')
        REQUIRED.add(path)
    binaries = {str(p.relative_to(ROOT)) for directory in ['models', 'tests/data']
                for p in (ROOT / directory).rglob('*') if p.suffix in {'.bin', '.kmodel'}}
    require(seen == binaries, 'every bundled binary must have provenance and integrity metadata')

    candidates = subprocess.run(['git', 'ls-files', '--cached', '--others', '--exclude-standard', '--full-name', '-z'],
                                cwd=ROOT.parent, capture_output=True)
    if candidates.returncode == 0:
        git_root = Path(subprocess.check_output(['git', 'rev-parse', '--show-toplevel'], cwd=ROOT, text=True).strip())
        paths = [git_root / p for p in candidates.stdout.decode().split('\0') if p]
    else:
        paths = [p for p in ROOT.rglob('*') if not SKIP_DIRS.intersection(p.relative_to(ROOT).parts)]
    secrets = [re.compile(r'-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----'),
               re.compile(r'(?:ghp_|github_pat_)[A-Za-z0-9_]{30,}'),
               re.compile(r'AKIA[A-Z0-9]{16}')]
    personal = re.compile(r'/(?:Users|home)/[A-Za-z0-9_.-]+/|/dev/cu\.usbserial-(?!YOUR-PORT)[A-Za-z0-9]+')
    count = 0
    for path in paths:
        if not path.is_file() or path.suffix in {'.bin', '.kmodel', '.elf', '.tflite', '.wav', '.rgb565', '.bmp'}:
            continue
        raw = path.read_bytes()
        # UART transcripts can contain loader bytes outside UTF-8. Preserve
        # those originals, while still checking every ASCII credential/path.
        text = raw.decode('utf-8', errors='replace' if path.suffix == '.log' else 'strict')
        relative = path.relative_to(ROOT.parent)
        require(not any(pattern.search(text) for pattern in secrets), f'possible credential in {relative}')
        require(not personal.search(text), f'personal path/device identifier in {relative}')
        if path.suffix == '.py':
            ast.parse(text, filename=str(relative))
        count += 1

    listed = subprocess.run([os.environ.get('CARGO', 'cargo'), 'package', '--list', '--allow-dirty', '--offline'],
                            cwd=ROOT, check=True, capture_output=True, text=True)
    packaged = set(listed.stdout.splitlines())
    require(REQUIRED <= packaged, f'package omits required files: {sorted(REQUIRED - packaged)}')
    for path in packaged:
        parts = Path(path).parts
        require(not SKIP_DIRS.intersection(parts), f'cache/build output in package: {path}')
        require(not any(part.startswith('.env') for part in parts), f'environment file in package: {path}')
        require(Path(path).suffix not in {'.pyc', '.pyo', '.key', '.pem'}, f'private/cache file in package: {path}')
    print(f'PASS: {len(seen)} asset hashes/notices, {count} text files, Python syntax, '
          f'and {len(packaged)} package entries; no serial access or publication')


if __name__ == '__main__':
    try:
        check()
    except (ValueError, OSError, KeyError, subprocess.CalledProcessError) as error:
        print(f'FAIL: {error}', file=sys.stderr)
        raise SystemExit(1) from error
