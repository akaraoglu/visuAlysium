#include "bridge.h"
#include <cstdio>
#include <jpeglib.h>
#include <setjmp.h>
#include <algorithm>
#include <climits>
#include <cstdint>

// libjpeg's documented error boundary uses longjmp. Only POD lives between the
// boundary and codec calls; every exit destroys the codec's allocation pool.
struct JpegError { jpeg_error_mgr base; jmp_buf jump; };
static void fail_jpeg(j_common_ptr c) { longjmp(reinterpret_cast<JpegError*>(c->err)->jump, 1); }
static void warning_jpeg(j_common_ptr c, int level) { if(level < 0) fail_jpeg(c); }
struct JpegProgress { jpeg_progress_mgr base; Cancel cancelled; const void* token; };
static void progress_jpeg(j_common_ptr c) {
 auto progress=reinterpret_cast<JpegProgress*>(c->progress);
 if(progress->cancelled(progress->token))fail_jpeg(c);
}
template<bool Compact, bool Bgra = false, typename Sample>
static int read_jpeg(const unsigned char* bytes, std::size_t length,
 unsigned int width, unsigned int height, unsigned int scale, Sample* output, std::size_t count,
 Cancel cancelled, const void* token) noexcept {
  if(!bytes || !length || !output || !width || !height || length > ULONG_MAX ||
     (scale!=1 && scale!=2 && scale!=4 && scale!=8) || !cancelled) return VY_INVALID;
  const auto out_width=1+(width-1)/scale, out_height=1+(height-1)/scale;
  constexpr std::size_t channels=Compact && !Bgra ? 3 : 4;
  constexpr int decoded_channels=Bgra ? 4 : 3;
  if(SIZE_MAX/channels/out_width < out_height ||
     count != std::size_t(out_width)*out_height*channels) return VY_INVALID;
 jpeg_decompress_struct c{}; JpegError error{}; JpegProgress progress{};
 c.err=jpeg_std_error(&error.base); error.base.error_exit=fail_jpeg; error.base.emit_message=warning_jpeg;
 if(setjmp(error.jump)) { jpeg_destroy_decompress(&c); return -1; }
 jpeg_create_decompress(&c); jpeg_mem_src(&c,bytes,length);
 progress.base.progress_monitor=progress_jpeg;progress.cancelled=cancelled;progress.token=token;c.progress=&progress.base;
 if(cancelled(token)) { jpeg_destroy_decompress(&c); return -3; }
 jpeg_read_header(&c,TRUE);
 if(c.image_width!=width || c.image_height!=height || c.data_precision!=8 ||
    (c.num_components!=1 && c.num_components!=3) ||
    (c.jpeg_color_space!=JCS_GRAYSCALE && c.jpeg_color_space!=JCS_RGB && c.jpeg_color_space!=JCS_YCbCr)) {
    jpeg_destroy_decompress(&c); return -2;
 }
 // Progressive coefficient storage is included in the Rust scratch reservation.
 c.mem->max_memory_to_use=LONG_MAX; c.out_color_space=Bgra ? JCS_EXT_BGRA : JCS_RGB;
  c.scale_num=1; c.scale_denom=scale;
 jpeg_start_decompress(&c);
 if(cancelled(token)) { jpeg_destroy_decompress(&c); return -3; }
  if(c.output_width!=out_width || c.output_height!=out_height || c.output_components!=decoded_channels) { jpeg_destroy_decompress(&c); return -2; }
  const auto row=Compact?nullptr:(*c.mem->alloc_sarray)(reinterpret_cast<j_common_ptr>(&c),JPOOL_IMAGE,out_width*3,1);
  while(c.output_scanline<out_height) {
    if(cancelled(token)) { jpeg_destroy_decompress(&c); return -3; }
    const auto y=c.output_scanline;
    if constexpr(Compact) {
        auto direct=output+std::size_t(y)*out_width*channels;
        if(jpeg_read_scanlines(&c,&direct,1)!=1) { jpeg_destroy_decompress(&c); return -1; }
    } else {
    if(jpeg_read_scanlines(&c,row,1)!=1) { jpeg_destroy_decompress(&c); return -1; }
    for(unsigned int x=0;x<out_width;x++) {
       auto p=output+(std::size_t(y)*out_width+x)*4;
       for(int i=0;i<3;i++) p[i]=row[0][x*3+i]*257;
       p[3]=65535;
    }
    }
 }
 jpeg_finish_decompress(&c); jpeg_destroy_decompress(&c); return cancelled(token)?-3:0;
}

