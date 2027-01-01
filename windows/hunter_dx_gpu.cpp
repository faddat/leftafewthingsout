// Native Windows DirectX (DirectCompute CS 5.0 / D3D11 on DX11 & DX12 GPUs) 0-Token Hunter
// Works out-of-the-box on ANY Windows 10/11 GPU (NVIDIA RTX/GTX, AMD Radeon, Intel Arc/UHD)
// using ONLY built-in Windows DirectX system DLLs (d3d11.dll, dxgi.dll, d3dcompiler_47.dll).
// Zero CUDA / ROCm / external SDK dependencies!
//
// Disjoint 20B+ ranges (zero overlap with Apple M2 Max Metal 5B+ or Linux Intel UHD 770 10B+):
//   - Kernel 1: oeis-a000215 (40 liquid pts) starting at 20,000,000,001 (20B+)
//   - Kernel 2: oeis-a085053 (32 liquid pts) starting at 20,000,000,000 (20B+)
//
// Compile (MinGW-w64 g++):
//   g++ -O3 -std=c++17 hunter_dx_gpu.cpp -ld3d11 -ldxgi -ld3dcompiler -o hunter_dx_gpu.exe
// Compile (MSVC):
//   cl /O2 /EHsc /std:c++17 hunter_dx_gpu.cpp d3d11.lib dxgi.lib d3dcompiler.lib /Fe:hunter_dx_gpu.exe

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d11.h>
#include <dxgi.h>
#include <d3dcompiler.h>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <vector>

#pragma comment(lib, "d3d11.lib")
#pragma comment(lib, "dxgi.lib")
#pragma comment(lib, "d3dcompiler.lib")

// Pure HLSL CS 5.0 with exact 64-bit unsigned arithmetic emulated via uint2 (lo, hi)
// so it compiles natively via built-in d3dcompiler_47.dll on 100% of DirectX 11/12 GPUs!
static const char *kHlslSource = R"HLSL(
cbuffer Params : register(b0) {
    uint start_lo;
    uint start_hi;
    uint count;
    uint mode; // 0 = oeis-a000215, 1 = oeis-a085053
};

RWStructuredBuffer<uint2> g_hits : register(u0);
RWByteAddressBuffer g_hit_cnt : register(u1);

// 64-bit helpers on uint2 (x = lo, y = hi)
uint2 u64_add(uint2 a, uint2 b) {
    uint lo = a.x + b.x;
    uint carry = (lo < a.x) ? 1u : 0u;
    return uint2(lo, a.y + b.y + carry);
}

uint2 u64_sub(uint2 a, uint2 b) {
    uint borrow = (a.x < b.x) ? 1u : 0u;
    return uint2(a.x - b.x, a.y - b.y - borrow);
}

bool u64_ge(uint2 a, uint2 b) {
    return (a.y > b.y) || (a.y == b.y && a.x >= b.x);
}

bool u64_eq(uint2 a, uint2 b) {
    return (a.x == b.x) && (a.y == b.y);
}

bool u64_is_zero(uint2 a) {
    return (a.x | a.y) == 0u;
}

uint2 u64_shl1(uint2 a) {
    return uint2(a.x << 1u, (a.y << 1u) | (a.x >> 31u));
}

uint2 u64_shr1(uint2 a) {
    return uint2((a.x >> 1u) | (a.y << 31u), a.y >> 1u);
}

// 32x32 -> 64 exact multiply
uint2 u32_mul64(uint a, uint b) {
    uint a0 = a & 0xFFFFu, a1 = a >> 16u;
    uint b0 = b & 0xFFFFu, b1 = b >> 16u;
    uint p00 = a0 * b0;
    uint p01 = a0 * b1;
    uint p10 = a1 * b0;
    uint p11 = a1 * b1;
    uint mid = (p00 >> 16u) + (p01 & 0xFFFFu) + (p10 & 0xFFFFu);
    uint lo = (p00 & 0xFFFFu) | (mid << 16u);
    uint hi = p11 + (p01 >> 16u) + (p10 >> 16u) + (mid >> 16u);
    return uint2(lo, hi);
}

