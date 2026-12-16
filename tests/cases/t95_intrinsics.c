// x86 SSE intrinsics: set/set1/load/store, arithmetic, compares,
// shuffles, shifts and conversions via <immintrin.h>.
#include <immintrin.h>
#include <stdio.h>

int main(void) {
  float fout[4];
  int iout[4];
  double dout[2];

  __m128 a = _mm_set_ps(1, 2, 3, 4);
  __m128 b = _mm_set1_ps(10.0f);
  _mm_storeu_ps(fout, _mm_add_ps(a, b));
  printf("%.0f %.0f %.0f %.0f\n", fout[0], fout[1], fout[2], fout[3]);

  __m128i ia = _mm_set_epi32(1, 2, 3, 4);
  __m128i ib = _mm_add_epi32(ia, _mm_set1_epi32(100));
  _mm_storeu_si128((__m128i *)iout, ib);
  printf("%d %d %d %d\n", iout[0], iout[1], iout[2], iout[3]);

  __m128 c = _mm_add_ps(_mm_setzero_ps(), _mm_set_ps(1, 1, 1, 1));
  printf("%d\n", _mm_movemask_ps(_mm_cmpeq_ps(c, _mm_set_ps(1, 1, 1, 1))));

  __m128d da = _mm_set_pd(1.5, 2.5);
  _mm_storeu_pd(dout, _mm_mul_pd(da, da));
  printf("%.2f %.2f\n", dout[0], dout[1]);

  __m128i sh = _mm_slli_epi32(ia, 2);
  _mm_storeu_si128((__m128i *)iout, sh);
  printf("%d %d\n", iout[0], iout[3]);
  _mm_storeu_si128((__m128i *)iout, _mm_shuffle_epi32(ia, 0x1B));
  printf("%d %d\n", iout[0], iout[3]);

  __m128 cv = _mm_set_ps(4, 3, 2, 1);
  printf("%.1f\n", (double)_mm_cvtss_f32(cv));

  float fin[4] = {1, 2, 3, 4};
  _mm_storeu_ps(fout, _mm_shuffle_ps(_mm_loadu_ps(fin), _mm_loadu_ps(fin), 0x1B));
  printf("%.0f %.0f %.0f %.0f\n", fout[0], fout[1], fout[2], fout[3]);

  __m128 sq = _mm_sqrt_ps(_mm_set_ps(16, 9, 4, 1));
  _mm_storeu_ps(fout, sq);
  printf("%.0f %.0f %d\n", fout[0], fout[3], _mm_cvttss_si32(sq));

  __m128 ss = _mm_add_ss(_mm_setzero_ps(), _mm_set_ss(2.5f));
  printf("%.1f\n", (double)_mm_cvtss_f32(ss));

  _mm_pause();
  printf("done\n");
  return 0;
}