extern "C" int vy_jpeg_read(const unsigned char* bytes, std::size_t length,
 unsigned int width, unsigned int height, unsigned int scale, unsigned short* output,
 std::size_t count, Cancel cancelled, const void* token) noexcept {
 return read_jpeg<false>(bytes,length,width,height,scale,output,count,cancelled,token);
}

extern "C" int vy_jpeg_read_rgb8(const unsigned char* bytes, std::size_t length,
 unsigned int width, unsigned int height, unsigned int scale, unsigned char* output,
 std::size_t count, Cancel cancelled, const void* token) noexcept {
 return read_jpeg<true>(bytes,length,width,height,scale,output,count,cancelled,token);
}

extern "C" int vy_jpeg_read_bgra8(const unsigned char* bytes, std::size_t length,
 unsigned int width, unsigned int height, unsigned int scale, unsigned char* output,
 std::size_t count, Cancel cancelled, const void* token) noexcept {
 return read_jpeg<true, true>(bytes,length,width,height,scale,output,count,cancelled,token);
}

template<bool Bgra>
static int read_jpeg_region8(const unsigned char* bytes, std::size_t length,
 unsigned int width, unsigned int height, unsigned int scale,
 unsigned int roi_x, unsigned int roi_y, unsigned int roi_width, unsigned int roi_height,
 unsigned char* output, std::size_t count, Cancel cancelled, const void* token) noexcept {
  if(!bytes || !length || !output || !width || !height || !roi_width || !roi_height ||
     length > ULONG_MAX || (scale!=1 && scale!=2 && scale!=4 && scale!=8) || !cancelled)
     return VY_INVALID;
  const auto out_width=1+(width-1)/scale, out_height=1+(height-1)/scale;
  if(roi_x >= out_width || roi_y >= out_height ||
     roi_width > out_width - roi_x || roi_height > out_height - roi_y) return VY_INVALID;
  constexpr int channels=Bgra ? 4 : 3;
  if(SIZE_MAX/channels/roi_width < roi_height ||
     count != std::size_t(roi_width)*roi_height*channels) return VY_INVALID;
  jpeg_decompress_struct c{}; JpegError error{}; JpegProgress progress{};
  c.err=jpeg_std_error(&error.base); error.base.error_exit=fail_jpeg; error.base.emit_message=warning_jpeg;
  if(setjmp(error.jump)) { jpeg_destroy_decompress(&c); return -1; }
  jpeg_create_decompress(&c); jpeg_mem_src(&c,bytes,length);
  progress.base.progress_monitor=progress_jpeg; progress.cancelled=cancelled; progress.token=token; c.progress=&progress.base;
  if(cancelled(token)) { jpeg_destroy_decompress(&c); return -3; }
  jpeg_read_header(&c,TRUE);
  if(c.image_width!=width || c.image_height!=height || c.data_precision!=8 ||
     (c.num_components!=1 && c.num_components!=3) ||
     (c.jpeg_color_space!=JCS_GRAYSCALE && c.jpeg_color_space!=JCS_RGB && c.jpeg_color_space!=JCS_YCbCr)) {
     jpeg_destroy_decompress(&c); return -2;
  }
  c.mem->max_memory_to_use=LONG_MAX; c.out_color_space=Bgra ? JCS_EXT_BGRA : JCS_RGB;
  c.scale_num=1; c.scale_denom=scale;
  jpeg_start_decompress(&c);
  if(cancelled(token)) { jpeg_abort_decompress(&c); jpeg_destroy_decompress(&c); return -3; }
  if(c.output_width!=out_width || c.output_height!=out_height || c.output_components!=channels) {
     jpeg_abort_decompress(&c); jpeg_destroy_decompress(&c); return -2;
  }
  const JDIMENSION pad_x = roi_x > 0 ? roi_x - 1 : 0;
  const JDIMENSION pad_end = std::min<JDIMENSION>(out_width, roi_x + roi_width + 2);
  JDIMENSION crop_x=pad_x, crop_w=pad_end - pad_x;
  jpeg_crop_scanline(&c, &crop_x, &crop_w);
  if(crop_x > roi_x || crop_x + crop_w < roi_x + roi_width || c.output_width != crop_w) {
     jpeg_abort_decompress(&c); jpeg_destroy_decompress(&c); return -2;
  }
  if(roi_y > 0) {
     const JDIMENSION skipped = jpeg_skip_scanlines(&c, roi_y);
     if(cancelled(token)) { jpeg_abort_decompress(&c); jpeg_destroy_decompress(&c); return -3; }
     if(skipped != roi_y || c.output_scanline != roi_y) {
        jpeg_abort_decompress(&c); jpeg_destroy_decompress(&c); return -1;
     }
  }
  const bool direct = crop_x == roi_x && crop_w == roi_width;
  const auto row=direct ? nullptr :
      (*c.mem->alloc_sarray)(reinterpret_cast<j_common_ptr>(&c),JPOOL_IMAGE,crop_w*channels,1);
  const std::size_t left_trim = std::size_t(roi_x - crop_x) * channels;
  const std::size_t row_bytes = std::size_t(roi_width) * channels;
  for(unsigned int dy=0; dy<roi_height; ++dy) {
     if(cancelled(token)) { jpeg_abort_decompress(&c); jpeg_destroy_decompress(&c); return -3; }
     auto destination = output + std::size_t(dy) * row_bytes;
     if(jpeg_read_scanlines(&c, direct ? &destination : row, 1) != 1) {
        jpeg_abort_decompress(&c); jpeg_destroy_decompress(&c); return -1;
     }
     if (!direct) std::memcpy(destination, row[0] + left_trim, row_bytes);
  }
  if(c.output_scanline < out_height) jpeg_abort_decompress(&c);
  else jpeg_finish_decompress(&c);
  jpeg_destroy_decompress(&c);
  return cancelled(token) ? -3 : 0;
}

