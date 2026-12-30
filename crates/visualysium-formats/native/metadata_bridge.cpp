#include "bridge.h"
#include <climits>
#include <gexiv2/gexiv2.h>
// LittleCMS 2.14 explicitly provides this switch for C++17 consumers.
#define CMS_NO_REGISTER_KEYWORD 1
#include <lcms2.h>
#include <memory>
#include <mutex>
#include <vector>

namespace {
std::mutex metadata_mutex;
void unref(GExiv2Metadata* metadata) { g_object_unref(metadata); }
struct Profile {
    cmsHPROFILE value;
    ~Profile() { if (value) cmsCloseProfile(value); }
};
}

extern "C" int vy_metadata_version() noexcept { return gexiv2_get_version(); }

extern "C" int vy_metadata_open(const unsigned char* data, std::size_t length) noexcept {
    if (!data || !length || length > LONG_MAX) return VY_INVALID;
    try {
        // Serialize initialization and use; GExiv2 exposes process-global setup.
        const std::lock_guard<std::mutex> lock(metadata_mutex);
        static const bool initialized = gexiv2_initialize();
        if (!initialized) return VY_ALLOCATION;
        const std::unique_ptr<GExiv2Metadata, decltype(&unref)>
            metadata(gexiv2_metadata_new(), unref);
        if (!metadata) return VY_ALLOCATION;
        GError* raw_error = nullptr;
        const bool ok = gexiv2_metadata_open_buf(
            metadata.get(), data, static_cast<glong>(length), &raw_error);
        const std::unique_ptr<GError, decltype(&g_error_free)>
            error(raw_error, g_error_free);
        if (!ok) return error && error->code ? error->code : -1;
        return 0;
    } catch (...) { return VY_EXCEPTION; }
}

extern "C" int vy_lcms_version() noexcept { return cmsGetEncodedCMMversion(); }

extern "C" int vy_lcms_roundtrip() noexcept {
    try {
        const Profile source{cmsCreate_sRGBProfile()};
        if (!source.value) return VY_ALLOCATION;
        cmsUInt32Number length = 0;
        if (!cmsSaveProfileToMem(source.value, nullptr, &length)) return -1;
        if (!length || length > 16 * 1024 * 1024) return VY_INVALID;
        std::vector<unsigned char> bytes(length);
        if (!cmsSaveProfileToMem(source.value, bytes.data(), &length)) return -1;
        const Profile restored{cmsOpenProfileFromMem(bytes.data(), length)};
        if (!restored.value) return -1;
        return cmsGetColorSpace(restored.value) == cmsSigRgbData ? 0 : -1;
    } catch (...) { return VY_EXCEPTION; }
}

struct Transform {cmsHTRANSFORM value;~Transform(){if(value)cmsDeleteTransform(value);}};
extern "C" int vy_lcms_float(const unsigned char* input_profile,std::size_t input_len,
 const unsigned char* output_profile,std::size_t output_len,const unsigned char* proof_profile,std::size_t proof_len,
 unsigned int intent,unsigned int proof_intent,int bpc,const float* input,float* output,unsigned int pixels) noexcept {
 if(!input_profile||!output_profile||!input||!output||!pixels||input_len>UINT32_MAX||output_len>UINT32_MAX||proof_len>UINT32_MAX||intent>3||proof_intent>3)return VY_INVALID;
 try {
    const Profile in{cmsOpenProfileFromMem(input_profile,input_len)},out{cmsOpenProfileFromMem(output_profile,output_len)},proof{proof_profile?cmsOpenProfileFromMem(proof_profile,proof_len):nullptr};
    if(!in.value||!out.value||(proof_profile&&!proof.value))return -1;
    if(cmsGetColorSpace(in.value)!=cmsSigRgbData||cmsGetColorSpace(out.value)!=cmsSigRgbData)return VY_INVALID;
    const auto flags=cmsFLAGS_NOCACHE|cmsFLAGS_NOOPTIMIZE|(bpc?cmsFLAGS_BLACKPOINTCOMPENSATION:0);
    const Transform transform{proof.value?cmsCreateProofingTransform(in.value,TYPE_RGB_FLT,out.value,TYPE_RGB_FLT,proof.value,intent,proof_intent,flags|cmsFLAGS_SOFTPROOFING):cmsCreateTransform(in.value,TYPE_RGB_FLT,out.value,TYPE_RGB_FLT,intent,flags)};
    if(!transform.value)return -1;
    cmsDoTransform(transform.value,input,output,pixels);return 0;
 }catch(...){return VY_EXCEPTION;}
}

