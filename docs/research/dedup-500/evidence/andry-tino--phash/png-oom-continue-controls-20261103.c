#include "png.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
static void*ptrs[512];static size_t sizes[512];static int calls,failat,live,errors;static size_t bytes;static png_structp png;static png_infop info;static FILE*file;
static png_voidp allocate(png_structp p,png_alloc_size_t size){int i;void*q;calls++;if(calls==failat)return NULL;q=malloc(size);if(!q)return NULL;for(i=0;i<512;i++)if(!ptrs[i]){ptrs[i]=q;sizes[i]=size;live++;bytes+=size;return q;}abort();}
static void release(png_structp p,png_voidp q){int i;if(!q)return;for(i=0;i<512;i++)if(ptrs[i]==q){bytes-=sizes[i];ptrs[i]=NULL;live--;free(q);return;}errors++;}
static int run(const char*path,int failure){int decoded=0;calls=live=errors=0;bytes=0;failat=failure;memset(ptrs,0,sizeof ptrs);info=NULL;file=fopen(path,"rb");if(!file)return -1;png=png_create_read_struct_2(PNG_LIBPNG_VER_STRING,NULL,NULL,NULL,NULL,allocate,release);if(png){if(!setjmp(png_jmpbuf(png))){info=png_create_info_struct(png);if(info){png_init_io(png,file);png_read_png(png,info,PNG_TRANSFORM_IDENTITY,NULL);decoded=1;}}png_destroy_read_struct(&png,&info,NULL);}fclose(file);printf("failat=%d calls=%d decoded=%d live=%d bytes=%lu free_errors=%d\n",failure,calls,decoded,live,(unsigned long)bytes,errors);return live||bytes||errors?-2:decoded;}
int main(int argc,char**argv){int baseline,i,r,leaks=0,j;if(argc!=2)return 2;r=run(argv[1],0);if(r!=1)return 3;baseline=calls;for(i=1;i<=baseline+1;i++){r=run(argv[1],i);if(r<0){leaks++;for(j=0;j<512;j++)if(ptrs[j]){free(ptrs[j]);ptrs[j]=NULL;}}}printf("failure_points=%d completed leak_cases=%d\n",baseline,leaks);return leaks?4:0;}
