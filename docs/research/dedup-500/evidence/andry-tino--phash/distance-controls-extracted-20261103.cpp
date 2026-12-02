#include <stdint.h>
#include <cstddef>
typedef uint64_t ulong64;
extern "C" {
int ph_hamming_distance(const ulong64 hash1, const ulong64 hash2) {
	ulong64 x = hash1^hash2;
	const ulong64 m1 = 0x5555555555555555ULL;
	const ulong64 m2 = 0x3333333333333333ULL;
	const ulong64 h01 = 0x0101010101010101ULL;
	const ulong64 m4 = 0x0f0f0f0f0f0f0f0fULL;
	x -= (x >> 1) & m1;
	x = (x & m2) + ((x >> 2) & m2);
	x = (x + (x >> 4)) & m4;
	return (x * h01) >> 56;
}
int ph_bitcount8(uint8_t val) {
	int num = 0;
	while (val) {
		++num;
		val &= val - 1;
	}
	return num;
}
double ph_hammingdistance2(uint8_t *hashA, int lenA, uint8_t *hashB, int lenB) {
	if (lenA != lenB) {
		return -1.0;
	}
	if ((hashA == NULL) || (hashB == NULL) || (lenA <= 0)) {
		return -1.0;
	}
	double dist = 0;
	uint8_t D = 0;
	for (int i = 0; i<lenA; i++) {
		D = hashA[i] ^ hashB[i];
		dist = dist + (double)ph_bitcount8(D);
	}
	double bits = (double)lenA * 8;
	return dist / bits;

}
double ph_dct_videohash_dist(ulong64 *hashA, int N1, ulong64 *hashB, int N2, int threshold) {

	int den = (N1 <= N2) ? N1 : N2;
	int C[N1 + 1][N2 + 1];

	for (int i = 0; i<N1 + 1; i++) {
		C[i][0] = 0;
	}
	for (int j = 0; j<N2 + 1; j++) {
		C[0][j] = 0;
	}
	for (int i = 1; i<N1 + 1; i++) {
		for (int j = 1; j<N2 + 1; j++) {
			int d = ph_hamming_distance(hashA[i - 1], hashB[j - 1]);
			if (d <= threshold) {
				C[i][j] = C[i - 1][j - 1] + 1;
			}
			else {
				C[i][j] = ((C[i - 1][j] >= C[i][j - 1])) ? C[i - 1][j] : C[i][j - 1];
			}
		}
	}

	double result = (double)(C[N1][N2]) / (double)(den);

	return result;
}
}
