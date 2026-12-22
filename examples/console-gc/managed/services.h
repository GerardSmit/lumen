/* The managed runtime services. Written by the test of crates/lumen-vm/src/aot_abi.rs with
   LUMEN_WRITE_SERVICES=1. Context, Handle and Status are declared by the includer. */
enum {
    OK = 0x0,
    EXCEPTION = 0x1,
    RESOURCE = 0x2,
    UNSUPPORTED = 0x3,
    INVALID = 0x4,
    LIVE = 0x5,
    SUSPENDED = 0x6,
    BOUNDS = 0x4c000401,
    ALLOCATION = 0x4c000402,
    TYPE = 0x4c000403,
    ENCODING = 0x4c000501,
    MISSING = 0x4c000502,
    THROWN_NUMBER = 0x4c000601,
    THROWN_OBJECT = 0x4c000602,
    SIGNATURE = 0x4c000603,
    METHOD = 0x4c000604,
    CALL_DEPTH = 0x4c000605,
    FRAME_LIMIT = 0x4c000701,
    JOB_LIMIT = 0x4c000702,
    UNHANDLED = 0x4c000703,
    FRAME_STATE = 0x4c000704,
    GENERATOR = 0x1,
    COROUTINE = 0x2,
    TASK = 0x3,
    PROMISE = 0x4,
    NEXT = 0x0,
    THROW = 0x1,
    CLOSE = 0x2,
    YIELDED = 0x1,
    WAITING = 0x2,
    READY_JOB = 0x3,
    BYTES = 0x0,
    UTF16 = 0x1,
    CODE_POINTS = 0x2,
    ZERO_BASED = 0x0,
    FROM_END = 0x1,
    ONE_BASED = 0x2,
    CALL_0 = 0x10600,
    CALL_1 = 0x10601,
    CALL_2 = 0x10602,
};

typedef struct {
    uint32_t shape, slot, signature;
    Status (*entry)(Context *, const Handle *, double, double, double *);
} Method;

extern const Handle * lumen_v1_borrow_slot(Handle *const *);
extern void lumen_v1_release(Context *, Handle *);
extern Status lumen_v1_retain(Context *, const Handle *, Handle **);
extern Status lumen_v1_poll(Context *);
extern Status lumen_v1_observe(Context *, const Handle *);
extern Status lumen_v1_array_new_f64(Context *, uint32_t, Handle **);
extern Status lumen_v1_array_get_f64(Context *, const Handle *, uint32_t, double *);
extern Status lumen_v1_array_set_f64(Context *, Handle *, uint32_t, double);
extern Status lumen_v1_array_index(Context *, const Handle *, uint32_t, uint32_t, uint32_t *);
extern Status lumen_v1_array_sum_f64(Context *, const Handle *, uint32_t, double *);
extern Status lumen_v1_record_new(Context *, uint32_t, Handle **);
extern Status lumen_v1_record_get_f64(Context *, const Handle *, uint32_t, uint32_t, double *);
extern Status lumen_v1_record_set_f64(Context *, Handle *, uint32_t, uint32_t, double);
extern Status lumen_v1_record_get_ref(Context *, const Handle *, uint32_t, uint32_t, Handle **);
extern Status lumen_v1_record_set_ref(Context *, Handle *, uint32_t, uint32_t, const Handle *);
extern Status lumen_v1_string_new(Context *, uint32_t, const uint8_t *, uint32_t, Handle **);
extern Status lumen_v1_string_len(Context *, const Handle *, uint32_t *);
extern Status lumen_v1_string_unit(Context *, const Handle *, uint32_t, uint32_t, uint32_t *);
extern Status lumen_v1_string_concat(Context *, const Handle *, const Handle *, Handle **);
extern Status lumen_v1_string_equal(Context *, const Handle *, const Handle *, uint32_t *);
extern Status lumen_v1_map_new(Context *, uint32_t, Handle **);
extern Status lumen_v1_map_get(Context *, const Handle *, uint32_t, double *);
extern Status lumen_v1_map_set(Context *, Handle *, uint32_t, double);
extern Status lumen_v1_map_entry(Context *, const Handle *, uint32_t, uint32_t *, double *);
extern Status lumen_v1_number_map_new(Context *, uint32_t, Handle **);
extern Status lumen_v1_number_map_get(Context *, const Handle *, double, double *);
extern Status lumen_v1_number_map_set(Context *, Handle *, double, double);
extern Status lumen_v1_number_map_has(Context *, const Handle *, double, uint32_t *);
extern Status lumen_v1_number_map_len(Context *, const Handle *, uint32_t *);
extern Status lumen_v1_throw_f64(Context *, double);
extern Status lumen_v1_catch_f64(Context *, double *);
extern Status lumen_v1_throw_ref(Context *, const Handle *);
extern Status lumen_v1_catch_ref(Context *, Handle **);
extern Status lumen_v1_bind(Context *, const Handle *, uint32_t, Status (*)(Context *, const Handle *, double, double, double *), Handle **);
extern Status lumen_v1_invoke(Context *, const Handle *, uint32_t, double, double, double *);
extern Status lumen_v1_dispatch(Context *, const Handle *, const Method *, uint32_t, uint32_t, uint32_t, double, double, double *);
extern Status lumen_v1_frame_new(Context *, const Handle *, uint32_t, Status (*)(Context *, const Handle *, const Handle *, uint32_t, uint32_t, double, double *), Handle **);
extern Status lumen_v1_suspend(Context *, const Handle *, uint32_t, uint32_t, double);
extern Status lumen_v1_resume(Context *, const Handle *, uint32_t, double, double *);
extern Status lumen_v1_delegate(Context *, const Handle *, const Handle *, uint32_t, double *);
extern Status lumen_v1_task_result(Context *, const Handle *, double *);
extern Status lumen_v1_paused(Context *, const Handle *, uint32_t *, double *);
extern Status lumen_v1_frame_bank(Context *, uint32_t, Handle **);
extern Status lumen_v1_enqueue(Context *, const Handle *, uint32_t, double);
extern Status lumen_v1_poll_jobs(Context *, uint32_t, uint32_t *);
