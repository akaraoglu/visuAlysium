// Independent direct LCMS reference with explicitly serialized standard sRGB profile.
#define CMS_NO_REGISTER_KEYWORD 1
#include <lcms2.h>
#include <cstdio>
int main(int argc,char**argv){
 if(argc!=5)return 2;
 auto srgb=cmsCreate_sRGBProfile();if(!srgb||!cmsSaveProfileToFile(srgb,argv[2]))return 3;
 cmsCloseProfile(srgb);srgb=cmsOpenProfileFromFile(argv[2],"r");
 auto input=cmsOpenProfileFromFile(argv[1],"r");if(!input)return 4;
 const bool proof=argv[3][0]=='1';const auto intent=static_cast<unsigned>(argv[4][0]-'0');
 const unsigned flags=cmsFLAGS_NOCACHE|cmsFLAGS_NOOPTIMIZE|cmsFLAGS_BLACKPOINTCOMPENSATION;
 auto t=proof?cmsCreateProofingTransform(input,TYPE_RGB_FLT,srgb,TYPE_RGB_FLT,srgb,intent,INTENT_ABSOLUTE_COLORIMETRIC,flags|cmsFLAGS_SOFTPROOFING):cmsCreateTransform(input,TYPE_RGB_FLT,srgb,TYPE_RGB_FLT,intent,flags);
 if(!t)return 5;float rgb[3],out[3];while(std::fread(rgb,sizeof(float),3,stdin)==3){cmsDoTransform(t,rgb,out,1);if(std::fwrite(out,sizeof(float),3,stdout)!=3)return 6;}
 cmsDeleteTransform(t);cmsCloseProfile(input);cmsCloseProfile(srgb);return 0;
}
