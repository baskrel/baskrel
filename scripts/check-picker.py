"""Run the isolated Grouped Product comparison with two explicit Git pins."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import signal

FIXTURE = Path(__file__).resolve().with_name('picker')
PICKER = 'baskrel-grouped-picker'


def verify(root, expected):
    def git(*args):
        return subprocess.check_output(['git', '--no-optional-locks', '-C', root, *args], text=True).strip()

    if Path(git('rev-parse', '--show-toplevel')).resolve() != root or git('rev-parse', 'HEAD') != expected:
        raise SystemExit(f'checkout or full commit mismatch: {root}')
    if git('status', '--porcelain', '--untracked-files=all', '--ignore-submodules=none'):
        raise SystemExit(f'dirty checkout: {root}')


def prepare(work, core, storefront):
    manifest = (FIXTURE / 'manifest.in').read_text()
    manifest = manifest.replace('@core@', json.dumps(str(core))[1:-1])
    manifest = manifest.replace('@storefront@', json.dumps(str(storefront))[1:-1])
    (work / 'Cargo.toml').write_text(manifest)
    shutil.copy(FIXTURE / 'lock.in', work / 'Cargo.lock')
    for source in FIXTURE.glob('*.rs'):
        shutil.copy(source, work)
    example = core / 'crates/baskrel-checkout-postgres'
    shutil.copy(example / 'examples/grouped_checkout/case.rs', work)
    shutil.copy(example / 'tests/grouped/seed.rs', work)
    graph = json.loads(subprocess.check_output(
        ['cargo', '+stable', 'metadata', '--locked', '--format-version=1'], cwd=work))
    seen = set()
    for package in graph['packages']:
        name = package['name']
        if not name.startswith('baskrel-'):
            continue
        source = storefront / 'custom/grouped-picker' if name == PICKER else core / 'crates' / name
        if package['source'] or Path(package['manifest_path']).resolve() != source / 'Cargo.toml':
            raise SystemExit(f'unexpected dependency source: {name}')
        seen.add(name)
    if not {PICKER, 'baskrel-checkout-postgres'} <= seen:
        raise SystemExit('missing picker or Core dependency')


def run_fixture(work):
    path = os.environ['PATH']
    if not shutil.which('initdb'):
        tools = Path('/opt/homebrew/opt/postgresql@18/bin')
        if not (tools / 'initdb').exists():
            tools = subprocess.check_output(['pg_config', '--bindir'], text=True).strip()
        path = f'{tools}:{path}'
    env = dict(PATH=path, HOME=str(work), LC_ALL='C', TMPDIR=str(work))
    data = work / 'data'

    def run(*args):
        subprocess.run(args, cwd=work, env=env, check=True)

    # Unix socket paths have a small platform limit, independent of TMPDIR.
    with tempfile.TemporaryDirectory(prefix='picker-', dir='/tmp') as socket:
        subprocess.run(['initdb', '-D', data, '-U', 'postgres', '--no-locale', '-E', 'UTF8',
                        '--auth-local=trust', '--auth-host=reject'], cwd=work, env=env,
                       stdout=subprocess.DEVNULL, check=True)
        try:
            run('pg_ctl', '-D', data, '-l', work / 'server.log', '-w', '-o',
                f"-k {socket} -h '' -p 5432", 'start')
            run(work / 'target/debug/compare', socket)
        finally:
            if (data / 'postmaster.pid').exists():
                run('pg_ctl', '-D', data, '-m', 'fast', '-w', 'stop')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('core', 'storefront'):
        parser.add_argument('--' + name, type=Path, required=True)
        parser.add_argument('--' + name + '-commit', required=True)
    args = parser.parse_args()
    core, storefront = args.core.resolve(), args.storefront.resolve()
    for key in list(os.environ):
        if key.startswith(('PG', 'GIT_')) or key in ('DATABASE_URL', 'BASKREL_TEST_DATABASE_URL'):
            del os.environ[key]
    pins = [(core, args.core_commit), (storefront, args.storefront_commit)]
    for pin in pins:
        verify(*pin)
    temp = Path(os.environ.get('TMPDIR') or '/tmp').resolve()
    if any(temp == path or path in temp.parents for path, _ in pins):
        raise SystemExit('choose a temporary directory outside both checkouts')
    with tempfile.TemporaryDirectory(dir=temp) as directory:
        work = Path(directory)
        os.environ['TMPDIR'] = str(work)
        os.environ['CARGO_TARGET_DIR'] = str(work / 'target')
        os.environ.pop('CARGO_BUILD_TARGET', None)
        os.environ['CARGO_BUILD_BUILD_DIR'] = str(work / 'build')
        prepare(work, core, storefront)
        print(f'Core {args.core_commit} Storefront {args.storefront_commit}', flush=True)
        subprocess.run(['cargo', '+stable', 'build', '--locked', '--quiet'], cwd=work, check=True)
        run_fixture(work)
    for pin in pins:
        verify(*pin)
    print('Picker comparison passed')


if __name__ == '__main__':
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        main()
    except subprocess.CalledProcessError as error:
        raise SystemExit(f'{error.cmd[0]} failed ({error.returncode})') from None
    except OSError as error:
        raise SystemExit(str(error)) from None
