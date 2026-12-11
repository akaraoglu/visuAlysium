#include "bridge.h"
#include <climits>
#include <libheif/heif.h>
#include <memory>

namespace {
struct HeifRuntime {
    heif_error error = heif_init(nullptr);
    ~HeifRuntime() { if (error.code == heif_error_Ok) heif_deinit(); }
};
int initialize() {
    static const HeifRuntime runtime;
    return static_cast<int>(runtime.error.code);
}
}

extern "C" int vy_heif_version(char* output, std::size_t capacity) noexcept {
    return vy_copy_text(heif_get_version(), output, capacity);
}

extern "C" int vy_heif_capabilities(unsigned int* flags) noexcept {
    if (!flags) return VY_INVALID;
    try {
        const int status = initialize();
        if (status) return status;
        *flags = (heif_have_decoder_for_format(heif_compression_HEVC) ? 1u : 0u)
            | (heif_have_decoder_for_format(heif_compression_AV1) ? 2u : 0u)
            | (heif_have_encoder_for_format(heif_compression_HEVC) ? 4u : 0u)
            | (heif_have_encoder_for_format(heif_compression_AV1) ? 8u : 0u);
        const std::unique_ptr<heif_context, decltype(&heif_context_free)>
            context(heif_context_alloc(), heif_context_free);
        return context ? 0 : VY_ALLOCATION;
    } catch (...) { return VY_EXCEPTION; }
}

extern "C" int vy_heif_open(const unsigned char* data, std::size_t length) noexcept {
    if (!data || !length || length > LONG_MAX) return VY_INVALID;
    try {
        const int status = initialize();
        if (status) return status;
        const std::unique_ptr<heif_context, decltype(&heif_context_free)>
            context(heif_context_alloc(), heif_context_free);
        if (!context) return VY_ALLOCATION;
        // Context is destroyed before returning to Rust, while the slice is live.
        return static_cast<int>(heif_context_read_from_memory_without_copy(
            context.get(), data, length, nullptr).code);
    } catch (...) { return VY_EXCEPTION; }
}

#include <vector>

