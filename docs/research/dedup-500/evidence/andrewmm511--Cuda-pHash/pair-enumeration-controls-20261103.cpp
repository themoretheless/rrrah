#include <cstdint>
#include <cmath>
#include <iostream>
#include <vector>
#define __global__
struct D {int x;};D blockIdx{0},blockDim{1},threadIdx{0},gridDim{1};
struct pHash{uint64_t words[2]={0,0};};struct Edge{int i,j,dist;};
int atomicAdd(int*p,int n){int old=*p;*p+=n;return old;}
int __popcll(uint64_t x){return __builtin_popcountll(x);}
__global__ void findPairsKernel(const uint64_t* __restrict__ d_keys, const int* __restrict__ d_idx, int n, const size_t* __restrict__ d_offsets, const pHash* __restrict__ d_hashes, int threshold, Edge* __restrict__ d_outEdges, int* __restrict__ d_edgeCount, int maxEdges, int maxPairsPerBucket) {
    int tid = blockIdx.x * blockDim.x + threadIdx.x;
    int totalThreads = gridDim.x * blockDim.x;

    for (int pos = tid; pos < n; pos += totalThreads) {
        uint64_t currentKey = d_keys[pos];

        int runStart = pos;
        while (runStart > 0 && d_keys[runStart - 1] == currentKey) {
            runStart--;
        }

        int runEnd = pos + 1;
        while (runEnd < n && d_keys[runEnd] == currentKey) {
            runEnd++;
        }

        int runSize = runEnd - runStart;

        if (pos != runStart) { continue; }

        long long totalPairs = (1ll * runSize * (runSize - 1)) / 2;
        long long pairsToProcess = totalPairs;

        if (maxPairsPerBucket > 0 && totalPairs > maxPairsPerBucket) {
            pairsToProcess = maxPairsPerBucket;
        }

        long long step = totalPairs / pairsToProcess;
        if (step < 1) { step = 1; }

        for (long long sampleIdx = 0; sampleIdx < pairsToProcess; sampleIdx++) {
            long long pairIdx = sampleIdx * step;
            if (pairIdx >= totalPairs) { break; }

            int i = static_cast<int>((sqrtf(8.0f * pairIdx + 1.0f) - 1.0f) * 0.5f);
            int j = static_cast<int>(pairIdx - (1ll * i * (i + 1) / 2)) + i + 1;

            if (i >= runSize || j >= runSize) { continue; }

            int idx1 = runStart + i;
            int idx2 = runStart + j;

            int img1_idx = d_idx[idx1];
            int img2_idx = d_idx[idx2];

            const pHash h1 = d_hashes[d_offsets[img1_idx]];
            const pHash h2 = d_hashes[d_offsets[img2_idx]];

            uint64_t x0 = h1.words[0] ^ h2.words[0];
            uint64_t x1 = h1.words[1] ^ h2.words[1];
            int dist = __popcll(x0) + __popcll(x1);

            if (dist < threshold) {
                int i_final = (img1_idx < img2_idx) ? img1_idx : img2_idx;
                int j_final = (img1_idx < img2_idx) ? img2_idx : img1_idx;

                int edgeIdx = atomicAdd(d_edgeCount, 1);
                if (edgeIdx < maxEdges) {
                    d_outEdges[edgeIdx] = { i_final, j_final, dist };
                }
            }
        }
    }
}
int main(){for(int n:{2,3,4,5,8}){std::vector<uint64_t>keys(n,0);std::vector<int>idx(n);std::vector<size_t>offsets(n);std::vector<pHash>hashes(n);std::vector<Edge>edges(n*n);for(int i=0;i<n;i++){idx[i]=i;offsets[i]=i;}int count=0;findPairsKernel(keys.data(),idx.data(),n,offsets.data(),hashes.data(),1,edges.data(),&count,n*n,10000);std::cout<<n<<":";for(int i=0;i<count;i++)std::cout<<edges[i].i<<","<<edges[i].j<<";";std::cout<<"\n";}}
