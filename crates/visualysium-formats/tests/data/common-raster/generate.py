"""Independent tiny PNG/TIFF byte fixtures. Run reference.cpp first. No product codecs."""
import hashlib,json,pathlib,struct,zlib,subprocess
root=pathlib.Path(__file__).parent

def chunk(kind,data):
    return struct.pack('>I',len(data))+kind+data+struct.pack('>I',zlib.crc32(kind+data))
def exif(orientation):
    return b'II*\0'+struct.pack('<I',8)+struct.pack('<H',1)+struct.pack('<HHIHHI',274,3,1,orientation,0,0)
def png(name,w,h,bits,kind,rows,extra=(),interlace=0):
    data=b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',struct.pack('>IIBBBBB',w,h,bits,kind,0,0,interlace))
    for tag,value in extra: data+=chunk(tag,value)
    data+=chunk(b'IDAT',zlib.compress(b''.join(b'\0'+r for r in rows)))+chunk(b'IEND',b'')
    (root/name).write_bytes(data)
rgba=[12345,23456,45678,32769,1,257,65534,65535]
png('rgba16.png',2,1,16,6,[struct.pack('>8H',*rgba)])
png('rgb8.png',2,1,8,2,[bytes([128,64,32,0,0,0])],[(b'tRNS',struct.pack('>3H',0,0,0))])
for bits in [8,16]:
    values=[31,127] if bits==8 else [12345,45678]
    row=bytes(values) if bits==8 else struct.pack('>2H',*values)
    png(f'gray{bits}.png',2,1,bits,0,[row])
    vals=[values[0],0,values[1],127 if bits==8 else 32769]
    png(f'grayalpha{bits}.png',2,1,bits,4,[bytes(vals) if bits==8 else struct.pack('>4H',*vals)])
