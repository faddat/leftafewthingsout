// Native Windows 64-bit Hardware GPU Compute Hunter via built-in OpenCL.dll (Dynamic Load, ZERO SDK!)
// Uses native 64-bit `ulong` GPU hardware ALUs (~5-10x faster than uint2 HLSL CS 5.0 emulation)
// across NVIDIA RTX/GTX, AMD Radeon, and Intel Arc/UHD on Windows 10/11!
// Dynamically loads `OpenCL.dll` from System32 — compiles cleanly with MinGW g++ or MSVC with NO headers!
// If no OpenCL GPU is present, returns exit code 2 so `join_swarm.ps1` automatically falls back to
// `hunter_dx_gpu.exe` (DirectX DirectCompute).
//
// Compile (MinGW): g++ -O3 -std=c++17 hunter_win_gpu_fast.cpp -o hunter_win_gpu_fast.exe
// Compile (MSVC):  cl /O2 /EHsc /std:c++17 hunter_win_gpu_fast.cpp /Fe:hunter_win_gpu_fast.exe

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>

typedef int32_t cl_int;
typedef uint32_t cl_uint;
typedef uint64_t cl_ulong;
typedef cl_ulong cl_bitfield;
typedef cl_bitfield cl_device_type;
typedef cl_bitfield cl_mem_flags;
typedef cl_bitfield cl_command_queue_properties;
typedef void *cl_platform_id;
typedef void *cl_device_id;
typedef void *cl_context;
typedef void *cl_command_queue;
typedef void *cl_program;
typedef void *cl_kernel;
typedef void *cl_mem;
typedef void *cl_event;

#define CL_SUCCESS 0
#define CL_TRUE 1
#define CL_DEVICE_TYPE_GPU (1ULL << 2)
#define CL_DEVICE_NAME 0x102B
#define CL_MEM_READ_WRITE (1ULL << 0)

typedef cl_int (__stdcall *PFN_clGetPlatformIDs)(cl_uint, cl_platform_id*, cl_uint*);
typedef cl_int (__stdcall *PFN_clGetDeviceIDs)(cl_platform_id, cl_device_type, cl_uint, cl_device_id*, cl_uint*);
typedef cl_int (__stdcall *PFN_clGetDeviceInfo)(cl_device_id, cl_uint, size_t, void*, size_t*);
typedef cl_context (__stdcall *PFN_clCreateContext)(const intptr_t*, cl_uint, const cl_device_id*, void*, void*, cl_int*);
typedef cl_command_queue (__stdcall *PFN_clCreateCommandQueue)(cl_context, cl_device_id, cl_command_queue_properties, cl_int*);
typedef cl_program (__stdcall *PFN_clCreateProgramWithSource)(cl_context, cl_uint, const char**, const size_t*, cl_int*);
typedef cl_int (__stdcall *PFN_clBuildProgram)(cl_program, cl_uint, const cl_device_id*, const char*, void*, void*);
typedef cl_kernel (__stdcall *PFN_clCreateKernel)(cl_program, const char*, cl_int*);
typedef cl_mem (__stdcall *PFN_clCreateBuffer)(cl_context, cl_mem_flags, size_t, void*, cl_int*);
typedef cl_int (__stdcall *PFN_clSetKernelArg)(cl_kernel, cl_uint, size_t, const void*);
typedef cl_int (__stdcall *PFN_clEnqueueNDRangeKernel)(cl_command_queue, cl_kernel, cl_uint, const size_t*, const size_t*, const size_t*, cl_uint, const cl_event*, cl_event*);
typedef cl_int (__stdcall *PFN_clEnqueueReadBuffer)(cl_command_queue, cl_mem, cl_uint, size_t, size_t, void*, cl_uint, const cl_event*, cl_event*);
typedef cl_int (__stdcall *PFN_clEnqueueWriteBuffer)(cl_command_queue, cl_mem, cl_uint, size_t, size_t, const void*, cl_uint, const cl_event*, cl_event*);

