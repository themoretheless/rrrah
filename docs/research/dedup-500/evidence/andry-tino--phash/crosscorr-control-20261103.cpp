#include <stdint.h>
#include <cmath>
#include <cstdio>
struct Digest{char*id;uint8_t*coeffs;int size;};
int ph_crosscorr(const Digest &x, const Digest &y, double &pcc, double threshold) {

	int N = y.size;
	int result = 0;

	uint8_t *x_coeffs = x.coeffs;
	uint8_t *y_coeffs = y.coeffs;

	double *r = new double[N];
	double sumx = 0.0;
	double sumy = 0.0;
	for (int i = 0; i < N; i++) {
		sumx += x_coeffs[i];
		sumy += y_coeffs[i];
	}
	double meanx = sumx / N;
	double meany = sumy / N;
	double max = 0;
	for (int d = 0; d<N; d++) {
		double num = 0.0;
		double denx = 0.0;
		double deny = 0.0;
		for (int i = 0; i<N; i++) {
			num += (x_coeffs[i] - meanx)*(y_coeffs[(N + i - d) % N] - meany);
			denx += pow((x_coeffs[i] - meanx), 2);
			deny += pow((y_coeffs[(N + i - d) % N] - meany), 2);
		}
		r[d] = num / sqrt(denx*deny);
		if (r[d] > max)
			max = r[d];
	}
	delete[] r;
	pcc = max;
	if (max > threshold)
		result = 1;

	return result;
}

int main(){uint8_t a[]={0,30,90,200},b[]={90,200,0,30},z[]={7,7,7,7};Digest x={nullptr,a,4},y={nullptr,b,4},c={nullptr,z,4};double p=0;int r=ph_crosscorr(x,y,p,.9);printf("rotated=%d pcc=%.17g\n",r,p);if(r!=1||fabs(p-1)>1e-12)return 1;r=ph_crosscorr(c,c,p,.9);printf("constant_self=%d pcc=%.17g\n",r,p);return !(r==0&&p==0);}
