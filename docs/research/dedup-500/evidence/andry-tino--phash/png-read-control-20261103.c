#include <stdio.h>
#include <stddef.h>
#include <setjmp.h>
#define PNGAPI
typedef size_t png_size_t;typedef unsigned char*png_bytep;typedef FILE*png_FILE_p;struct png_struct{void*io_ptr;};typedef struct png_struct*png_structp;static jmp_buf env;static int errors;void png_error(png_structp p,const char*msg){errors++;longjmp(env,1);}
void PNGAPI
png_default_read_data(png_structp png_ptr, png_bytep data, png_size_t length)
{
   png_size_t check;

   if (png_ptr == NULL)
      return;
   /* fread() returns 0 on error, so it is OK to store this in a png_size_t
    * instead of an int, which is what fread() actually returns.
    */
   check = fread(data, 1, length, (png_FILE_p)png_ptr->io_ptr);

   if (check != length)
      png_error(png_ptr, "Read Error");
}
int main(void){FILE*f=tmpfile();if(!f)return 2;fwrite("abc",1,3,f);rewind(f);struct png_struct p={f};unsigned char b[4];if(!setjmp(env)){png_default_read_data(&p,b,4);return 3;}if(errors!=1)return 4;rewind(f);png_default_read_data(&p,b,3);fclose(f);printf("short_read_error=1 exact_read_pass=1\n");return 0;}
