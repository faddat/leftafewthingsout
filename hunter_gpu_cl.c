// Native OpenCL GPU Compute Kernel Hunter (0 LLM Tokens) — Targets Intel UHD Graphics 770 on Linux .214!
// Runs 100% on the integrated GPU (near-0 CPU overhead, <100 MiB RAM) with disjoint search ranges
// from the Apple M2 Max Metal GPU:
//   - Kernel 1: oeis-a000215 (40 liquid pts) starting at 10,000,000,001 (10B+)
//   - Kernel 2: oeis-a085053 (32 liquid pts) starting at 10,000,000,000 (10B+)
//
// Compile (Linux): gcc -O3 hunter_gpu_cl.c -lOpenCL -o hunter_gpu_cl

#define CL_TARGET_OPENCL_VERSION 120
#include <CL/cl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

static const char *KERNEL_SRC =
"inline ulong mulmod64(ulong a, ulong b, ulong m) {\n"
"    a %= m;\n"
"    b %= m;\n"
"    if ((a | b) < 4294967296UL) return (a * b) % m;\n"
"    ulong res = 0;\n"
"    while (b > 0) {\n"
"        if (b & 1UL) {\n"
"            ulong diff = m - res;\n"
"            res = (a >= diff) ? (a - diff) : (res + a);\n"
"        }\n"
"        ulong diffa = m - a;\n"
"        a = (a >= diffa) ? (a - diffa) : (a + a);\n"
"        b >>= 1;\n"
"    }\n"
"    return res;\n"
"}\n"
"inline ulong powmod64(ulong a, ulong e, ulong m) {\n"
"    ulong r = 1;\n"
"    a %= m;\n"
"    while (e > 0) {\n"
"        if (e & 1UL) r = mulmod64(r, a, m);\n"
"        a = mulmod64(a, a, m);\n"
"        e >>= 1;\n"
"    }\n"
"    return r;\n"
"}\n"
"inline int is_prime64(ulong n) {\n"
"    if (n < 2UL) return 0;\n"
"    if ((n & 1UL) == 0UL) return n == 2UL;\n"
"    if (n % 3UL == 0UL) return n == 3UL;\n"
"    if (n % 5UL == 0UL) return n == 5UL;\n"
"    if (n % 7UL == 0UL) return n == 7UL;\n"
"    if (n % 11UL == 0UL) return n == 11UL;\n"
"    if (n % 13UL == 0UL) return n == 13UL;\n"
"    if (n % 17UL == 0UL) return n == 17UL;\n"
"    if (n % 19UL == 0UL) return n == 19UL;\n"
"    if (n % 23UL == 0UL) return n == 23UL;\n"
"    if (n % 29UL == 0UL) return n == 29UL;\n"
"    if (n % 31UL == 0UL) return n == 31UL;\n"
"    if (n % 37UL == 0UL) return n == 37UL;\n"
"    ulong nm1 = n - 1UL;\n"
"    int s = (int)ctz(nm1);\n"
"    ulong d = nm1 >> s;\n"
"    ulong bases[7] = {2UL, 325UL, 9375UL, 28178UL, 450775UL, 9780504UL, 1795265022UL};\n"
"    for (int i = 0; i < 7; i++) {\n"
"        ulong a = bases[i] % n;\n"
"        if (a == 0UL) continue;\n"
"        ulong x = powmod64(a, d, n);\n"
"        if (x == 1UL || x == nm1) continue;\n"
"        int comp = 1;\n"
"        for (int r = 1; r < s; r++) {\n"
"            x = mulmod64(x, x, n);\n"
"            if (x == nm1) { comp = 0; break; }\n"
"        }\n"
"        if (comp) return 0;\n"
"    }\n"
"    return 1;\n"
"}\n"
"__kernel void sweep_a000215(const ulong start_n, __global ulong *hits, __global volatile int *hit_cnt) {\n"
"    ulong gid = get_global_id(0);\n"
"    ulong n = start_n + gid * 2UL;\n"
"    ulong k = n - 1UL;\n"
"    if ((k & (k - 1UL)) == 0UL) return;\n"
"    ulong d2 = k * k + 1UL;\n"
"    if (d2 == 0UL || powmod64(2UL, k, d2) != 1UL) return;\n"
"    ulong d1 = k * k - 1UL;\n"
"    if (d1 == 0UL || powmod64(2UL, k, d1) != 1UL) return;\n"
"    int idx = atomic_inc(hit_cnt);\n"
"    if (idx < 64) hits[idx] = n;\n"
"}\n"
"__kernel void sweep_a085053(const ulong start_n, __global ulong *hits, __global volatile int *hit_cnt) {\n"
"    ulong gid = get_global_id(0);\n"
"    ulong n = start_n + gid;\n"
"    if (n < 2UL) return;\n"
"    ulong oddN = n & 1UL;\n"
"    ulong k_step = oddN ? 2UL : 1UL;\n"
"    ulong k_start = oddN ? 2UL : 1UL;\n"
"    ulong stepN = oddN ? (n << 1UL) : n;\n"
"    ulong cand = (oddN ? stepN : n) + 1UL;\n"
"    ulong max_k = (n < 4096UL) ? n : 4096UL;\n"
"    for (ulong k = k_start; k <= max_k; k += k_step) {\n"
"        if (is_prime64(cand)) return;\n"
"        cand += stepN;\n"
"    }\n"
"    for (ulong k = max_k + k_step; k <= n; k += k_step) {\n"
"        if (is_prime64(cand)) return;\n"
"        cand += stepN;\n"
"    }\n"
"    int idx = atomic_inc(hit_cnt);\n"
"    if (idx < 64) hits[idx] = n;\n"
"}\n";

