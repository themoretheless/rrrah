#include <stddef.h>
#include <stdio.h>
#define PNGAPI
#define PNG_FLAG_MALLOC_NULL_MEM_OK 128
typedef void*png_voidp;typedef size_t png_alloc_size_t;typedef unsigned png_uint_32;struct png_struct{unsigned flags;};typedef struct png_struct*png_structp;static int calls;static unsigned seen;void*png_malloc(png_structp p,size_t n){calls++;seen=p->flags;return NULL;}
png_voidp PNGAPI
png_malloc_warn(png_structp png_ptr, png_alloc_size_t size)
{
   png_voidp ptr;
   png_uint_32 save_flags;
   if (png_ptr == NULL)
      return (NULL);

   save_flags = png_ptr->flags;
   png_ptr->flags|=PNG_FLAG_MALLOC_NULL_MEM_OK;
   ptr = (png_voidp)png_malloc((png_structp)png_ptr, size);
   png_ptr->flags=save_flags;
   return(ptr);
}
int main(void){struct png_struct p={5};if(png_malloc_warn(&p,10)!=NULL||p.flags!=5||seen!=133||calls!=1)return 1;if(png_malloc_warn(NULL,10)!=NULL||calls!=1)return 2;puts("allocation_failure_flags_restored=1 null_context_skips_allocator=1");return 0;}
