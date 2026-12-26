/* gpupeek: read registers through /dev/gpu0's BAR5 mapping. Read-only.
 *   gpupeek <dword-index>...         one register per argument (hex or decimal)
 *   gpupeek psp                      the PSP (MP0) mailbox registers on the 840M
 * Build: musl-gcc -static -O2 -o gpupeek gpupeek.c
 */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>

#define BAR(n, off) (((uint64_t)(n) << 40) | (off))
#define REGS_BYTES (512 * 1024)
#define MP0_BASE 0x16000u /* IP discovery: MP0 (hw_id 255) segment 0 */
#define C2PMSG(n) (MP0_BASE + 64 + (n))

int main(int argc, char **argv) {
    if (argc < 2) { fprintf(stderr, "usage: gpupeek psp | <dword>...\n"); return 2; }
    int fd = open("/dev/gpu0", O_RDWR | O_CLOEXEC);
    if (fd < 0) { perror("open /dev/gpu0"); return 1; }
    /* PROT_READ only: this tool never writes a register. */
    volatile uint32_t *r = mmap(0, REGS_BYTES, PROT_READ, MAP_SHARED, fd, BAR(5, 0));
    if (r == MAP_FAILED) { perror("mmap BAR5"); return 1; }
    if (!strcmp(argv[1], "psp")) {
        static const struct { int n; const char *what; } m[] = {
            {35, "bootloader cmd/ready (bit31 = ready)"},
            {36, "bootloader msg1 address >> 20"},
            {64, "ring cmd/status (bit31 = sOS ready)"},
            {67, "ring write pointer (dwords)"},
            {69, "ring address lo"},
            {70, "ring address hi"},
            {71, "ring size (0 = no ring)"},
            {81, "sOS version (0 = not running)"},
        };
        for (unsigned i = 0; i < sizeof m / sizeof m[0]; i++)
            printf("C2PMSG_%-2d [%#7x] = %#010x  %s\n", m[i].n, C2PMSG(m[i].n), r[C2PMSG(m[i].n)], m[i].what);
        return 0;
    }
    for (int i = 1; i < argc; i++) {
        unsigned long idx = strtoul(argv[i], 0, 0);
        if (idx >= REGS_BYTES / 4) { fprintf(stderr, "%s: outside BAR5\n", argv[i]); continue; }
        printf("[%#7lx] = %#010x\n", idx, r[idx]);
    }
    return 0;
}
