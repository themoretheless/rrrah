#include <stdint.h>
#include <stdio.h>
#include <stddef.h>
typedef struct ph_datapoint {
		char *id;
		void *hash;
		float *path;
		uint32_t hash_length;
		uint8_t hash_type;
	}DP;
int main(void){printf("native_size=%zu\nhash_length=%zu\nhash_type=%zu\n",sizeof(DP),offsetof(DP,hash_length),offsetof(DP,hash_type));}