extern "C" int vy_jpeg_read_region_rgb8(const unsigned char* bytes, std::size_t length,
 unsigned int width, unsigned int height, unsigned int scale,
 unsigned int roi_x, unsigned int roi_y, unsigned int roi_width, unsigned int roi_height,
 unsigned char* output, std::size_t count, Cancel cancelled, const void* token) noexcept {
 return read_jpeg_region8<false>(bytes,length,width,height,scale,roi_x,roi_y,roi_width,roi_height,
    output,count,cancelled,token);
}

extern "C" int vy_jpeg_read_region_bgra8(const unsigned char* bytes, std::size_t length,
 unsigned int width, unsigned int height, unsigned int scale,
 unsigned int roi_x, unsigned int roi_y, unsigned int roi_width, unsigned int roi_height,
 unsigned char* output, std::size_t count, Cancel cancelled, const void* token) noexcept {
 return read_jpeg_region8<true>(bytes,length,width,height,scale,roi_x,roi_y,roi_width,roi_height,
    output,count,cancelled,token);
}

struct BoundedDestination { jpeg_destination_mgr base; unsigned char* output; std::size_t capacity; };
static void init_output(j_compress_ptr c) {
 auto d=reinterpret_cast<BoundedDestination*>(c->dest); d->base.next_output_byte=d->output; d->base.free_in_buffer=d->capacity;
}
static boolean full_output(j_compress_ptr c) { fail_jpeg(reinterpret_cast<j_common_ptr>(c)); return FALSE; }
static void finish_output(j_compress_ptr) {}
static int write_jpeg(const unsigned char* input,unsigned int width,unsigned int height,
 unsigned int quality,const unsigned char* profile,std::size_t profile_length,unsigned char* output,
 std::size_t capacity,std::size_t* length,Cancel cancelled,const void* token) noexcept {
 if(!input||!output||!length||!capacity||!width||!height||quality<1||quality>100||profile_length>16*1024*1024||!cancelled)return VY_INVALID;
 if(cancelled(token))return -3;
 jpeg_compress_struct c{}; JpegError error{}; BoundedDestination dest{};
 c.err=jpeg_std_error(&error.base);error.base.error_exit=fail_jpeg;error.base.emit_message=warning_jpeg;
 if(setjmp(error.jump)){jpeg_destroy_compress(&c);return -1;}
 jpeg_create_compress(&c);dest.output=output;dest.capacity=capacity;
 dest.base.init_destination=init_output;dest.base.empty_output_buffer=full_output;dest.base.term_destination=finish_output;c.dest=&dest.base;
 c.image_width=width;c.image_height=height;c.input_components=3;c.in_color_space=JCS_RGB;
 jpeg_set_defaults(&c);jpeg_set_quality(&c,quality,TRUE);
 // 4:4:4 avoids a hidden chroma-subsampling setting in this small public API.
 if(profile)for(int i=0;i<3;i++){c.comp_info[i].h_samp_factor=1;c.comp_info[i].v_samp_factor=1;}
 else for(int i=0;i<3;i++){c.comp_info[i].h_samp_factor=i==0?2:1;c.comp_info[i].v_samp_factor=i==0?2:1;}
 jpeg_start_compress(&c,TRUE);
 constexpr std::size_t chunk=65519;
 const auto parts=(profile_length+chunk-1)/chunk;
 if(parts>255){jpeg_destroy_compress(&c);return VY_INVALID;}
 unsigned char marker[65533];
 for(std::size_t part=0;part<parts;part++) {
   const auto n=std::min(chunk,profile_length-part*chunk);
   std::memcpy(marker,"ICC_PROFILE\0",12);marker[12]=part+1;marker[13]=parts;
   std::memcpy(marker+14,profile+part*chunk,n);jpeg_write_marker(&c,JPEG_APP0+2,marker,n+14);
 }
 while(c.next_scanline<height) {
   if(cancelled(token)){jpeg_destroy_compress(&c);return -3;}
   auto row=const_cast<unsigned char*>(input)+std::size_t(c.next_scanline)*width*3;
   if(jpeg_write_scanlines(&c,&row,1)!=1){jpeg_destroy_compress(&c);return -1;}
 }
 jpeg_finish_compress(&c);const auto written=capacity-dest.base.free_in_buffer;jpeg_destroy_compress(&c);
 if(cancelled(token))return -3;
 *length=written;return 0;
}

extern "C" int vy_jpeg_write(const unsigned char* input,unsigned int width,unsigned int height,
 unsigned int quality,const unsigned char* profile,std::size_t profile_length,unsigned char* output,
 std::size_t capacity,std::size_t* length,Cancel cancelled,const void* token) noexcept {
 if(!profile||!profile_length)return VY_INVALID;
 return write_jpeg(input,width,height,quality,profile,profile_length,output,capacity,length,cancelled,token);
}

extern "C" int vy_jpeg_write_thumb(const unsigned char* input,std::size_t rgb_bytes,
 unsigned int width,unsigned int height,unsigned char* output,std::size_t capacity,
 std::size_t* written,Cancel cancelled,const void* token) noexcept {
 if(!written)return VY_INVALID;
 *written=0;
 if(!width||!height||SIZE_MAX/3/width<height||rgb_bytes!=std::size_t(width)*height*3)return VY_INVALID;
 return write_jpeg(input,width,height,82,nullptr,0,output,capacity,written,cancelled,token);
}
