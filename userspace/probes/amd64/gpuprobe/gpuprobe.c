/* gpuprobe: /dev/gpu0, the userspace GPU driver's device (crates/akuma-gpudev,
 * proposals/AMDGPU_COMPUTE.md phase 1). Reads only.
 *
 *   x86_64-linux-musl-gcc -static -O2 -o gpuprobe gpuprobe.c
 *
 * 1. GPU_IOC_INFO: ids, BARs, the reserved ranges.
 * 2. The register BAR: the SMU's response register (MP1 base 0x16000 dwords + C2PMSG_90),
 *    which the kernel's SMU driver leaves at 1 (OK) after every message.
 * 3. The top 64 KiB of the VRAM window, where the firmware leaves the IP discovery table
 *    (binary signature 0x28211407).
 * 4. Refusals: the framebuffer (EPERM), MAP_PRIVATE (EINVAL), PROT_EXEC (EACCES), a second
 *    owner (EBUSY).
 * Prints PASS/FAIL per check and exits 0 only if all passed.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

struct wire_bar { uint64_t phys, size; };
struct info {
    uint16_t vendor, device;
    uint8_t revision, wc_bar, pad[2];
    struct wire_bar bars[6];
    uint64_t reserved[2][2];
    uint64_t vram_mc_base;
};
#define GPU_IOC_INFO ((2u << 30) | ((unsigned)sizeof(struct info) << 16) | ('g' << 8))
#define BAR(i, at) (((uint64_t)(i) << 40) | (at))

static int fails;
static void check(int ok, const char *what) {
    printf("%s %s\n", ok ? "PASS" : "FAIL", what);
    if (!ok) fails++;
}

int main(void) {
    int fd = open("/dev/gpu0", O_RDWR | O_CLOEXEC);
    if (fd < 0) { printf("FAIL open /dev/gpu0: %s\n", strerror(errno)); return 1; }
    struct info in;
    memset(&in, 0, sizeof in);
    check(ioctl(fd, GPU_IOC_INFO, &in) == 0, "GPU_IOC_INFO");
    printf("gpu %04x:%04x rev %02x wc_bar %u vram_mc_base 0x%llx\n", in.vendor, in.device, in.revision,
           in.wc_bar, (unsigned long long)in.vram_mc_base);
    for (int i = 0; i < 6; i++)
        if (in.bars[i].size)
            printf("  bar%d phys 0x%llx size 0x%llx\n", i, (unsigned long long)in.bars[i].phys,
                   (unsigned long long)in.bars[i].size);
    for (int i = 0; i < 2; i++)
        if (in.reserved[i][1])
            printf("  reserved [0x%llx, 0x%llx)\n", (unsigned long long)in.reserved[i][0],
                   (unsigned long long)in.reserved[i][1]);

    if (in.bars[5].size >= 512 * 1024) {
        volatile uint32_t *regs = mmap(0, 512 * 1024, PROT_READ | PROT_WRITE, MAP_SHARED, fd, BAR(5, 0));
        check(regs != MAP_FAILED, "mmap the register BAR");
        if (regs != MAP_FAILED) {
            uint32_t resp = regs[0x16000 + 0x29a];
            printf("  smu C2PMSG_90 = 0x%x\n", resp);
            check(resp == 1, "SMU response register reads 1");
            munmap((void *)regs, 512 * 1024);
        }
    }

    uint64_t vram = in.bars[in.wc_bar].size;
    if (vram >= (1 << 20)) {
        volatile uint32_t *top = mmap(0, 64 * 1024, PROT_READ, MAP_SHARED, fd, BAR(in.wc_bar, vram - 64 * 1024));
        check(top != MAP_FAILED, "mmap the top 64 KiB of VRAM");
        if (top != MAP_FAILED) {
            printf("  vram top:");
            for (int i = 0; i < 8; i++) printf(" %08x", top[i]);
            printf("\n");
            check(top[0] == 0x28211407, "IP discovery signature at the top of VRAM");
            munmap((void *)top, 64 * 1024);
        }
        if (in.reserved[0][1]) {
            uint64_t at = in.reserved[0][0] - in.bars[in.wc_bar].phys;
            void *p = mmap(0, 4096, PROT_READ, MAP_SHARED, fd, BAR(in.wc_bar, at));
            check(p == MAP_FAILED && errno == EPERM, "the framebuffer is refused (EPERM)");
        }
        void *p = mmap(0, 4096, PROT_READ, MAP_PRIVATE, fd, BAR(in.wc_bar, vram - 4096));
        check(p == MAP_FAILED && errno == EINVAL, "MAP_PRIVATE is refused (EINVAL)");
        p = mmap(0, 4096, PROT_READ | PROT_EXEC, MAP_SHARED, fd, BAR(in.wc_bar, vram - 4096));
        check(p == MAP_FAILED && errno == EACCES, "PROT_EXEC is refused (EACCES)");
    }

    pid_t c = fork();
    if (c == 0) {
        int f2 = open("/dev/gpu0", O_RDWR);
        _exit(f2 < 0 && errno == EBUSY ? 0 : 1);
    }
    int st = 0;
    waitpid(c, &st, 0);
    check(WIFEXITED(st) && WEXITSTATUS(st) == 0, "a second process gets EBUSY");
    close(fd);
    printf("gpuprobe: %s\n", fails ? "FAIL" : "PASS");
    return fails ? 1 : 0;
}
