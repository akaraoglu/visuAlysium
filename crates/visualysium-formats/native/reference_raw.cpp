// Developer-owned direct LibRaw reference. Does not call the product bridge.
#include <libraw/libraw.h>
#include <cstdio>
int main(int argc,char** argv){
 if(argc!=2)return 2;LibRaw raw;int e=raw.open_file(argv[1]);if(e)return 3;
 auto& p=raw.imgdata.params;p.output_bps=16;p.gamm[0]=p.gamm[1]=1;p.no_auto_bright=1;p.bright=1;p.output_color=1;p.half_size=0;p.exp_correc=0;p.use_auto_wb=0;p.use_camera_wb=raw.imgdata.color.cam_mul[0]>0;p.highlight=3;p.user_qual=3;p.user_flip=0;
 if(raw.unpack()||raw.dcraw_process())return 4;auto* image=raw.dcraw_make_mem_image(&e);if(!image||e)return 5;
 if(image->bits!=16||image->colors!=3||image->type!=LIBRAW_IMAGE_BITMAP)return 6;
 bool ok=std::fwrite(image->data,1,image->data_size,stdout)==image->data_size;LibRaw::dcraw_clear_mem(image);return ok?0:7;
}
