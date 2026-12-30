#pragma once
#include <cstddef>
#include <cstring>

using Cancel = int (*)(const void*);

// Reserved bridge errors cannot be confused with the libraries' status codes.
constexpr int VY_INVALID = -2000000000;
constexpr int VY_BUFFER_SMALL = -2000000001;
constexpr int VY_ALLOCATION = -2000000002;
constexpr int VY_EXCEPTION = -2000000003;
constexpr int VY_CANCELLED = -2000000004;

inline int vy_copy_text(const char* text, char* output, std::size_t capacity) noexcept {
    if (!text || !output) return VY_INVALID;
    const auto length = std::strlen(text);
    if (length >= capacity) return VY_BUFFER_SMALL;
    std::memcpy(output, text, length + 1);
    return 0;
}

extern "C" {
int vy_jpeg_read_rgb8(const unsigned char*, std::size_t, unsigned int, unsigned int,
    unsigned int, unsigned char*, std::size_t, Cancel, const void*) noexcept;
int vy_jpeg_read_region_rgb8(const unsigned char*, std::size_t, unsigned int, unsigned int,
    unsigned int, unsigned int, unsigned int, unsigned int, unsigned int,
    unsigned char*, std::size_t, Cancel, const void*) noexcept;
int vy_jpeg_read_bgra8(const unsigned char*, std::size_t, unsigned int, unsigned int,
    unsigned int, unsigned char*, std::size_t, Cancel, const void*) noexcept;
int vy_jpeg_read_region_bgra8(const unsigned char*, std::size_t, unsigned int, unsigned int,
    unsigned int, unsigned int, unsigned int, unsigned int, unsigned int,
    unsigned char*, std::size_t, Cancel, const void*) noexcept;
int vy_jpeg_write_thumb(const unsigned char*, std::size_t, unsigned int, unsigned int,
    unsigned char*, std::size_t, std::size_t*, Cancel, const void*) noexcept;
int vy_raw_thumbnail(const unsigned char*, std::size_t, unsigned int, std::size_t,
    unsigned int*, unsigned int*, unsigned int*, unsigned char*, std::size_t,
    std::size_t*, Cancel, const void*) noexcept;
int vy_raw_version(char*, std::size_t) noexcept;
int vy_raw_camera_count() noexcept;
int vy_raw_open(const unsigned char*, std::size_t) noexcept;
int vy_heif_version(char*, std::size_t) noexcept;
int vy_heif_capabilities(unsigned int*) noexcept;
int vy_heif_open(const unsigned char*, std::size_t) noexcept;
int vy_metadata_version() noexcept;
int vy_metadata_open(const unsigned char*, std::size_t) noexcept;
int vy_lcms_version() noexcept;
int vy_lcms_roundtrip() noexcept;
int vy_webp_probe(const unsigned char*, std::size_t, unsigned int*, unsigned int*,
    unsigned int*, std::size_t*) noexcept;
int vy_webp_read_icc(const unsigned char*, std::size_t, unsigned char*, std::size_t,
    std::size_t*) noexcept;
int vy_webp_decode_rgba8(const unsigned char*, std::size_t, unsigned int, unsigned int,
    unsigned char*, std::size_t) noexcept;
int vy_webp_decode_bgra8(const unsigned char*, std::size_t, unsigned int, unsigned int,
    unsigned int, unsigned char*, std::size_t) noexcept;
int vy_lcms_bgra8_to_srgb(const unsigned char*, std::size_t, int, unsigned char*,
    unsigned int, Cancel, const void*) noexcept;
int vy_webp_encode(const unsigned char*, unsigned int, unsigned int, unsigned int,
    unsigned int, unsigned int, unsigned char*, std::size_t, std::size_t*) noexcept;
}