for bits in [1,2,4,8]:
    indexes=[0,1] if bits==1 else [0,1,2]
    packed=bytearray((len(indexes)*bits+7)//8)
    for i,v in enumerate(indexes): packed[i*bits//8]|=v << (8-bits-(i*bits)%8)
    png(f'palette{bits}.png',len(indexes),1,bits,3,[bytes(packed)],[(b'PLTE',bytes([255,0,0,0,255,0] if bits==1 else [255,0,0,0,255,0,0,0,255])),(b'tRNS',bytes([0,128] if bits==1 else [0,128,255]))])
profile=(root/'linear709.icc').read_bytes()
grayprofile=(root/'gray22.icc').read_bytes()
png('tagged16.png',2,1,16,6,[struct.pack('>8H',*rgba)],[(b'iCCP',b'linear709\0\0'+zlib.compress(profile))])
png('gray-tagged.png',2,1,16,0,[struct.pack('>2H',12345,45678)],[(b'iCCP',b'gray22\0\0'+zlib.compress(grayprofile))])
png('srgb.png',1,1,8,2,[bytes([128,64,32])],[(b'sRGB',b'\1')])
png('gamma.png',1,1,8,2,[bytes([128,64,32])],[(b'gAMA',struct.pack('>I',100000))])
png('hdr.png',1,1,8,2,[bytes([128,64,32])],[(b'cICP',bytes([9,16,0,1]))])
png('private-oriented.png',2,1,16,6,[struct.pack('>8H',*rgba)],[(b'eXIf',exif(6)),(b'tEXt',b'GPS\0PRIVATE-LOCATION-60.1-24.9')])
for o in range(1,9):
    png(f'orientation{o}.png',2,3,8,0,[bytes([10,20]),bytes([30,40]),bytes([50,60])],[(b'eXIf',exif(o))])

def tiff(name,bits,channels,photo,values,orientation=1,alpha=None,profile=None,endian='<',sampleformat=1,planar=1):
    # One uncompressed strip; tag and pixel layout is built directly from TIFF 6.0.
    w,h=2,1
    tags={256:(4,[w]),257:(4,[h]),258:(3,[bits]*channels),259:(3,[1]),262:(3,[photo]),273:(4,[0]),274:(3,[orientation]),277:(3,[channels]),278:(4,[h]),279:(4,[len(values)*bits//8]),284:(3,[planar]),339:(3,[sampleformat])}
    if alpha is not None: tags[338]=(3,[alpha])
    if profile: tags[34675]=(7,profile)
    tags[270]=(2,b'PRIVATE-LOCATION-60.1-24.9\0')
    header=(b'II' if endian=='<' else b'MM')+struct.pack(endian+'HI',42,8)
    offset=8+2+len(tags)*12+4
    out=bytearray();entries=[]
    for tag,(kind,values_) in sorted(tags.items()):
        raw=values_ if isinstance(values_,bytes) else struct.pack(endian+({3:'H',4:'I'}[kind])*len(values_),*values_)
        count=len(values_)
        if len(raw)<=4: value=raw.ljust(4,b'\0')
        else:
            value=struct.pack(endian+'I',offset+len(out));out+=raw
            if len(out)%2:out+=b'\0'
        entries.append([tag,kind,count,value])
    pixel_at=offset+len(out)
    for entry in entries:
        if entry[0]==273:entry[3]=struct.pack(endian+'I',pixel_at)
    directory=struct.pack(endian+'H',len(entries))+b''.join(struct.pack(endian+'HHI',*e[:3])+e[3] for e in entries)+b'\0'*4
    pixels=bytes(values) if bits==8 else struct.pack(endian+'H'*len(values),*values)
    (root/name).write_bytes(header+directory+out+pixels)
for bits in [8,16]:
    for gray in [False,True]:
        for alpha in [False,True]:
            channels=(1 if gray else 3)+alpha
            v=([31,127] if gray else [128,64,32,10,20,30]) if bits==8 else ([12345,45678] if gray else [12345,23456,45678,1,257,65534])
            if alpha:
                n=channels-1;v=[x for i in range(2) for x in v[i*n:(i+1)*n]+[127 if bits==8 else 32769]]
            tiff(f'{"gray" if gray else "rgb"}{"a" if alpha else ""}{bits}.tiff',bits,channels,1 if gray else 2,v,alpha=2 if alpha else None)
tiff('bigendian16.tiff',16,3,2,[12345,23456,45678,1,257,65534],endian='>')
tiff('white16.tiff',16,1,0,[12345,45678])
tiff('associated16.tiff',16,4,2,[8192,4096,2048,32768,100,50,25,0],alpha=1)
tiff('tagged16.tiff',16,4,2,rgba,alpha=2,profile=profile)
tiff('gray-tagged.tiff',16,1,1,[12345,45678],profile=grayprofile)
tiff('oriented.tiff',16,4,2,rgba,alpha=2,orientation=6)
tiff('float.tiff',16,3,2,[0]*6,sampleformat=3)
tiff('planar.tiff',16,3,2,[0]*6,planar=2)
tiff('unspecified-alpha.tiff',16,4,2,rgba,alpha=0)
base=(root/'baseline.jpg').read_bytes()
def marker(kind,data):return bytes([255,kind])+struct.pack('>H',len(data)+2)+data
(root/'tagged.jpg').write_bytes(base[:2]+marker(0xe2,b'ICC_PROFILE\0\1\1'+profile)+base[2:])
(root/'oriented-private.jpg').write_bytes(base[:2]+marker(0xe1,b'Exif\0\0'+exif(6))+marker(0xe1,b'http://ns.adobe.com/xap/1.0/\0PRIVATE-LOCATION-60.1-24.9')+base[2:])
(root/'gray-tagged.jpg').write_bytes((root/'gray.jpg').read_bytes()[:2]+marker(0xe2,b'ICC_PROFILE\0\1\1'+grayprofile)+(root/'gray.jpg').read_bytes()[2:])
for name in ['baseline.jpg','progressive.jpg','gray.jpg']:
    # Native reference output includes dimensions on the first line then exact RGB8.
    (root/(name+'.rgb')).write_bytes(subprocess.check_output(['/tmp/T023-reference','decode',str(root/name)]))
# Adam7 passes assembled directly, independent of png crate encoders.
rows=[]
for x0,y0,dx,dy in [(0,0,8,8),(4,0,8,8),(0,4,4,8),(2,0,4,4),(0,2,2,4),(1,0,2,2),(0,1,1,2)]:
    if x0>=7:continue
    for y in range(y0,5,dy):
        row=[]
        for x in range(x0,7,dx):
            i=y*7+x;row.extend([1234+i*123,65535-i*257,i*619,65535-i*127])
        rows.append(struct.pack('>'+str(len(row))+'H',*row))
png('adam7-rgba16.png',7,5,16,6,rows,interlace=1)
png('bad-icc.png',1,1,8,2,[bytes([128,64,32])],[(b'iCCP',b'broken\0\0'+b'not-zlib')])
png('animated.png',1,1,8,2,[bytes([128,64,32])],[(b'acTL',struct.pack('>II',1,0))])
png('ignored-compressed-location.png',1,1,8,2,[bytes([128,64,32])],[(b'zTXt',b'Location\0\0'+zlib.compress(b'PRIVATE-LOCATION'*1000000))])
for colour,name in [(1,'exif-srgb.jpg'),(65535,'exif-uncalibrated.jpg')]:
    metadata=b'II*\0'+struct.pack('<I',8)+struct.pack('<HHHIII',1,34665,4,1,26,0)+struct.pack('<HHHIHHI',1,40961,3,1,colour,0,0)
    (root/name).write_bytes(base[:2]+marker(0xe1,b'Exif\0\0'+metadata)+base[2:])
pattern=(root/'pattern.jpg').read_bytes()
(root/'pattern-oriented.jpg').write_bytes(pattern[:2]+marker(0xe1,b'Exif\0\0'+exif(6))+pattern[2:])
(root/'pattern.jpg.rgb').write_bytes(subprocess.check_output(['/tmp/T023-reference','decode',str(root/'pattern.jpg')]))
png('trns-gray16.png',2,1,16,0,[struct.pack('>2H',12345,45678)],[(b'tRNS',struct.pack('>H',12345))])
png('trns-rgb16.png',2,1,16,2,[struct.pack('>6H',12345,23456,45678,1,257,65534)],[(b'tRNS',struct.pack('>3H',12345,23456,45678))])
manifest={p.name:{'bytes':p.stat().st_size,'sha256':hashlib.sha256(p.read_bytes()).hexdigest()} for p in sorted(root.iterdir()) if p.is_file() and p.name!='manifest.json'}
(root/'manifest.json').write_text(json.dumps({'method':'direct TIFF/PNG byte construction; libjpeg-turbo 2.1.5 / LCMS 2.14 / libtiff 4.5.1 reference.cpp; generated samples, no downloaded photography','files':manifest},indent=2)+'\n')
