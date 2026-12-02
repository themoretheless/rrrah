#include <stdint.h>
#include <cstdlib>
#include <cstdio>
	struct BinHash
	{
		uint8_t *hash;
		uint32_t bytelength;
		uint32_t byteidx; // used by addbit()
		uint8_t bitmask;  // used by addbit()

						  /*
						  * add a single bit to hash. the bits are
						  * written from left to right.
						  */
		int addbit(uint8_t bit)
		{
			if (bitmask == 0)
			{
				bitmask = 128; // reset bitmask to "10000000"
				byteidx++;     // jump to next byte in array
			}

			if (byteidx >= bytelength) return -1;

			if (bit == 1) *(hash + byteidx) |= bitmask;
			bitmask >>= 1;
			return 0;
		}
	};

BinHash* _ph_bmb_new(uint32_t bytelength)
{
	BinHash* bh = (BinHash*)malloc(sizeof(BinHash));
	bh->bytelength = bytelength;
	bh->hash = (uint8_t*)calloc(sizeof(uint8_t), bytelength);
	bh->byteidx = 0;
	bh->bitmask = 128;
	return bh;
}

void ph_bmb_free(BinHash *bh)
{
	if (bh)
	{
		free(bh->hash);
		free(bh);
	}
}

int main(){int bits=31*31;BinHash*h=_ph_bmb_new(bits/8);int rejected=0;for(int i=0;i<bits;i++)if(h->addbit(1)!=0)rejected++;printf("requested_bits=%d allocated_bytes=%u rejected_bits=%d\n",bits,h->bytelength,rejected);ph_bmb_free(h);return rejected!=1;}
