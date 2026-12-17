/* Compare the complete byte streams in the guest. The decimal formatter
   is shared by signed-integer lines and fragmented script output. */
extern unsigned lumen_test_line(long long, unsigned char *);

typedef struct {
    const unsigned char *next;
    unsigned left;
} Channel;

static Channel output, errors;
static unsigned char failed;

static void consume(Channel *ch, const unsigned char *bytes, unsigned count) {
    if (!bytes || count > ch->left) {
        failed = 1;
        return;
    }
    for (unsigned i = 0; i < count; ++i) {
        if (bytes[i] != *ch->next++) failed = 1;
    }
    ch->left -= count;
}

void reference_out(const unsigned char *bytes, unsigned count) {
    consume(&output, bytes, count);
}

void reference_err(const unsigned char *bytes, unsigned count) {
    if (output.left) failed = 1;
    consume(&errors, bytes, count);
}

static void number(long long value, unsigned trim_lf) {
    unsigned char bytes[21];
    unsigned count = lumen_test_line(value, bytes);
    if (count < 2 || count > sizeof(bytes) || bytes[count - 1] != '\n') {
        failed = 1;
        return;
    }
    consume(&output, bytes, count - trim_lf);
}

void reference_integer(long long value) { number(value, 1); }
void reference_line_i64(long long value) { number(value, 0); }
void reference_line_i32(int value) { reference_line_i64(value); }

static void start(const unsigned char *text, unsigned length, const unsigned char *err, unsigned size) {
    output.next = text;
    output.left = length;
    errors.next = err;
    errors.left = size;
    failed = 0;
}

static unsigned char check_output(void (*entry)(void), const unsigned char *text, unsigned length) {
    start(text, length, 0, 0);
    entry();
    return failed || output.left;
}

static unsigned char check_stream(int (*entry)(void), const unsigned char *text, unsigned length,
                                  const unsigned char *err, unsigned size, int status) {
    start(text, length, err, size);
    int result = entry();
    return failed || output.left || errors.left || result != status;
}

/* DECLARATIONS */

unsigned lumen_test_cases(unsigned char *codes) {
    unsigned n = 0;
    /* CHECKS */
    return n;
}
