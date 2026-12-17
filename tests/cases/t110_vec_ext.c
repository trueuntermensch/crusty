// Vector extensions: AVX/AVX2/FMA/AVX-512, AES/SHA/BMI/CRC and inline asm "A".
#include <immintrin.h>
#include <stdint.h>
#include <stdio.h>

#if defined(__GNUC__) && !defined(__clang__) && defined(__x86_64__)
#pragma GCC target("avx,avx2,fma,aes,sha,bmi,bmi2,lzcnt,popcnt,sse4.1")
#endif

typedef union { __m128i v; uint32_t w[4]; } U128;

static void pr128(const char *n, __m128i r) {
  U128 u;
  u.v = r;
  printf("%s %08x %08x %08x %08x\n", n, u.w[0], u.w[1], u.w[2], u.w[3]);
}

static __m128i mk(uint32_t a, uint32_t b, uint32_t c, uint32_t d) {
  return _mm_set_epi32(d, c, b, a);
}

// Compiled (not called) to cover the AVX-512 lowering on hosts without it.
static void __attribute__((target("avx512f"))) touch_avx512(float *p, int *q) {
  __m512 v = _mm512_loadu_ps(p);
  v = _mm512_add_ps(v, _mm512_set1_ps(1.5f));
  v = _mm512_mul_ps(v, _mm512_set1_ps(2.0f));
  v = _mm512_fmadd_ps(v, _mm512_set1_ps(0.5f), _mm512_set1_ps(1.0f));
  _mm512_storeu_ps(p, v);
  __m512i vi = _mm512_loadu_si512((void *)q);
  vi = _mm512_add_epi32(vi, _mm512_set1_epi32(3));
  _mm512_storeu_si512((void *)q, vi);
}

static void __attribute__((target("sha,sse4.1"))) touch_sha(__m128i *p) {
  __m128i a = _mm_sha256msg1_epu32(_mm_loadu_si128(p), _mm_set1_epi32(1));
  _mm_storeu_si128(p, a);
}

