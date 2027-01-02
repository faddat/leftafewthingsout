// LeftAFewThingsOut 0-token GPU counterexample kernels (WGSL compute, wgpu).
// Port of native/ios/HunterShaders.metal + native/android GLES 3.1 shader.
//
//  - mul_wide64 / mul_mod64: exact 64-bit modular multiplication via 32-bit limb
//    multiplication (a = a_hi*2^32 + a_lo, b = b_hi*2^32 + b_lo) and 2-step normalized
//    base-2^32 reduction (no 64-iteration bit loop, bit-exact for all u64 a, b, m >= 1).
//  - mont_inv64 / mont_mul64 / pow_mod64: exact 64-bit Montgomery multiplication for odd
//    moduli > 2^32 (zero 64-bit divisions in the exponentiation loop), falling back to
//    limb-based mul_mod64 for even moduli and direct (a*b)%m for m <= 2^32.
//  - is_prime_mr: 25-prime wheel + the full 7-base deterministic Miller-Rabin (the Metal
//    shader used 4 bases, which is only proven below 3.2e18; we keep all 7), sharing one
//    Montgomery context across all 7 bases for n > 2^32.
//  - hunt_a085053: n is a candidate if NO 1<=k<=min(n,512) makes n*k+1 prime (sieve bound
//    shared with every other engine; CPU confirms survivors further).
//  - hunt_a000215: ((n-1)^4-1) | (2^(n-1)-1) via coprime (k^2+1) and (k^2-1) where k = n-1.
//    k*k is computed in u64, so this kernel only evaluates n < 2^32; gpu.rs routes
//    n >= 2^32 to the exact u128 CPU path without overflow.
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

struct U128 {
  hi: u64,
  lo: u64,
}

@group(0) @binding(0) var<storage, read> p: Params;
@group(0) @binding(1) var<storage, read_write> hits: Hits;

// Exact 64x64 -> 128-bit product via 32-bit limbs:
// a = a_hi*2^32 + a_lo, b = b_hi*2^32 + b_lo.
fn mul_wide64(a: u64, b: u64) -> U128 {
  let a_lo = a & 0xfffffffflu;
  let a_hi = a >> 32u;
  let b_lo = b & 0xfffffffflu;
  let b_hi = b >> 32u;

  let p0 = a_lo * b_lo;
  let p1a = a_hi * b_lo;
  let p1b = a_lo * b_hi;
  let p2 = a_hi * b_hi;

  let mid = p1a + p1b;
  let mid_carry = select(0lu, 1lu << 32u, mid < p1a);

  let lo = p0 + (mid << 32u);
  let lo_carry = select(0lu, 1lu, lo < p0);

  let hi = p2 + (mid >> 32u) + mid_carry + lo_carry;
  return U128(hi, lo);
}

// Single normalized base-2^32 remainder step:
// Given vn >= 2^63 (vn1 = vn >> 32, vn0 = vn & 0xffffffff), un_hi < vn, un_mid < 2^32,
// returns (un_hi * 2^32 + un_mid) % vn.
// By Knuth TAOCP Vol. 2 (4.3.1), q_exact <= q <= q_exact + 2.
fn rem96_step(un_hi: u64, un_mid: u64, vn: u64, vn1: u64, vn0: u64) -> u64 {
  let q = min(un_hi / vn1, 0xfffffffflu);
  let r_hat = un_hi - q * vn1;
  let d_hi = r_hat >> 32u;
  let d_lo = (r_hat << 32u) | un_mid;
  let sub = q * vn0;
  let borrow = select(0lu, 1lu, d_lo < sub);
  var rem = d_lo - sub;
  if (d_hi < borrow) {
    // Signed difference lies in [-2*vn, 0); add vn once or twice to restore [0, vn).
    let r1 = rem + vn;
    rem = select(r1 + vn, r1, r1 < rem);
  }
  return rem;
}

// Exact (a0 * b0) % m for all u64 a0, b0 and m >= 1 without a 64-iteration bit loop.
fn mul_mod64(a0: u64, b0: u64, m: u64) -> u64 {
  let a = a0 % m;
  let b = b0 % m;
  if ((a | b) < 4294967296lu) {
    return (a * b) % m;
  }
  let prod = mul_wide64(a, b);
  if (prod.hi == 0lu) {
    return prod.lo % m;
  }
  // Because (a | b) >= 2^32 and a, b < m, m > 2^32 so u32(m >> 32u) >= 1 and s in 0..=31.
  let s = countLeadingZeros(u32(m >> 32u));
  var vn = m;
  var un_hi = prod.hi;
  var un_lo = prod.lo;
  if (s != 0u) {
    vn = m << s;
    un_hi = (prod.hi << s) | (prod.lo >> (64u - s));
    un_lo = prod.lo << s;
  }
  let vn1 = vn >> 32u;
  let vn0 = vn & 0xfffffffflu;
  let r1 = rem96_step(un_hi, un_lo >> 32u, vn, vn1, vn0);
  let r2 = rem96_step(r1, un_lo & 0xfffffffflu, vn, vn1, vn0);
  return r2 >> s;
}

