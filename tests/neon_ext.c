#include <arm_neon.h>
#include <stdint.h>
uint8x16_t add16(uint8x16_t a, uint8x16_t b) { return vaddq_u8(a, b); }
uint8x8_t add8(uint8x8_t a, uint8x8_t b) { return vadd_u8(a, b); }
uint32x4_t mulf(uint32x4_t a, uint32x4_t b) { return vmulq_u32(a, b); }
float32x4_t fma(float32x4_t a, float32x4_t b, float32x4_t c) { return vfmaq_f32(a, b, c); }
uint8x16_t dup(uint8_t x) { return vdupq_n_u8(x); }
uint32_t lane(uint32x4_t a) { return vgetq_lane_u32(a, 2); }
uint32x4_t load(const uint32_t *p) { return vld1q_u32(p); }
void store(uint32_t *p, uint32x4_t v) { vst1q_u32(p, v); }
uint32x4_t comb(uint32x2_t a, uint32x2_t b) { return vcombine_u32(a, b); }
uint32x2_t lo(uint32x4_t a) { return vget_low_u32(a); }
uint8x16_t rev(uint8x16_t a) { return vrev32q_u8(a); }
uint8x16_t ext(uint8x16_t a, uint8x16_t b) { return vextq_u8(a, b, 3); }
uint8x16_t cmp(uint8x16_t a, uint8x16_t b) { return vceqq_u8(a, b); }
uint32x4_t cvt(float32x4_t a) { return vcvtq_u32_f32(a); }
uint16x8_t widen(uint8x8_t a) { return vmovl_u8(a); }
uint8x8_t narrow(uint16x8_t a) { return vmovn_u16(a); }
uint8x16_t sat(uint8x16_t a, uint8x16_t b) { return vqaddq_u8(a, b); }
uint32x4_t sel(uint32x4_t m, uint32x4_t a, uint32x4_t b) { return vbslq_u32(m, a, b); }
uint32x4_t maxv(uint32x4_t a, uint32x4_t b) { return vmaxq_u32(a, b); }
uint8_t hsum(uint8x16_t a) { return vaddvq_u8(a); }
