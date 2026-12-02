#include <stdio.h>
#define PNGAPI
#define PNG_FLAG_STRIP_ERROR_NUMBERS 0x40000L
#define PNG_FLAG_STRIP_ERROR_TEXT 0x80000L
typedef unsigned png_uint_32;struct png_struct{unsigned flags;};typedef struct png_struct*png_structp;
void PNGAPI
png_set_strip_error_numbers(png_structp png_ptr, png_uint_32 strip_mode)
{
   if (png_ptr != NULL)
   {
     png_ptr->flags &=
       ((~(PNG_FLAG_STRIP_ERROR_NUMBERS|PNG_FLAG_STRIP_ERROR_TEXT))&strip_mode);
   }
}
int main(void){struct png_struct p={1};png_set_strip_error_numbers(&p,PNG_FLAG_STRIP_ERROR_NUMBERS);printf("requested_strip=0x40000 resulting_flags=%u\n",p.flags);return p.flags!=0;}