int main(void) {
  int out[16];
  float fout[16];

  __m256 a = _mm256_set_ps(8, 7, 6, 5, 4, 3, 2, 1);
  __m256 b = _mm256_set1_ps(2.0f);
  _mm256_storeu_ps(fout, _mm256_add_ps(a, b));
  printf("avx %.0f %.0f %.0f %.0f\n", fout[0], fout[3], fout[4], fout[7]);
  _mm256_storeu_ps(fout, _mm256_sub_ps(a, b));
  printf("sub %.0f %.0f\n", fout[1], fout[6]);

  __m256i ia = _mm256_set_epi32(8, 7, 6, 5, 4, 3, 2, 1);
  __m256i ib = _mm256_mullo_epi32(ia, _mm256_set1_epi32(3));
  _mm256_storeu_si256((__m256i *)out, ib);
  printf("avx2 %d %d %d %d\n", out[0], out[2], out[5], out[7]);
  __m256i ic = _mm256_max_epi32(ia, _mm256_set1_epi32(5));
  _mm256_storeu_si256((__m256i *)out, ic);
  printf("max %d %d %d %d\n", out[0], out[3], out[4], out[7]);
  __m256i sh = _mm256_shuffle_epi32(ia, 0x1b);
  _mm256_storeu_si256((__m256i *)out, sh);
  printf("shuf %d %d %d %d\n", out[0], out[1], out[4], out[7]);

  __m256 fa = _mm256_set_ps(8, 7, 6, 5, 4, 3, 2, 1);
  __m256 fb = _mm256_set1_ps(2.0f);
  __m256 fc = _mm256_set1_ps(0.5f);
  _mm256_storeu_ps(fout, _mm256_fmadd_ps(fa, fb, fc));
  printf("fma %.1f %.1f %.1f\n", fout[0], fout[4], fout[7]);
  _mm256_storeu_ps(fout, _mm256_fmsub_ps(fa, fb, fc));
  printf("fmsub %.1f %.1f\n", fout[0], fout[7]);

  printf("cmp %d\n",
         _mm256_movemask_ps(_mm256_cmp_ps(
             a, _mm256_set_ps(8, 7, 6, 5, 4, 3, 2, 1), _CMP_EQ_OQ)));
  printf("cmp2 %d\n",
         _mm256_movemask_ps(_mm256_cmp_ps(
             a, _mm256_set1_ps(4.0f), _CMP_GT_OQ)));

  __m128i x = mk(0x11111111, 0x22222222, 0x33333333, 0x44444444);
  __m128i k = mk(0x55555555, 0x66666666, 0x77777777, 0x88888888);
  __m128i z = mk(0, 0, 0, 0);
  pr128("aesenc", _mm_aesenc_si128(x, k));
  pr128("aesenclast", _mm_aesenclast_si128(x, k));
  pr128("aesdec", _mm_aesdec_si128(x, k));
  pr128("aesdeclast", _mm_aesdeclast_si128(x, k));
  pr128("aesimc", _mm_aesimc_si128(x));
  pr128("aeskeygen", _mm_aeskeygenassist_si128(x, 0x1b));

  __m128i a2 = mk(0xdeadbeef, 0x01234567, 0x89abcdef, 0xfedcba98);
  __m128i b2 = mk(0x13579bdf, 0x2468ace0, 0x0f0f0f0f, 0xf0f0f0f0);
  pr128("sha256msg1", _mm_sha256msg1_epu32(x, k));
  pr128("sha256msg2", _mm_sha256msg2_epu32(x, k));
  pr128("sha256rnds2", _mm_sha256rnds2_epu32(a2, b2, k));
  pr128("sha1msg1", _mm_sha1msg1_epu32(x, k));
  pr128("sha1msg2", _mm_sha1msg2_epu32(x, k));
  pr128("sha1nexte", _mm_sha1nexte_epu32(x, k));
  pr128("sha1rnds4_0", _mm_sha1rnds4_epu32(a2, b2, 0));
  pr128("sha1rnds4_1", _mm_sha1rnds4_epu32(a2, b2, 1));
  pr128("sha1rnds4_2", _mm_sha1rnds4_epu32(a2, b2, 2));
  pr128("sha1rnds4_3", _mm_sha1rnds4_epu32(a2, b2, 3));
  pr128("sha1z_b", _mm_sha1msg2_epu32(z, b2));
  pr128("sha256z", _mm_sha256rnds2_epu32(z, z, z));

  uint32_t v = 0x00a5f0c3u;
  printf("bmi1 %x %x %x %x\n", _andn_u32(0xff00ff00u, 0x0ff00ff0u),
         _bextr_u32(0x12345678u, 4, 8), _bzhi_u32(0xffffffffu, 13),
         _blsi_u32(0x0000a000u));
  printf("bmi2 %x %x %x %x\n", _blsmsk_u32(0x0000a000u),
         _blsr_u32(0x0000a000u), _pdep_u32(0x1234u, 0x0f0f0f0fu),
         _pext_u32(0xabcd1234u, 0x0f0f0f0fu));
  printf("bmi3 %u %u %u %08x %08x\n", _tzcnt_u32(0), _tzcnt_u32(v),
         _lzcnt_u32(v), (unsigned)_tzcnt_u64(0), (unsigned)_lzcnt_u32(0));
  unsigned long long mulhi64;
  unsigned long long mullo64 =
      _mulx_u64(0x123456789abcdef0ull, 0xfedcba9876543210ull, &mulhi64);
  printf("mulx64 %016llx %016llx\n", mulhi64, mullo64);

  uint32_t crc = 0xffffffffu;
  crc = _mm_crc32_u8(crc, 0x12);
  crc = _mm_crc32_u16(crc, 0x3456);
  crc = _mm_crc32_u32(crc, 0x789abcdef0u);
  crc = _mm_crc32_u8(crc, 0x5a);
  unsigned long long crc64 = 0xffffffffffffffffull;
  crc64 = _mm_crc32_u64(crc64, 0x0123456789abcdefull);
  printf("crc %08x %08llx\n", crc, (unsigned long long)crc64);

  unsigned __int128 q;
  __asm__("movq $1, %%rax\n\tmovq $2, %%rdx" : "=A"(q));
  printf("Aout %llx %llx\n", (unsigned long long)(q >> 64),
         (unsigned long long)q);
  unsigned __int128 in =
      ((unsigned __int128)0x1111222233334444ULL << 64) | 0x5555666677778888ULL;
  unsigned __int128 r;
  __asm__("addq %1, %%rax\n\tadcq %2, %%rdx\n\tmovq %%rax, %0"
          : "=A"(r) : "A"(in), "r"(7ULL));
  printf("Aadd %llx %llx\n", (unsigned long long)(r >> 64),
         (unsigned long long)r);
  unsigned __int128 io = ((unsigned __int128)3 << 64) | 9;
  __asm__("addq $1, %%rax\n\tadcq $0, %%rdx" : "+A"(io) : : "cc");
  printf("Ainout %llx %llx\n", (unsigned long long)(io >> 64),
         (unsigned long long)io);
  return 0;
}
