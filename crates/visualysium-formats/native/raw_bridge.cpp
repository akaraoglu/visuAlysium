#include "bridge.h"
#include <climits>
#include <libraw/libraw.h>
#include <memory>
#include <omp.h>

// LibRaw X-Trans produced schedule-dependent low-bit differences with two threads.
// Keep this development boundary deterministic; restore the calling worker's OpenMP setting.
struct RawThreadScope {
    int previous=omp_get_max_threads();
    RawThreadScope(){omp_set_num_threads(1);}
    ~RawThreadScope(){omp_set_num_threads(previous);}
};

extern "C" int vy_raw_version(char* output, std::size_t capacity) noexcept {
    return vy_copy_text(libraw_version(), output, capacity);
}

extern "C" int vy_raw_camera_count() noexcept { return libraw_cameraCount(); }

extern "C" int vy_raw_open(const unsigned char* data, std::size_t length) noexcept {
    if (!data || !length || length > LONG_MAX) return VY_INVALID;
    try {
        const std::unique_ptr<libraw_data_t, decltype(&libraw_close)>
            raw(libraw_init(0), libraw_close);
        if (!raw) return VY_ALLOCATION;
        // Borrowed input is live until this local handle is closed. No unpack/decode.
        return libraw_open_buffer(raw.get(), data, length);
    } catch (...) {
        return VY_EXCEPTION;
    }
}

extern "C" int vy_raw_copy_rgb16(const unsigned char* data,std::size_t length,unsigned short* output,std::size_t count) noexcept {
    if(!data||!output||count>SIZE_MAX/2)return VY_INVALID;
    if(length!=count*2)return VY_BUFFER_SMALL;
    std::memcpy(output,data,length);return 0;
}

// A developed bitmap stays entirely bridge-owned until copied into checked Rust storage.
struct VyRawBitmap {
    libraw_processed_image_t* value;
    ~VyRawBitmap() { if(value) libraw_dcraw_clear_mem(value); }
};

extern "C" int vy_raw_thumbnail(const unsigned char* bytes, std::size_t length,
    unsigned int max_dimension, std::size_t max_pixels, unsigned int* src_width,
    unsigned int* src_height, unsigned int* flip, unsigned char* jpeg,
    std::size_t capacity, std::size_t* written, Cancel cancelled, const void* token) noexcept {
    if(!written) return VY_INVALID;
    *written=0;
    if(!bytes || !length || length>LONG_MAX || !src_width || !src_height || !flip ||
       !jpeg || !capacity || !cancelled) return VY_INVALID;
#if LIBRAW_VERSION == LIBRAW_MAKE_VERSION(0,21,2)
    try {
        if(libraw_versionNumber()!=LIBRAW_VERSION) return LIBRAW_NO_THUMBNAIL;
        const RawThreadScope threads;
        auto handle=std::make_unique<LibRaw>();
        auto* raw=&handle->imgdata;
        if(cancelled(token)) return LIBRAW_CANCELLED_BY_CALLBACK;
        int code=libraw_open_buffer(raw,bytes,length);
        if(cancelled(token)) return LIBRAW_CANCELLED_BY_CALLBACK;
        if(code) return code;
        const unsigned int width=raw->sizes.width, height=raw->sizes.height;
        const int camera_flip=raw->sizes.flip;
        if(!width || !height) return LIBRAW_NO_THUMBNAIL;
        if(width>max_dimension || height>max_dimension || max_pixels/width<height) return VY_BUFFER_SMALL;
        if(camera_flip!=0 && camera_flip!=3 && camera_flip!=5 && camera_flip!=6) return LIBRAW_NO_THUMBNAIL;
        const auto* internal=handle->get_internal_data_pointer();
        const auto offset=internal->internal_data.toffset;
        const std::size_t encoded=raw->thumbnail.tlength;
        constexpr std::size_t max_encoded=16*1024*1024, exif_overhead=0x56a;
        if(internal->unpacker_data.thumb_format!=LIBRAW_INTERNAL_THUMBNAIL_JPEG ||
           offset<=0 || static_cast<unsigned long long>(offset)>length || encoded<64 ||
           encoded>max_encoded || encoded>length-static_cast<std::size_t>(offset) ||
           capacity<encoded || capacity-encoded<exif_overhead) return LIBRAW_NO_THUMBNAIL;
        const auto* original=bytes+offset;
        if(original[0]!=0xff || original[1]!=0xd8) return LIBRAW_NO_THUMBNAIL;
        const auto* decoder=handle->unpack_function_name();
        if(!decoder || std::strcmp(decoder,"crxLoadRaw()")==0) return LIBRAW_NO_THUMBNAIL;
        if(cancelled(token)) return LIBRAW_CANCELLED_BY_CALLBACK;
        code=libraw_unpack_thumb(raw);
        if(cancelled(token)) return LIBRAW_CANCELLED_BY_CALLBACK;
        if(code) return code;
        if(raw->thumbnail.tformat!=LIBRAW_THUMBNAIL_JPEG || raw->thumbnail.tlength!=encoded ||
           !raw->thumbnail.thumb || std::memcmp(raw->thumbnail.thumb,original,encoded)!=0)
            return LIBRAW_NO_THUMBNAIL;
        VyRawBitmap thumbnail{libraw_dcraw_make_mem_thumb(raw,&code)};
        if(cancelled(token)) return LIBRAW_CANCELLED_BY_CALLBACK;
        if(code) return code;
        if(!thumbnail.value) return VY_ALLOCATION;
        const auto& image=*thumbnail.value;
        if(image.type!=LIBRAW_IMAGE_JPEG || image.data_size>capacity) return LIBRAW_NO_THUMBNAIL;
        if(image.data_size==encoded) {
            if(std::memcmp(image.data,original,encoded)!=0) return LIBRAW_NO_THUMBNAIL;
        } else {
            // 0.21.2 may insert EXIF. Do not use its synthesized orientation for rotated RAWs.
            if(camera_flip!=0 || image.data_size!=encoded+exif_overhead ||
               std::memcmp(image.data+2+exif_overhead,original+2,encoded-2)!=0)
                return LIBRAW_NO_THUMBNAIL;
        }
        std::memcpy(jpeg,image.data,image.data_size);
        if(cancelled(token)) return LIBRAW_CANCELLED_BY_CALLBACK;
        *src_width=width; *src_height=height; *flip=static_cast<unsigned int>(camera_flip);
        *written=image.data_size;
        return 0;
    } catch(...) {return VY_EXCEPTION;}
#else
    (void)max_dimension; (void)max_pixels; (void)token;
    return LIBRAW_NO_THUMBNAIL;
#endif
}