static const char *kKernelSrc = R"CL(
inline ulong mulmod64(ulong a, ulong b, ulong m) {
    ulong res = 0;
    a %= m;
    while (b > 0) {
        if (b & 1UL) {
            ulong diff = m - res;
            res = (a >= diff) ? (a - diff) : (res + a);
        }
        ulong diffa = m - a;
        a = (a >= diffa) ? (a - diffa) : (a + a);
        b >>= 1;
    }
    return res;
}
inline ulong powmod64(ulong a, ulong e, ulong m) {
    ulong r = 1UL % m;
    a %= m;
    while (e > 0) {
        if (e & 1UL) r = mulmod64(r, a, m);
        a = mulmod64(a, a, m);
        e >>= 1;
    }
    return r;
}
inline int is_prime64(ulong n) {
    if (n < 2UL) return 0;
    if (n == 2UL || n == 3UL || n == 5UL || n == 7UL) return 1;
    if ((n & 1UL) == 0UL || n % 3UL == 0UL || n % 5UL == 0UL || n % 7UL == 0UL) return 0;
    if (n % 11UL == 0UL || n % 13UL == 0UL || n % 17UL == 0UL || n % 19UL == 0UL) return (n <= 19UL);
    ulong d = n - 1UL;
    int s = 0;
    while ((d & 1UL) == 0UL) { d >>= 1; s++; }
    ulong bases[7] = {2UL, 325UL, 9375UL, 28178UL, 450775UL, 9780504UL, 1795265022UL};
    for (int i = 0; i < 7; i++) {
        ulong a = bases[i] % n;
        if (a == 0UL) continue;
        ulong x = powmod64(a, d, n);
        if (x == 1UL || x == n - 1UL) continue;
        int comp = 1;
        for (int r = 1; r < s; r++) {
            x = mulmod64(x, x, n);
            if (x == n - 1UL) { comp = 0; break; }
        }
        if (comp) return 0;
    }
    return 1;
}
__kernel void sweep_a000215(const ulong start_n, __global ulong *hits, __global volatile int *hit_cnt) {
    ulong gid = get_global_id(0);
    ulong n = start_n + gid * 2UL;
    ulong k = n - 1UL;
    if ((k & (k - 1UL)) == 0UL) return;
    ulong d2 = k * k + 1UL;
    if (d2 == 0UL || powmod64(2UL, k, d2) != 1UL) return;
    ulong d1 = k * k - 1UL;
    if (d1 == 0UL || powmod64(2UL, k, d1) != 1UL) return;
    int idx = atomic_inc(hit_cnt);
    if (idx < 64) hits[idx] = n;
}
__kernel void sweep_a085053(const ulong start_n, __global ulong *hits, __global volatile int *hit_cnt) {
    ulong gid = get_global_id(0);
    ulong n = start_n + gid;
    if (n < 2UL) return;
    ulong step = (n & 1UL) ? 2UL : 1UL;
    ulong st = (n & 1UL) ? 2UL : 1UL;
    ulong lim = (n < 4096UL) ? n : 4096UL;
    for (ulong k = st; k <= lim; k += step) {
        if (is_prime64(n * k + 1UL)) return;
    }
    for (ulong k = lim + step; k <= n; k += step) {
        if (is_prime64(n * k + 1UL)) return;
    }
    int idx = atomic_inc(hit_cnt);
    if (idx < 64) hits[idx] = n;
}
)CL";