extern "C" int vy_lcms_compare(const unsigned char* profile,std::size_t length,
 const float* a,const float* b,unsigned int count,double* statistics) noexcept {
 if(!profile||!length||length>UINT32_MAX||!a||!b||!count||!statistics)return VY_INVALID;
 try {
    const Profile source{cmsOpenProfileFromMem(profile,length)},lab{cmsCreateLab4Profile(nullptr)};
    if(!source.value||!lab.value)return -1;
    const Transform transform{cmsCreateTransform(source.value,TYPE_RGB_FLT,lab.value,TYPE_Lab_DBL,INTENT_RELATIVE_COLORIMETRIC,cmsFLAGS_NOOPTIMIZE|cmsFLAGS_NOCACHE)};
    if(!transform.value)return -1;
    double sum=0,max=0;
    for(unsigned int i=0;i<count;i++) {
       cmsCIELab x{},y{};cmsDoTransform(transform.value,a+i*3,&x,1);cmsDoTransform(transform.value,b+i*3,&y,1);
       const double error=cmsCIE2000DeltaE(&x,&y,1,1,1);sum+=error;if(error>max)max=error;
    }
    statistics[0]=sum/count;statistics[1]=max;return 0;
 }catch(...){return VY_EXCEPTION;}
}

extern "C" int vy_lcms_rgb_profile(int space,unsigned char* output,std::size_t capacity,std::size_t* length) noexcept {
 if(!output||!length||capacity>UINT32_MAX||space<0||space>2)return VY_INVALID;
 try {
    const cmsCIExyY white{0.3127,0.3290,1.0};
    const cmsCIExyYTRIPLE primaries=space==0?cmsCIExyYTRIPLE{{0.708,0.292,1},{0.170,0.797,1},{0.131,0.046,1}}:cmsCIExyYTRIPLE{{0.64,0.33,1},{0.30,0.60,1},{0.15,0.06,1}};
    auto* curve=cmsBuildGamma(nullptr,1.0);if(!curve)return VY_ALLOCATION;
    cmsToneCurve* curves[3]={curve,curve,curve};
    const Profile profile{space==2?cmsCreate_sRGBProfile():cmsCreateRGBProfile(&white,&primaries,curves)};cmsFreeToneCurve(curve);
    if(!profile.value)return -1;
    cmsUInt32Number n=capacity;if(!cmsSaveProfileToMem(profile.value,output,&n))return VY_BUFFER_SMALL;*length=n;return 0;
 }catch(...){return VY_EXCEPTION;}
}

extern "C" int vy_lcms_float_cancel(const unsigned char* input_profile,std::size_t input_len,
 const unsigned char* output_profile,std::size_t output_len,const unsigned char* proof_profile,std::size_t proof_len,
 unsigned int intent,unsigned int proof_intent,int bpc,const float* input,float* output,unsigned int pixels,
 Cancel cancel,const void* cancel_ctx) noexcept {
 if(!input_profile||!output_profile||!input||!output||!pixels||input_len>UINT32_MAX||output_len>UINT32_MAX||proof_len>UINT32_MAX||intent>3||proof_intent>3)return VY_INVALID;
 try {
    if(cancel&&cancel(cancel_ctx))return VY_CANCELLED;
    const Profile in{cmsOpenProfileFromMem(input_profile,input_len)},out{cmsOpenProfileFromMem(output_profile,output_len)},proof{proof_profile?cmsOpenProfileFromMem(proof_profile,proof_len):nullptr};
    if(!in.value||!out.value||(proof_profile&&!proof.value))return -1;
    if(cmsGetColorSpace(in.value)!=cmsSigRgbData||cmsGetColorSpace(out.value)!=cmsSigRgbData)return VY_INVALID;
    const auto flags=cmsFLAGS_NOCACHE|cmsFLAGS_NOOPTIMIZE|(bpc?cmsFLAGS_BLACKPOINTCOMPENSATION:0);
    const Transform transform{proof.value?cmsCreateProofingTransform(in.value,TYPE_RGB_FLT,out.value,TYPE_RGB_FLT,proof.value,intent,proof_intent,flags|cmsFLAGS_SOFTPROOFING):cmsCreateTransform(in.value,TYPE_RGB_FLT,out.value,TYPE_RGB_FLT,intent,flags)};
    if(!transform.value)return -1;
    constexpr unsigned int CHUNK=65536;
    for(unsigned int offset=0;offset<pixels;offset+=CHUNK) {
       if(cancel&&cancel(cancel_ctx))return VY_CANCELLED;
       const unsigned int count=(pixels-offset<CHUNK)?(pixels-offset):CHUNK;
       cmsDoTransform(transform.value,input+std::size_t(offset)*3,output+std::size_t(offset)*3,count);
    }
    return 0;
 }catch(...){return VY_EXCEPTION;}
}

