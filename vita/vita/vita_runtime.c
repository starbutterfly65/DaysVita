/*
 * vita_runtime.c - startup settings most Vita ports forget.
 *
 * Copy into <project>/vita/ and call vita_runtime_init() first thing in main().
 * Numbers are starting points. Budget the SUM of everything that lives in MAIN memory:
 *   newlib heap + thread stacks + sceLibc heap + vitaGL RAM pool + any AllocMemBlock arenas
 * against 256 MiB (default) or 365 MiB (param.sfo ATTRIBUTE2=12). See references/runtime.md.
 */
#include <psp2/kernel/clib.h>
#include <psp2/kernel/sysmem.h>
#include <malloc.h>
#include <stdint.h>
#include <psp2/kernel/processmgr.h>
#include <psp2/kernel/threadmgr.h>
#include <psp2/io/stat.h>
#include <psp2/power.h>

#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <sys/types.h>
#include <sys/stat.h>
#include <sys/unistd.h>

/* Rust's generic newlib std build references a few POSIX filesystem helpers
 * that the Vita libc declares but does not export. DaysEngine never uses
 * symlinks, FIFOs, ownership changes, or parent-process descriptors on Vita;
 * provide the documented ENOSYS fallback so those otherwise-unused std
 * objects can be linked into the static library. */
int symlink(const char *target, const char *linkpath)
{
	(void)target;
	(void)linkpath;
	errno = ENOSYS;
	return -1;
}

ssize_t readlink(const char *path, char *buf, size_t bufsiz)
{
	(void)path;
	(void)buf;
	(void)bufsiz;
	errno = ENOSYS;
	return -1;
}

int lchown(const char *path, uid_t owner, gid_t group)
{
	(void)path;
	(void)owner;
	(void)group;
	errno = ENOSYS;
	return -1;
}

int fchown(int fd, uid_t owner, gid_t group)
{
	(void)fd;
	(void)owner;
	(void)group;
	errno = ENOSYS;
	return -1;
}

int mkfifo(const char *path, mode_t mode)
{
	(void)path;
	(void)mode;
	errno = ENOSYS;
	return -1;
}

int dup2(int oldfd, int newfd)
{
	(void)oldfd;
	(void)newfd;
	errno = ENOSYS;
	return -1;
}

pid_t getppid(void)
{
	errno = ENOSYS;
	return (pid_t)-1;
}

/* malloc() is backed by ONE memblock of this size taken at startup. If it exceeds free MAIN memory,
 * newlib silently ends up with an empty heap and every malloc fails (boot crash with no log). */
unsigned int _newlib_heap_size_user = 240 * 1024 * 1024;

/* Sony libc heap, used by Sony libraries (not by newlib malloc). */
unsigned int sceLibcHeapSize = 4 * 1024 * 1024;

/* Main-thread stack. The default is small and undocumented; deep recursion crashes silently. */
const unsigned int sceUserMainThreadStackSize = 8 * 1024 * 1024;

/* Lower = higher priority. 0x60 (96) is a common choice for game threads. */
const int sceUserMainThreadPriority = 0x60;

/* Create the writable data directory. app0: (the bundle and default cwd) is read-only. */
static void ensure_data_dir(void)
{
	sceIoMkdir("ux0:data", 0777);
	sceIoMkdir(DAYSENGINE_DATA_DIR, 0777);
}

/* Common port clocks (Halo CE, Quake II, GTA SA, fheroes2). Return values are ignored on purpose:
 * whether a safe eboot may set these, and whether 500 MHz works, is unverified: test on hardware. */
static void set_clocks(void)
{
	scePowerSetArmClockFrequency(444);
	scePowerSetBusClockFrequency(222);
	scePowerSetGpuClockFrequency(222);
	scePowerSetGpuXbarClockFrequency(166);
}

/* Pin the calling thread to user core 0..2 (masks verified in a shipping port). */
void vita_pin_thread_to_core(int core)
{
	static const int masks[3] = { 0x10000, 0x20000, 0x40000 };
	if (core >= 0 && core < 3)
		sceKernelChangeThreadCpuAffinityMask(sceKernelGetThreadId(), masks[core]);
}

void vita_runtime_init(void)
{
	set_clocks();
	ensure_data_dir();
	sceClibPrintf("vita_runtime: heap=%u MiB stack=%u MiB\n",
	              _newlib_heap_size_user >> 20, sceUserMainThreadStackSize >> 20);
}

/* Keep large file lengths out of newlib's signed 32-bit struct stat. */
int daysengine_file_size64(const char *path, uint64_t *size)
{
    SceIoStat st;
    memset(&st, 0, sizeof(st));
    int result = sceIoGetstat(path, &st);
    if (result < 0) return result;
    if (st.st_size < 0) return -1;
    *size = (uint64_t)st.st_size;
    return 0;
}

/* malloc's arena free space is distinct from the kernel's pool-external
 * free space. Called at clip opens, never from the audio callback. */
void daysengine_memory_stats(uint32_t *out)
{
    struct mallinfo heap = mallinfo();
    SceKernelFreeMemorySizeInfo free_mem = {0};
    free_mem.size = sizeof(free_mem);
    int result = sceKernelGetFreeMemorySize(&free_mem);
    out[0] = heap.uordblks;
    out[1] = heap.fordblks;
    out[2] = heap.ordblks;
    out[3] = result < 0 ? 0 : free_mem.size_user;
    out[4] = result < 0 ? 0 : free_mem.size_cdram;
}