int main(int argc, char **argv) {
    SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
    HMODULE hCL = LoadLibraryA("OpenCL.dll");
    if (!hCL) { std::fprintf(stderr, "OpenCL.dll not found — falling back to DirectX!\n"); return 2; }

    auto pGetPlatforms = (PFN_clGetPlatformIDs)GetProcAddress(hCL, "clGetPlatformIDs");
    auto pGetDevices   = (PFN_clGetDeviceIDs)GetProcAddress(hCL, "clGetDeviceIDs");
    auto pGetDevInfo   = (PFN_clGetDeviceInfo)GetProcAddress(hCL, "clGetDeviceInfo");
    auto pCreateCtx    = (PFN_clCreateContext)GetProcAddress(hCL, "clCreateContext");
    auto pCreateQ      = (PFN_clCreateCommandQueue)GetProcAddress(hCL, "clCreateCommandQueue");
    auto pCreateProg   = (PFN_clCreateProgramWithSource)GetProcAddress(hCL, "clCreateProgramWithSource");
    auto pBuildProg    = (PFN_clBuildProgram)GetProcAddress(hCL, "clBuildProgram");
    auto pCreateKern   = (PFN_clCreateKernel)GetProcAddress(hCL, "clCreateKernel");
    auto pCreateBuf    = (PFN_clCreateBuffer)GetProcAddress(hCL, "clCreateBuffer");
    auto pSetArg       = (PFN_clSetKernelArg)GetProcAddress(hCL, "clSetKernelArg");
    auto pEnqueueND    = (PFN_clEnqueueNDRangeKernel)GetProcAddress(hCL, "clEnqueueNDRangeKernel");
    auto pReadBuf      = (PFN_clEnqueueReadBuffer)GetProcAddress(hCL, "clEnqueueReadBuffer");
    auto pWriteBuf     = (PFN_clEnqueueWriteBuffer)GetProcAddress(hCL, "clEnqueueWriteBuffer");
    if (!pGetPlatforms || !pGetDevices || !pCreateCtx || !pCreateQ || !pCreateProg || !pBuildProg || !pCreateKern) {
        return 2;
    }

    cl_uint nplat = 0;
    if (pGetPlatforms(0, nullptr, &nplat) != CL_SUCCESS || nplat == 0) return 2;
    cl_platform_id plats[16];
    pGetPlatforms(nplat > 16 ? 16 : nplat, plats, &nplat);

    cl_device_id dev = nullptr;
    for (cl_uint i = 0; i < nplat; ++i) {
        if (pGetDevices(plats[i], CL_DEVICE_TYPE_GPU, 1, &dev, nullptr) == CL_SUCCESS && dev) break;
    }
    if (!dev) return 2;

    char dname[256] = {0};
    pGetDevInfo(dev, CL_DEVICE_NAME, sizeof(dname), dname, nullptr);
    std::printf("WIN_OPENCL64_GPU_START | device=%s | ts=%ld\n", dname, (long)std::time(nullptr));
    std::fflush(stdout);

    cl_int err = 0;
    cl_context ctx = pCreateCtx(nullptr, 1, &dev, nullptr, nullptr, &err);
    if (err != CL_SUCCESS) return 2;
    cl_command_queue q = pCreateQ(ctx, dev, 0, &err);
    if (err != CL_SUCCESS) return 2;
    cl_program prog = pCreateProg(ctx, 1, &kKernelSrc, nullptr, &err);
    if (err != CL_SUCCESS || pBuildProg(prog, 1, &dev, "-cl-std=CL1.2", nullptr, nullptr) != CL_SUCCESS) return 2;

    cl_kernel k1 = pCreateKern(prog, "sweep_a000215", &err);
    cl_kernel k2 = pCreateKern(prog, "sweep_a085053", &err);
    cl_mem b_hits = pCreateBuf(ctx, CL_MEM_READ_WRITE, 64 * sizeof(uint64_t), nullptr, &err);
    cl_mem b_cnt  = pCreateBuf(ctx, CL_MEM_READ_WRITE, sizeof(int), nullptr, &err);

    const size_t BATCH = 262144; // 256K GPU threads per dispatch (full RTX/Radeon saturation!)
    uint64_t cur1 = (argc >= 2) ? (_strtoui64(argv[1], nullptr, 10) | 1ULL) : 20000000001ULL;
    uint64_t cur2 = (argc >= 3) ? _strtoui64(argv[2], nullptr, 10) : 20000000000ULL;

    for (uint64_t round = 1; ; ++round) {
        int zero = 0, hc = 0;
        uint64_t hh[64];

        pWriteBuf(q, b_cnt, CL_TRUE, 0, sizeof(int), &zero, 0, nullptr, nullptr);
        pSetArg(k1, 0, sizeof(uint64_t), &cur1);
        pSetArg(k1, 1, sizeof(cl_mem), &b_hits);
        pSetArg(k1, 2, sizeof(cl_mem), &b_cnt);
        pEnqueueND(q, k1, 1, nullptr, &BATCH, nullptr, 0, nullptr, nullptr);
        pReadBuf(q, b_cnt, CL_TRUE, 0, sizeof(int), &hc, 0, nullptr, nullptr);
        if (hc > 0) {
            int n = hc > 64 ? 64 : hc;
            pReadBuf(q, b_hits, CL_TRUE, 0, n * sizeof(uint64_t), hh, 0, nullptr, nullptr);
            for (int i = 0; i < n; ++i)
                std::printf("HIT_CONFIRMED | ts=%ld | id=oeis-a000215 | pts=40 | n=%llu\n",
                            (long)std::time(nullptr), (unsigned long long)hh[i]);
            std::fflush(stdout);
        }
        cur1 += (uint64_t)BATCH * 2ULL;

        pWriteBuf(q, b_cnt, CL_TRUE, 0, sizeof(int), &zero, 0, nullptr, nullptr);
        pSetArg(k2, 0, sizeof(uint64_t), &cur2);
        pSetArg(k2, 1, sizeof(cl_mem), &b_hits);
        pSetArg(k2, 2, sizeof(cl_mem), &b_cnt);
        pEnqueueND(q, k2, 1, nullptr, &BATCH, nullptr, 0, nullptr, nullptr);
        pReadBuf(q, b_cnt, CL_TRUE, 0, sizeof(int), &hc, 0, nullptr, nullptr);
        if (hc > 0) {
            int n = hc > 64 ? 64 : hc;
            pReadBuf(q, b_hits, CL_TRUE, 0, n * sizeof(uint64_t), hh, 0, nullptr, nullptr);
            for (int i = 0; i < n; ++i)
                std::printf("HIT_CONFIRMED | ts=%ld | id=oeis-a085053 | pts=32 | n=%llu\n",
                            (long)std::time(nullptr), (unsigned long long)hh[i]);
            std::fflush(stdout);
        }
        cur2 += (uint64_t)BATCH;

        if ((round % 20) == 0) {
            std::printf("WIN_OPENCL64_GPU_PROGRESS | round=%llu | gpu_a000215<=%llu | gpu_a085053<=%llu | ts=%ld\n",
                        (unsigned long long)round, (unsigned long long)cur1, (unsigned long long)cur2,
                        (long)std::time(nullptr));
            std::fflush(stdout);
        }
    }
    return 0;
}
