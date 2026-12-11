#include "bridge.h"
#include <tiffio.h>
#include <cstdint>
#include <memory>
#include <vector>
#include <limits>
#include <algorithm>
struct MemoryTiff { const unsigned char* data; std::size_t length; std::size_t pos=0; std::vector<unsigned char>* output=nullptr; };
static tmsize_t read_tiff(thandle_t h,void* out,tmsize_t n) {
    auto& m=*static_cast<MemoryTiff*>(h);if(n<0 || m.pos>m.length) return 0;
    auto size=std::min(std::size_t(n),m.length-m.pos);std::memcpy(out,m.data+m.pos,size);m.pos+=size;return size;
}
static tmsize_t write_tiff(thandle_t h,void* in,tmsize_t n) {
    auto& m=*static_cast<MemoryTiff*>(h);
    if(!m.output || n<0 || std::size_t(n)>m.length || m.pos>m.length-std::size_t(n)) return 0;
    try {if(m.output->size()<m.pos+n)m.output->resize(m.pos+n);std::memcpy(m.output->data()+m.pos,in,n);m.pos+=n;return n;}catch(...){return 0;}
}
static toff_t seek_tiff(thandle_t h,toff_t offset,int whence) {
    auto& m=*static_cast<MemoryTiff*>(h);
    auto base=whence==SEEK_SET?0:whence==SEEK_CUR?m.pos:m.output?m.output->size():m.length;
    if(offset>m.length || base>m.length-offset)return toff_t(-1);
    m.pos=base+offset;return m.pos;
}
static int close_tiff(thandle_t){return 0;}
static toff_t size_tiff(thandle_t h){auto& m=*static_cast<MemoryTiff*>(h);return m.output?m.output->size():m.length;}
static int map_tiff(thandle_t,void**,toff_t*){return 0;}
static void unmap_tiff(thandle_t,void*,toff_t){}
static TIFF* open_tiff(MemoryTiff& m,const char* mode,tmsize_t allocation_limit=16*1024*1024){
    TIFFOpenOptions* options=TIFFOpenOptionsAlloc();if(!options)return nullptr;
    TIFFOpenOptionsSetMaxSingleMemAlloc(options,allocation_limit);
    auto t=TIFFClientOpenExt("memory",mode,&m,read_tiff,write_tiff,seek_tiff,close_tiff,size_tiff,map_tiff,unmap_tiff,options);
    TIFFOpenOptionsFree(options);return t;
}
using Cancel = int (*)(const void*);
// info: width, height, orientation, grayscale, associated, bits, other colour tags, channels.
extern "C" int vy_tiff_common_read(const unsigned char* data,std::size_t length,
 unsigned int directory,unsigned int* info,void* output,std::size_t count,int compact,Cancel cancelled,const void* token) noexcept {
 if(!data || !length || !info || !cancelled)return VY_INVALID;
 try {
    // Header/tag payloads were bounded by Rust before this call. Decoding may
    // need a whole large strip, so its cap follows the admitted input/output
    // sizes rather than imposing the metadata cap on ordinary photographs.
    if(count>std::size_t(PTRDIFF_MAX)/2||length>std::size_t(PTRDIFF_MAX))return VY_INVALID;
    const auto cap=output?std::max({std::size_t(16*1024*1024),count*(compact?1:2),length}):std::size_t(16*1024*1024);
    MemoryTiff memory{data,length};const std::unique_ptr<TIFF,decltype(&TIFFClose)> t(open_tiff(memory,"r",static_cast<tmsize_t>(cap)),TIFFClose);if(!t)return -1;
    if (directory && !TIFFSetSubDirectory(t.get(), directory)) return -1;
    uint32_t width=0,height=0;
    uint16_t bits=0,channels=0,format=1,planar=0,photo=0,extras=0,*extra=nullptr,orientation=1,compression=0;
    if(!TIFFGetField(t.get(),TIFFTAG_IMAGEWIDTH,&width)||!TIFFGetField(t.get(),TIFFTAG_IMAGELENGTH,&height))return -1;
    TIFFGetFieldDefaulted(t.get(),TIFFTAG_BITSPERSAMPLE,&bits);TIFFGetFieldDefaulted(t.get(),TIFFTAG_SAMPLESPERPIXEL,&channels);
    TIFFGetFieldDefaulted(t.get(),TIFFTAG_SAMPLEFORMAT,&format);TIFFGetFieldDefaulted(t.get(),TIFFTAG_PLANARCONFIG,&planar);
    TIFFGetFieldDefaulted(t.get(),TIFFTAG_ORIENTATION,&orientation);TIFFGetField(t.get(),TIFFTAG_PHOTOMETRIC,&photo);
    TIFFGetField(t.get(),TIFFTAG_EXTRASAMPLES,&extras,&extra);TIFFGetFieldDefaulted(t.get(),TIFFTAG_COMPRESSION,&compression);
    const bool gray=photo==PHOTOMETRIC_MINISBLACK||photo==PHOTOMETRIC_MINISWHITE;
    const uint16_t colour_channels=gray?1:3;
    if((bits!=8&&bits!=16)||format!=SAMPLEFORMAT_UINT||planar!=PLANARCONFIG_CONTIG||(!gray&&photo!=PHOTOMETRIC_RGB)||
       orientation<1||orientation>8||
       (channels!=colour_channels&&channels!=colour_channels+1)||extras!=channels-colour_channels||
       (extras&&(!extra||(extra[0]!=EXTRASAMPLE_UNASSALPHA&&extra[0]!=EXTRASAMPLE_ASSOCALPHA)))||
       (photo==PHOTOMETRIC_MINISWHITE&&extras&&extra[0]==EXTRASAMPLE_ASSOCALPHA)||
       (compression!=COMPRESSION_NONE&&compression!=COMPRESSION_LZW&&compression!=COMPRESSION_ADOBE_DEFLATE&&compression!=COMPRESSION_DEFLATE&&compression!=COMPRESSION_PACKBITS))return -2;
    float* colour=nullptr;uint16_t* transfer=nullptr;
    info[0]=width;info[1]=height;info[2]=orientation;info[3]=gray;info[4]=extras&&extra[0]==EXTRASAMPLE_ASSOCALPHA;info[5]=bits;
    info[6]=TIFFGetField(t.get(),TIFFTAG_WHITEPOINT,&colour)||TIFFGetField(t.get(),TIFFTAG_PRIMARYCHROMATICITIES,&colour)||TIFFGetField(t.get(),TIFFTAG_TRANSFERFUNCTION,&transfer,&transfer,&transfer);
    info[7]=channels;
    if(!output)return cancelled(token)?-3:0;
    if(!width||!height||std::size_t(width)>SIZE_MAX/height/4||
       count!=std::size_t(width)*height*(compact?channels:4))return VY_BUFFER_SMALL;
    const auto row_size=std::size_t(width)*channels*(bits/8);
    if(TIFFScanlineSize64(t.get())!=row_size||row_size>16*1024*1024)return -2;
    if (compact && (bits != 8 || orientation != ORIENTATION_TOPLEFT || info[4] || info[6])) {
      return -2;
    }
    const bool inverted = photo == PHOTOMETRIC_MINISWHITE;
    const auto unpack_row = [&](const unsigned short* row, std::size_t offset, uint32_t length) {
      const auto* bytes = reinterpret_cast<const unsigned char*>(row);
      const auto sample = [&](std::size_t at) -> unsigned short {
        return bits == 16 ? row[at] : bytes[at] * 257;
      };
      auto* pixels = static_cast<unsigned short*>(output) + offset * 4;
      for (uint32_t x = 0; x < length; ++x, pixels += 4) {
        const auto at = std::size_t(x) * channels;
        for (int c = 0; c < 3; ++c) {
          const auto value = sample(gray ? at : at + c);
          pixels[c] = inverted ? 65535 - value : value;
        }
        pixels[3] = extras ? sample(at + colour_channels) : 65535;
      }
    };
    if (TIFFIsTiled(t.get())) {
      uint32_t tile_width = 0, tile_height = 0;
      if (!TIFFGetField(t.get(), TIFFTAG_TILEWIDTH, &tile_width) ||
          !TIFFGetField(t.get(), TIFFTAG_TILELENGTH, &tile_height) ||
          tile_width == 0 || tile_height == 0) {
        return -1;
      }
      const auto tile_row = std::uint64_t(tile_width) * channels * (bits / 8);
      if (tile_row > (8 * 1024 * 1024u) / tile_height ||
          TIFFTileRowSize64(t.get()) != tile_row) {
        return -2;
      }
      const auto tile_bytes = static_cast<tmsize_t>(tile_row * tile_height);
      if (TIFFTileSize64(t.get()) != std::uint64_t(tile_bytes)) return -2;
      std::vector<unsigned short> buffer((std::size_t(tile_bytes) + 1) / 2);
      const auto* data = reinterpret_cast<const unsigned char*>(buffer.data());
      for (uint32_t y = 0; y < height;) {
        const auto rows = std::min(tile_height, height - y);
        for (uint32_t x = 0; x < width;) {
          if (cancelled(token)) return -3;
          const auto columns = std::min(tile_width, width - x);
          const auto tile = TIFFComputeTile(t.get(), x, y, 0, 0);
          if (TIFFReadEncodedTile(t.get(), tile, buffer.data(), tile_bytes) != tile_bytes) {
            return -1;
          }
          for (uint32_t i = 0; i < rows; ++i) {
            const auto offset = std::size_t(y + i) * width + x;
            const auto* line = data + i * tile_row;
            if (compact) {
              auto* destination = static_cast<unsigned char*>(output) + offset * channels;
              std::memcpy(destination, line, std::size_t(columns) * channels);
              if (inverted) {
                for (std::size_t c = 0; c < std::size_t(columns) * channels; c += channels) {
                  destination[c] = 255 - destination[c];
                }
              }
            } else {
              unpack_row(reinterpret_cast<const unsigned short*>(line), offset, columns);
            }
          }
          x += columns;
        }
        y += rows;
      }
      return cancelled(token) ? -3 : 0;
    }
    if (compact) {
      auto* pixels = static_cast<unsigned char*>(output);
      uint32_t rows_per_strip = 0;
      TIFFGetFieldDefaulted(t.get(), TIFFTAG_ROWSPERSTRIP, &rows_per_strip);
      if (!rows_per_strip) return -1;
      const auto strip_rows = std::min(rows_per_strip, height);
      const bool read_strips = std::size_t(strip_rows) * row_size <= 8 * 1024 * 1024;
      for (uint32_t y = 0; y < height;) {
        if (cancelled(token)) return -3;
        auto* row = pixels + std::size_t(y) * row_size;
        const auto rows = read_strips ? std::min(rows_per_strip, height - y) : 1u;
        const auto bytes = std::size_t(rows) * row_size;
        if (read_strips) {
          const auto size = static_cast<tmsize_t>(bytes);
          if (TIFFReadEncodedStrip(t.get(), y / rows_per_strip, row, size) != size) return -1;
        } else if (TIFFReadScanline(t.get(), row, y, 0) < 0) {
          return -1;
        }
        if (inverted) {
          for (std::size_t x = 0; x < bytes; x += channels) row[x] = 255 - row[x];
        }
        y += rows;
      }
      return cancelled(token) ? -3 : 0;
    }
    // Each native allocation is capped by admitted sizes; the caller reserves
    // encoded- and decoded-size scratch before this call, including strips.
    std::vector<unsigned short> row((row_size+1)/2);
    for(uint32_t y=0;y<height;y++) {
      if(cancelled(token))return -3;
      if(TIFFReadScanline(t.get(),row.data(),y,0)<0)return -1;
      unpack_row(row.data(), std::size_t(y) * width, width);
    }
    return cancelled(token)?-3:0;
 }catch(...){return VY_EXCEPTION;}
}
extern "C" int vy_tiff_common_write(const unsigned short* data,unsigned int width,unsigned int height,unsigned int bits,unsigned int channels,unsigned char* output,std::size_t capacity,std::size_t* length,const unsigned char* profile,std::size_t profile_length,Cancel cancelled,const void* token) noexcept {
 if(!data||!width||!height||!output||!length||(bits!=8&&bits!=16)||(channels!=3&&channels!=4))return VY_INVALID;
 try {
    std::vector<unsigned char> bytes;MemoryTiff memory{nullptr,capacity,0,&bytes};
    {const std::unique_ptr<TIFF,decltype(&TIFFClose)> t(open_tiff(memory,"w"),TIFFClose);if(!t)return -1;
    if(profile_length>UINT32_MAX)return VY_INVALID;
    if(profile&&profile_length)TIFFSetField(t.get(),TIFFTAG_ICCPROFILE,static_cast<uint32_t>(profile_length),profile);
    uint16_t extra=EXTRASAMPLE_UNASSALPHA;
    TIFFSetField(t.get(),TIFFTAG_IMAGEWIDTH,width);TIFFSetField(t.get(),TIFFTAG_IMAGELENGTH,height);
    TIFFSetField(t.get(),TIFFTAG_BITSPERSAMPLE,bits);TIFFSetField(t.get(),TIFFTAG_SAMPLESPERPIXEL,channels);
    TIFFSetField(t.get(),TIFFTAG_ORIENTATION,ORIENTATION_TOPLEFT);
    TIFFSetField(t.get(),TIFFTAG_PHOTOMETRIC,PHOTOMETRIC_RGB);TIFFSetField(t.get(),TIFFTAG_PLANARCONFIG,PLANARCONFIG_CONTIG);
    TIFFSetField(t.get(),TIFFTAG_COMPRESSION,COMPRESSION_NONE);if(channels==4)TIFFSetField(t.get(),TIFFTAG_EXTRASAMPLES,1,&extra);
    TIFFSetField(t.get(),TIFFTAG_ROWSPERSTRIP,1);
    std::vector<unsigned char> row(bits==8?std::size_t(width)*channels:0);
    for(uint32_t y=0;y<height;y++) {
      if(cancelled&&cancelled(token))return -3;
      auto source=data+std::size_t(y)*width*channels;
      if(bits==8)for(std::size_t i=0;i<row.size();i++)row[i]=source[i]/257;
      void* line=bits==8?static_cast<void*>(row.data()):static_cast<void*>(const_cast<unsigned short*>(source));
      if(TIFFWriteScanline(t.get(),line,y,0)<0)return -1;
    }
    if(!TIFFWriteDirectory(t.get()))return -1;}
    if(bytes.size()>capacity)return VY_BUFFER_SMALL;
    std::memcpy(output,bytes.data(),bytes.size());*length=bytes.size();return 0;
 }catch(...){return VY_EXCEPTION;}
}

extern "C" int vy_tiff_profile(const unsigned char* data,std::size_t length,unsigned char* output,std::size_t capacity,std::size_t* profile_length) noexcept {
 if(!data||!length||!profile_length)return VY_INVALID;
 try {
  MemoryTiff memory{data,length};const std::unique_ptr<TIFF,decltype(&TIFFClose)> t(open_tiff(memory,"r"),TIFFClose);if(!t)return -1;
  uint32_t n=0;void* profile=nullptr;
  if(!TIFFGetField(t.get(),TIFFTAG_ICCPROFILE,&n,&profile)){*profile_length=0;return 0;}
  *profile_length=n;if(!output)return 0;if(n>capacity)return VY_BUFFER_SMALL;std::memcpy(output,profile,n);return 0;
 }catch(...){return VY_EXCEPTION;}
}

extern "C" int vy_tiff_write(const unsigned short* data,unsigned int width,unsigned int height,unsigned char* output,std::size_t capacity,std::size_t* length,const unsigned char* profile,std::size_t profile_length) noexcept {
 return vy_tiff_common_write(data,width,height,16,4,output,capacity,length,profile,profile_length,nullptr,nullptr);
}
