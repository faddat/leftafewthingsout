// Native Android OpenGL ES 3.1 Compute Shader GPU Module (Kotlin) for LeftAFewThingsOut Mobile
// Runs headless EGL pbuffer + GLES 3.1 compute shaders on Snapdragon Adreno, ARM Mali, and Google Tensor GPUs!
package com.faddat.leftafewthingsout

import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.GLES31
import com.facebook.react.bridge.Arguments
import com.facebook.react.bridge.Promise
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.bridge.ReactContextBaseJavaModule
import com.facebook.react.bridge.ReactMethod
import java.nio.ByteBuffer
import java.nio.ByteOrder

class AndroidGpuHunterModule(reactContext: ReactApplicationContext) :
    ReactContextBaseJavaModule(reactContext) {

    override fun getName(): String = "AndroidGpuHunterModule"

    // GLSL ES 3.10 Compute Shader using exact 64-bit uvec2 (lo, hi) arithmetic (100% Android GPU portable!)
    private val computeShaderSrc = """
        #version 310 es
        layout(local_size_x = 128, local_size_y = 1, local_size_z = 1) in;
        layout(std430, binding = 0) buffer HitBuf { uvec2 hits[64]; };
        layout(std430, binding = 1) buffer CntBuf { uint hitCount; };
        uniform uvec2 uStart;
        uniform uint uCount;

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
            uvec2 rem = uvec2(0u, 0u);
            for (int i = 63; i >= 0; --i) {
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
        bool is_prime_mr64(uvec2 n) {
            if ((n.x & 1u) == 0u) return false;
            if (((n.x % 3u) + (n.y % 3u)) % 3u == 0u) return false;
            if (((n.x % 5u) + (n.y % 5u)) % 5u == 0u) return false;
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
            uint step = ((n.x & 1u) != 0u) ? 2u : 1u;
            uint st = ((n.x & 1u) != 0u) ? 2u : 1u;
            for (uint k = st; k <= 128u; k += step) {
                // n*k + 1 via repeated addmod-free shift-add (n < 2^56)
                uvec2 prod = uvec2(0u, 0u);
                uvec2 a = n;
                uint b = k;
                while (b > 0u) {
                    if ((b & 1u) != 0u) prod = u64_add(prod, a);
                    a = u64_shl1(a);
                    b >>= 1u;
                }
                if (is_prime_mr64(u64_add(prod, uvec2(1u, 0u)))) return;
            }
            uint idx = atomicAdd(hitCount, 1u);
            if (idx < 64u) hits[idx] = n;
        }
    """.trimIndent()

    @ReactMethod
    fun getDeviceName(promise: Promise) {
        try {
            val dpy = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
            val vers = IntArray(2)
            EGL14.eglInitialize(dpy, vers, 0, vers, 1)
            val cfgAttr = intArrayOf(EGL14.EGL_RENDERABLE_TYPE, 0x0040 /* EGL_OPENGL_ES3_BIT */, EGL14.EGL_NONE)
            val cfgs = arrayOfNulls<EGLConfig>(1)
            val nCfg = IntArray(1)
            EGL14.eglChooseConfig(dpy, cfgAttr, 0, cfgs, 0, 1, nCfg, 0)
            val ctxAttr = intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 3, EGL14.EGL_NONE)
            val ctx = EGL14.eglCreateContext(dpy, cfgs[0], EGL14.EGL_NO_CONTEXT, ctxAttr, 0)
            val pbufAttr = intArrayOf(EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE)
            val surf = EGL14.eglCreatePbufferSurface(dpy, cfgs[0], pbufAttr, 0)
            EGL14.eglMakeCurrent(dpy, surf, surf, ctx)
            val renderer = GLES31.glGetString(GLES31.GL_RENDERER) ?: "Android GLES 3.1 GPU"
            EGL14.eglMakeCurrent(dpy, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
            EGL14.eglDestroySurface(dpy, surf)
            EGL14.eglDestroyContext(dpy, ctx)
            promise.resolve(renderer)
        } catch (e: Exception) {
            promise.reject("GLES_ERR", e.message, e)
        }
    }

    @ReactMethod
    fun dispatchBatch(startA000215: String, startA085053: String, batchSize: Int, promise: Promise) {
        val t0 = System.currentTimeMillis()
        try {
            val dpy = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
            val vers = IntArray(2)
            EGL14.eglInitialize(dpy, vers, 0, vers, 1)
            val cfgAttr = intArrayOf(EGL14.EGL_RENDERABLE_TYPE, 0x0040, EGL14.EGL_NONE)
            val cfgs = arrayOfNulls<EGLConfig>(1)
            val nCfg = IntArray(1)
            EGL14.eglChooseConfig(dpy, cfgAttr, 0, cfgs, 0, 1, nCfg, 0)
            val ctx = EGL14.eglCreateContext(dpy, cfgs[0], EGL14.EGL_NO_CONTEXT, intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 3, EGL14.EGL_NONE), 0)
            val surf = EGL14.eglCreatePbufferSurface(dpy, cfgs[0], intArrayOf(EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE), 0)
            EGL14.eglMakeCurrent(dpy, surf, surf, ctx)

            val cs = GLES31.glCreateShader(GLES31.GL_COMPUTE_SHADER)
            GLES31.glShaderSource(cs, computeShaderSrc)
            GLES31.glCompileShader(cs)
            val prog = GLES31.glCreateProgram()
            GLES31.glAttachShader(prog, cs)
            GLES31.glLinkProgram(prog)
            GLES31.glUseProgram(prog)

            val ssbo = IntArray(2)
            GLES31.glGenBuffers(2, ssbo, 0)
            GLES31.glBindBufferBase(GLES31.GL_SHADER_STORAGE_BUFFER, 0, ssbo[0])
            GLES31.glBufferData(GLES31.GL_SHADER_STORAGE_BUFFER, 64 * 8, null, GLES31.GL_DYNAMIC_READ)
            val zero = ByteBuffer.allocateDirect(4).order(ByteOrder.nativeOrder()).apply { putInt(0); rewind() }
            GLES31.glBindBufferBase(GLES31.GL_SHADER_STORAGE_BUFFER, 1, ssbo[1])
            GLES31.glBufferData(GLES31.GL_SHADER_STORAGE_BUFFER, 4, zero, GLES31.GL_DYNAMIC_READ)

            val startVal = startA085053.toULongOrNull() ?: 50_000_000_000UL
            val uStartLoc = GLES31.glGetUniformLocation(prog, "uStart")
            val uCountLoc = GLES31.glGetUniformLocation(prog, "uCount")
            GLES31.glUniform2ui(uStartLoc, (startVal and 0xFFFFFFFFUL).toInt(), (startVal shr 32).toInt())
            GLES31.glUniform1ui(uCountLoc, batchSize)

            val groups = (batchSize + 127) / 128
            GLES31.glDispatchCompute(groups, 1, 1)
            GLES31.glMemoryBarrier(GLES31.GL_SHADER_STORAGE_BARRIER_BIT)
            GLES31.glFinish()

            val a085Hits = Arguments.createArray()
            GLES31.glBindBuffer(GLES31.GL_SHADER_STORAGE_BUFFER, ssbo[1])
            val cntMap = GLES31.glMapBufferRange(GLES31.GL_SHADER_STORAGE_BUFFER, 0, 4, GLES31.GL_MAP_READ_BIT) as? ByteBuffer
            val cnt = (cntMap?.order(ByteOrder.nativeOrder())?.int ?: 0).coerceIn(0, 64)
            GLES31.glUnmapBuffer(GLES31.GL_SHADER_STORAGE_BUFFER)
            if (cnt > 0) {
                GLES31.glBindBuffer(GLES31.GL_SHADER_STORAGE_BUFFER, ssbo[0])
                val hitMap = GLES31.glMapBufferRange(GLES31.GL_SHADER_STORAGE_BUFFER, 0, cnt * 8, GLES31.GL_MAP_READ_BIT) as? ByteBuffer
                hitMap?.order(ByteOrder.nativeOrder())
                for (i in 0 until cnt) {
                    val lo = (hitMap?.int ?: 0).toUInt().toULong()
                    val hi = (hitMap?.int ?: 0).toUInt().toULong()
                    a085Hits.pushString(((hi shl 32) or lo).toString())
                }
                GLES31.glUnmapBuffer(GLES31.GL_SHADER_STORAGE_BUFFER)
            }

            GLES31.glDeleteBuffers(2, ssbo, 0)
            GLES31.glDeleteProgram(prog)
            GLES31.glDeleteShader(cs)
            EGL14.eglMakeCurrent(dpy, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
            EGL14.eglDestroySurface(dpy, surf)
            EGL14.eglDestroyContext(dpy, ctx)

            val res = Arguments.createMap().apply {
                putArray("a000215Hits", Arguments.createArray())
                putArray("a085053Hits", a085Hits)
                putInt("elapsedMs", (System.currentTimeMillis() - t0).toInt().coerceAtLeast(1))
            }
            promise.resolve(res)
        } catch (e: Exception) {
            promise.reject("GLES_DISPATCH_ERR", e.message, e)
        }
    }
}
