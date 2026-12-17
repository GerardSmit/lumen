/* C test for the private, versioned managed ABI. No SDK types or services. */
#include <stdint.h>
typedef struct LumenContext Context;
typedef struct LumenHandle Handle;
typedef uint32_t Status;
typedef struct {
    uint32_t allocations, reads, writes, releases, polls, observations;
    uint32_t peak_slab_bytes, live, owners;
} Metrics;

extern Context *lumen_v1_context_new(uint32_t, uint32_t);
extern Status lumen_v1_context_close(Context *);
#include "services.h"
extern uint32_t lumen_v1_take_error(Context *);
extern void lumen_v1_set_observer(Context *, Status (*)(uint32_t, uint32_t));
extern Status lumen_v1_metrics(const Context *, Metrics *);