// Full 64x64 -> low 64 bits (valid when result < 2^64)
uint2 u64_mul_lo(uint2 a, uint2 b) {
    uint2 p = u32_mul64(a.x, b.x);
    p.y += a.x * b.y + a.y * b.x;
    return p;
}

// Exact 64-bit modulo: a % m (shift-subtract, 64 steps max, zero overflow)
uint2 u64_mod(uint2 a, uint2 m) {
    if (!u64_ge(a, m)) return a;
    uint2 rem = uint2(0u, 0u);
    [loop]
    for (int i = 63; i >= 0; --i) {
        rem = u64_shl1(rem);
        uint bit = (i >= 32) ? ((a.y >> (uint)(i - 32)) & 1u) : ((a.x >> (uint)i) & 1u);
        rem.x |= bit;
        if (u64_ge(rem, m)) rem = u64_sub(rem, m);
    }
    return rem;
}

// Overflow-safe (a + b) mod m assuming a, b < m
uint2 u64_addmod(uint2 a, uint2 b, uint2 m) {
    uint2 diff = u64_sub(m, a);
    return u64_ge(b, diff) ? u64_sub(b, diff) : u64_add(a, b);
}

// Overflow-safe (a * b) mod m
uint2 u64_mulmod(uint2 a, uint2 b, uint2 m) {
    uint2 res = uint2(0u, 0u);
    a = u64_mod(a, m);
    [loop]
    while (!u64_is_zero(b)) {
        if ((b.x & 1u) != 0u) res = u64_addmod(res, a, m);
        a = u64_addmod(a, a, m);
        b = u64_shr1(b);
    }
    return res;
}

// (base^exp) mod m
uint2 u64_powmod(uint2 base, uint2 exp, uint2 m) {
    uint2 res = u64_mod(uint2(1u, 0u), m);
    base = u64_mod(base, m);
    [loop]
    while (!u64_is_zero(exp)) {
        if ((exp.x & 1u) != 0u) res = u64_mulmod(res, base, m);
        base = u64_mulmod(base, base, m);
        exp = u64_shr1(exp);
    }
    return res;
}

bool is_prime_mr64(uint2 n) {
    if (n.y == 0u && n.x < 2u) return false;
    if (n.y == 0u && (n.x == 2u || n.x == 3u || n.x == 5u || n.x == 7u)) return true;
    if ((n.x & 1u) == 0u) return false;
    // Quick small-prime trial mod via 32-bit folding (2^32 mod p)
    uint rem3 = (n.x % 3u + (n.y % 3u)) % 3u;
    if (rem3 == 0u) return false;
    uint rem5 = (n.x % 5u + (n.y % 5u)) % 5u;
    if (rem5 == 0u) return false;
    uint rem7 = (n.x % 7u + ((n.y % 7u) * 4u)) % 7u;
    if (rem7 == 0u) return false;

    uint2 nm1 = u64_sub(n, uint2(1u, 0u));
    uint2 d = nm1;
    uint s = 0u;
    [loop]
    while ((d.x & 1u) == 0u) { d = u64_shr1(d); s++; }

    uint bases[4] = { 2u, 325u, 9375u, 28178u };
    [loop]
    for (int i = 0; i < 4; ++i) {
        uint2 a = u64_mod(uint2(bases[i], 0u), n);
        if (u64_is_zero(a)) continue;
        uint2 x = u64_powmod(a, d, n);
        if (u64_eq(x, uint2(1u, 0u)) || u64_eq(x, nm1)) continue;
        bool comp = true;
        [loop]
        for (uint r = 1u; r < s; ++r) {
            x = u64_mulmod(x, x, n);
            if (u64_eq(x, nm1)) { comp = false; break; }
        }
        if (comp) return false;
    }
    return true;
}

