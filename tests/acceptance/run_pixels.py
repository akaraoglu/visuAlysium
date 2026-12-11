#!/usr/bin/env python3
"""Focused T008 reference build/checks; never invokes the configured Integration Gate."""
import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
parser = argparse.ArgumentParser()
selection = parser.add_mutually_exclusive_group()
selection.add_argument('--test-filter')
selection.add_argument('--quick', action='store_true', help='Rerun the eight affected non-camera pixel cases')
parser.add_argument('--check-isolation', action='store_true', help='Also exercise concurrent direct Cargo runs and reference defaults')
args = parser.parse_args()
ROOT = Path(__file__).resolve().parents[2]
ENV = {
    'CARGO_HOME': '/tmp/visualysium-cargo-cache',
    'CARGO_TARGET_DIR': '/tmp/visualysium-cargo-target',
    'PKG_CONFIG_PATH': '/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu/pkgconfig:/tmp/visualysium-native-sysroot/usr/share/pkgconfig',
    'LIBRARY_PATH': '/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu',
    'LD_LIBRARY_PATH': '/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu',
    'LIBHEIF_PLUGIN_PATH': '/tmp/visualysium-reference-tools/usr/lib/x86_64-linux-gnu/libheif/plugins',
    'PATH': '/tmp/visualysium-native-sysroot/usr/bin:' + os.environ['PATH'],
}
env = dict(os.environ, **ENV)
records = []
path = ROOT / 'tests/acceptance/evidence/T008-focused.json'
if path.exists(): records = json.loads(path.read_text())['commands']
def call(argv, command_env=None):
    command_env = env if command_env is None else command_env
    print('RUN', ' '.join(argv), flush=True)
    start = datetime.datetime.now(datetime.timezone.utc).isoformat()
    p = subprocess.run(argv, cwd=ROOT, env=command_env, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    record = dict(argv=argv, started=start, exit_code=p.returncode, stdout=p.stdout, stderr=p.stderr,
                  attempt='att-002', runtime_environment={key: command_env.get(key) for key in
                  ['VISUALYSIUM_TEST_RUN_DIR', 'VISUALYSIUM_REFERENCE_BINARY']})
    records.append(record)
    print(p.stdout, end=''); print(p.stderr, end='', file=sys.stderr)
    return record
def observed_files():
    # Bounded check of the historical runtime files and checked evidence only.
    # The launcher-owned gate remains the full verification-manifest proof.
    return {str(p.relative_to(ROOT)): hashlib.sha256(p.read_bytes()).hexdigest()
            for folder in ['tests/acceptance/tmp', 'tests/acceptance/evidence']
            for p in sorted((ROOT / folder).rglob('*')) if p.is_file()}
parent = Path(tempfile.gettempdir()).resolve(strict=True)
if parent.is_relative_to(ROOT):
    parser.error('OS temporary directory must be outside the work root')
with tempfile.TemporaryDirectory(prefix='visualysium-pixels-run-', dir=parent) as directory:
    run_dir = Path(directory)
    reference_binary = run_dir / 'reference-pixels'
    env.update(VISUALYSIUM_TEST_RUN_DIR=str(run_dir), VISUALYSIUM_REFERENCE_BINARY=str(reference_binary))
    flags = subprocess.check_output(['pkg-config', '--cflags', '--libs', 'libraw', 'libheif', 'lcms2'],env=env,text=True).split()
    commands = [
        ['c++','-std=c++17','-Wall','-Wextra','-Werror','-Wno-register','-fopenmp','tests/acceptance/reference_pixels.cpp',*flags,'-o',str(reference_binary)],
        ['cargo','build','-p','visualysium-formats','--example','headless_edit','--locked','--offline'],
        ['cargo','test','--manifest-path','tests/acceptance/Cargo.toml','--test','pixels','--locked','--offline','--','--test-threads=1','--nocapture'],
        ['cargo','test','--manifest-path','tests/acceptance/Cargo.toml','--test','bootstrap','--test','fixtures','--locked','--offline','--','--test-threads=1'],
        ['cargo','fmt','--manifest-path','tests/acceptance/Cargo.toml','--','--check'],
        ['cargo','clippy','--manifest-path','tests/acceptance/Cargo.toml','--all-targets','--locked','--offline','--','-D','warnings'],
    ]
    filters = [args.test_filter] if args.test_filter else []
    if args.quick:
        filters = ['tiff_formula_public_import_and_independent_16bit_export',
                   'tiff_embedded_profile_and_explicit_assignment_are_distinct',
                   'lcms_direct_float_profile_proof_intents_and_extended_matrix_route',
                   'encode_heic8', 'encode_heic10', 'encode_avif8', 'encode_avif10',
                   'actual_headless_executable_pixels_and_existing_file_protection']
    at = commands[2].index('--') + 1
    commands[2][at:at] = filters
    before = observed_files()
    checks = [call(command) for command in commands]
    isolation = None
    if args.check_isolation:
        direct_env = env.copy()
        for key in ['VISUALYSIUM_TEST_RUN_DIR', 'VISUALYSIUM_REFERENCE_BINARY']:
            direct_env.pop(key)
        direct = ['cargo','test','--manifest-path','tests/acceptance/Cargo.toml','--test','pixels',
                  '--locked','--offline','--','encode_avif8',
                  'tiff_formula_public_import_and_independent_16bit_export',
                  'lcms_direct_float_profile_proof_intents_and_extended_matrix_route',
                  'actual_headless_executable_pixels_and_existing_file_protection',
                  '--test-threads=1','--nocapture']
        # Separate processes must compile/use their own references and filenames.
        with ThreadPoolExecutor(max_workers=2) as executor:
            futures = [executor.submit(call, direct, direct_env) for _ in range(2)]
            direct_checks = [future.result() for future in futures]
        checks.extend(direct_checks)
        checks.append(call(['python3','tests/acceptance/reference_encode.py'], direct_env))
        directories = [line.split('pixel runtime directory: ', 1)[1] for check in direct_checks
                       for line in check['stdout'].splitlines()
                       if 'pixel runtime directory: ' in line]
        after = observed_files()
        isolation = dict(
            task_id='T008', attempt_id='att-002',
            purpose='Bounded runtime isolation observations; full Integration remains launcher-owned and pending',
            before=before, after=after, observed_files_unchanged=(before == after),
            concurrent_direct_run_directories=directories,
            concurrent_direct_runs_distinct=(len(directories) == 2 and len(set(directories)) == 2),
            direct_run_modes={p: oct(Path(p).stat().st_mode & 0o777) for p in directories},
            runner_directory=str(run_dir),
            checks=checks[-3:],
            expensive_camera_evidence='Unchanged att-001 evidence reused; not rerun in att-002')
        if before != after or not isolation['concurrent_direct_runs_distinct']:
            checks.append(dict(exit_code=1, classification='test defect',
                               stderr='runtime isolation observation failed'))
    failures = [check['exit_code'] for check in checks]
    # Only this explicitly invoked runner captures checked evidence, after checks.
    path.write_text(json.dumps(dict(environment=ENV, commands=records), indent=2)+'\n')
    if not any(failures):
        reference_path = ROOT / 'tests/acceptance/evidence/T008-reference-encode.json'
        observations = json.loads(reference_path.read_text()) if reference_path.exists() else []
        for runtime_record in sorted(run_dir.glob('visualysium-pixels-*/encoder-reference.json')):
            observations.extend(json.loads(runtime_record.read_text()))
        reference_path.write_text(json.dumps(observations, indent=2)+'\n')
    if isolation is not None:
        isolation['focused_checks_passed'] = not any(failures)
        isolation_path = ROOT / 'tests/acceptance/evidence/T008-isolation.json'
        if isolation_path.exists():
            previous = json.loads(isolation_path.read_text())
            history = previous.pop('history', [])
            isolation['history'] = [*history, previous]
        isolation_path.write_text(json.dumps(isolation, indent=2)+'\n')
    fingerprint_path = ROOT / 'tests/acceptance/evidence/T008-source-fingerprint.json'
    fingerprint = json.loads(fingerprint_path.read_text())
    fingerprint.setdefault('corrections', []).append(dict(
        attempt_id='att-002', purpose='Runtime isolation source provenance after focused checks; no gate claim',
        files=[dict(path=name, root='work', bytes=(ROOT/name).stat().st_size,
                    sha256=hashlib.sha256((ROOT/name).read_bytes()).hexdigest())
               for name in ['tests/acceptance/tests/pixels.rs', 'tests/acceptance/reference_pixels.cpp',
                            'tests/acceptance/reference_encode.py', 'tests/acceptance/run_pixels.py',
                            'tests/acceptance/README.md']]))
    fingerprint_path.write_text(json.dumps(fingerprint, indent=2)+'\n')
sys.exit(1 if any(failures) else 0)
