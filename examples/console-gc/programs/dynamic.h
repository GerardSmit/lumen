/* Entry points of the dynamic tier. The runtime offers the same names as
   ENTRY_POINTS in crates/lumen-vm/src/aot_abi/dynamic.rs. */
#include <stddef.h>
#include <stdint.h>
typedef struct LumenContext Context;
typedef uint32_t Status;
typedef void (*Output)(uint32_t channel, const uint8_t *bytes, uint32_t length);
/* Seconds: source 0 is monotonic, 1 is the wall clock. Without one, both read 0. */
typedef double (*Clock)(uint32_t source);

/* LUMEN_SUSPENDED from lumen_v1_run_jobs: the limit was reached and jobs remain. */
enum { LUMEN_OK = 0, LUMEN_UNSUPPORTED = 3, LUMEN_SUSPENDED = 6 };

extern Context *lumen_v1_context_new(uint32_t max_live, uint32_t max_chunks);
extern Status lumen_v1_context_close(Context *);
extern void lumen_console_give_back(void);
extern uint32_t lumen_v1_take_error(Context *);
extern void lumen_v1_set_output(Context *, Output);
extern void lumen_v1_set_clock(Context *, Clock);
/* Bytes of native stack the program may use below the caller. */
extern void lumen_v1_set_stack(Context *, uint32_t bytes);
extern uint32_t lumen_v1_module_status(Context *, char *out, uint32_t capacity);
extern Status lumen_v1_run_jobs(Context *, uint32_t limit, uint32_t *ran);

/* A context reserves one word for every object it may hold, so a limit far above what fits in the
   memory of a small console takes that memory from the objects themselves. */
static inline uint32_t live_objects(uint32_t bytes, uint32_t most) {
    uint32_t fit = bytes / 32;
    return fit < most ? fit : most;
}