extern "C" int vy_raw_develop(const unsigned char* data, std::size_t length,
    unsigned int* width, unsigned int* height, unsigned short* output,
    std::size_t count, unsigned int* fallback) noexcept {
    if(!data || !length || length>LONG_MAX || !width || !height || !fallback) return VY_INVALID;
    try {
        const std::unique_ptr<libraw_data_t, decltype(&libraw_close)> raw(libraw_init(0),libraw_close);
        if(!raw) return VY_ALLOCATION;
        const RawThreadScope threads;
        int code=libraw_open_buffer(raw.get(),data,length); if(code) return code;
        // Header-only dimensions allow the caller to reject budgets before unpacking.
        *width=raw->sizes.width; *height=raw->sizes.height;
        if(!output) return 0;
        const std::size_t expected=std::size_t(*width)*(*height)*3;
        if(count!=expected) return VY_BUFFER_SMALL;
        auto& p=raw->params;
        p.output_bps=16; p.gamm[0]=1; p.gamm[1]=1; p.no_auto_bright=1; p.bright=1;
        p.output_color=1; p.half_size=0; p.exp_correc=0; p.use_auto_wb=0;
        *fallback=raw->color.cam_mul[0]>0 ? 0 : 1;
        p.use_camera_wb=*fallback ? 0 : 1;
        p.highlight=3; p.user_qual=3; p.user_flip=0;
        code=libraw_unpack(raw.get()); if(code) return code;
        code=libraw_dcraw_process(raw.get()); if(code) return code;
        VyRawBitmap bitmap{libraw_dcraw_make_mem_image(raw.get(),&code)};
        if(code) return code;
        if(!bitmap.value) return VY_ALLOCATION;
        const auto& b=*bitmap.value;
        if(b.type!=LIBRAW_IMAGE_BITMAP || b.bits!=16 || b.colors!=3 ||
           b.width!=*width || b.height!=*height || b.data_size!=expected*2) return VY_INVALID;
        // Alignment-safe copy of native-endian u16 channels. No byte quantization.
        return vy_raw_copy_rgb16(b.data,b.data_size,output,count);
    } catch(...) {return VY_EXCEPTION;}
}
