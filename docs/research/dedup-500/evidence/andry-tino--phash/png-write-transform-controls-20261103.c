#include "png.h"
#include "pngpriv.h"
#include <string.h>
#include <stdio.h>
int main(void){png_row_info r;unsigned char d[80],e[80];int b,w,i,n=0,ch;
for(b=1;b<=4;b*=2)for(w=1;w<=17;w++){memset(&r,0,sizeof r);r.width=w;r.channels=1;r.bit_depth=8;r.rowbytes=w;memset(e,0,sizeof e);for(i=0;i<w;i++){d[i]=(i*37+w*11)&255;unsigned v=b==1?(d[i]!=0):(d[i]&((1<<b)-1));e[i*b/8]|=v<<(8-b-(i*b%8));}png_do_pack(&r,d,b);if(r.bit_depth!=b||r.rowbytes!=(w*b+7)/8||memcmp(d,e,r.rowbytes))return 1;n++;}
for(b=8;b<=16;b+=8)for(ch=2;ch<=4;ch+=2){int bytes=b/8,size=2*ch*bytes;memset(&r,0,sizeof r);r.width=2;r.channels=ch;r.bit_depth=b;r.color_type=ch==2?PNG_COLOR_TYPE_GRAY_ALPHA:PNG_COLOR_TYPE_RGB_ALPHA;for(i=0;i<size;i++)d[i]=e[i]=i+1;for(w=0;w<2;w++){for(i=0;i<(ch-1)*bytes;i++)e[w*ch*bytes+i]=d[w*ch*bytes+bytes+i];for(i=0;i<bytes;i++)e[w*ch*bytes+(ch-1)*bytes+i]=d[w*ch*bytes+i];}png_do_write_swap_alpha(&r,d);if(memcmp(d,e,size))return 2;n++;for(i=0;i<size;i++)d[i]=e[i]=i+1;for(w=0;w<2;w++)for(i=0;i<bytes;i++)e[w*ch*bytes+(ch-1)*bytes+i]^=255;png_do_write_invert_alpha(&r,d);if(memcmp(d,e,size))return 3;n++;}printf("write_transform_controls=%d passed\n",n);return 0;}
