#include "png.h"
#include "pngpriv.h"
#include <stdio.h>
#include <string.h>
int main(void){png_row_info r;unsigned char data[32],expected[32];int n=0,b,v,i,ch,w;
for(b=1;b<=4;b*=2)for(v=0;v<256;v++){unsigned want=0;memset(&r,0,sizeof r);r.bit_depth=b;r.rowbytes=1;data[0]=v;for(i=0;i<8/b;i++)want|=((v>>(i*b))&((1<<b)-1))<<(8-b-i*b);png_do_packswap(&r,data);if(data[0]!=want)return 1;n++;}
for(b=8;b<=16;b+=8)for(ch=3;ch<=4;ch++){int bytes=b/8;memset(&r,0,sizeof r);r.width=2;r.channels=ch;r.bit_depth=b;r.color_type=ch==3?PNG_COLOR_TYPE_RGB:PNG_COLOR_TYPE_RGB_ALPHA;r.rowbytes=2*ch*bytes;for(i=0;i<r.rowbytes;i++)data[i]=expected[i]=i+1;for(w=0;w<2;w++)for(i=0;i<bytes;i++){expected[w*ch*bytes+i]=data[w*ch*bytes+2*bytes+i];expected[w*ch*bytes+2*bytes+i]=data[w*ch*bytes+i];}png_do_bgr(&r,data);if(memcmp(data,expected,r.rowbytes))return 2;n++;}
for(b=8;b<=16;b+=8)for(ch=2;ch<=4;ch+=2){int bytes=b/8,out=0;memset(&r,0,sizeof r);r.width=2;r.channels=ch;r.bit_depth=b;r.color_type=ch==2?PNG_COLOR_TYPE_GRAY_ALPHA:PNG_COLOR_TYPE_RGB_ALPHA;r.rowbytes=2*ch*bytes;for(i=0;i<r.rowbytes;i++)data[i]=i+1;for(w=0;w<2;w++)for(i=0;i<(ch-1)*bytes;i++)expected[out++]=data[w*ch*bytes+i];png_do_strip_filler(&r,data,PNG_FLAG_STRIP_ALPHA|PNG_FLAG_FILLER_AFTER);if(r.channels!=ch-1||r.rowbytes!=out||memcmp(data,expected,out)||(r.color_type&PNG_COLOR_MASK_ALPHA))return 3;n++;}
memset(&r,0,sizeof r);r.width=2;r.channels=4;r.bit_depth=16;for(i=0;i<16;i++)data[i]=i;for(i=0;i<16;i+=2){expected[i]=i+1;expected[i+1]=i;}png_do_swap(&r,data);if(memcmp(data,expected,16))return 4;n++;printf("original_transform_controls=%d passed\n",n);return 0;}
