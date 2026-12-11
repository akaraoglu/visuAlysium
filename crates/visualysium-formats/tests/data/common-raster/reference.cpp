// Independent fixture/reference utility: direct libjpeg-turbo, LCMS and libtiff.
// It does not include or call any visuAlysium bridge or Rust code.
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>
#include <jpeglib.h>
#include <lcms2.h>
#include <tiffio.h>
static void save_profile(cmsHPROFILE p,const std::string& path) {
 if(!p||!cmsSaveProfileToFile(p,path.c_str()))std::exit(2);cmsCloseProfile(p);
}
int main(int argc,char** argv) {
 if(argc==3&&std::strcmp(argv[1],"decode")==0) {
   FILE* f=std::fopen(argv[2],"rb");if(!f)return 2;
   jpeg_decompress_struct c{};jpeg_error_mgr e{};c.err=jpeg_std_error(&e);jpeg_create_decompress(&c);jpeg_stdio_src(&c,f);jpeg_read_header(&c,TRUE);c.out_color_space=JCS_RGB;jpeg_start_decompress(&c);
   std::printf("%u %u\n",c.output_width,c.output_height);
   std::vector<unsigned char> row(c.output_width*3);
   while(c.output_scanline<c.output_height){auto r=row.data();jpeg_read_scanlines(&c,&r,1);std::fwrite(row.data(),1,row.size(),stdout);}
   jpeg_finish_decompress(&c);jpeg_destroy_decompress(&c);std::fclose(f);return 0;
 }
 if(argc==3&&std::strcmp(argv[1],"pattern")==0) {
   FILE* f=std::fopen(argv[2],"wb");if(!f)return 2;
   jpeg_compress_struct c{};jpeg_error_mgr e{};c.err=jpeg_std_error(&e);jpeg_create_compress(&c);jpeg_stdio_dest(&c,f);
   c.image_width=2;c.image_height=3;c.input_components=3;c.in_color_space=JCS_RGB;
   jpeg_set_defaults(&c);jpeg_set_quality(&c,100,TRUE);for(int i=0;i<3;i++){c.comp_info[i].h_samp_factor=1;c.comp_info[i].v_samp_factor=1;}jpeg_start_compress(&c,TRUE);
   while(c.next_scanline<3){unsigned char row[6];for(int x=0;x<2;x++)for(int channel=0;channel<3;channel++)row[x*3+channel]=30+c.next_scanline*40+x*10+channel*5;auto r=row;jpeg_write_scanlines(&c,&r,1);}
   jpeg_finish_compress(&c);jpeg_destroy_compress(&c);std::fclose(f);return 0;
 }
 if(argc!=2)return 2;std::string dir=argv[1];
 cmsCIExyY white{};cmsWhitePointFromTemp(&white,6504);
 cmsCIExyYTRIPLE primaries{{0.64,0.33,1},{0.30,0.60,1},{0.15,0.06,1}};
 auto linear=cmsBuildGamma(nullptr,1);cmsToneCurve* curves[3]={linear,linear,linear};
 save_profile(cmsCreateRGBProfile(&white,&primaries,curves),dir+"/linear709.icc");cmsFreeToneCurve(linear);
 auto gamma=cmsBuildGamma(nullptr,2.2);save_profile(cmsCreateGrayProfile(&white,gamma),dir+"/gray22.icc");cmsFreeToneCurve(gamma);
 save_profile(cmsCreate_sRGBProfile(),dir+"/srgb.icc");
 for(auto name:{"baseline.jpg","progressive.jpg","gray.jpg","cmyk.jpg"}) {
   bool gray=std::strcmp(name,"gray.jpg")==0,cmyk=std::strcmp(name,"cmyk.jpg")==0;
   auto f=std::fopen((dir+"/"+name).c_str(),"wb");if(!f)return 2;
   jpeg_compress_struct c{};jpeg_error_mgr e{};c.err=jpeg_std_error(&e);jpeg_create_compress(&c);jpeg_stdio_dest(&c,f);
   c.image_width=8;c.image_height=8;c.input_components=gray?1:cmyk?4:3;c.in_color_space=gray?JCS_GRAYSCALE:cmyk?JCS_CMYK:JCS_RGB;
   jpeg_set_defaults(&c);jpeg_set_quality(&c,100,TRUE);
   if(std::strcmp(name,"progressive.jpg")==0)jpeg_simple_progression(&c);
   jpeg_start_compress(&c,TRUE);std::vector<unsigned char> row(8*c.input_components);
   for(int x=0;x<8;x++)for(int channel=0;channel<c.input_components;channel++)row[x*c.input_components+channel]=gray?128:(channel==0?128:channel==1?64:32);
   while(c.next_scanline<8){auto r=row.data();jpeg_write_scanlines(&c,&r,1);}jpeg_finish_compress(&c);jpeg_destroy_compress(&c);std::fclose(f);
 }
 for(auto compression:{COMPRESSION_LZW,COMPRESSION_ADOBE_DEFLATE,COMPRESSION_PACKBITS}) {
   auto path=dir+"/compression-"+std::to_string(compression)+".tiff";auto t=TIFFOpen(path.c_str(),"w");if(!t)return 2;
   TIFFSetField(t,TIFFTAG_IMAGEWIDTH,2);TIFFSetField(t,TIFFTAG_IMAGELENGTH,1);TIFFSetField(t,TIFFTAG_BITSPERSAMPLE,16);TIFFSetField(t,TIFFTAG_SAMPLESPERPIXEL,3);
   TIFFSetField(t,TIFFTAG_PHOTOMETRIC,PHOTOMETRIC_RGB);TIFFSetField(t,TIFFTAG_PLANARCONFIG,PLANARCONFIG_CONTIG);TIFFSetField(t,TIFFTAG_COMPRESSION,compression);
   unsigned short row[6]={12345,23456,45678,1,257,65534};if(TIFFWriteScanline(t,row,0,0)<0)return 2;TIFFClose(t);
 }
 return 0;
}
