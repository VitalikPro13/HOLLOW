#pragma once
// Counts what a test's tables really take from the heap: every allocation of the program,
// rounded the way 64-bit glibc rounds it (a 16-byte chunk with an 8-byte header, 32 at
// least). Replaces the global operator new, so include it in one file of a program.
#include <algorithm>
#include <cstddef>
#include <cstdlib>
#include <new>

namespace heap_count {
inline size_t live = 0;         // bytes held now
inline size_t allocations = 0;  // ever made
inline size_t chunk(size_t n) { return std::max<size_t>(32, (n + 8 + 15) / 16 * 16); }
// The size sits in front of the block, 16 bytes to keep its alignment.
inline void* take(size_t n) {
    auto* p = static_cast<size_t*>(std::malloc(n + 16));
    if (!p) throw std::bad_alloc();
    p[0] = n;
    live += chunk(n);
    allocations++;
    return p + 2;
}
inline void give(void* q) noexcept {
    if (!q) return;
    auto* p = static_cast<size_t*>(q) - 2;
    live -= chunk(p[0]);
    std::free(p);
}
}  // namespace heap_count

void* operator new(size_t n) { return heap_count::take(n); }
void* operator new[](size_t n) { return heap_count::take(n); }
void operator delete(void* p) noexcept { heap_count::give(p); }
void operator delete[](void* p) noexcept { heap_count::give(p); }
void operator delete(void* p, size_t) noexcept { heap_count::give(p); }
void operator delete[](void* p, size_t) noexcept { heap_count::give(p); }