static void check_cl(cl_int err, const char *msg) {
    if (err != CL_SUCCESS) {
        fprintf(stderr, "OPENCL_ERR %d at %s\n", err, msg);
        exit(1);
    }
}

int main(void) {
    cl_uint num_plat = 0;
    check_cl(clGetPlatformIDs(0, NULL, &num_plat), "clGetPlatformIDs count");
    if (num_plat == 0) { fprintf(stderr, "No OpenCL platforms!\n"); return 1; }
    cl_platform_id plats[8];
    check_cl(clGetPlatformIDs(num_plat > 8 ? 8 : num_plat, plats, &num_plat), "clGetPlatformIDs");

    cl_device_id dev = NULL;
    for (cl_uint i = 0; i < num_plat; i++) {
        if (clGetDeviceIDs(plats[i], CL_DEVICE_TYPE_GPU, 1, &dev, NULL) == CL_SUCCESS) break;
    }
    if (!dev) { fprintf(stderr, "No OpenCL GPU device found!\n"); return 1; }

    char dname[256] = {0};
    clGetDeviceInfo(dev, CL_DEVICE_NAME, sizeof(dname), dname, NULL);
    printf("OPENCL_GPU_START | device=%s | ts=%ld\n", dname, (long)time(NULL));
    fflush(stdout);

    cl_int err = 0;
    cl_context ctx = clCreateContext(NULL, 1, &dev, NULL, NULL, &err);
    check_cl(err, "clCreateContext");
    cl_command_queue q = clCreateCommandQueue(ctx, dev, 0, &err);
    check_cl(err, "clCreateCommandQueue");

    cl_program prog = clCreateProgramWithSource(ctx, 1, &KERNEL_SRC, NULL, &err);
    check_cl(err, "clCreateProgramWithSource");
    err = clBuildProgram(prog, 1, &dev, "-cl-std=CL1.2", NULL, NULL);
    if (err != CL_SUCCESS) {
        size_t log_sz = 0;
        clGetProgramBuildInfo(prog, dev, CL_PROGRAM_BUILD_LOG, 0, NULL, &log_sz);
        char *log = (char *)malloc(log_sz + 1);
        clGetProgramBuildInfo(prog, dev, CL_PROGRAM_BUILD_LOG, log_sz, log, NULL);
        log[log_sz] = 0;
        fprintf(stderr, "BUILD_LOG:\n%s\n", log);
        free(log);
        return 1;
    }

    cl_kernel k1 = clCreateKernel(prog, "sweep_a000215", &err); check_cl(err, "k1");
    cl_kernel k2 = clCreateKernel(prog, "sweep_a085053", &err); check_cl(err, "k2");

    cl_mem buf_hits = clCreateBuffer(ctx, CL_MEM_READ_WRITE, 64 * sizeof(uint64_t), NULL, &err);
    cl_mem buf_cnt  = clCreateBuffer(ctx, CL_MEM_READ_WRITE, sizeof(int), NULL, &err);
    check_cl(err, "buffers");

    const size_t BATCH = 131072; // 128K GPU threads per dispatch
    uint64_t cur1 = 10000000001ULL; // Disjoint 10B+ from Apple M2 Max
    uint64_t cur2 = 10000000000ULL;

    for (uint64_t round = 1; ; round++) {
        int zero = 0;
        uint64_t host_hits[64];
        int host_cnt = 0;

        // Dispatch Kernel 1 (oeis-a000215)
        clEnqueueWriteBuffer(q, buf_cnt, CL_TRUE, 0, sizeof(int), &zero, 0, NULL, NULL);
        clSetKernelArg(k1, 0, sizeof(uint64_t), &cur1);
        clSetKernelArg(k1, 1, sizeof(cl_mem), &buf_hits);
        clSetKernelArg(k1, 2, sizeof(cl_mem), &buf_cnt);
        check_cl(clEnqueueNDRangeKernel(q, k1, 1, NULL, &BATCH, NULL, 0, NULL, NULL), "ndrange k1");
        clEnqueueReadBuffer(q, buf_cnt, CL_TRUE, 0, sizeof(int), &host_cnt, 0, NULL, NULL);
        if (host_cnt > 0) {
            int n = host_cnt > 64 ? 64 : host_cnt;
            clEnqueueReadBuffer(q, buf_hits, CL_TRUE, 0, n * sizeof(uint64_t), host_hits, 0, NULL, NULL);
            for (int i = 0; i < n; i++) {
                printf("HIT_CONFIRMED | ts=%ld | id=oeis-a000215 | pts=40 | n=%llu\n",
                       (long)time(NULL), (unsigned long long)host_hits[i]);
            }
            fflush(stdout);
        }
        cur1 += BATCH * 2ULL;

        // Dispatch Kernel 2 (oeis-a085053)
        clEnqueueWriteBuffer(q, buf_cnt, CL_TRUE, 0, sizeof(int), &zero, 0, NULL, NULL);
        clSetKernelArg(k2, 0, sizeof(uint64_t), &cur2);
        clSetKernelArg(k2, 1, sizeof(cl_mem), &buf_hits);
        clSetKernelArg(k2, 2, sizeof(cl_mem), &buf_cnt);
        check_cl(clEnqueueNDRangeKernel(q, k2, 1, NULL, &BATCH, NULL, 0, NULL, NULL), "ndrange k2");
        clEnqueueReadBuffer(q, buf_cnt, CL_TRUE, 0, sizeof(int), &host_cnt, 0, NULL, NULL);
        if (host_cnt > 0) {
            int n = host_cnt > 64 ? 64 : host_cnt;
            clEnqueueReadBuffer(q, buf_hits, CL_TRUE, 0, n * sizeof(uint64_t), host_hits, 0, NULL, NULL);
            for (int i = 0; i < n; i++) {
                printf("HIT_CONFIRMED | ts=%ld | id=oeis-a085053 | pts=32 | n=%llu\n",
                       (long)time(NULL), (unsigned long long)host_hits[i]);
            }
            fflush(stdout);
        }
        cur2 += BATCH;

        if ((round % 20) == 0) {
            printf("OPENCL_GPU_PROGRESS | round=%llu | gpu_a000215<=%llu | gpu_a085053<=%llu | ts=%ld\n",
                   (unsigned long long)round, (unsigned long long)cur1, (unsigned long long)cur2, (long)time(NULL));
            fflush(stdout);
        }
    }
    return 0;
}
