// Native Android OpenGL ES 3.1 Compute Shader GPU Module v3 (Kotlin) for LeftAFewThingsOut Mobile
// Optimization Pass #2:
//   - Fixed 2^32 mod 13 folded prefilter constant (9u) & expanded 32-bit folded prefilter to 11 primes (3..37)!
//   - Eliminated inner binary multiply loop in oeis-a085053 -> O(1) incremental u64_add(cand, stepN).
//   - Leading-zero skip (findMSB) in u64_mod cuts restoring-division iterations 2x-4x.
//   - Dual cached GLES 3.1 compute programs (oeis-a000215 + oeis-a085053) + shader compile/link validation.
package com.faddat.leftafewthingsout

import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLContext
import android.opengl.EGLDisplay
import android.opengl.EGLSurface
import android.opengl.GLES31
import com.facebook.react.bridge.Arguments
import com.facebook.react.bridge.Promise
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.bridge.ReactContextBaseJavaModule
import com.facebook.react.bridge.ReactMethod
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.Executors

class AndroidGpuHunterModule(reactContext: ReactApplicationContext) :
    ReactContextBaseJavaModule(reactContext) {

    override fun getName(): String = "AndroidGpuHunterModule"

    // Dedicated single thread keeps EGL context bound persistently across all dispatches!
    private val gpuExec = Executors.newSingleThreadExecutor()
    private var initialized = false
    private var eglDpy: EGLDisplay = EGL14.EGL_NO_DISPLAY
    private var eglCtx: EGLContext = EGL14.EGL_NO_CONTEXT
    private var eglSurf: EGLSurface = EGL14.EGL_NO_SURFACE
    private var programA085 = 0
    private var programA215 = 0
    private var ssboHits = 0
    private var ssboCnt = 0
    private var uStart085Loc = -1
    private var uCount085Loc = -1
    private var uStart215Loc = -1
    private var uCount215Loc = -1
    private var cachedRenderer = "Android GLES 3.1 GPU"
    private val zeroBuf: ByteBuffer = ByteBuffer.allocateDirect(4).order(ByteOrder.nativeOrder()).apply { putInt(0); rewind() }

    private val commonMathGlsl = """
        uvec2 u64_add(uvec2 a, uvec2 b) {
            uint lo = a.x + b.x;
            return uvec2(lo, a.y + b.y + (lo < a.x ? 1u : 0u));
        }
        uvec2 u64_sub(uvec2 a, uvec2 b) {
            return uvec2(a.x - b.x, a.y - b.y - (a.x < b.x ? 1u : 0u));
        }
        bool u64_ge(uvec2 a, uvec2 b) {
            return (a.y > b.y) || (a.y == b.y && a.x >= b.x);
        }
        uvec2 u64_shl1(uvec2 a) { return uvec2(a.x << 1u, (a.y << 1u) | (a.x >> 31u)); }
        uvec2 u64_shr1(uvec2 a) { return uvec2((a.x >> 1u) | (a.y << 31u), a.y >> 1u); }
        uvec2 u64_mod(uvec2 a, uvec2 m) {
            if (!u64_ge(a, m)) return a;
            int topBit = (a.y != 0u) ? (32 + findMSB(a.y)) : findMSB(a.x);
            uvec2 rem = uvec2(0u, 0u);
            for (int i = topBit; i >= 0; --i) {
                rem = u64_shl1(rem);
                uint bit = (i >= 32) ? ((a.y >> uint(i - 32)) & 1u) : ((a.x >> uint(i)) & 1u);
                rem.x |= bit;
                if (u64_ge(rem, m)) rem = u64_sub(rem, m);
            }
            return rem;
        }
        uvec2 u64_addmod(uvec2 a, uvec2 b, uvec2 m) {
            uvec2 d = u64_sub(m, a);
            return u64_ge(b, d) ? u64_sub(b, d) : u64_add(a, b);
        }
        uvec2 u64_mulmod(uvec2 a, uvec2 b, uvec2 m) {
            uvec2 res = uvec2(0u, 0u);
            a = u64_mod(a, m);
            while ((b.x | b.y) != 0u) {
                if ((b.x & 1u) != 0u) res = u64_addmod(res, a, m);
                a = u64_addmod(a, a, m);
                b = u64_shr1(b);
            }
            return res;
        }
        uvec2 u64_powmod(uvec2 base, uvec2 exp, uvec2 m) {
            uvec2 r = u64_mod(uvec2(1u, 0u), m);
            base = u64_mod(base, m);
            while ((exp.x | exp.y) != 0u) {
                if ((exp.x & 1u) != 0u) r = u64_mulmod(r, base, m);
                base = u64_mulmod(base, base, m);
                exp = u64_shr1(exp);
            }
            return r;
        }
    """.trimIndent()

    private val shaderA085Src = """
        #version 310 es
        layout(local_size_x = 128, local_size_y = 1, local_size_z = 1) in;
        layout(std430, binding = 0) buffer HitBuf { uvec2 hits[64]; };
        layout(std430, binding = 1) buffer CntBuf { uint hitCount; };
        uniform uvec2 uStart;
        uniform uint uCount;
        $commonMathGlsl
        // Verified 2^32 mod p constants: 3->1, 5->1, 7->4, 11->4, 13->9, 17->1, 19->6, 23->12, 29->16, 31->4, 37->7
        bool is_prime_mr64(uvec2 n) {
            if ((n.x & 1u) == 0u) return false;
            if (((n.x % 3u)  + (n.y % 3u))         % 3u  == 0u) return false;
            if (((n.x % 5u)  + (n.y % 5u))         % 5u  == 0u) return false;
            if (((n.x % 7u)  + ((n.y % 7u)  * 4u)) % 7u  == 0u) return false;
            if (((n.x % 11u) + ((n.y % 11u) * 4u)) % 11u == 0u) return false;
            if (((n.x % 13u) + ((n.y % 13u) * 9u)) % 13u == 0u) return false;
            if (((n.x % 17u) + (n.y % 17u))        % 17u == 0u) return false;
            if (((n.x % 19u) + ((n.y % 19u) * 6u)) % 19u == 0u) return false;
            if (((n.x % 23u) + ((n.y % 23u) * 12u)) % 23u == 0u) return false;
            if (((n.x % 29u) + ((n.y % 29u) * 16u)) % 29u == 0u) return false;
            if (((n.x % 31u) + ((n.y % 31u) * 4u))  % 31u == 0u) return false;
            if (((n.x % 37u) + ((n.y % 37u) * 7u))  % 37u == 0u) return false;
            uvec2 nm1 = u64_sub(n, uvec2(1u, 0u));
            uvec2 d = nm1;
            uint s = 0u;
            while ((d.x & 1u) == 0u) { d = u64_shr1(d); s++; }
            uint bases[3] = uint[3](2u, 325u, 9375u);
            for (int i = 0; i < 3; ++i) {
                uvec2 a = u64_mod(uvec2(bases[i], 0u), n);
                if ((a.x | a.y) == 0u) continue;
                uvec2 x = u64_powmod(a, d, n);
                if ((x == uvec2(1u, 0u)) || (x == nm1)) continue;
                bool comp = true;
                for (uint r = 1u; r < s; ++r) {
                    x = u64_mulmod(x, x, n);
                    if (x == nm1) { comp = false; break; }
                }
                if (comp) return false;
            }
            return true;
        }
        void main() {
            uint gid = gl_GlobalInvocationID.x;
            if (gid >= uCount) return;
            uvec2 n = u64_add(uStart, uvec2(gid, 0u));
            bool oddN = ((n.x & 1u) != 0u);
            uint step = oddN ? 2u : 1u;
            uint st = oddN ? 2u : 1u;
            uvec2 stepN = oddN ? u64_shl1(n) : n;
            uvec2 cand = u64_add(oddN ? stepN : n, uvec2(1u, 0u));
            for (uint k = st; k <= 128u; k += step) {
                if (is_prime_mr64(cand)) return;
                cand = u64_add(cand, stepN);
            }
            uint idx = atomicAdd(hitCount, 1u);
            if (idx < 64u) hits[idx] = n;
        }
    """.trimIndent()

    private val shaderA215Src = """
        #version 310 es
        layout(local_size_x = 128, local_size_y = 1, local_size_z = 1) in;
        layout(std430, binding = 0) buffer HitBuf { uvec2 hits[64]; };
        layout(std430, binding = 1) buffer CntBuf { uint hitCount; };
        uniform uvec2 uStart;
        uniform uint uCount;
        $commonMathGlsl
        void main() {
            uint gid = gl_GlobalInvocationID.x;
            if (gid >= uCount) return;
            // Odd n = uStart + 2 * gid; skip Fermat numbers where k = n - 1 is a power of 2
            uvec2 n = u64_add(uStart, uvec2(gid << 1u, gid >> 31u));
            uvec2 k = u64_sub(n, uvec2(1u, 0u));
            if (k.y != 0u) return; // k^2 fits in 64 bits iff k < 2^32
            if ((k.x & (k.x - 1u)) == 0u) return;
            uint lo, hi;
            umulExtended(k.x, k.x, hi, lo);
            uvec2 k2 = uvec2(lo, hi);
            uvec2 d2 = u64_add(k2, uvec2(1u, 0u));
            if ((d2.x | d2.y) == 0u || u64_powmod(uvec2(2u, 0u), k, d2) != uvec2(1u, 0u)) return;
            uvec2 d1 = u64_sub(k2, uvec2(1u, 0u));
            if ((d1.x | d1.y) == 0u || u64_powmod(uvec2(2u, 0u), k, d1) != uvec2(1u, 0u)) return;
            uint idx = atomicAdd(hitCount, 1u);
            if (idx < 64u) hits[idx] = n;
        }
    """.trimIndent()

    private fun buildProgram(src: String): Int {
        val cs = GLES31.glCreateShader(GLES31.GL_COMPUTE_SHADER)
        GLES31.glShaderSource(cs, src)
        GLES31.glCompileShader(cs)
        val compiled = IntArray(1)
        GLES31.glGetShaderiv(cs, GLES31.GL_COMPILE_STATUS, compiled, 0)
        if (compiled[0] == 0) {
            val log = GLES31.glGetShaderInfoLog(cs)
            GLES31.glDeleteShader(cs)
            throw RuntimeException("GLES compute shader compile failed: $log")
        }
        val prog = GLES31.glCreateProgram()
        GLES31.glAttachShader(prog, cs)
        GLES31.glLinkProgram(prog)
        GLES31.glDeleteShader(cs)
        val linked = IntArray(1)
        GLES31.glGetProgramiv(prog, GLES31.GL_LINK_STATUS, linked, 0)
        if (linked[0] == 0) {
            val log = GLES31.glGetProgramInfoLog(prog)
            GLES31.glDeleteProgram(prog)
            throw RuntimeException("GLES compute program link failed: $log")
        }
        return prog
    }

    private fun ensureInitialized() {
        if (initialized) return
        eglDpy = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
        val vers = IntArray(2)
        EGL14.eglInitialize(eglDpy, vers, 0, vers, 1)
        val cfgAttr = intArrayOf(EGL14.EGL_RENDERABLE_TYPE, 0x0040, EGL14.EGL_NONE)
        val cfgs = arrayOfNulls<EGLConfig>(1)
        val nCfg = IntArray(1)
        EGL14.eglChooseConfig(eglDpy, cfgAttr, 0, cfgs, 0, 1, nCfg, 0)
        eglCtx = EGL14.eglCreateContext(
            eglDpy, cfgs[0], EGL14.EGL_NO_CONTEXT,
            intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 3, EGL14.EGL_NONE), 0
        )
        eglSurf = EGL14.eglCreatePbufferSurface(
            eglDpy, cfgs[0],
            intArrayOf(EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE), 0
        )
        EGL14.eglMakeCurrent(eglDpy, eglSurf, eglSurf, eglCtx)
        cachedRenderer = GLES31.glGetString(GLES31.GL_RENDERER) ?: "Android GLES 3.1 GPU"

        programA085 = buildProgram(shaderA085Src)
        programA215 = buildProgram(shaderA215Src)

        val ssbo = IntArray(2)
        GLES31.glGenBuffers(2, ssbo, 0)
        ssboHits = ssbo[0]
        ssboCnt = ssbo[1]
        GLES31.glBindBufferBase(GLES31.GL_SHADER_STORAGE_BUFFER, 0, ssboHits)
        GLES31.glBufferData(GLES31.GL_SHADER_STORAGE_BUFFER, 64 * 8, null, GLES31.GL_DYNAMIC_READ)
        GLES31.glBindBufferBase(GLES31.GL_SHADER_STORAGE_BUFFER, 1, ssboCnt)
        GLES31.glBufferData(GLES31.GL_SHADER_STORAGE_BUFFER, 4, zeroBuf, GLES31.GL_DYNAMIC_READ)

        uStart085Loc = GLES31.glGetUniformLocation(programA085, "uStart")
        uCount085Loc = GLES31.glGetUniformLocation(programA085, "uCount")
        uStart215Loc = GLES31.glGetUniformLocation(programA215, "uStart")
        uCount215Loc = GLES31.glGetUniformLocation(programA215, "uCount")
        initialized = true
    }

    private fun runProgram(programId: Int, startLoc: Int, countLoc: Int, startVal: ULong, batchSize: Int) =
        Arguments.createArray().also { out ->
            GLES31.glUseProgram(programId)
            zeroBuf.rewind()
            GLES31.glBindBuffer(GLES31.GL_SHADER_STORAGE_BUFFER, ssboCnt)
            GLES31.glBufferSubData(GLES31.GL_SHADER_STORAGE_BUFFER, 0, 4, zeroBuf)

            GLES31.glUniform2ui(startLoc, (startVal and 0xFFFFFFFFUL).toInt(), (startVal shr 32).toInt())
            GLES31.glUniform1ui(countLoc, batchSize)

            val groups = (batchSize + 127) / 128
            GLES31.glDispatchCompute(groups, 1, 1)
            GLES31.glMemoryBarrier(GLES31.GL_SHADER_STORAGE_BARRIER_BIT)
            GLES31.glFinish()

            GLES31.glBindBuffer(GLES31.GL_SHADER_STORAGE_BUFFER, ssboCnt)
            val cntMap = GLES31.glMapBufferRange(GLES31.GL_SHADER_STORAGE_BUFFER, 0, 4, GLES31.GL_MAP_READ_BIT) as? ByteBuffer
            val cnt = (cntMap?.order(ByteOrder.nativeOrder())?.int ?: 0).coerceIn(0, 64)
            GLES31.glUnmapBuffer(GLES31.GL_SHADER_STORAGE_BUFFER)

            if (cnt > 0) {
                GLES31.glBindBuffer(GLES31.GL_SHADER_STORAGE_BUFFER, ssboHits)
                val hitMap = GLES31.glMapBufferRange(GLES31.GL_SHADER_STORAGE_BUFFER, 0, cnt * 8, GLES31.GL_MAP_READ_BIT) as? ByteBuffer
                hitMap?.order(ByteOrder.nativeOrder())
                for (i in 0 until cnt) {
                    val lo = (hitMap?.int ?: 0).toUInt().toULong()
                    val hi = (hitMap?.int ?: 0).toUInt().toULong()
                    out.pushString(((hi shl 32) or lo).toString())
                }
                GLES31.glUnmapBuffer(GLES31.GL_SHADER_STORAGE_BUFFER)
            }
        }

    @ReactMethod
    fun getDeviceName(promise: Promise) {
        gpuExec.execute {
            try {
                ensureInitialized()
                promise.resolve(cachedRenderer)
            } catch (e: Exception) {
                promise.reject("GLES_ERR", e.message, e)
            }
        }
    }

    @ReactMethod
    fun dispatchBatch(startA000215: String, startA085053: String, batchSize: Int, promise: Promise) {
        gpuExec.execute {
            val t0 = System.currentTimeMillis()
            try {
                ensureInitialized()
                val start215 = (startA000215.toULongOrNull() ?: 50_000_001UL) or 1UL
                val start085 = startA085053.toULongOrNull() ?: 50_000_000_000UL
                val a215Hits = if (start215 < 4_294_000_000UL) {
                    runProgram(programA215, uStart215Loc, uCount215Loc, start215, batchSize)
                } else {
                    Arguments.createArray()
                }
                val a085Hits = runProgram(programA085, uStart085Loc, uCount085Loc, start085, batchSize)

                val res = Arguments.createMap().apply {
                    putArray("a000215Hits", a215Hits)
                    putArray("a085053Hits", a085Hits)
                    putInt("elapsedMs", (System.currentTimeMillis() - t0).toInt().coerceAtLeast(1))
                }
                promise.resolve(res)
            } catch (e: Exception) {
                promise.reject("GLES_DISPATCH_ERR", e.message, e)
            }
        }
    }

    override fun invalidate() {
        gpuExec.execute {
            if (initialized) {
                GLES31.glDeleteBuffers(2, intArrayOf(ssboHits, ssboCnt), 0)
                if (programA085 != 0) GLES31.glDeleteProgram(programA085)
                if (programA215 != 0) GLES31.glDeleteProgram(programA215)
                EGL14.eglMakeCurrent(eglDpy, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
                EGL14.eglDestroySurface(eglDpy, eglSurf)
                EGL14.eglDestroyContext(eglDpy, eglCtx)
                EGL14.eglTerminate(eglDpy)
                initialized = false
            }
        }
        gpuExec.shutdown()
        super.invalidate()
    }
}
