#include <algorithm>
#include <chrono>
#include <condition_variable>
#include <iostream>
#include <limits>
#include <mutex>
#include <stdexcept>
#include <unordered_map>
#include <vector>
struct FreeSegment{size_t offset,size;};
struct MemoryRegion{std::mutex mtx;std::condition_variable cv;void*basePtr;std::vector<FreeSegment>freeList;std::unordered_map<void*,size_t>allocations;};
class MemoryManager{public:unsigned char*allocate(MemoryRegion&,size_t);void free(MemoryRegion&,unsigned char*);};
inline size_t alignSize(size_t size, size_t alignment = 16) {
    // Adjust alignment based on allocation size for better CUDA performance
    if (size >= 4096)      alignment = 256;
    else if (size >= 1024) alignment = 128;
    else if (size >= 256)  alignment = 64;

    return (size + alignment - 1) & ~(alignment - 1);
}

/**
 * @brief Helper function to insert a new free segment into a free list and coalesce with neighbors.
 *
 * @param freeList The free list
 * @param newSeg   The segment to insert
 */
static void insertSegmentAndCoalesce(std::vector<FreeSegment>& freeList, const FreeSegment& newSeg) {
    if (freeList.empty()) {
        freeList.push_back(newSeg);
        return;
    }

    // Fast path for appending at the end
    if (newSeg.offset > freeList.back().offset) {
        if (freeList.back().offset + freeList.back().size == newSeg.offset) {
            freeList.back().size += newSeg.size;
        }
        else {
            freeList.push_back(newSeg);
        }
        return;
    }

    // Fast path for prepending at the beginning
    if (newSeg.offset + newSeg.size == freeList.front().offset) {
        freeList.front().offset = newSeg.offset;
        freeList.front().size += newSeg.size;
        return;
    }
    if (newSeg.offset < freeList.front().offset) {
        freeList.insert(freeList.begin(), newSeg);
        return;
    }

    // Binary search to find insertion point
    auto it = std::lower_bound(
        freeList.begin(),
        freeList.end(),
        newSeg,
        [](const FreeSegment& a, const FreeSegment& b) {
            return a.offset < b.offset;
        }
    );

    size_t insertIdx = static_cast<size_t>(std::distance(freeList.begin(), it));
    bool hasPrev = (insertIdx > 0);
    bool hasNext = (insertIdx < freeList.size());

    // Coalesce forward
    if (hasNext && (newSeg.offset + newSeg.size == freeList[insertIdx].offset)) {
        freeList[insertIdx].offset = newSeg.offset;
        freeList[insertIdx].size += newSeg.size;

        // Also coalesce backward if adjacent
        if (hasPrev &&
            (freeList[insertIdx - 1].offset + freeList[insertIdx - 1].size == freeList[insertIdx].offset))
        {
            freeList[insertIdx - 1].size += freeList[insertIdx].size;
            freeList.erase(freeList.begin() + insertIdx);
        }
        return;
    }

    // Coalesce backward
    if (hasPrev &&
        (freeList[insertIdx - 1].offset + freeList[insertIdx - 1].size == newSeg.offset))
    {
        freeList[insertIdx - 1].size += newSeg.size;
        return;
    }

    // No coalescing, just insert
    freeList.insert(it, newSeg);
}

unsigned char* MemoryManager::allocate(MemoryRegion& region, size_t size) {
    size_t alignedSize = alignSize(size);
    auto startTime = std::chrono::steady_clock::now();

    std::unique_lock<std::mutex> lock(region.mtx);

    while (true)
    {
        auto bestIt = region.freeList.end();
        size_t bestSize = std::numeric_limits<size_t>::max();

        for (auto it = region.freeList.begin(); it != region.freeList.end(); ++it) {
            if (it->size >= alignedSize && it->size < bestSize) {
                bestIt = it;
                bestSize = it->size;
            }
        }

        if (bestIt != region.freeList.end()) {
            // Found a suitable segment
            size_t offset = bestIt->offset;

            // Take whole segment if size close to avoid too much fragmentation on small leftover
            if (bestIt->size <= alignedSize + 128) {
                region.freeList.erase(bestIt);
                unsigned char* userPtr = static_cast<unsigned char*>(region.basePtr) + offset;
                region.allocations[userPtr] = bestSize;
                return userPtr;
            }
            else {
                // Split segment
                bestIt->offset += alignedSize;
                bestIt->size -= alignedSize;

                unsigned char* userPtr = static_cast<unsigned char*>(region.basePtr) + offset;
                region.allocations[userPtr] = alignedSize;
                return userPtr;
            }
        }

		// No segment was large enough, check search duration
        auto now = std::chrono::steady_clock::now();
        auto elapsedMs = std::chrono::duration_cast<std::chrono::milliseconds>(now - startTime).count();
        if (elapsedMs >= 500) {
            std::cerr << "Out of memory in pool. Lower batch size or increase pool." << std::endl;
            throw std::runtime_error("MemoryManager: out of memory after 500ms wait.");
        }

        // Wait for something to be freed up to max timeout
		long remainingMs = std::max<long>(500 - static_cast<long>(elapsedMs), 1);
        region.cv.wait_for(lock, std::chrono::milliseconds(remainingMs));
    }
}

void MemoryManager::free(MemoryRegion& region, unsigned char* ptr) {
    if (!ptr) return;
    std::unique_lock<std::mutex> lock(region.mtx);

    auto it = region.allocations.find(ptr);
    if (it == region.allocations.end()) return;

    size_t freedSize = it->second;
    region.allocations.erase(it);

    size_t offset = static_cast<size_t>(
        reinterpret_cast<unsigned char*>(ptr) -
        static_cast<unsigned char*>(region.basePtr)
        );

    insertSegmentAndCoalesce(region.freeList, { offset, freedSize });
    region.cv.notify_all();
}


int main(){std::vector<unsigned char>storage(1024);MemoryRegion region;region.basePtr=storage.data();region.freeList.push_back({0,1024});MemoryManager manager;auto zero=manager.allocate(region,0);auto live=manager.allocate(region,16);manager.free(region,zero);auto other=manager.allocate(region,16);std::cout<<"zero_alias "<<(zero==live)<<" live_positive_allocations_overlap "<<(live==other)<<"\n";manager.free(region,other);}