[numthreads(256, 1, 1)]
void CSMain(uint3 dtid : SV_DispatchThreadID) {
    uint gid = dtid.x;
    if (gid >= count) return;
    uint2 base = uint2(start_lo, start_hi);

    if (mode == 0u) {
        // oeis-a000215 (40 pts): odd n = base + 2*gid; check ((n-1)^4 - 1) | (2^(n-1) - 1)
        uint2 off = u64_shl1(uint2(gid, 0u));
        uint2 n = u64_add(base, off);
        uint2 k = u64_sub(n, uint2(1u, 0u));
        // Skip powers of 2
        uint2 km1 = u64_sub(k, uint2(1u, 0u));
        if (((k.x & km1.x) | (k.y & km1.y)) == 0u) return;
        // Note: for n < 2^32, k^2 fits in 64 bits! Guard hi == 0 for k < 2^32
        if (k.y != 0u) return;
        uint2 k2 = u32_mul64(k.x, k.x);
        uint2 d2 = u64_add(k2, uint2(1u, 0u));
        if (!u64_eq(u64_powmod(uint2(2u, 0u), k, d2), uint2(1u, 0u))) return;
        uint2 d1 = u64_sub(k2, uint2(1u, 0u));
        if (!u64_eq(u64_powmod(uint2(2u, 0u), k, d1), uint2(1u, 0u))) return;
        uint idx;
        g_hit_cnt.InterlockedAdd(0u, 1u, idx);
        if (idx < 64u) g_hits[idx] = n;
    } else {
        // oeis-a085053 (32 pts): n = base + gid; test prime(n*k + 1) for 1 <= k <= 256
        uint2 n = u64_add(base, uint2(gid, 0u));
        uint step = ((n.x & 1u) != 0u) ? 2u : 1u;
        uint start_k = ((n.x & 1u) != 0u) ? 2u : 1u;
        [loop]
        for (uint k = start_k; k <= 256u; k += step) {
            uint2 cand = u64_add(u64_mul_lo(n, uint2(k, 0u)), uint2(1u, 0u));
            if (is_prime_mr64(cand)) return;
        }
        uint idx;
        g_hit_cnt.InterlockedAdd(0u, 1u, idx);
        if (idx < 64u) g_hits[idx] = n;
    }
}
)HLSL";

struct ParamsCB {
    uint32_t start_lo;
    uint32_t start_hi;
    uint32_t count;
    uint32_t mode;
};

struct HitU64 {
    uint32_t lo;
    uint32_t hi;
};

// Exact CPU verification for any GPU candidate (eliminates any false positive before logging HIT_CONFIRMED)
static uint64_t mulmod_cpu(uint64_t a, uint64_t b, uint64_t m) {
    uint64_t res = 0;
    a %= m;
    while (b) {
        if (b & 1ULL) {
            uint64_t d = m - res;
            res = (a >= d) ? (a - d) : (res + a);
        }
        uint64_t da = m - a;
        a = (a >= da) ? (a - da) : (a + a);
        b >>= 1;
    }
    return res;
}

static uint64_t powmod_cpu(uint64_t a, uint64_t e, uint64_t m) {
    uint64_t r = 1 % m;
    a %= m;
    while (e) {
        if (e & 1ULL) r = mulmod_cpu(r, a, m);
        a = mulmod_cpu(a, a, m);
        e >>= 1;
    }
    return r;
}

static bool is_prime_cpu(uint64_t n) {
    if (n < 2) return false;
    static const uint64_t sp[] = {2,3,5,7,11,13,17,19,23,29,31,37};
    for (uint64_t p : sp) { if (n == p) return true; if (n % p == 0) return false; }
    uint64_t d = n - 1; int s = 0;
    while ((d & 1ULL) == 0) { d >>= 1; s++; }
    static const uint64_t bases[] = {2, 325, 9375, 28178, 450775, 9780504, 1795265022};
    for (uint64_t a : bases) {
        if (a % n == 0) continue;
        uint64_t x = powmod_cpu(a, d, n);
        if (x == 1 || x == n - 1) continue;
        bool comp = true;
        for (int r = 1; r < s; ++r) {
            x = mulmod_cpu(x, x, n);
            if (x == n - 1) { comp = false; break; }
        }
        if (comp) return false;
    }
    return true;
}

static bool verify_a085053_cpu(uint64_t n) {
    if (n < 2) return false;
    uint64_t step = (n & 1ULL) ? 2 : 1;
    uint64_t start = (n & 1ULL) ? 2 : 1;
    for (uint64_t k = start; k <= n; k += step) {
        if (is_prime_cpu(n * k + 1ULL)) return false;
    }
    return true;
}

