//! Self-contained runtime helpers for `-fsanitize=undefined`,
//! `-fstack-protector*`, and `--coverage`.

pub const UBSAN_RT_C: &str = r#"
void abort(void);
int fprintf(void *stream, const char *fmt, ...);
extern void *stderr;

__attribute__((weak)) void __crusty_ubsan_abort(const char *msg) {
    fprintf(stderr, "crusty UBSan: %s\n", msg);
    abort();
}
"#;

pub const STACK_CHK_RT_C: &str = r#"
void abort(void);
int fprintf(void *stream, const char *fmt, ...);
extern void *stderr;

__attribute__((weak)) unsigned long __stack_chk_guard = 0x595e9fbd94fda766UL;

__attribute__((weak)) void __stack_chk_fail(void) {
    fprintf(stderr, "*** stack smashing detected ***: terminated\n");
    abort();
}
"#;

pub const COV_RT_C: &str = r#"
typedef struct {
    const char *name;
    unsigned long *cnt;
} __crusty_cov_entry_t;

static __crusty_cov_entry_t __crusty_cov_entries[4096];
static unsigned long __crusty_cov_len = 0;

__attribute__((weak)) void __crusty_cov_register(const char *name, unsigned long *cnt) {
    if (__crusty_cov_len < 4096) {
        __crusty_cov_entries[__crusty_cov_len].name = name;
        __crusty_cov_entries[__crusty_cov_len].cnt = cnt;
        __crusty_cov_len++;
    }
}

void *fopen(const char *path, const char *mode);
int fclose(void *f);
int fprintf(void *f, const char *fmt, ...);
char *getenv(const char *name);

__attribute__((weak)) __attribute__((destructor)) void __crusty_cov_dump(void) {
    const char *path = getenv("CRUSTY_COV_FILE");
    if (!path || !path[0]) path = "crusty_coverage.txt";
    void *f = fopen(path, "a");
    if (!f) return;
    for (unsigned long i = 0; i < __crusty_cov_len; i++) {
        fprintf(f, "%s %lu\n", __crusty_cov_entries[i].name, *__crusty_cov_entries[i].cnt);
    }
    fclose(f);
}
"#;
