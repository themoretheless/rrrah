#include <stdint.h>
#include <stddef.h>
#include <limits.h>
#include <stdio.h>
#define PNG_SIZE_MAX SIZE_MAX
typedef void*png_voidp;typedef const void*png_const_structrp;typedef size_t png_alloc_size_t;static int calls;static size_t requested;void*png_malloc_base(const void*p,size_t n){calls++;requested=n;return NULL;}
static png_voidp
png_malloc_array_checked(png_const_structrp png_ptr, int nelements,
   size_t element_size)
{
   png_alloc_size_t req = nelements; /* known to be > 0 */

   if (req <= PNG_SIZE_MAX/element_size)
      return png_malloc_base(png_ptr, req * element_size);

   /* The failure case when the request is too large */
   return NULL;
}
int main(void){png_malloc_array_checked(NULL,2,SIZE_MAX);if(calls)return 1;png_malloc_array_checked(NULL,INT_MAX,SIZE_MAX/2);if(calls)return 2;png_malloc_array_checked(NULL,2,16);if(calls!=1||requested!=32)return 3;png_malloc_array_checked(NULL,1,SIZE_MAX);if(calls!=2||requested!=SIZE_MAX)return 4;puts("overflow_refused_before_allocator=2 exact_product_forwarded=2");return 0;}
