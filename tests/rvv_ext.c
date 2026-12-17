#include <riscv_vector.h>
#include <stdint.h>
void vadd_arr(int32_t *dst, const int32_t *a, const int32_t *b, int n) {
  for (int i = 0; i < n; ) {
    size_t vl = __riscv_vsetvl_e32m1(n - i);
    vint32m1_t va = __riscv_vle32_v_i32m1(a + i, vl);
    vint32m1_t vb = __riscv_vle32_v_i32m1(b + i, vl);
    vint32m1_t vc = __riscv_vadd_vv_i32m1(va, vb, vl);
    __riscv_vse32_v_i32m1(dst + i, vc, vl);
    i += vl;
  }
}
vint32m1_t bcast(int32_t x, size_t vl) { return __riscv_vmv_v_x_i32m1(x, vl); }
vint32m1_t arith(vint32m1_t a, int32_t s, size_t vl) {
  a = __riscv_vadd_vx_i32m1(a, s, vl);
  a = __riscv_vmul_vx_i32m1(a, 3, vl);
  a = __riscv_vand_vv_i32m1(a, __riscv_vmv_v_x_i32m1(255, vl), vl);
  return a;
}
vfloat32m1_t fma(vfloat32m1_t a, vfloat32m1_t b, vfloat32m1_t c, size_t vl) {
  return __riscv_vfmacc_vv_f32m1(a, b, c, vl);
}
int sum(int32_t *p, int n) {
  size_t vl = __riscv_vsetvl_e32m1(4);
  vint32m1_t v = __riscv_vle32_v_i32m1(p, vl);
  vint32m1_t init = __riscv_vmv_v_x_i32m1(0, vl);
  vint32m1_t r = __riscv_vredsum_vs_i32m1(v, init, vl);
  return __riscv_vmv_x_s_i32m1_i32(r);
}