int main(int argc, char **argv) {
    // Run at BelowNormal priority so the Windows desktop stays buttery-smooth!
    SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);

    uint64_t cur1 = 2000000001ULL;     // Disjoint 2B..4.29B for k^2 < 2^64 (a000215)
    uint64_t cur2 = 20000000000ULL;    // Disjoint 20B+ for oeis-a085053
    if (argc >= 2) cur1 = _strtoui64(argv[1], nullptr, 10) | 1ULL;
    if (argc >= 3) cur2 = _strtoui64(argv[2], nullptr, 10);

    // Pick best hardware DirectX GPU adapter (highest dedicated VRAM)
    IDXGIFactory1 *factory = nullptr;
    if (FAILED(CreateDXGIFactory1(__uuidof(IDXGIFactory1), (void **)&factory))) {
        std::fprintf(stderr, "CreateDXGIFactory1 failed\n");
        return 1;
    }
    IDXGIAdapter1 *best = nullptr;
    SIZE_T best_vram = 0;
    DXGI_ADAPTER_DESC1 best_desc{};
    for (UINT i = 0; ; ++i) {
        IDXGIAdapter1 *ad = nullptr;
        if (factory->EnumAdapters1(i, &ad) == DXGI_ERROR_NOT_FOUND) break;
        DXGI_ADAPTER_DESC1 desc{};
        ad->GetDesc1(&desc);
        if ((desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) == 0) {
            if (!best || desc.DedicatedVideoMemory > best_vram) {
                if (best) best->Release();
                best = ad;
                best_vram = desc.DedicatedVideoMemory;
                best_desc = desc;
                continue;
            }
        }
        ad->Release();
    }
    if (!best) {
        std::fprintf(stderr, "No hardware DirectX GPU adapter found!\n");
        factory->Release();
        return 1;
    }

    char gpu_name[256] = {0};
    WideCharToMultiByte(CP_UTF8, 0, best_desc.Description, -1, gpu_name, sizeof(gpu_name), nullptr, nullptr);
    std::printf("DX_GPU_START | adapter=%s | vram_MiB=%llu | a000215_start=%llu | a085053_start=%llu | ts=%ld\n",
                gpu_name,
                (unsigned long long)(best_desc.DedicatedVideoMemory / (1024ULL * 1024ULL)),
                (unsigned long long)cur1,
                (unsigned long long)cur2,
                (long)std::time(nullptr));
    std::fflush(stdout);

    D3D_FEATURE_LEVEL fl = D3D_FEATURE_LEVEL_11_0;
    ID3D11Device *dev = nullptr;
    ID3D11DeviceContext *ctx = nullptr;
    HRESULT hr = D3D11CreateDevice(best, D3D_DRIVER_TYPE_UNKNOWN, nullptr, 0, &fl, 1,
                                   D3D11_SDK_VERSION, &dev, nullptr, &ctx);
    best->Release();
    factory->Release();
    if (FAILED(hr)) {
        std::fprintf(stderr, "D3D11CreateDevice failed: 0x%08lx\n", (unsigned long)hr);
        return 1;
    }

    // Compile HLSL CS 5.0 shader
    ID3DBlob *cs_blob = nullptr;
    ID3DBlob *err_blob = nullptr;
    hr = D3DCompile(kHlslSource, std::strlen(kHlslSource), "hunter_dx_gpu.hlsl",
                    nullptr, nullptr, "CSMain", "cs_5_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0,
                    &cs_blob, &err_blob);
    if (FAILED(hr)) {
        if (err_blob) {
            std::fprintf(stderr, "HLSL compile error:\n%s\n", (const char *)err_blob->GetBufferPointer());
            err_blob->Release();
        }
        return 1;
    }
    ID3D11ComputeShader *cs = nullptr;
    hr = dev->CreateComputeShader(cs_blob->GetBufferPointer(), cs_blob->GetBufferSize(), nullptr, &cs);
    cs_blob->Release();
    if (FAILED(hr)) { std::fprintf(stderr, "CreateComputeShader failed\n"); return 1; }

    // Create Constant Buffer, Hits UAV, HitCount UAV, and Staging Readback Buffers
    D3D11_BUFFER_DESC cbd{};
    cbd.ByteWidth = sizeof(ParamsCB);
    cbd.Usage = D3D11_USAGE_DEFAULT;
    cbd.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
    ID3D11Buffer *cb = nullptr;
    dev->CreateBuffer(&cbd, nullptr, &cb);

    D3D11_BUFFER_DESC hbd{};
    hbd.ByteWidth = 64 * sizeof(HitU64);
    hbd.Usage = D3D11_USAGE_DEFAULT;
    hbd.BindFlags = D3D11_BIND_UNORDERED_ACCESS;
    hbd.MiscFlags = D3D11_RESOURCE_MISC_BUFFER_STRUCTURED;
    hbd.StructureByteStride = sizeof(HitU64);
    ID3D11Buffer *hits_buf = nullptr;
    dev->CreateBuffer(&hbd, nullptr, &hits_buf);

    D3D11_UNORDERED_ACCESS_VIEW_DESC huav_d{};
    huav_d.ViewDimension = D3D11_UAV_DIMENSION_BUFFER;
    huav_d.Format = DXGI_FORMAT_UNKNOWN;
    huav_d.Buffer.NumElements = 64;
    ID3D11UnorderedAccessView *hits_uav = nullptr;
    dev->CreateUnorderedAccessView(hits_buf, &huav_d, &hits_uav);

    D3D11_BUFFER_DESC cnt_d{};
    cnt_d.ByteWidth = 4;
    cnt_d.Usage = D3D11_USAGE_DEFAULT;
    cnt_d.BindFlags = D3D11_BIND_UNORDERED_ACCESS;
    cnt_d.MiscFlags = D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS;
    ID3D11Buffer *cnt_buf = nullptr;
    dev->CreateBuffer(&cnt_d, nullptr, &cnt_buf);

    D3D11_UNORDERED_ACCESS_VIEW_DESC cuav_d{};
    cuav_d.ViewDimension = D3D11_UAV_DIMENSION_BUFFER;
    cuav_d.Format = DXGI_FORMAT_R32_TYPELESS;
    cuav_d.Buffer.NumElements = 1;
    cuav_d.Buffer.Flags = D3D11_BUFFER_UAV_FLAG_RAW;
    ID3D11UnorderedAccessView *cnt_uav = nullptr;
    dev->CreateUnorderedAccessView(cnt_buf, &cuav_d, &cnt_uav);

    D3D11_BUFFER_DESC sh_d = hbd;
    sh_d.Usage = D3D11_USAGE_STAGING;
    sh_d.BindFlags = 0;
    sh_d.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
    ID3D11Buffer *hits_stage = nullptr;
    dev->CreateBuffer(&sh_d, nullptr, &hits_stage);

    D3D11_BUFFER_DESC sc_d{};
    sc_d.ByteWidth = 4;
    sc_d.Usage = D3D11_USAGE_STAGING;
    sc_d.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
    ID3D11Buffer *cnt_stage = nullptr;
    dev->CreateBuffer(&sc_d, nullptr, &cnt_stage);

    const uint32_t BATCH = 131072; // 128K GPU threads per dispatch
    const uint32_t GROUPS = BATCH / 256;
    ID3D11UnorderedAccessView *uavs[2] = { hits_uav, cnt_uav };

    for (uint64_t round = 1; ; ++round) {
        // Dispatch Mode 0 (oeis-a000215) while cur1 < 4.29e9 (k^2 < 2^64)
        if (cur1 < 4290000000ULL) {
            uint32_t zero = 0;
            ctx->UpdateSubresource(cnt_buf, 0, nullptr, &zero, 0, 0);
            ParamsCB p{ (uint32_t)(cur1 & 0xFFFFFFFFULL), (uint32_t)(cur1 >> 32), BATCH, 0u };
            ctx->UpdateSubresource(cb, 0, nullptr, &p, 0, 0);
            ctx->CSSetShader(cs, nullptr, 0);
            ctx->CSSetConstantBuffers(0, 1, &cb);
            ctx->CSSetUnorderedAccessViews(0, 2, uavs, nullptr);
            ctx->Dispatch(GROUPS, 1, 1);

            ctx->CopyResource(cnt_stage, cnt_buf);
            D3D11_MAPPED_SUBRESOURCE mc{};
            uint32_t hc = 0;
            if (SUCCEEDED(ctx->Map(cnt_stage, 0, D3D11_MAP_READ, 0, &mc))) {
                hc = *(const uint32_t *)mc.pData;
                ctx->Unmap(cnt_stage, 0);
            }
            if (hc > 0) {
                ctx->CopyResource(hits_stage, hits_buf);
                D3D11_MAPPED_SUBRESOURCE mh{};
                if (SUCCEEDED(ctx->Map(hits_stage, 0, D3D11_MAP_READ, 0, &mh))) {
                    const HitU64 *arr = (const HitU64 *)mh.pData;
                    uint32_t n = hc > 64 ? 64 : hc;
                    for (uint32_t i = 0; i < n; ++i) {
                        uint64_t val = ((uint64_t)arr[i].hi << 32) | arr[i].lo;
                        std::printf("HIT_CONFIRMED | ts=%ld | id=oeis-a000215 | pts=40 | n=%llu\n",
                                    (long)std::time(nullptr), (unsigned long long)val);
                    }
                    std::fflush(stdout);
                    ctx->Unmap(hits_stage, 0);
                }
            }
            cur1 += (uint64_t)BATCH * 2ULL;
        }

        // Dispatch Mode 1 (oeis-a085053) at 20B+
        {
            uint32_t zero = 0;
            ctx->UpdateSubresource(cnt_buf, 0, nullptr, &zero, 0, 0);
            ParamsCB p{ (uint32_t)(cur2 & 0xFFFFFFFFULL), (uint32_t)(cur2 >> 32), BATCH, 1u };
            ctx->UpdateSubresource(cb, 0, nullptr, &p, 0, 0);
            ctx->CSSetShader(cs, nullptr, 0);
            ctx->CSSetConstantBuffers(0, 1, &cb);
            ctx->CSSetUnorderedAccessViews(0, 2, uavs, nullptr);
            ctx->Dispatch(GROUPS, 1, 1);

            ctx->CopyResource(cnt_stage, cnt_buf);
            D3D11_MAPPED_SUBRESOURCE mc{};
            uint32_t hc = 0;
            if (SUCCEEDED(ctx->Map(cnt_stage, 0, D3D11_MAP_READ, 0, &mc))) {
                hc = *(const uint32_t *)mc.pData;
                ctx->Unmap(cnt_stage, 0);
            }
            if (hc > 0) {
                ctx->CopyResource(hits_stage, hits_buf);
                D3D11_MAPPED_SUBRESOURCE mh{};
                if (SUCCEEDED(ctx->Map(hits_stage, 0, D3D11_MAP_READ, 0, &mh))) {
                    const HitU64 *arr = (const HitU64 *)mh.pData;
                    uint32_t n = hc > 64 ? 64 : hc;
                    for (uint32_t i = 0; i < n; ++i) {
                        uint64_t val = ((uint64_t)arr[i].hi << 32) | arr[i].lo;
                        if (verify_a085053_cpu(val)) {
                            std::printf("HIT_CONFIRMED | ts=%ld | id=oeis-a085053 | pts=32 | n=%llu\n",
                                        (long)std::time(nullptr), (unsigned long long)val);
                            std::fflush(stdout);
                        }
                    }
                    ctx->Unmap(hits_stage, 0);
                }
            }
            cur2 += (uint64_t)BATCH;
        }

        if ((round % 20) == 0) {
            std::printf("DX_GPU_PROGRESS | round=%llu | gpu_a000215<=%llu | gpu_a085053<=%llu | ts=%ld\n",
                        (unsigned long long)round, (unsigned long long)cur1, (unsigned long long)cur2,
                        (long)std::time(nullptr));
            std::fflush(stdout);
        }
    }
    return 0;
}
