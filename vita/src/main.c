#include <stdio.h>
#include <stdlib.h>
#include <malloc.h>
#include <unistd.h>
#include <psp2/io/fcntl.h>
#define NATIVE_LOG_PATH DAYSENGINE_DATA_DIR "/native-errors.log"

void vita_runtime_init(void);

void *__real_malloc(size_t size);
void *__real_realloc(void *ptr, size_t size);
static void record_allocation_failure(const char *kind, size_t size)
{
    char line[256];
    struct mallinfo heap = mallinfo();
    int len = snprintf(line, sizeof(line), "%s failed bytes=%u caller=%p heap_used=%u heap_free=%u free_blocks=%u top_free=%u\n", kind,
                       (unsigned)size, __builtin_return_address(0),
                       (unsigned)heap.uordblks, (unsigned)heap.fordblks,
                       (unsigned)heap.ordblks, (unsigned)heap.keepcost);
    int fd = sceIoOpen(NATIVE_LOG_PATH, SCE_O_WRONLY | SCE_O_CREAT | SCE_O_APPEND, 0777);
    if (fd >= 0) {
        sceIoWrite(fd, line, len);
        sceIoClose(fd);
    }
}
void *__wrap_malloc(size_t size)
{
    void *ptr = __real_malloc(size);
#ifdef DAYSENGINE_TRACE_ALLOCATIONS
    if (ptr && size >= 2 * 1024 * 1024) {
        char line[256];
        struct mallinfo heap = mallinfo();
        int len = snprintf(line, sizeof(line), "malloc large bytes=%u ptr=%p caller=%p heap_used=%u heap_free=%u free_blocks=%u top_free=%u\n",
                           (unsigned)size, ptr, __builtin_return_address(0),
                           (unsigned)heap.uordblks, (unsigned)heap.fordblks,
                           (unsigned)heap.ordblks, (unsigned)heap.keepcost);
        int fd = sceIoOpen(NATIVE_LOG_PATH, SCE_O_WRONLY | SCE_O_CREAT | SCE_O_APPEND, 0777);
        if (fd >= 0) { sceIoWrite(fd, line, len); sceIoClose(fd); }
    }
#endif
    if (!ptr && size) record_allocation_failure("malloc", size);
    return ptr;
}
void *__wrap_realloc(void *ptr, size_t size)
{
    void *out = __real_realloc(ptr, size);
    if (!out && size) record_allocation_failure("realloc", size);
    return out;
}

ssize_t __real_write(int fd, const void *data, size_t len);
ssize_t __wrap_write(int fd, const void *data, size_t len)
{
    if (fd == STDERR_FILENO) {
        FILE *file = fopen(NATIVE_LOG_PATH, "a");
        if (file) {
            fwrite(data, 1, len, file);
            fclose(file);
        }
    }
    return __real_write(fd, data, len);
}

void __real_abort(void) __attribute__((noreturn));
void __wrap_abort(void) __attribute__((noreturn));
void __wrap_abort(void)
{
    FILE *file = fopen(NATIVE_LOG_PATH, "a");
    if (file) {
        fprintf(file, "abort caller=%p\n", __builtin_return_address(0));
        fclose(file);
    }
    __real_abort();
}

#ifdef DAYSENGINE_RUST_LINKED
extern unsigned int daysengine_vita_core_version(void);
extern int daysengine_vita_run(void);
#endif

int main(void)
{
    vita_runtime_init();
    freopen(NATIVE_LOG_PATH, "a", stderr);
    setvbuf(stderr, NULL, _IONBF, 0);

#ifdef DAYSENGINE_RUST_LINKED
    if (daysengine_vita_core_version() != 0x00020002)
        return 2;
    return daysengine_vita_run();
#else
    return 0;
#endif
}