extern "C" int vy_lcms_gray_float_cancel(const unsigned char* input_profile,std::size_t input_len,
 const unsigned char* output_profile,std::size_t output_len,const float* input,float* output,unsigned int pixels,
 Cancel cancel,const void* cancel_ctx) noexcept {
 if(!input_profile||!output_profile||!input||!output||!pixels||input_len>UINT32_MAX||output_len>UINT32_MAX)return VY_INVALID;
 try {
    if(cancel&&cancel(cancel_ctx))return VY_CANCELLED;
    const Profile in{cmsOpenProfileFromMem(input_profile,input_len)},out{cmsOpenProfileFromMem(output_profile,output_len)};
    if(!in.value||!out.value||cmsGetColorSpace(in.value)!=cmsSigGrayData||cmsGetColorSpace(out.value)!=cmsSigRgbData)return -1;
    const Transform transform{cmsCreateTransform(in.value,TYPE_GRAY_FLT,out.value,TYPE_RGB_FLT,INTENT_RELATIVE_COLORIMETRIC,cmsFLAGS_NOCACHE|cmsFLAGS_NOOPTIMIZE)};
    if(!transform.value)return -1;
    constexpr unsigned int CHUNK=65536;
    std::vector<float> gray_chunk;
    gray_chunk.reserve(pixels<CHUNK?pixels:CHUNK);
    for(unsigned int offset=0;offset<pixels;offset+=CHUNK) {
       if(cancel&&cancel(cancel_ctx))return VY_CANCELLED;
       const unsigned int count=(pixels-offset<CHUNK)?(pixels-offset):CHUNK;
       gray_chunk.resize(count);
       for(unsigned int i=0;i<count;i++)gray_chunk[i]=input[std::size_t(offset+i)*3];
       cmsDoTransform(transform.value,gray_chunk.data(),output+std::size_t(offset)*3,count);
    }
    return 0;
 }catch(...){return VY_EXCEPTION;}
}

// Skip an exact match to the output profile, allowing its creation time to differ.
static bool matches_srgb(const unsigned char* input, std::size_t length, cmsHPROFILE srgb) {
    unsigned char canonical[1024];
    cmsUInt32Number size = sizeof(canonical);
    constexpr std::size_t date_start = 24, date_end = 36;
    return length >= date_end && length <= sizeof(canonical) &&
        cmsSaveProfileToMem(srgb, canonical, &size) && size == length &&
        std::memcmp(input, canonical, date_start) == 0 &&
        std::memcmp(input + date_end, canonical + date_end, length - date_end) == 0;
}

static int transform_8_to_srgb(const unsigned char* input_profile,std::size_t input_len,
 int gray,unsigned char* bytes,unsigned int pixels,Cancel cancel,const void* cancel_ctx,
 cmsUInt32Number format) noexcept {
 if(!input_profile||!bytes||!pixels||input_len>UINT32_MAX)return VY_INVALID;
 try {
    if(cancel&&cancel(cancel_ctx))return VY_CANCELLED;
    const Profile in{cmsOpenProfileFromMem(input_profile,input_len)},out{cmsCreate_sRGBProfile()};
    if(!in.value||!out.value)return -1;
    if(format == TYPE_BGRA_8 && matches_srgb(input_profile, input_len, out.value)) return 0;
    const cmsColorSpaceSignature space=cmsGetColorSpace(in.value);
    constexpr unsigned int CHUNK=65536;
    if(space==cmsSigRgbData) {
       const Transform transform{cmsCreateTransform(in.value,format,out.value,format,INTENT_RELATIVE_COLORIMETRIC,cmsFLAGS_COPY_ALPHA)};
       if(!transform.value)return -1;
       for(unsigned int offset=0;offset<pixels;offset+=CHUNK) {
          if(cancel&&cancel(cancel_ctx))return VY_CANCELLED;
          const unsigned int count=(pixels-offset<CHUNK)?(pixels-offset):CHUNK;
          unsigned char* slice=bytes+std::size_t(offset)*4;
          cmsDoTransform(transform.value,slice,slice,count);
       }
       return 0;
    }
    if(space==cmsSigGrayData&&gray) {
       const Transform transform{cmsCreateTransform(in.value,TYPE_GRAYA_8,out.value,format,INTENT_RELATIVE_COLORIMETRIC,cmsFLAGS_COPY_ALPHA)};
       if(!transform.value)return -1;
       std::vector<unsigned char> chunk;
       chunk.reserve(std::size_t(pixels<CHUNK?pixels:CHUNK)*2);
       for(unsigned int offset=0;offset<pixels;offset+=CHUNK) {
          if(cancel&&cancel(cancel_ctx))return VY_CANCELLED;
          const unsigned int count=(pixels-offset<CHUNK)?(pixels-offset):CHUNK;
          chunk.resize(std::size_t(count)*2);
          unsigned char* slice=bytes+std::size_t(offset)*4;
          for(unsigned int i=0;i<count;i++) {
             chunk[std::size_t(i)*2]=slice[std::size_t(i)*4];
             chunk[std::size_t(i)*2+1]=slice[std::size_t(i)*4+3];
          }
          cmsDoTransform(transform.value,chunk.data(),slice,count);
       }
       return 0;
    }
    return -1;
 }catch(...){return VY_EXCEPTION;}
}

extern "C" int vy_lcms_rgba8_to_srgb(const unsigned char* profile,std::size_t length,
 int gray,unsigned char* pixels,unsigned int count,Cancel cancel,const void* context) noexcept {
 return transform_8_to_srgb(profile,length,gray,pixels,count,cancel,context,TYPE_RGBA_8);
}

extern "C" int vy_lcms_bgra8_to_srgb(const unsigned char* profile,std::size_t length,
 int gray,unsigned char* pixels,unsigned int count,Cancel cancel,const void* context) noexcept {
 return transform_8_to_srgb(profile,length,gray,pixels,count,cancel,context,TYPE_BGRA_8);
}
