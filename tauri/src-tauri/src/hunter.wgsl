// LeftAFewThingsOut 0-token GPU counterexample kernels (WGSL compute, wgpu).
// Port of native/ios/HunterShaders.metal + native/android GLES 3.1 shader.
//
//  - mul_mod64 / pow_mod64: exact 64-bit modular arithmetic via double-and-add (no u128 in
//    WGSL / Metal / GLSL ES).
//  - is_prime_mr: 25-prime wheel + the full 7-base deterministic Miller-Rabin (the Metal
//    shader used 4 bases, which is only proven below 3.2e18; we keep all 7).
//  - hunt_a085053: n is a candidate if NO 1<=k<=min(n,512) makes n*k+1 prime (sieve bound
//    shared with every other engine; CPU confirms survivors further).
//  - hunt_a000215: ((n-1)^4-1) | (2^(n-1)-1). k*k is computed in u64, so the dispatcher only
//    runs this kernel for n < 2^32 (above that the CPU u128 engine is used instead).
//
// 64-bit integers are not core WGSL: the device must be created with wgpu `SHADER_INT64`
// (Vulkan, DX12/DXC, MSL 2.3+). `gpu.rs` requests it and reports "no GPU engine" otherwise.

struct Params {
  base_n: u64,
  limit_n: u64,   // exclusive upper bound for n
  count: u32,     // number of work items
  pad: u32,
}

struct Hits {
  count: atomic<u32>,
  data: array<u64, 64>,
}

@group(0) @binding(0) var<storage, read> p: Params;
@group(0) @binding(1) var<storage, read_write> hits: Hits;

fn mul_mod64(a0: u64, b0: u64, m: u64) -> u64 {
  var a = a0 % m;
  var b = b0 % m;
  if ((a | b) < 4294967296lu) {
    return (a * b) % m;
  }
  var res: u64 = 0lu;
  while (b > 0lu) {
    if ((b & 1lu) != 0lu) {
      let diff = m - res;
      res = select(res + a, a - diff, a >= diff);
    }
    let diff2 = m - a;
    a = select(a + a, a - diff2, a >= diff2);
    b >>= 1u;
  }
  return res;
}

fn pow_mod64(a0: u64, e0: u64, m: u64) -> u64 {
  var r = 1lu % m;
  var a = a0 % m;
  var e = e0;
  while (e > 0lu) {
    if ((e & 1lu) != 0lu) {
      r = mul_mod64(r, a, m);
    }
    a = mul_mod64(a, a, m);
    e >>= 1u;
  }
  return r;
}

fn is_prime_mr(n: u64) -> bool {
  if (n < 2lu) { return false; }
  if ((n & 1lu) == 0lu) { return n == 2lu; }
  if (n % 3lu == 0lu) { return n == 3lu; }
  if (n % 5lu == 0lu) { return n == 5lu; }
  if (n % 7lu == 0lu) { return n == 7lu; }
  if (n % 11lu == 0lu) { return n == 11lu; }
  if (n % 13lu == 0lu) { return n == 13lu; }
  if (n % 17lu == 0lu) { return n == 17lu; }
  if (n % 19lu == 0lu) { return n == 19lu; }
  if (n % 23lu == 0lu) { return n == 23lu; }
  if (n % 29lu == 0lu) { return n == 29lu; }
  if (n % 31lu == 0lu) { return n == 31lu; }
  if (n % 37lu == 0lu) { return n == 37lu; }
  if (n % 41lu == 0lu) { return n == 41lu; }
  if (n % 43lu == 0lu) { return n == 43lu; }
  if (n % 47lu == 0lu) { return n == 47lu; }
  if (n % 53lu == 0lu) { return n == 53lu; }
  if (n % 59lu == 0lu) { return n == 59lu; }
  if (n % 61lu == 0lu) { return n == 61lu; }
  if (n % 67lu == 0lu) { return n == 67lu; }
  if (n % 71lu == 0lu) { return n == 71lu; }
  if (n % 73lu == 0lu) { return n == 73lu; }
  if (n % 79lu == 0lu) { return n == 79lu; }
  if (n % 83lu == 0lu) { return n == 83lu; }
  if (n % 89lu == 0lu) { return n == 89lu; }
  if (n % 97lu == 0lu) { return n == 97lu; }

  let nm1 = n - 1lu;
  var d = nm1;
  var s = 0u;
  while ((d & 1lu) == 0lu) {
    d >>= 1u;
    s++;
  }
  // `var`, not `let`: Naga only allows a non-constant index into a variable.
  var bases = array<u64, 7>(2lu, 325lu, 9375lu, 28178lu, 450775lu, 9780504lu, 1795265022lu);
  for (var i = 0u; i < 7u; i++) {
    let a = bases[i] % n;
    if (a == 0lu) { continue; }
    var x = pow_mod64(a, d, n);
    if (x == 1lu || x == nm1) { continue; }
    var comp = true;
    for (var r = 1u; r < s; r++) {
      x = mul_mod64(x, x, n);
      if (x == nm1) { comp = false; break; }
    }
    if (comp) { return false; }
  }
  return true;
}

fn record_hit(n: u64) {
  let i = atomicAdd(&hits.count, 1u);
  if (i < 64u) { hits.data[i] = n; }
}

@compute @workgroup_size(64)
fn hunt_a085053(@builtin(global_invocation_id) gid: vec3<u32>) {
  if (gid.x >= p.count) { return; }
  let n = p.base_n + u64(gid.x);
  if (n >= p.limit_n) { return; }
  let odd_n = (n & 1lu) == 1lu;
  let start = select(1lu, 2lu, odd_n);
  let step = select(1lu, 2lu, odd_n);
  let step_n = select(n, n * 2lu, odd_n);
  var cand = n * start + 1lu;
  let lim = min(n, 512lu);
  var k = start;
  loop {
    if (k > lim) { break; }
    if (is_prime_mr(cand)) { return; }
    cand += step_n;
    k += step;
  }
  record_hit(n);
}

@compute @workgroup_size(64)
fn hunt_a000215(@builtin(global_invocation_id) gid: vec3<u32>) {
  if (gid.x >= p.count) { return; }
  let n = p.base_n + 2lu * u64(gid.x);
  if (n >= p.limit_n) { return; }
  let k = n - 1lu;
  if ((k & (k - 1lu)) == 0lu) { return; } // skip Fermat numbers 2^(2^j)+1
  let k2 = k * k;
  let d2 = k2 + 1lu;
  if (d2 == 0lu || pow_mod64(2lu, k, d2) != 1lu) { return; }
  let d1 = k2 - 1lu;
  if (d1 == 0lu || pow_mod64(2lu, k, d1) != 1lu) { return; }
  record_hit(n);
}
