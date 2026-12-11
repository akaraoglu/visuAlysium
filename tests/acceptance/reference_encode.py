#!/usr/bin/env python3
"""Separate libheif CLI encode/decode observations, preserving every command."""
import argparse
import atexit
import json
import os
from pathlib import Path
import struct
import zlib
import binascii
import subprocess
import sys
import tempfile
ROOT=Path(__file__).resolve().parents[2]
env=dict(os.environ)
env.update(CARGO_HOME='/tmp/visualysium-cargo-cache', CARGO_TARGET_DIR='/tmp/visualysium-cargo-target', PKG_CONFIG_PATH='/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu/pkgconfig:/tmp/visualysium-native-sysroot/usr/share/pkgconfig', LIBRARY_PATH='/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu', LD_LIBRARY_PATH='/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu', LIBHEIF_PLUGIN_PATH='/tmp/visualysium-reference-tools/usr/lib/x86_64-linux-gnu/libheif/plugins',PATH='/tmp/visualysium-native-sysroot/usr/bin:'+os.environ['PATH'])
parser=argparse.ArgumentParser()
parser.add_argument('--run-dir', type=Path, help='Private runtime directory supplied by the caller')
parser.add_argument('--reference-binary', type=Path, help='Explicit direct native decoder')
parser.add_argument('--output', type=Path, help='Runtime JSON destination (defaults inside run directory)')
args=parser.parse_args()
if args.run_dir:
 run_dir=args.run_dir.resolve(strict=True)
else:
 parent=Path(tempfile.gettempdir()).resolve(strict=True)
 if parent.is_relative_to(ROOT): parser.error('OS temporary directory must be outside the work root')
 owned_run=tempfile.TemporaryDirectory(prefix='visualysium-reference-', dir=parent)
 atexit.register(owned_run.cleanup)
 run_dir=Path(owned_run.name)
if not run_dir.is_dir() or run_dir.is_relative_to(ROOT):
 parser.error('run directory must be outside the work root')
record_path=(args.output or run_dir/'encoder-reference.json').resolve()
if not record_path.is_relative_to(run_dir):
 parser.error('output must stay inside the private run directory; use run_pixels.py to capture evidence')
records=[]
failures=0
def run(a):
 p=subprocess.run(a,env=env,cwd=ROOT,capture_output=True,text=True)
 records.append(dict(argv=a,exit_code=p.returncode,stdout=p.stdout,stderr=p.stderr))
 return p.returncode
reference_binary=args.reference_binary.resolve(strict=True) if args.reference_binary else run_dir/'reference-pixels'
if reference_binary.is_relative_to(ROOT):
 parser.error('reference binary must be outside the work root')
if not args.reference_binary:
 flags=subprocess.check_output(['pkg-config','--cflags','--libs','libraw','libheif','lcms2'],env=env,text=True).split()
 if run(['c++','-std=c++17','-Wall','-Wextra','-Werror','-Wno-register','-fopenmp',str(ROOT/'tests/acceptance/reference_pixels.cpp'),*flags,'-o',str(reference_binary)]):
  record_path.write_text(json.dumps(records,indent=2)+'\n')
  sys.exit(1)
for av1 in [False,True]:
 for depth in [8,10]:
  name=f'ref-{av1}-{depth}'
  out=str(run_dir/f'{name}.heif')
  def chunk(t,b): return struct.pack('>I',len(b))+t+b+struct.pack('>I',binascii.crc32(t+b)&0xffffffff)
  rows=bytearray()
  for y in range(16):
   rows.append(0)
   for x in range(32):
    j=y*32+x
    for v in [127*j,65535-127*j,313*j%65536,197*j%65536]:
     code=round(v/65535*((1<<depth)-1))
     rows.extend(struct.pack('>H',code<<(16-depth)))
  png=str(run_dir/f'codes-{depth}.png')
  (ROOT/png).write_bytes(b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',struct.pack('>IIBBBBB',32,16,16,6,0,0,0))+chunk(b'IDAT',zlib.compress(bytes(rows)))+chunk(b'IEND',b''))
  args=['/tmp/visualysium-reference-tools/usr/bin/heif-enc','-L','-b',str(depth),'-o',out,png]
  if av1: args.insert(1,'-A')
  if run(args):
   failures+=1
   continue
  decoded=out+'.rgba'
  if run([str(reference_binary),'heif',out,decoded]):
   failures+=1
   continue
  b=(ROOT/decoded).read_bytes();w,h,d=struct.unpack('<III',b[:12]);s=struct.unpack('<'+'H'*(w*h*4),b[12:]);maximum=0
  for j in range(w*h):
   e=[127*j,65535-127*j,313*j%65536]
   maximum=max(maximum,*(abs(s[4*j+c]/((1<<d)-1)-e[c]/65535) for c in range(3)))
  records.append(dict(case=name,width=w,height=h,requested_depth=depth,decoded_depth=d,max_rgb_error=maximum))
print(json.dumps(records,indent=2))
record_path.write_text(json.dumps(records,indent=2)+'\n')

sys.exit(1 if failures else 0)
