#!/usr/bin/env python3
"""Adapt staged compiler executables for Alpine, retaining manifest integrity.

Only package staging may call this helper. Runtime sources and the raw engine
remain byte-identical: their identity is also checked by native activation.
"""
import hashlib
import json
from pathlib import Path
import subprocess
import sys


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def adapt_executable(path):
    old_rpath = subprocess.check_output(
        ['patchelf', '--print-rpath', str(path)], text=True).strip()
    rpath = ':'.join(filter(None, [old_rpath, '/usr/lib/denial/alpine']))
    subprocess.run([
        'patchelf', '--set-rpath', rpath,
        '--add-needed', 'libgcompat.so.0',
        '--add-needed', 'libdenial-resolver-bridge.so.0',
        '--add-needed', 'libdenial-pthread-stack.so.0', str(path),
    ], check=True)


def main():
    kit = Path(sys.argv[1]).resolve(strict=True)
    manifest_file = kit / 'kit.json'
    manifest = json.loads(manifest_file.read_text())
    assert manifest['schema'] == 1
    # Reject changed/traversing inputs before doing any adaptation.
    for name, expected in manifest['files'].items():
        path = kit / name
        assert path.resolve().is_relative_to(kit), name
        assert not path.is_symlink() and digest(path) == expected, name
    for name, target in manifest['links'].items():
        path = kit / name
        assert path.resolve().is_relative_to(kit), name
        assert str(path.readlink()) == target, name
    for name in manifest['files']:
        if not name.startswith(('flutter/bin/', 'engine/out/')):
            continue
        path = kit / name
        with path.open('rb') as stream:
            if stream.read(4) != b'\x7fELF':
                continue
        interpreter = subprocess.run(
            ['patchelf', '--print-interpreter', str(path)],
            capture_output=True, text=True)
        if interpreter.returncode:
            continue  # Shared libraries and AOT data have no program interpreter.
        adapt_executable(path)
        manifest['files'][name] = digest(path)
        print(f'Adapted {name}')
    manifest_file.write_text(json.dumps(manifest, sort_keys=True, indent=2) + '\n')


if __name__ == '__main__':
    main()
