#include "bridge.h"
#include <webp/decode.h>
#include <webp/demux.h>
#include <webp/encode.h>
#include <climits>
#include <cstdint>
#include <cstring>

extern "C" {

int vy_webp_probe(const unsigned char* bytes, std::size_t length,
    unsigned int* width, unsigned int* height, unsigned int* has_alpha,
    std::size_t* icc_length) noexcept {
    if (!bytes || !length || !width || !height || !has_alpha || !icc_length) {
        return VY_INVALID;
    }
    WebPData data{bytes, length};
    WebPDemuxer* demux = WebPDemux(&data);
    if (!demux) {
        return -1;
    }
    const uint32_t w = WebPDemuxGetI(demux, WEBP_FF_CANVAS_WIDTH);
    const uint32_t h = WebPDemuxGetI(demux, WEBP_FF_CANVAS_HEIGHT);
    const uint32_t flags = WebPDemuxGetI(demux, WEBP_FF_FORMAT_FLAGS);
    if (w == 0 || h == 0) {
        WebPDemuxDelete(demux);
        return -2;
    }
    *width = w;
    *height = h;
    *has_alpha = (flags & ALPHA_FLAG) ? 1u : 0u;
    *icc_length = 0;
    WebPChunkIterator chunk{};
    if (WebPDemuxGetChunk(demux, "ICCP", 1, &chunk)) {
        *icc_length = chunk.chunk.size;
        WebPDemuxReleaseChunkIterator(&chunk);
    }
    WebPDemuxDelete(demux);
    return 0;
}

int vy_webp_read_icc(const unsigned char* bytes, std::size_t length,
    unsigned char* output, std::size_t capacity, std::size_t* written) noexcept {
    if (!bytes || !length || !written || (capacity > 0 && !output)) {
        return VY_INVALID;
    }
    *written = 0;
    WebPData data{bytes, length};
    WebPDemuxer* demux = WebPDemux(&data);
    if (!demux) {
        return -1;
    }
    WebPChunkIterator chunk{};
    int result = 0;
    if (WebPDemuxGetChunk(demux, "ICCP", 1, &chunk)) {
        if (chunk.chunk.size > capacity) {
            result = VY_BUFFER_SMALL;
        } else {
            if (chunk.chunk.size > 0) {
                std::memcpy(output, chunk.chunk.bytes, chunk.chunk.size);
            }
            *written = chunk.chunk.size;
        }
        WebPDemuxReleaseChunkIterator(&chunk);
    }
    WebPDemuxDelete(demux);
    return result;
}

static bool decode_fragment(const WebPIterator& frame, WEBP_CSP_MODE mode,
    unsigned char* output, std::size_t output_length, int stride) noexcept {
    WebPDecoderConfig config{};
    if (!WebPInitDecoderConfig(&config)) return false;
    config.options.use_threads = 1;
    config.output.colorspace = mode;
    config.output.is_external_memory = 1;
    config.output.u.RGBA = {output, stride, output_length};
    const auto status = WebPDecode(frame.fragment.bytes, frame.fragment.size, &config);
    WebPFreeDecBuffer(&config.output);
    return status == VP8_STATUS_OK;
}

static int decode_webp(const unsigned char* bytes, std::size_t length,
    unsigned int width, unsigned int height, WEBP_CSP_MODE mode,
    unsigned char* output, std::size_t output_length) noexcept {
    if (!bytes || !length || !output || !width || !height ||
        width > static_cast<unsigned int>(INT_MAX / 4) ||
        height > static_cast<unsigned int>(INT_MAX) ||
        SIZE_MAX / 4 / width < height || output_length != std::size_t(width) * height * 4) {
        return VY_INVALID;
    }
    WebPData data{bytes, length};
    WebPDemuxer* demux = WebPDemux(&data);
    if (!demux) return -1;
    const auto canvas_w = WebPDemuxGetI(demux, WEBP_FF_CANVAS_WIDTH);
    const auto canvas_h = WebPDemuxGetI(demux, WEBP_FF_CANVAS_HEIGHT);
    if (canvas_w != width || canvas_h != height) {
        WebPDemuxDelete(demux);
        return -2;
    }
    WebPIterator frame{};
    if (!WebPDemuxGetFrame(demux, 1, &frame)) {
        WebPDemuxDelete(demux);
        return -3;
    }
    const int stride = static_cast<int>(width * 4);
    int result;
    if (frame.x_offset == 0 && frame.y_offset == 0 &&
        static_cast<unsigned int>(frame.width) == canvas_w &&
        static_cast<unsigned int>(frame.height) == canvas_h) {
        result = decode_fragment(frame, mode, output, output_length, stride) ? 0 : -4;
    } else if (frame.x_offset >= 0 && frame.y_offset >= 0 && frame.width > 0 && frame.height > 0 &&
               static_cast<unsigned int>(frame.x_offset) + static_cast<unsigned int>(frame.width) <= width &&
               static_cast<unsigned int>(frame.y_offset) + static_cast<unsigned int>(frame.height) <= height) {
        std::memset(output, 0, output_length);
        const std::size_t offset = (std::size_t(frame.y_offset) * width + frame.x_offset) * 4;
        result = decode_fragment(frame, mode, output + offset,
                                 output_length - offset, stride) ? 0 : -4;
    } else {
        result = -5;
    }
    WebPDemuxReleaseIterator(&frame);
    WebPDemuxDelete(demux);
    return result;
}

int vy_webp_decode_rgba8(const unsigned char* bytes, std::size_t length,
    unsigned int width, unsigned int height,
    unsigned char* output, std::size_t output_length) noexcept {
    return decode_webp(bytes, length, width, height, MODE_RGBA, output, output_length);
}

int vy_webp_decode_bgra8(const unsigned char* bytes, std::size_t length,
    unsigned int width, unsigned int height, unsigned int premultiply,
    unsigned char* output, std::size_t output_length) noexcept {
    return decode_webp(bytes, length, width, height, premultiply ? MODE_bgrA : MODE_BGRA,
                       output, output_length);
}

int vy_webp_encode(const unsigned char* pixels, unsigned int width, unsigned int height,
    unsigned int channels, unsigned int quality, unsigned int lossless,
    unsigned char* output, std::size_t capacity, std::size_t* written) noexcept {
    if (!pixels || !width || !height || (channels != 3 && channels != 4) ||
        !output || !written || width > static_cast<unsigned int>(INT_MAX / 4) ||
        height > static_cast<unsigned int>(INT_MAX)) {
        return VY_INVALID;
    }
    if (!lossless && (quality < 1 || quality > 100)) {
        return VY_INVALID;
    }
    const int w = static_cast<int>(width);
    const int h = static_cast<int>(height);
    const int stride = w * static_cast<int>(channels);
    uint8_t* encoded = nullptr;
    std::size_t encoded_size = 0;
    if (lossless) {
        encoded_size = (channels == 4)
            ? WebPEncodeLosslessRGBA(pixels, w, h, stride, &encoded)
            : WebPEncodeLosslessRGB(pixels, w, h, stride, &encoded);
    } else {
        const float q = static_cast<float>(quality);
        encoded_size = (channels == 4)
            ? WebPEncodeRGBA(pixels, w, h, stride, q, &encoded)
            : WebPEncodeRGB(pixels, w, h, stride, q, &encoded);
    }
    if (!encoded || encoded_size == 0) {
        if (encoded) WebPFree(encoded);
        return -1;
    }
    if (encoded_size > capacity) {
        WebPFree(encoded);
        return VY_BUFFER_SMALL;
    }
    std::memcpy(output, encoded, encoded_size);
    *written = encoded_size;
    WebPFree(encoded);
    return 0;
}

} // extern "C"