// Computes -m^{-1} mod 2^64 for odd m via 5 Newton-Raphson iterations.
fn mont_inv64(m: u64) -> u64 {
  var x = m;
  x = x * (2lu - m * x);
  x = x * (2lu - m * x);
  x = x * (2lu - m * x);
  x = x * (2lu - m * x);
  x = x * (2lu - m * x);
  return 0lu - x;
}

// Exact Montgomery multiplication: (a * b * 2^{-64}) mod m for odd m, a < m, b < m.
fn mont_mul64(a: u64, b: u64, m: u64, m_inv: u64) -> u64 {
  let t = mul_wide64(a, b);
  let q = t.lo * m_inv;
  let qm = mul_wide64(q, m);
  let carry = select(0lu, 1lu, t.lo != 0lu);
  let u = qm.hi + carry;
  let s = t.hi + u;
  let overflow = s < t.hi;
  return select(s, s - m, overflow || s >= m);
}

fn pow_mont64(base_m: u64, e0: u64, m: u64, m_inv: u64, r1: u64) -> u64 {
  var r = r1;
  var a = base_m;
  var e = e0;
  while (e > 0lu) {
    if ((e & 1lu) != 0lu) {
      r = mont_mul64(r, a, m, m_inv);
    }
    a = mont_mul64(a, a, m, m_inv);
    e >>= 1u;
  }
  return r;
}

fn pow_mod64(a0: u64, e0: u64, m: u64) -> u64 {
  if (m == 1lu) { return 0lu; }
  var a = a0 % m;
  var e = e0;
  if (m <= 4294967296lu) {
    var r = 1lu;
    while (e > 0lu) {
      if ((e & 1lu) != 0lu) {
        r = (r * a) % m;
      }
      a = (a * a) % m;
      e >>= 1u;
    }
    return r;
  }
  if ((m & 1lu) != 0lu) {
    let m_inv = mont_inv64(m);
    let r1 = (0lu - m) % m; // 2^64 mod m (Montgomery 1)
    let r2 = mul_mod64(r1, r1, m); // 2^128 mod m
    let base_m = mont_mul64(a, r2, m, m_inv);
    let res_m = pow_mont64(base_m, e, m, m_inv, r1);
    return mont_mul64(res_m, 1lu, m, m_inv);
  }
  var r = 1lu;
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
  if (n <= 4294967296lu) {
    for (var i = 0u; i < 7u; i++) {
      let a = bases[i] % n;
      if (a == 0lu) { continue; }
      var x = pow_mod64(a, d, n);
      if (x == 1lu || x == nm1) { continue; }
      var comp = true;
      for (var r = 1u; r < s; r++) {
        x = (x * x) % n;
        if (x == nm1) { comp = false; break; }
      }
      if (comp) { return false; }
    }
    return true;
  }

  // Share a single Montgomery context across all 7 Miller-Rabin bases (n is odd and > 2^32,
  // so every base in `bases` is strictly less than n and non-zero).
  let m_inv = mont_inv64(n);
  let r1 = (0lu - n) % n;
  let nm1_m = n - r1;
  let r2 = mul_mod64(r1, r1, n);
  for (var i = 0u; i < 7u; i++) {
    let base_m = mont_mul64(bases[i], r2, n, m_inv);
    var x = pow_mont64(base_m, d, n, m_inv, r1);
    if (x == r1 || x == nm1_m) { continue; }
    var comp = true;
    for (var r = 1u; r < s; r++) {
      x = mont_mul64(x, x, n, m_inv);
      if (x == nm1_m) { comp = false; break; }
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
  // k*k fits in u64 iff n < 2^32 (n <= 4294967295); gpu.rs routes n >= 2^32 to CPU u128.
  if (n <= 5lu || n >= 4294967296lu) { return; }
  let k = n - 1lu;
  if ((k & (k - 1lu)) == 0lu) { return; } // skip Fermat numbers 2^(2^j)+1
  let k2 = k * k;
  let d2 = k2 + 1lu;
  if (d2 == 0lu || pow_mod64(2lu, k, d2) != 1lu) { return; }
  let d1 = k2 - 1lu;
  if (d1 == 0lu || pow_mod64(2lu, k, d1) != 1lu) { return; }
  record_hit(n);
}