extern "C" int vy_heif_decode(const unsigned char* data,std::size_t length,
 unsigned int* info,unsigned short* output,std::size_t count) noexcept {
 if(!data||!length||!info)return VY_INVALID;
 try {
    int code=initialize();if(code)return code;
    const std::unique_ptr<heif_context,decltype(&heif_context_free)> ctx(heif_context_alloc(),heif_context_free);
    if(!ctx)return VY_ALLOCATION;
    auto e=heif_context_read_from_memory_without_copy(ctx.get(),data,length,nullptr);if(e.code)return e.code;
    if(heif_context_get_number_of_top_level_images(ctx.get())!=1)return VY_INVALID;
    heif_image_handle* ptr=nullptr;e=heif_context_get_primary_image_handle(ctx.get(),&ptr);
    const std::unique_ptr<heif_image_handle,decltype(&heif_image_handle_release)> handle(ptr,heif_image_handle_release);if(e.code)return e.code;
    info[0]=heif_image_handle_get_width(handle.get());info[1]=heif_image_handle_get_height(handle.get());
    info[2]=heif_image_handle_get_luma_bits_per_pixel(handle.get());info[3]=heif_image_handle_has_alpha_channel(handle.get());
    heif_color_profile_nclx* n=nullptr;e=heif_image_handle_get_nclx_color_profile(handle.get(),&n);
    const std::unique_ptr<heif_color_profile_nclx,decltype(&heif_nclx_color_profile_free)> profile(n,heif_nclx_color_profile_free);
    if(e.code)return e.code;
    if(heif_image_handle_get_raw_color_profile_size(handle.get())!=0)return VY_INVALID;
    info[4]=n->color_primaries;info[5]=n->transfer_characteristics;info[6]=n->matrix_coefficients;info[7]=n->full_range_flag;
    if(!output)return 0;
    if(count!=std::size_t(info[0])*info[1]*4||info[2]<8||info[2]>12)return VY_INVALID;
    heif_image* image_ptr=nullptr;e=heif_decode_image(handle.get(),&image_ptr,heif_colorspace_RGB,info[2]==8?heif_chroma_interleaved_RGBA:heif_chroma_interleaved_RRGGBBAA_LE,nullptr);
    const std::unique_ptr<heif_image,decltype(&heif_image_release)> image(image_ptr,heif_image_release);if(e.code)return e.code;
    if(heif_image_is_premultiplied_alpha(image.get()))return VY_INVALID;
    int stride=0;const auto* plane=heif_image_get_plane_readonly(image.get(),heif_channel_interleaved,&stride);
    if(!plane||stride<0||std::size_t(stride)<std::size_t(info[0])*(info[2]==8?4:8))return VY_INVALID;
    info[8]=heif_image_get_bits_per_pixel_range(image.get(),heif_channel_interleaved);
    if(info[8]!=info[2])return VY_INVALID;
    for(unsigned y=0;y<info[1];y++) for(unsigned x=0;x<info[0]*4;x++) {
       const auto* p=plane+std::size_t(y)*stride+x*(info[2]==8?1:2);output[(std::size_t(y)*info[0]*4)+x]=info[2]==8?unsigned(p[0]):unsigned(p[0])|(unsigned(p[1])<<8);
    }
    return 0;
 }catch(...){return VY_EXCEPTION;}
}
struct HeifOutput {std::vector<unsigned char> bytes;std::size_t limit;};
static heif_error write_heif(heif_context*,const void* data,std::size_t size,void* userdata) {
 auto& out=*static_cast<HeifOutput*>(userdata);
 if(size>out.limit-out.bytes.size())return {heif_error_Encoding_error,heif_suberror_Unspecified,"output limit"};
 try {const auto* p=static_cast<const unsigned char*>(data);out.bytes.insert(out.bytes.end(),p,p+size);return {heif_error_Ok,heif_suberror_Unspecified,"ok"};}
 catch(...){return {heif_error_Memory_allocation_error,heif_suberror_Unspecified,"allocation"};}
}
extern "C" int vy_heif_encode(const unsigned short* data,unsigned int width,unsigned int height,unsigned int depth,int av1,
 unsigned char* output,std::size_t capacity,std::size_t* length,char* encoder_name,std::size_t name_capacity) noexcept {
 if(!data||!width||!height||width>INT_MAX||height>INT_MAX||!output||!length||(depth!=8&&depth!=10))return VY_INVALID;
 try {
    int code=initialize();if(code)return code;
    const std::unique_ptr<heif_context,decltype(&heif_context_free)> ctx(heif_context_alloc(),heif_context_free);if(!ctx)return VY_ALLOCATION;
    heif_encoder* enc_ptr=nullptr;auto e=heif_context_get_encoder_for_format(ctx.get(),av1?heif_compression_AV1:heif_compression_HEVC,&enc_ptr);
    const std::unique_ptr<heif_encoder,decltype(&heif_encoder_release)> enc(enc_ptr,heif_encoder_release);if(e.code)return e.code;
    code=vy_copy_text(heif_encoder_get_name(enc.get()),encoder_name,name_capacity);if(code)return code;
    e=heif_encoder_set_lossless(enc.get(),1);if(e.code)return e.code;heif_encoder_set_parameter_integer(enc.get(),"threads",1);
    heif_image* image_ptr=nullptr;
    const auto chroma=depth==8?heif_chroma_interleaved_RGBA:heif_chroma_interleaved_RRGGBBAA_LE;
    e=heif_image_create(width,height,heif_colorspace_RGB,chroma,&image_ptr);
    const std::unique_ptr<heif_image,decltype(&heif_image_release)> image(image_ptr,heif_image_release);if(e.code)return e.code;
    e=heif_image_add_plane(image.get(),heif_channel_interleaved,width,height,depth);if(e.code)return e.code;
    int stride=0;auto* plane=heif_image_get_plane(image.get(),heif_channel_interleaved,&stride);
    const unsigned bytes=depth==8?4:8;if(!plane||stride<0||std::size_t(stride)<std::size_t(width)*bytes)return VY_INVALID;
    for(unsigned y=0;y<height;y++)for(unsigned x=0;x<width*4;x++) {
      auto value=data[std::size_t(y)*width*4+x];auto* p=plane+std::size_t(y)*stride+x*(depth==8?1:2);
      p[0]=value&255;if(depth==10)p[1]=value>>8;
    }
    const std::unique_ptr<heif_color_profile_nclx,decltype(&heif_nclx_color_profile_free)> n(heif_nclx_color_profile_alloc(),heif_nclx_color_profile_free);
    if(!n)return VY_ALLOCATION;
    n->color_primaries=heif_color_primaries_ITU_R_BT_709_5;n->transfer_characteristics=heif_transfer_characteristic_IEC_61966_2_1;n->matrix_coefficients=heif_matrix_coefficients_ITU_R_BT_601_6;n->full_range_flag=1;
    e=heif_image_set_nclx_color_profile(image.get(),n.get());if(e.code)return e.code;
    const std::unique_ptr<heif_encoding_options,decltype(&heif_encoding_options_free)> options(heif_encoding_options_alloc(),heif_encoding_options_free);
    if(!options)return VY_ALLOCATION;
    options->output_nclx_profile=n.get();options->macOS_compatibility_workaround_no_nclx_profile=0;
    heif_image_handle* handle_ptr=nullptr;e=heif_context_encode_image(ctx.get(),image.get(),enc.get(),options.get(),&handle_ptr);
    const std::unique_ptr<heif_image_handle,decltype(&heif_image_handle_release)> handle(handle_ptr,heif_image_handle_release);if(e.code)return e.code;
    HeifOutput out{{},capacity};heif_writer writer{1,write_heif};e=heif_context_write(ctx.get(),&writer,&out);if(e.code)return e.code;
    std::memcpy(output,out.bytes.data(),out.bytes.size());*length=out.bytes.size();return 0;
 }catch(...){return VY_EXCEPTION;}
}
