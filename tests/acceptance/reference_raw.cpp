// Fixture intake only: direct LibRaw, independent of the production bridge.
#include <libraw/libraw.h>
#include <array>
#include <iostream>
int main(int argc, char **argv) {
  if (argc != 2) return 2;
  LibRaw raw;
  int code = raw.open_file(argv[1]);
  if (code != LIBRAW_SUCCESS) { std::cerr << libraw_strerror(code); return 1; }
  const auto &d = raw.imgdata;
  std::cout << "version=" << LibRaw::version() << "\nmake=" << d.idata.make
            << "\nmodel=" << d.idata.model << "\nsoftware=" << d.idata.software
            << "\nraw_width=" << d.sizes.raw_width << "\nraw_height=" << d.sizes.raw_height
            << "\nwidth=" << d.sizes.width << "\nheight=" << d.sizes.height
            << "\nfilters=" << d.idata.filters << "\nraw_bps=" << d.color.raw_bps
            << "\nmaximum=" << d.color.maximum << "\nxtrans=";
  for (auto &row : d.idata.xtrans) for (char c : row) std::cout << int(c);
  std::cout << '\n';
  // Mosaic evidence only; do not call this a developed RGB16 reference.
  code = raw.unpack();
  if (code != LIBRAW_SUCCESS) { std::cerr << libraw_strerror(code); return 1; }
  if (!d.rawdata.raw_image) return 3;
  std::array<bool, 65536> seen{};
  unsigned minimum = 65535, maximum = 0, distinct = 0;
  const unsigned stride = d.sizes.raw_pitch / sizeof(unsigned short);
  if (stride < d.sizes.raw_width) return 4;
  for (unsigned y = 0; y < d.sizes.raw_height; ++y) {
    for (unsigned x = 0; x < d.sizes.raw_width; ++x) {
      const unsigned v = d.rawdata.raw_image[y * stride + x];
      if (v < minimum) minimum = v;
      if (v > maximum) maximum = v;
      if (!seen[v]) { seen[v] = true; ++distinct; }
    }
  }
  std::cout << "mosaic_min=" << minimum << "\nmosaic_max=" << maximum
            << "\nmosaic_distinct_codes=" << distinct << '\n';
  return 0;
}
