// Test-owned direct native oracles. No production bridge or evaluator is linked.
#include <libraw/libraw.h>
#include <libheif/heif.h>
#include <lcms2.h>
#include <omp.h>
#include <cstring>
#include <fstream>
#include <iostream>
#include <vector>
#include <stdexcept>
static void require(bool ok, const char* message) { if (!ok) throw std::runtime_error(message); }
static void word(std::ostream& o, unsigned v) { for (int i=0;i<4;i++) o.put((v>>(i*8))&255); }
static std::vector<char> load(const char* p) { std::ifstream f(p,std::ios::binary); require(bool(f),"open input"); return {std::istreambuf_iterator<char>(f),{}}; }
int main(int argc,char** argv) { try {
 require(argc>=4,"mode input output"); std::ofstream out(argv[3],std::ios::binary); require(bool(out),"output");
 if (std::string(argv[1])=="raw") {
  omp_set_num_threads(1); LibRaw raw; require(raw.open_file(argv[2])==0,"raw open");
  auto& p=raw.imgdata.params; p.output_bps=16; p.gamm[0]=p.gamm[1]=1; p.no_auto_bright=1; p.bright=1;
  p.output_color=1; p.half_size=0; p.exp_correc=0; p.use_auto_wb=0;
  p.use_camera_wb=raw.imgdata.color.cam_mul[0]>0; p.highlight=3; p.user_qual=3; p.user_flip=0;
  require(raw.unpack()==0,"unpack"); require(raw.dcraw_process()==0,"develop"); int error=0;
  auto* b=raw.dcraw_make_mem_image(&error); require(b && error==0,"bitmap");
  require(b->type==LIBRAW_IMAGE_BITMAP && b->bits==16 && b->colors==3,"RGB16 bitmap");
  require(b->data_size==unsigned(b->width)*b->height*6,"bitmap size");
  word(out,b->width); word(out,b->height); out.write(reinterpret_cast<char*>(b->data),b->data_size);
  std::cout<<raw.imgdata.idata.make<<' '<<raw.imgdata.idata.model<<" RGB16 "<<b->width<<'x'<<b->height<<" camera_wb="<<p.use_camera_wb<<'\n';
  LibRaw::dcraw_clear_mem(b);
 } else if (std::string(argv[1])=="heif") {
  require(heif_init(nullptr).code==0,"heif init"); auto* c=heif_context_alloc();
  require(heif_context_read_from_file(c,argv[2],nullptr).code==0,"heif read"); heif_image_handle* h=nullptr;
  require(heif_context_get_primary_image_handle(c,&h).code==0,"primary");
  unsigned depth=heif_image_handle_get_luma_bits_per_pixel(h); heif_image* image=nullptr;
  require(heif_decode_image(h,&image,heif_colorspace_RGB,depth==8?heif_chroma_interleaved_RGBA:heif_chroma_interleaved_RRGGBBAA_LE,nullptr).code==0,"heif decode");
  unsigned w=heif_image_get_width(image,heif_channel_interleaved), height=heif_image_get_height(image,heif_channel_interleaved);
  word(out,w);word(out,height);word(out,depth); int stride=0; auto* data=heif_image_get_plane_readonly(image,heif_channel_interleaved,&stride);
  require(data && stride>=int(w*(depth==8?4:8)),"plane");
  for(unsigned y=0;y<height;y++) for(unsigned x=0;x<w*4;x++) {
   unsigned value=depth==8?data[y*stride+x]:data[y*stride+x*2]|unsigned(data[y*stride+x*2+1])<<8;
   out.put(value&255);out.put(value>>8);
  }
  std::cout<<"direct heif "<<w<<'x'<<height<<" depth="<<depth<<" alpha="<<heif_image_handle_has_alpha_channel(h)<<'\n';
  heif_image_release(image);heif_image_handle_release(h);heif_context_free(c);heif_deinit();
 } else if (std::string(argv[1])=="icc") {
  // Packed RGB floats; both profile byte streams are supplied explicitly by the consumer.
  require(argc==8,"icc input output input-profile intent proof output-profile"); auto data=load(argv[2]); require(data.size()%12==0,"float rows");
  auto a=cmsOpenProfileFromFile(argv[4],"r"); auto b=cmsOpenProfileFromFile(argv[7],"r"); require(a&&b,"profiles");
  int intent=std::stoi(argv[5]); bool proof=std::stoi(argv[6]); auto flags=cmsFLAGS_NOCACHE|cmsFLAGS_NOOPTIMIZE|cmsFLAGS_BLACKPOINTCOMPENSATION;
  auto t=proof?cmsCreateProofingTransform(a,TYPE_RGB_FLT,b,TYPE_RGB_FLT,b,intent,INTENT_ABSOLUTE_COLORIMETRIC,flags|cmsFLAGS_SOFTPROOFING):cmsCreateTransform(a,TYPE_RGB_FLT,b,TYPE_RGB_FLT,intent,flags);
  require(t,"transform"); std::vector<float> values(data.size()/4); cmsDoTransform(t,data.data(),values.data(),data.size()/12);
  out.write(reinterpret_cast<char*>(values.data()),data.size()); cmsDeleteTransform(t);cmsCloseProfile(a);cmsCloseProfile(b);
 } else { throw std::runtime_error("unknown mode"); }
 require(bool(out),"write"); return 0;
 } catch(const std::exception& e) {std::cerr<<e.what()<<'\n';return 1;} }
