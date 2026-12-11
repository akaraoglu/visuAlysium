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
