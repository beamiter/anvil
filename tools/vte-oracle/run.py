#!/usr/bin/env python3
"""Run the historical VTE comparison fixture outside production Cargo.

The source overlay inherits the production lock and adds pinned oracle-only
packages. A stable path reuses compilation for per-test GTK processes.
"""
import fcntl
import os
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
MARKER = '\n[[package]]\n'
PACKAGE_ID = re.compile(r'^name = "([^"]+)"\nversion = "([^"]+)"\n')


def once(contents, old, new):
    if contents.count(old) != 1:
        raise ValueError(f'unexpected oracle input for {old!r}')
    return contents.replace(old, new, 1)


def package_id(block):
    match = PACKAGE_ID.match(block.lstrip())
    if match is None:
        raise ValueError('invalid lock package')
    return match.groups()


def fixture_lock():
    header, *packages = (ROOT / 'Cargo.lock').read_text().split(MARKER)
    extra = ('\n' + (ROOT / 'tools/vte-oracle/lock-packages.toml').read_text()).split(MARKER)[1:]
    locked = {package_id(block): block for block in packages}
    if locked.keys() & {package_id(block) for block in extra}:
        raise ValueError('oracle-only package already present in the production lock')

    # Adding the oracle's io-lifetimes 2 makes the existing reference ambiguous.
    (lifetime_version,) = (version for name, version in locked if name == 'io-lifetimes')
    packages = [
        block.replace(' "io-lifetimes",\n', f' "io-lifetimes {lifetime_version}",\n')
        for block in packages
    ]
    app = next(index for index, block in enumerate(packages) if package_id(block)[0] == 'anvil')
    packages[app] = once(packages[app], ' "uuid",\n', ' "uuid",\n "vte4",\n')

    # Both GTK's bindings and VTE's bindings use the locked system-deps 7.
    (gtk_sys,) = (block for (name, _), block in locked.items() if name == 'gtk4-sys')
    (system_deps,) = re.findall(r'^ "(system-deps(?: [^"]+)?)",$', gtk_sys, re.M)
    extra = [
        once(block, ' "system-deps",\n', f' "{system_deps}",\n')
        if package_id(block)[0] == 'vte4-sys' else block
        for block in extra
    ]
    combined = sorted(extra + packages, key=lambda block: package_id(block)[0])
    return header.rstrip() + '\n' + ''.join(f'{MARKER}{block.strip()}\n' for block in combined)


def main():
    target = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target')).resolve()
    overlay = target / 'anvil-vte-oracle' / 'source'
    overlay.mkdir(parents=True, exist_ok=True)
    with (overlay.parent / 'build.lock').open('a') as guard:
        fcntl.flock(guard, fcntl.LOCK_EX)
        for entry in ROOT.iterdir():
            if entry.name in {'Cargo.toml', 'Cargo.lock', 'target', '.git'}:
                continue
            link = overlay / entry.name
            if link.is_symlink() and link.readlink() != entry:
                link.unlink()
            if not link.is_symlink():
                link.symlink_to(entry, target_is_directory=entry.is_dir())

        manifest = once(
            (ROOT / 'Cargo.toml').read_text(), '[dependencies]\n',
            '[dependencies]\nvte4 = { version = "=0.10.0", features = ["v0_76"] }\n',
        )
        for name, contents in [('Cargo.toml', manifest), ('Cargo.lock', fixture_lock())]:
            path = overlay / name
            if not path.exists() or path.read_text() != contents:
                path.write_text(contents)

        command, *arguments = sys.argv[1:] or ['test', '--all-targets']
        delimiter = arguments.index('--') if '--' in arguments else len(arguments)
        cargo_args = [argument for argument in arguments[:delimiter] if argument != '--locked']
        environment = dict(os.environ, JTERM_ANVIL_VTE_ORACLE='1', CARGO_TARGET_DIR=str(target))
        return subprocess.run(
            ['cargo', command, '--manifest-path', str(overlay / 'Cargo.toml'), '--locked',
             *cargo_args, *arguments[delimiter:]],
            cwd=ROOT,
            env=environment,
        ).returncode


if __name__ == '__main__':
    sys.exit(main())
