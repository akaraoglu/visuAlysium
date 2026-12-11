#!/usr/bin/env python3
"""Explicit fixture intake recipe. Not run automatically by acceptance tests.
Requires supplied reference tools; stops rather than substituting missing inputs.
"""
import ctypes as C
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--output-root', type=Path, default=Path(__file__).resolve().parents[2])
ROOT = parser.parse_args().output_root.resolve()
if (ROOT / 'fixtures/manifest.json').exists():
    raise SystemExit('Refusing to overwrite frozen fixtures. Use --output-root with a fresh scratch directory for a new intake.')
for directory in ['fixtures/raw', 'fixtures/images', 'fixtures/icc', 'fixtures/fonts', 'tests/acceptance']:
    (ROOT / directory).mkdir(parents=True, exist_ok=True)
ENV = dict(os.environ, LD_LIBRARY_PATH='/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu', LIBHEIF_PLUGIN_PATH='/tmp/visualysium-reference-tools/usr/lib/x86_64-linux-gnu/libheif/plugins')
HEIF = '/tmp/visualysium-reference-tools/usr/bin/'
rows = []
observations = []

def run(args):
    p = subprocess.run(args, env=ENV, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    observations.append({'argv': args, 'exit': p.returncode, 'stdout': p.stdout, 'stderr': p.stderr})
    if p.returncode: raise RuntimeError(p.stderr)
    return p.stdout

def add(path, **kw):
    data = (ROOT / path).read_bytes()
    row = dict(path=path, bytes=len(data), sha256=hashlib.sha256(data).hexdigest(), **kw)
    rows.append(row)
    return row

for source in json.loads(Path('/tmp/visualysium-input-cache/camera-provenance.json').read_text()):
    data = Path(source['path']).read_bytes()
    assert len(data) == source['bytes'] and hashlib.sha256(data).hexdigest() == source['sha256']
    dest = 'fixtures/raw/' + Path(source['path']).name
    shutil.copyfile(source['path'], ROOT / dest)
    props = dict(line.split('=', 1) for line in run(['/tmp/t006-reference-raw', str(ROOT / dest)]).splitlines())
    assert int(props['mosaic_distinct_codes']) > 256
    add(dest, origin='original-camera', license=source['license'], source=source['source'], catalogue_row=source['catalogue'], published_sha256=source['sha256'], container='NEF' if dest.endswith('nef') else 'RAF', camera=dict(make=props['make'], model=props['model'], firmware=props['software'].strip(), firmware_basis='LibRaw idata.software, not an independently parsed firmware tag', cfa='X-Trans' if props['filters']=='9' else 'Bayer', filters=int(props['filters']), xtrans=props['xtrans']), width=int(props['width']), height=int(props['height']), raw_width=int(props['raw_width']), raw_height=int(props['raw_height']), depth=int(props['raw_bps']), channels='CFA mosaic', alpha='none', profile='camera-native, no RGB working profile assumed', reference=dict(tool='direct LibRaw '+props['version'], method='open_file header inspection and unpack of original CFA mosaic; reference_raw.cpp; no developed RGB claim', properties=props), product_decode_status='unimplemented; header probe only')

with tempfile.TemporaryDirectory(prefix='t006-fixtures-') as td:
    td = Path(td)
    # 512 pixels have 512 distinct R codes, including values off the 8-bit grid.
    pixels = [(i*127, 65535-i*127, (i*313)%65536, (i*197)%65536) for i in range(512)]
    raw = b''.join(struct.pack('<4H', *p) for p in pixels)
    (td/'ramp.rgba64le').write_bytes(raw)
    common = ['/usr/bin/ffmpeg','-v','error','-y','-f','rawvideo','-pixel_format','rgba64le','-video_size','32x16','-i',str(td/'ramp.rgba64le'),'-frames:v','1']
    run(common + ['-c:v','tiff','-compression_algo','raw',str(ROOT/'fixtures/images/ramp16.tiff')])
    run(common + ['-c:v','png','-pix_fmt','rgba64be',str(ROOT/'fixtures/images/ramp16.png')])
    for name, container in [('ramp16.tiff','TIFF'),('ramp16.png','PNG')]:
        f = ROOT/'fixtures/images'/name
        out = td/'decoded.raw'
        run(['/usr/bin/ffmpeg','-v','error','-y','-i',str(f),'-f','rawvideo','-pix_fmt','rgba64le',str(out)])
        assert out.read_bytes() == raw, name
        add('fixtures/images/'+name, origin='mathematical', license='CC0-1.0', source='tests/acceptance/prepare_fixtures.py', container=container, width=32,height=16,depth=16,channels='RGBA',alpha='straight, A=(197*i)%65536',profile='untagged; nominal sRGB primaries and transfer; numeric code ramp, no transform', formula='i=y*32+x; R=127*i; G=65535-127*i; B=(313*i)%65536; A=(197*i)%65536', reference=dict(tool='ffmpeg', method='decode rgba64le and compare every sample byte to mathematical input', decoded_sha256=hashlib.sha256(raw).hexdigest(), exact=True),product_decode_status='unimplemented; no product pixel assertion')
    # Planar G/B/R/A FLOAT: binary fractions exactly representable in f32.
    planes = [[(i%8)/4 for i in range(32)], [2-(i%8)/4 for i in range(32)], [(i%8-2)/4 for i in range(32)], [(i%4)/4 for i in range(32)]]
    fraw = b''.join(struct.pack('<f', v) for plane in planes for v in plane)
    (td/'signed.gbrapf32le').write_bytes(fraw)
    exr = ROOT/'fixtures/images/signed-float.exr'
    run(['/usr/bin/ffmpeg','-v','error','-y','-f','rawvideo','-pixel_format','gbrapf32le','-video_size','8x4','-i',str(td/'signed.gbrapf32le'),'-frames:v','1','-c:v','exr','-format','float','-compression','none',str(exr)])
    run(['/usr/bin/ffmpeg','-v','error','-y','-i',str(exr),'-f','rawvideo','-pix_fmt','gbrapf32le',str(td/'decoded-float.raw')])
    assert (td/'decoded-float.raw').read_bytes()==fraw
    add('fixtures/images/signed-float.exr',origin='mathematical',license='CC0-1.0',source='tests/acceptance/prepare_fixtures.py',container='EXR',width=8,height=4,depth=32,channels='RGBA FLOAT',alpha='straight A=(i%4)/4',profile='untagged scene-linear; nominal Rec.2020 primaries; no chromaticities attribute or conversion',formula='i=y*8+x; R=(i%8-2)/4; G=(i%8)/4; B=2-(i%8)/4; A=(i%4)/4',reference=dict(tool='ffmpeg',method='decode gbrapf32le and compare every FLOAT byte, including negative and >1 values',decoded_sha256=hashlib.sha256(fraw).hexdigest(),exact=True),product_decode_status='unimplemented; no product pixel assertion')
    for name, options, container in [('ramp10.heic',['-e','x265'],'HEIC'),('ramp10.avif',['-A','-e','aom'],'AVIF')]:
        f=ROOT/'fixtures/images'/name
        run([HEIF+'heif-enc',*options,'-q','90','-b','10','--colour_primaries','1','--transfer_characteristic','13','--matrix_coefficients','6','-o',str(f),str(ROOT/'fixtures/images/ramp16.png')])
        info=run([HEIF+'heif-info',str(f)])
        assert '32x16' in info and '10' in info
        # A separate decoder actually reads the fixture; not a renamed extension.
        run([HEIF+'heif-convert',str(f),str(td/(name+'.png'))])
        decoded=run(['/usr/bin/ffprobe','-v','error','-show_entries','stream=width,height,pix_fmt','-of','json',str(td/(name+'.png'))])
        assert json.loads(decoded)['streams'][0]['width']==32 and json.loads(decoded)['streams'][0]['height']==16
        add('fixtures/images/'+name,origin='mathematical-derived',license='CC0-1.0',source='fixtures/images/ramp16.png',container=container,width=32,height=16,depth=10,channels='YCbCr + alpha',alpha='straight; independent decode observed',profile='nclx primaries=1 (BT.709), transfer=13 (sRGB), matrix=6; input untagged assumed sRGB',formula='lossy q90 10-bit derivative of ramp16.png; no exact-pixel or 16-bit preservation claim',reference=dict(tool='libheif 1.17.6 with explicit x265/aom plugins',method='heif-info and actual heif-convert decode; dimensions checked with ffprobe',info=info,decoded_stream=json.loads(decoded)),product_decode_status='unimplemented; header probe only')

# Exact linear Rec.2020 profile via native LittleCMS, independent of Rust bridge.
class xyY(C.Structure): _fields_=[('x',C.c_double),('y',C.c_double),('Y',C.c_double)]
class Triple(C.Structure): _fields_=[('Red',xyY),('Green',xyY),('Blue',xyY)]
lcms=C.CDLL('/tmp/visualysium-native-sysroot/usr/lib/x86_64-linux-gnu/liblcms2.so')
lcms.cmsBuildGamma.argtypes=[C.c_void_p,C.c_double];lcms.cmsBuildGamma.restype=C.c_void_p
lcms.cmsCreateRGBProfile.argtypes=[C.POINTER(xyY),C.POINTER(Triple),C.POINTER(C.c_void_p)];lcms.cmsCreateRGBProfile.restype=C.c_void_p
lcms.cmsSaveProfileToFile.argtypes=[C.c_void_p,C.c_char_p];lcms.cmsSaveProfileToFile.restype=C.c_int
lcms.cmsOpenProfileFromFile.argtypes=[C.c_char_p,C.c_char_p];lcms.cmsOpenProfileFromFile.restype=C.c_void_p
lcms.cmsGetColorSpace.argtypes=[C.c_void_p];lcms.cmsGetColorSpace.restype=C.c_uint32
lcms.cmsCloseProfile.argtypes=[C.c_void_p];lcms.cmsFreeToneCurve.argtypes=[C.c_void_p]
white=xyY(.3127,.3290,1);prim=Triple(xyY(.708,.292,1),xyY(.170,.797,1),xyY(.131,.046,1))
curve=lcms.cmsBuildGamma(None,1.0);assert curve
curves=(C.c_void_p*3)(curve,curve,curve)
p=lcms.cmsCreateRGBProfile(C.byref(white),C.byref(prim),curves);assert p
icc=ROOT/'fixtures/icc/linear-rec2020.icc'
assert lcms.cmsSaveProfileToFile(p,os.fsencode(icc));lcms.cmsCloseProfile(p);lcms.cmsFreeToneCurve(curve)
p=lcms.cmsOpenProfileFromFile(os.fsencode(icc),b'r');assert p
assert lcms.cmsGetColorSpace(p)==0x52474220;lcms.cmsCloseProfile(p)
add('fixtures/icc/linear-rec2020.icc',origin='mathematical',license='CC0-1.0',source='tests/acceptance/prepare_fixtures.py',container='ICC',profile='RGB linear Rec.2020 D65, gamma 1 per channel',whitepoint=[.3127,.3290,1],primaries=[[.708,.292,1],[.170,.797,1],[.131,.046,1]],trc_gamma=[1,1,1],reference=dict(tool='LittleCMS 2.14',method='cmsCreateRGBProfile, save, reopen and verify RGB signature'),product_decode_status='fixture only; no colour-transform claim')
shutil.copyfile('/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf',ROOT/'fixtures/fonts/DejaVuSans.ttf')
shutil.copyfile('/usr/share/doc/fonts-dejavu-core/copyright',ROOT/'fixtures/fonts/copyright')
add('fixtures/fonts/copyright',origin='installed-license',license='Bitstream-Vera and Debian packaging GPL-2+',source='/usr/share/doc/fonts-dejavu-core/copyright',container='text',reference=dict(tool='copy',method='installed package copyright retained verbatim'))
add('fixtures/fonts/DejaVuSans.ttf',origin='installed-font',license='Bitstream-Vera; DejaVu changes public domain',source='/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf',container='TrueType',license_file='fixtures/fonts/copyright',reference=dict(tool='fc-scan',method='fontconfig parses family/style/version',output=run(['/usr/bin/fc-scan','--format','%{family}\n%{style}\n%{fontversion}\n',str(ROOT/'fixtures/fonts/DejaVuSans.ttf')])) )
ffmpeg_version = run(['/usr/bin/ffmpeg', '-version']).splitlines()[0]
encoders = run([HEIF + 'heif-enc', '--list-encoders'])
font_package = run(['/usr/bin/dpkg-query', '-W', 'fonts-dejavu-core']).strip()
for row in rows:
    if row['container'] in ['TIFF', 'PNG', 'EXR']:
        row['reference']['tool_version'] = ffmpeg_version
    if row['container'] in ['HEIC', 'AVIF']:
        row['reference']['encoder_inventory'] = encoders
        row['reference']['encoder_id'] = 'x265' if row['container'] == 'HEIC' else 'aom'
    if row['origin'] in ['installed-font', 'installed-license']:
        row['reference']['installed_package'] = font_package
manifest=dict(schema_version=1,task='T006/att-001',purpose='I0 baseline inputs and bootstrap header evidence; not codec/feature acceptance',policy='Immutable input bytes; revisions require new hashes and independent observations. Never regenerate to satisfy a failing product test.',fixtures=rows)
(ROOT/'fixtures/manifest.json').write_text(json.dumps(manifest,indent=2)+'\n')
(ROOT/'tests/acceptance/intake-observations.json').write_text(json.dumps(observations,indent=2)+'\n')
print('Prepared and independently checked',len(rows),'fixtures')
