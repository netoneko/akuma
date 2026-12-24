/*
 * qemuprobe: the /dev/kvm surface QEMU's KVM accelerator uses, checked one call at a time.
 *
 * QEMU (-M pc,kernel-irqchip=split,smm=off -vga none) was recorded on Linux KVM with
 * scripts/kvm/kvmtap.c (docs/archive/QEMU_KVM_ACCEL.md). This program makes the same calls with
 * the same argument shapes, then runs a small 32-bit guest through every exit and interrupt path
 * QEMU depends on. It runs on Linux KVM (the reference: every line must PASS there) and on
 * Akuma's /dev/kvm. No KVM header is used: request words and layouts are the recorded ones.
 *
 * Build (static musl):
 *   x86_64-linux-musl-gcc -static -O2 -pthread -o qemuprobe qemuprobe.c
 * Run:  qemuprobe [-v]     exit status = number of failed checks
 */
#define _GNU_SOURCE
#include <errno.h>
#include <stdarg.h>
#include <sys/syscall.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

/* ---- request words, as recorded ---- */
#define R_GET_API_VERSION 0xae00u
#define R_CREATE_VM 0xae01u
#define R_GET_MSR_INDEX_LIST 0xc004ae02u
#define R_CHECK_EXTENSION 0xae03u
#define R_GET_VCPU_MMAP_SIZE 0xae04u
#define R_GET_SUPPORTED_CPUID 0xc008ae05u
#define R_CREATE_VCPU 0xae41u
#define R_SET_USER_MEMORY_REGION 0x4020ae46u
#define R_SET_TSS_ADDR 0xae47u
#define R_SET_IDENTITY_MAP_ADDR 0x4008ae48u
#define R_IRQ_LINE 0x4008ae61u
#define R_SET_GSI_ROUTING 0x4008ae6au
#define R_IRQFD 0x4020ae76u
#define R_IOEVENTFD 0x4040ae79u
#define R_SET_CLOCK 0x4030ae7bu
#define R_GET_CLOCK 0x8030ae7cu
#define R_RUN 0xae80u
#define R_GET_REGS 0x8090ae81u
#define R_SET_REGS 0x4090ae82u
#define R_GET_SREGS 0x8138ae83u
#define R_SET_SREGS 0x4138ae84u
#define R_INTERRUPT 0x4004ae86u
#define R_GET_MSRS 0xc008ae88u
#define R_SET_MSRS 0x4008ae89u
#define R_GET_LAPIC 0x8400ae8eu
#define R_SET_LAPIC 0x4400ae8fu
#define R_SET_CPUID2 0x4008ae90u
#define R_SET_VAPIC_ADDR 0x4008ae93u
#define R_GET_MP_STATE 0x8004ae98u
#define R_SET_MP_STATE 0x4004ae99u
#define R_SETUP_MCE 0x4008ae9cu
#define R_GET_MCE_CAP 0x8008ae9du
#define R_GET_VCPU_EVENTS 0x8040ae9fu
#define R_SET_VCPU_EVENTS 0x4040aea0u
#define R_GET_DEBUGREGS 0x8080aea1u
#define R_SET_DEBUGREGS 0x4080aea2u
#define R_ENABLE_CAP 0x4068aea3u
#define R_GET_XSAVE 0x9000aea4u
#define R_SET_XSAVE 0x5000aea5u
#define R_SIGNAL_MSI 0x4020aea5u
#define R_GET_XCRS 0x8188aea6u
#define R_SET_XCRS 0x4188aea7u
#define R_GET_ONE_REG 0x4010aeabu
#define R_SET_ONE_REG 0x4010aeacu

/* The capabilities QEMU refuses to start without (QEMU_KVM_ACCEL.md § 2). */
static const unsigned caps_needed[] = {0x00, 0x03, 0x04, 0x07, 0x09, 0x0a, 0x0e, 0x15, 0x19, 0x1e, 0x1f, 0x20,
                                       0x24, 0x25, 0x27, 0x28, 0x29, 0x32, 0x33, 0x37, 0x42, 0x4d, 0x7a, 0x88};

/* ---- the run page (offsets as Akuma's akuma-kvm-abi runpage records them) ---- */
#define RP_REQUEST_IRQ_WINDOW 0
#define RP_IMMEDIATE_EXIT 1
#define RP_EXIT_REASON 8
#define RP_READY_FOR_IRQ 12
#define RP_IF_FLAG 13
#define RP_UNION 32
#define EXIT_IO 2
#define EXIT_HLT 5
#define EXIT_MMIO 6
#define EXIT_IRQ_WINDOW_OPEN 7
#define EXIT_SHUTDOWN 8
#define EXIT_INTR 10
#define EXIT_INTERNAL_ERROR 17

/* ---- guest layout ---- */
#define RAM_SIZE (4u << 20)
#define CODE_GPA 0x1000u
#define FLAG_GPA 0x6000u
#define SCRATCH_GPA 0x6100u
#define STACK_TOP 0x7000u
#define IDT_GPA 0x8000u
#define GDT_GPA 0x9000u /* null, code 0x08, data 0x10: interrupt delivery and IRET load CS from it */
#define ALIAS_GPA 0x10000000u /* slot 1: RAM offset 1 MiB, again */
#define MOVED_GPA 0x20000000u
#define MMIO_GPA 0xd0000000u
#define DOORBELL_GPA 0xd0001000u
#define REAL_GPA 0x500u

/* ports the guest uses */
#define P_REPORT 0x10 /* out32: a value for the host */
#define P_INPUT 0x11  /* in32: a value from the host */
#define P_VECTOR 0x12 /* out8: an interrupt handler ran */
#define P_CMD 0x14    /* in8: next command */
#define P_STRING 0x15 /* rep outsb */
#define P_DOORBELL 0x18 /* port-I/O ioeventfd */

/* The guest: 32-bit protected mode, flat segments, loaded at CODE_GPA. */
__asm__(".pushsection .rodata\n"
        ".globl qp_guest, qp_guest_end, qp_h0, qp_msg, qp_real, qp_real_end\n"
        ".intel_syntax noprefix\n"
        ".code32\n"
        "qp_guest:\n"
        "1:  in al, 0x14\n"
        "    cmp al, 1\n  je c_out\n"
        "    cmp al, 2\n  je c_in\n"
        "    cmp al, 3\n  je c_mmio\n"
        "    cmp al, 4\n  je c_outs\n"
        "    cmp al, 5\n  je c_hlt\n"
        "    cmp al, 6\n  je c_spin\n"
        "    cmp al, 7\n  je c_timer\n"
        "    cmp al, 8\n  je c_forever\n"
        "    cmp al, 9\n  je c_read\n"
        "    cmp al, 10\n je c_lapic\n"
        "    cmp al, 11\n je c_doorbell\n"
        "    cmp al, 12\n je c_write\n"
        "    cmp al, 13\n je c_mxcsr\n"
        "    cmp al, 14\n je c_pio_doorbell\n"
        "    out 0x16, al\n"
        "    jmp 1b\n"
        "c_out: mov eax, 0x5a5a1234\n out 0x10, eax\n jmp 1b\n"
        "c_in: in eax, 0x11\n not eax\n out 0x10, eax\n jmp 1b\n"
        "c_mmio: mov dword ptr [0xd0000000], 0x12345678\n mov eax, dword ptr [0xd0000004]\n out 0x10, eax\n jmp 1b\n"
        "c_outs: mov esi, offset qp_msg - qp_guest + 0x1000\n mov ecx, 4\n mov dx, 0x15\n rep outsb\n jmp 1b\n"
        "c_hlt: sti\n hlt\n cli\n jmp c_report\n"
        "c_spin: sti\n"
        "2:  cmp byte ptr [0x6000], 0\n je 2b\n cli\n"
        "c_report: movzx eax, byte ptr [0x6000]\n mov byte ptr [0x6000], 0\n out 0x10, eax\n jmp 1b\n"
        "c_timer: mov dword ptr [0xfee003e0], 0xb\n mov dword ptr [0xfee00320], 0x44\n"
        "    mov dword ptr [0xfee00380], 200000\n jmp c_spin\n"
        "c_forever: jmp c_forever\n"
        "c_read: in eax, 0x11\n mov eax, dword ptr [eax]\n out 0x10, eax\n jmp 1b\n"
        "c_write: in eax, 0x11\n mov ebx, eax\n in eax, 0x11\n mov dword ptr [ebx], eax\n jmp 1b\n"
        "c_lapic: mov dword ptr [0xfee000f0], 0x1ff\n mov eax, dword ptr [0xfee00030]\n out 0x10, eax\n jmp 1b\n"
        "c_doorbell: mov dword ptr [0xd0001000], 0xabcd\n jmp 1b\n"
        "c_pio_doorbell: mov ax, 0x77\n out 0x18, ax\n jmp 1b\n"
        "c_mxcsr: stmxcsr dword ptr [0x6100]\n mov eax, dword ptr [0x6100]\n out 0x10, eax\n jmp 1b\n"
        /* eight handlers, vectors 0x40..0x47, equal length */
        ".irp v,0,1,2,3,4,5,6,7\n"
        "qp_h\\v: push eax\n mov al, 0x40+\\v\n mov byte ptr [0x6000], al\n out 0x12, al\n"
        "    mov dword ptr [0xfee000b0], 0\n pop eax\n iretd\n"
        ".endr\n"
        "qp_msg: .ascii \"QEMU\"\n"
        "qp_guest_end:\n"
        /* real mode, at REAL_GPA: report 0x77, then ask for the next command (port 0x14) */
        ".code16\n"
        "qp_real: mov al, 0x77\n out 0x10, al\n in al, 0x14\n"
        "qp_real_end:\n"
        ".code64\n"
        ".att_syntax prefix\n"
        ".popsection\n");
extern const unsigned char qp_guest[], qp_guest_end[], qp_h0[], qp_h1[], qp_msg[], qp_real[], qp_real_end[];

/* ---- argument structures (sizes from the request words) ---- */
struct region { uint32_t slot, flags; uint64_t gpa, size, uaddr; };
struct regs { uint64_t r[18]; }; /* rax rbx rcx rdx rsi rdi rsp rbp r8..r15 rip rflags */
struct seg { uint64_t base; uint32_t limit; uint16_t sel; uint8_t type, present, dpl, db, s, l, g, avl, unusable, pad; };
struct dt { uint64_t base; uint16_t limit, pad[3]; };
struct sregs { struct seg cs, ds, es, fs, gs, ss, tr, ldt; struct dt gdt, idt; uint64_t cr0, cr2, cr3, cr4, cr8, efer, apic_base, bitmap[4]; };
struct cpuid_ent { uint32_t function, index, flags, eax, ebx, ecx, edx, pad[3]; };
struct msr_ent { uint32_t index, pad; uint64_t data; };
struct route { uint32_t gsi, type, flags, pad; uint32_t addr_lo, addr_hi, data, pad2; uint32_t pad3[4]; };
struct msi { uint32_t addr_lo, addr_hi, data, flags; uint8_t pad[16]; };
struct irqfd_arg { uint32_t fd, gsi, flags, resample; uint8_t pad[16]; };
struct ioevent { uint64_t datamatch, addr; uint32_t len; int32_t fd; uint32_t flags; uint8_t pad[36]; };
struct enable_cap { uint32_t cap, flags; uint64_t args[4]; uint8_t pad[64]; };
struct one_reg { uint64_t id, addr; };
struct debugregs { uint64_t db[4], dr6, dr7, flags, reserved[9]; };
struct xcr { uint32_t xcr, pad; uint64_t value; };
struct xcrs { uint32_t nr, flags; struct xcr x[16]; uint64_t padding[16]; };
_Static_assert(sizeof(struct region) == 32, "region");
_Static_assert(sizeof(struct regs) == 144, "regs");
_Static_assert(sizeof(struct sregs) == 312, "sregs");
_Static_assert(sizeof(struct route) == 48, "route");
_Static_assert(sizeof(struct msi) == 32, "msi");
_Static_assert(sizeof(struct irqfd_arg) == 32, "irqfd");
_Static_assert(sizeof(struct ioevent) == 64, "ioevent");
_Static_assert(sizeof(struct enable_cap) == 104, "enable_cap");
_Static_assert(sizeof(struct debugregs) == 128, "debugregs");
_Static_assert(sizeof(struct xcrs) == 392, "xcrs");

static int verbose, failed, passed;
static int sysfd, vmfd, vcpufd;
static uint8_t *ram, *run;
static volatile int vcpu_tid;

static void check_impl(int ok, const char *what, const char *fmt, ...) __attribute__((format(printf, 3, 4)));
/* The condition is evaluated before the detail arguments (C leaves argument order open). */
#define check(cond, what, ...) do { int ok__ = (cond); check_impl(ok__, what, __VA_ARGS__); } while (0)
static void check_impl(int ok, const char *what, const char *fmt, ...) {
    char detail[256] = "";
    if (fmt) {
        va_list ap;
        va_start(ap, fmt);
        vsnprintf(detail, sizeof detail, fmt, ap);
        va_end(ap);
    }
    printf("%s %-34s %s\n", ok ? "PASS" : "FAIL", what, detail);
    fflush(stdout);
    if (ok) passed++; else failed++;
}

static long io(int fd, unsigned long req, void *arg) {
    long r = ioctl(fd, req, arg);
    return r < 0 ? -errno : r;
}
static long ioi(int fd, unsigned long req, unsigned long arg) {
    long r = ioctl(fd, req, arg);
    return r < 0 ? -errno : r;
}

static uint32_t rp32(int off) { uint32_t v; memcpy(&v, run + off, 4); return v; }
static uint64_t rp64(int off) { uint64_t v; memcpy(&v, run + off, 8); return v; }

/* One exit as the harness sees it. */
struct exit { long ret; uint32_t reason; uint8_t io_dir, io_size; uint16_t port; uint32_t count; uint64_t data_off;
              uint64_t mmio_addr; uint32_t mmio_len; uint8_t mmio_write; uint64_t mmio_data; };

static struct exit do_run(void) {
    struct exit e = {0};
    e.ret = ioi(vcpufd, R_RUN, 0);
    e.reason = rp32(RP_EXIT_REASON);
    if (e.ret == 0 && e.reason == EXIT_IO) {
        e.io_dir = run[RP_UNION];
        e.io_size = run[RP_UNION + 1];
        memcpy(&e.port, run + RP_UNION + 2, 2);
        e.count = rp32(RP_UNION + 4);
        e.data_off = rp64(RP_UNION + 8);
    } else if (e.ret == 0 && e.reason == EXIT_MMIO) {
        e.mmio_addr = rp64(RP_UNION);
        memcpy(&e.mmio_data, run + RP_UNION + 8, 8);
        e.mmio_len = rp32(RP_UNION + 16);
        e.mmio_write = run[RP_UNION + 20];
    }
    if (verbose)
        fprintf(stderr, "  run -> %ld reason %u port %#x dir %u size %u count %u mmio %#llx\n", e.ret, e.reason, e.port,
                e.io_dir, e.io_size, e.count, (unsigned long long)e.mmio_addr);
    return e;
}

static int vectors_seen[256];

/*
 * Run until the guest asks for a command (IN 0x14), answering it with `cmd`. Port 0x12 exits are
 * interrupt handlers reporting; they are recorded and the run continues. Returns the exit that
 * stopped the run if it was something else.
 */
static int is_cmd_request(const struct exit *e) {
    return e->ret == 0 && e->reason == EXIT_IO && e->port == P_CMD && e->io_dir == 0;
}
static struct exit run_until_cmd(void) {
    for (int i = 0; i < 10000; i++) {
        struct exit e = do_run();
        if (e.ret == 0 && e.reason == EXIT_IO && e.port == P_VECTOR && e.io_dir == 1) {
            vectors_seen[run[e.data_off]]++;
            continue;
        }
        return e;
    }
    struct exit e = {.ret = -ETIMEDOUT};
    return e;
}
static void answer_cmd(uint8_t cmd) { run[rp64(RP_UNION + 8)] = cmd; }

/* Give command `cmd` (the guest is waiting on IN 0x14) and run to the next exit that is not a handler report. */
static struct exit command(uint8_t cmd) {
    answer_cmd(cmd);
    return run_until_cmd();
}
static int report_of(const struct exit *e, uint32_t *v) {
    if (e->ret != 0 || e->reason != EXIT_IO || e->port != P_REPORT || e->io_dir != 1) return 0;
    memcpy(v, run + e->data_off, 4);
    return 1;
}
static const char *describe(const struct exit *e) {
    static char b[128];
    snprintf(b, sizeof b, "ret %ld reason %u port %#x dir %u", e->ret, e->reason, e->port, e->io_dir);
    return b;
}
/* After a report exit, run on to the next command request. */
static int to_next_cmd(void) {
    struct exit e = run_until_cmd();
    return is_cmd_request(&e);
}

/* ---- set-up ---- */

static struct seg flat(uint16_t sel, uint8_t type) {
    struct seg s = {.base = 0, .limit = 0xffffffff, .sel = sel, .type = type, .present = 1, .dpl = 0, .db = 1, .s = 1, .g = 1};
    return s;
}

static void write_idt(void) {
    const uint64_t gdt[3] = {0, 0x00cf9b000000ffffull, 0x00cf93000000ffffull};
    memcpy(ram + GDT_GPA, gdt, sizeof gdt);
    uint32_t stride = (uint32_t)(qp_h1 - qp_h0);
    for (int v = 0; v < 8; v++) {
        uint32_t h = CODE_GPA + (uint32_t)(qp_h0 - qp_guest) + v * stride;
        uint8_t *g = ram + IDT_GPA + (0x40 + v) * 8;
        g[0] = h; g[1] = h >> 8; g[2] = 0x08; g[3] = 0; g[4] = 0; g[5] = 0x8e; g[6] = h >> 16; g[7] = h >> 24;
    }
}

static int set_region(uint32_t slot, uint64_t gpa, uint64_t size, void *uaddr) {
    struct region r = {.slot = slot, .flags = 0, .gpa = gpa, .size = size, .uaddr = (uint64_t)(uintptr_t)uaddr};
    return (int)io(vmfd, R_SET_USER_MEMORY_REGION, &r);
}

static int protected_mode(void) {
    struct sregs s;
    if (io(vcpufd, R_GET_SREGS, &s) < 0) return -1;
    s.cs = flat(0x08, 0xb);
    s.ds = s.es = s.fs = s.gs = s.ss = flat(0x10, 0x3);
    s.gdt.base = GDT_GPA;
    s.gdt.limit = 3 * 8 - 1;
    s.idt.base = IDT_GPA;
    s.idt.limit = 256 * 8 - 1;
    s.cr0 = 0x11;          /* PE, ET */
    s.cr4 = 0x200;         /* OSFXSR: SSE instructions */
    s.efer = 0;
    if (io(vcpufd, R_SET_SREGS, &s) < 0) return -1;
    struct regs r = {0};
    r.r[6] = STACK_TOP;
    r.r[16] = CODE_GPA;
    r.r[17] = 2;
    return io(vcpufd, R_SET_REGS, &r) < 0 ? -1 : 0;
}

/* ---- background helpers ---- */

static void on_sig(int s) { (void)s; }
struct later { int kind; useconds_t delay; uint64_t arg; };
static void *later_thread(void *p) {
    struct later *l = p;
    usleep(l->delay);
    if (l->kind == 0) { /* SIGNAL_MSI */
        struct msi m = {.addr_lo = 0xfee00000, .addr_hi = 0, .data = (uint32_t)l->arg};
        io(vmfd, R_SIGNAL_MSI, &m);
    } else if (l->kind == 1) { /* eventfd write (irqfd) */
        uint64_t one = 1;
        if (write((int)l->arg, &one, 8) != 8) perror("eventfd write");
    } else if (l->kind == 2) { /* kick the vCPU thread with a signal */
        syscall(SYS_tgkill, getpid(), vcpu_tid, SIGUSR1);
    }
    return NULL;
}
static pthread_t later_start(struct later *l) {
    pthread_t t;
    pthread_create(&t, NULL, later_thread, l);
    return t;
}

int main(int argc, char **argv) {
    verbose = argc > 1 && strcmp(argv[1], "-v") == 0;
    setvbuf(stdout, NULL, _IOLBF, 0);
    vcpu_tid = (int)syscall(SYS_gettid);
    struct sigaction sa = {.sa_handler = on_sig};
    sigaction(SIGUSR1, &sa, NULL);

    sysfd = open("/dev/kvm", O_RDWR | O_CLOEXEC);
    if (sysfd < 0) { perror("open /dev/kvm"); return 99; }

    /* 1. the system descriptor */
    check(ioi(sysfd, R_GET_API_VERSION, 0) == 12, "GET_API_VERSION", NULL);
    {
        char missing[256] = "";
        int n = 0;
        for (unsigned i = 0; i < sizeof caps_needed / sizeof caps_needed[0]; i++)
            if (ioi(sysfd, R_CHECK_EXTENSION, caps_needed[i]) <= 0)
                n += snprintf(missing + n, sizeof missing - n, " %#x", caps_needed[i]);
        check(missing[0] == 0, "CHECK_EXTENSION (24 caps)", missing[0] ? "missing:%s" : NULL, missing);
    }
    long mmap_size = ioi(sysfd, R_GET_VCPU_MMAP_SIZE, 0);
    check(mmap_size >= 4096, "GET_VCPU_MMAP_SIZE", "%ld", mmap_size);
    {
        struct { uint32_t n, idx[255]; } l = {.n = 0};
        long r = io(sysfd, R_GET_MSR_INDEX_LIST, &l);
        uint32_t want = l.n;
        if (r == -E2BIG) { l.n = want; r = io(sysfd, R_GET_MSR_INDEX_LIST, &l); }
        check(r == 0, "GET_MSR_INDEX_LIST", "%u entries (r=%ld)", l.n, r);
    }
    static struct { uint32_t n, pad; struct cpuid_ent e[256]; } cpuid;
    {
        long r = -E2BIG;
        uint32_t n = 4;
        int tries = 0;
        while (r == -E2BIG && n <= 256) { cpuid.n = n; r = io(sysfd, R_GET_SUPPORTED_CPUID, &cpuid); n *= 2; tries++; }
        uint32_t edx1 = 0;
        for (uint32_t i = 0; r == 0 && i < cpuid.n; i++) if (cpuid.e[i].function == 1) edx1 = cpuid.e[i].edx;
        check(r == 0 && cpuid.n > 0, "GET_SUPPORTED_CPUID (E2BIG retry)", "%u leaves after %d calls", cpuid.n, tries);
        check(edx1 & (1u << 9), "  leaf 1 EDX.APIC", "edx %#x", edx1);
        check(edx1 & (1u << 25), "  leaf 1 EDX.SSE", NULL);
    }
    uint64_t mce_cap = 0;
    check(io(sysfd, R_GET_MCE_CAP, &mce_cap) == 0, "X86_GET_MCE_CAP_SUPPORTED", "%#llx", (unsigned long long)mce_cap);

    /* 2. the VM */
    vmfd = (int)ioi(sysfd, R_CREATE_VM, 0);
    check(vmfd >= 0, "CREATE_VM", "fd %d", vmfd);
    if (vmfd < 0) return 100 + failed;
    struct enable_cap split = {.cap = 0x79, .args = {24}};
    check(io(vmfd, R_ENABLE_CAP, &split) == 0, "ENABLE_CAP split irqchip (0x79, 24)", NULL);
    uint64_t idmap = 0xfeffc000;
    check(io(vmfd, R_SET_IDENTITY_MAP_ADDR, &idmap) == 0, "SET_IDENTITY_MAP_ADDR", NULL);
    check(ioi(vmfd, R_SET_TSS_ADDR, 0xfeffd000) == 0, "SET_TSS_ADDR", NULL);
    {
        static struct { uint32_t n, flags; struct route r[24]; } rt;
        rt.n = 24;
        for (int i = 0; i < 24; i++) rt.r[i] = (struct route){.gsi = i, .type = 2};
        check(io(vmfd, R_SET_GSI_ROUTING, &rt) == 0, "SET_GSI_ROUTING (24 empty MSI)", NULL);
        rt.r[5].addr_lo = 0xfee00000; rt.r[5].data = 0x42;
        rt.r[6].addr_lo = 0xfee00000; rt.r[6].data = 0x43;
        check(io(vmfd, R_SET_GSI_ROUTING, &rt) == 0, "SET_GSI_ROUTING (gsi 5, 6 -> 0x42, 0x43)", NULL);
    }
    struct { uint64_t clock; uint32_t flags, pad[9]; } clk1 = {0}, clk2 = {0};
    _Static_assert(sizeof clk1 == 48, "clock");
    long c1 = io(vmfd, R_GET_CLOCK, &clk1);
    usleep(2000);
    long c2 = io(vmfd, R_GET_CLOCK, &clk2);
    check(c1 == 0 && c2 == 0 && clk2.clock > clk1.clock, "GET_CLOCK advances", "%llu -> %llu ns",
          (unsigned long long)clk1.clock, (unsigned long long)clk2.clock);
    clk1.clock = clk2.clock + 1000000000ull;
    clk1.flags = 0;
    check(io(vmfd, R_SET_CLOCK, &clk1) == 0, "SET_CLOCK", NULL);
    io(vmfd, R_GET_CLOCK, &clk2);
    check(clk2.clock >= clk1.clock, "  GET_CLOCK after SET_CLOCK", "%llu >= %llu", (unsigned long long)clk2.clock,
          (unsigned long long)clk1.clock);

    /* 3. memory: QEMU's pattern of whole, delete, split, alias */
    ram = mmap(NULL, RAM_SIZE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    memcpy(ram + CODE_GPA, qp_guest, qp_guest_end - qp_guest);
    memcpy(ram + REAL_GPA, qp_real, qp_real_end - qp_real);
    write_idt();
    memcpy(ram + 0x100000, "\xbe\xba\xfe\xca", 4); /* 0xcafebabe at RAM offset 1 MiB */
    check(set_region(0, 0, RAM_SIZE, ram) == 0, "SET_USER_MEMORY_REGION whole RAM", NULL);
    check(set_region(0, 0, 0, ram) == 0, "  delete slot 0", NULL);
    check(set_region(0, 0, 0xc0000, ram) == 0, "  slot 0: 0..0xc0000 (4 KiB granular)", NULL);
    check(set_region(2, 0xc0000, RAM_SIZE - 0xc0000, ram + 0xc0000) == 0, "  slot 2: the rest", NULL);
    check(set_region(1, ALIAS_GPA, 0x10000, ram + 0x100000) == 0, "  slot 1: alias of RAM+1MiB at 256MiB", NULL);

    /* 4. the vCPU */
    vcpufd = (int)ioi(vmfd, R_CREATE_VCPU, 0);
    check(vcpufd >= 0, "CREATE_VCPU", "fd %d", vcpufd);
    if (vcpufd < 0) return 100 + failed;
    run = mmap(NULL, mmap_size, PROT_READ | PROT_WRITE, MAP_SHARED, vcpufd, 0);
    check(run != MAP_FAILED, "mmap run page", NULL);
    if (run == MAP_FAILED) return 100 + failed;
    check(io(vcpufd, R_SET_CPUID2, &cpuid) == 0, "SET_CPUID2", NULL);
    {
        uint64_t banks = mce_cap & 0xff;
        uint64_t mcg = (mce_cap & ~0xffull) | (banks == 0 || banks > 10 ? 10 : banks); /* QEMU asks for 10 */
        check(io(vcpufd, R_SETUP_MCE, &mcg) == 0, "X86_SETUP_MCE", "%#llx", (unsigned long long)mcg);
    }
    /* QEMU's reset: put every piece of state, read it back */
    {
        struct regs r;
        check(io(vcpufd, R_GET_REGS, &r) == 0, "GET_REGS", "rip %#llx", (unsigned long long)r.r[16]);
        struct sregs s;
        long gs = io(vcpufd, R_GET_SREGS, &s);
        check(gs == 0 && s.cs.sel == 0xf000 && s.cs.base == 0xffff0000, "GET_SREGS (reset state)", "cs %#x base %#llx",
              s.cs.sel, (unsigned long long)s.cs.base);
        static uint8_t xs[4096];
        memset(xs, 0, sizeof xs);
        xs[0] = 0x7f; xs[1] = 0x03;                    /* FCW 0x37f */
        uint32_t mxcsr = 0x7f80;                        /* round toward zero, all masked */
        memcpy(xs + 24, &mxcsr, 4);
        uint64_t bv = 3;                                /* XSTATE_BV: x87 | SSE */
        memcpy(xs + 512, &bv, 8);
        check(io(vcpufd, R_SET_XSAVE, xs) == 0, "SET_XSAVE", NULL);
        memset(xs, 0, sizeof xs);
        long gx = io(vcpufd, R_GET_XSAVE, xs);
        uint32_t back;
        memcpy(&back, xs + 24, 4);
        check(gx == 0 && back == 0x7f80, "  GET_XSAVE: MXCSR round trip", "%#x", back);
        struct xcrs x = {.nr = 1, .x = {{.xcr = 0, .value = 1}}};
        check(io(vcpufd, R_SET_XCRS, &x) == 0, "SET_XCRS (XCR0 = 1)", NULL);
        memset(&x, 0, sizeof x);
        long gxc = io(vcpufd, R_GET_XCRS, &x);
        check(gxc == 0 && x.nr >= 1 && x.x[0].xcr == 0 && (x.x[0].value & 1), "  GET_XCRS", "nr %u xcr0 %#llx", x.nr,
              (unsigned long long)x.x[0].value);
        uint8_t ev[64];
        check(io(vcpufd, R_GET_VCPU_EVENTS, ev) == 0, "GET_VCPU_EVENTS", NULL);
        check(io(vcpufd, R_SET_VCPU_EVENTS, ev) == 0, "  SET_VCPU_EVENTS (as read)", NULL);
        uint32_t mp = 0;
        check(io(vcpufd, R_SET_MP_STATE, &mp) == 0, "SET_MP_STATE runnable", NULL);
        mp = 99;
        check(io(vcpufd, R_GET_MP_STATE, &mp) == 0 && mp == 0, "  GET_MP_STATE", "%u", mp);
        struct debugregs d = {.db = {0x1234}, .dr6 = 0xffff0ff0, .dr7 = 0x400};
        check(io(vcpufd, R_SET_DEBUGREGS, &d) == 0, "SET_DEBUGREGS", NULL);
        memset(&d, 0, sizeof d);
        long gd = io(vcpufd, R_GET_DEBUGREGS, &d);
        check(gd == 0 && d.db[0] == 0x1234 && d.dr7 == 0x400 && (d.dr6 & 0xffff0ff0) == 0xffff0ff0, "  GET_DEBUGREGS",
              "db0 %#llx dr6 %#llx dr7 %#llx", (unsigned long long)d.db[0], (unsigned long long)d.dr6,
              (unsigned long long)d.dr7);
        uint64_t val = 0;
        struct one_reg o = {.id = 0x2030000300000000ull, .addr = (uint64_t)(uintptr_t)&val};
        check(io(vcpufd, R_GET_ONE_REG, &o) == 0, "GET_ONE_REG 0x2030000300000000", "%#llx", (unsigned long long)val);
        check(io(vcpufd, R_SET_ONE_REG, &o) == 0, "  SET_ONE_REG (as read)", NULL);
        static uint8_t lapic[1024];
        long gl = io(vcpufd, R_GET_LAPIC, lapic);
        uint32_t ver;
        memcpy(&ver, lapic + 0x30, 4);
        check(gl == 0 && (ver & 0xff) != 0, "GET_LAPIC", "version %#x", ver);
        uint32_t svr = 0x1ff, lvt0 = 0x700; /* software enabled; LINT0 ExtINT (the BIOS virtual wire) */
        memcpy(lapic + 0xf0, &svr, 4);
        memcpy(lapic + 0x350, &lvt0, 4);
        check(io(vcpufd, R_SET_LAPIC, lapic) == 0, "  SET_LAPIC (SVR 0x1ff, LINT0 ExtINT)", NULL);
        memset(lapic, 0, sizeof lapic);
        io(vcpufd, R_GET_LAPIC, lapic);
        memcpy(&svr, lapic + 0xf0, 4);
        check(svr == 0x1ff, "  GET_LAPIC: SVR round trip", "%#x", svr);
        uint64_t vapic = 0;
        check(io(vcpufd, R_SET_VAPIC_ADDR, &vapic) == 0, "SET_VAPIC_ADDR", NULL);
        static struct { uint32_t n, pad; struct msr_ent e[16]; } m;
        const uint32_t idx[] = {0x174, 0x175, 0x176, 0x277, 0xc0000081, 0xc0000082, 0xc0000083, 0xc0000084, 0xc0000102,
                                0xc0000103, 0x10, 0x3b, 0x1a0};
        m.n = sizeof idx / sizeof idx[0];
        for (uint32_t i = 0; i < m.n; i++) m.e[i] = (struct msr_ent){.index = idx[i], .data = 0};
        m.e[3].data = 0x0007040600070406ull; /* PAT, as QEMU writes it */
        m.e[12].data = 1;                    /* MISC_ENABLE fast strings */
        long sm = io(vcpufd, R_SET_MSRS, &m);
        check(sm == (long)m.n, "SET_MSRS (QEMU's base set)", "%ld of %u", sm, m.n);
        m.e[3].data = 0;
        long gm = io(vcpufd, R_GET_MSRS, &m);
        check(gm == (long)m.n && m.e[3].data == 0x0007040600070406ull, "  GET_MSRS: PAT round trip", "%ld, pat %#llx", gm,
              (unsigned long long)m.e[3].data);
    }

    /* 5. real mode, the way SeaBIOS starts */
    {
        struct sregs s;
        io(vcpufd, R_GET_SREGS, &s);
        struct seg rm = {.base = 0, .limit = 0xffff, .sel = 0, .type = 0xb, .present = 1, .s = 1};
        s.cs = rm;
        rm.type = 3;
        s.ds = s.es = s.fs = s.gs = s.ss = rm;
        s.cr0 = 0x60000010;
        s.cr4 = 0;
        s.efer = 0;
        io(vcpufd, R_SET_SREGS, &s);
        struct regs r = {0};
        r.r[16] = REAL_GPA;
        r.r[17] = 2;
        io(vcpufd, R_SET_REGS, &r);
        struct exit e = do_run();
        int ok = e.ret == 0 && e.reason == EXIT_IO && e.port == P_REPORT && e.io_dir == 1 && e.io_size == 1 &&
                 run[e.data_off] == 0x77;
        check(ok, "RUN real mode: OUT 0x10, al", "%s", describe(&e));
        e = do_run();
        check(is_cmd_request(&e), "  then IN 0x14", "%s", describe(&e));
    }

    /* 6. protected mode: the exits QEMU emulates */
    protected_mode();
    io(vcpufd, R_SET_XSAVE, (uint8_t[4096]){0}); /* clean FPU before SSE use */
    {
        static uint8_t xs[4096];
        memset(xs, 0, sizeof xs);
        xs[0] = 0x7f; xs[1] = 0x03;
        uint32_t mxcsr = 0x7f80;
        memcpy(xs + 24, &mxcsr, 4);
        uint64_t bv = 3;
        memcpy(xs + 512, &bv, 8);
        io(vcpufd, R_SET_XSAVE, xs);
    }
    struct exit e = run_until_cmd();
    check(is_cmd_request(&e), "RUN protected mode: IN 0x14", "%s", describe(&e));
    uint32_t v = 0;

    e = command(1);
    check(report_of(&e, &v) && v == 0x5a5a1234 && e.io_size == 4, "OUT 0x10, eax", "%#x size %u", v, e.io_size);
    to_next_cmd();

    answer_cmd(2);
    e = do_run();
    int in_ok = e.ret == 0 && e.reason == EXIT_IO && e.port == P_INPUT && e.io_dir == 0 && e.io_size == 4;
    if (in_ok) { uint32_t x = 0x0f0f1234; memcpy(run + e.data_off, &x, 4); }
    e = run_until_cmd();
    check(in_ok && report_of(&e, &v) && v == ~0x0f0f1234u, "IN eax, 0x11 (value from the VMM)", "%#x", v);
    to_next_cmd();

    answer_cmd(3);
    e = do_run();
    int st = e.ret == 0 && e.reason == EXIT_MMIO && e.mmio_write && e.mmio_addr == MMIO_GPA && e.mmio_len == 4 &&
             (uint32_t)e.mmio_data == 0x12345678;
    check(st, "MMIO store (exit, data)", "%s addr %#llx data %#llx", describe(&e), (unsigned long long)e.mmio_addr,
          (unsigned long long)e.mmio_data);
    e = do_run();
    int ld = e.ret == 0 && e.reason == EXIT_MMIO && !e.mmio_write && e.mmio_addr == MMIO_GPA + 4 && e.mmio_len == 4;
    if (ld) { uint64_t x = 0xdeadbeef; memcpy(run + RP_UNION + 8, &x, 8); }
    e = run_until_cmd();
    check(ld && report_of(&e, &v) && v == 0xdeadbeef, "MMIO load (value from the VMM)", "%#x", v);
    to_next_cmd();

    answer_cmd(4);
    e = do_run();
    {
        int ok = e.ret == 0 && e.reason == EXIT_IO && e.port == P_STRING && e.io_dir == 1 && e.io_size == 1;
        char got[8] = "";
        uint32_t taken = 0;
        while (ok && taken < 4) { /* one exit may carry several bytes (count) */
            memcpy(got + taken, run + e.data_off, e.count);
            taken += e.count;
            if (taken < 4) { e = do_run(); ok = e.ret == 0 && e.reason == EXIT_IO && e.port == P_STRING; }
        }
        check(ok && memcmp(got, "QEMU", 4) == 0, "rep outsb (string port I/O)", "got '%.4s' %s", got, describe(&e));
        e = run_until_cmd();
        check(is_cmd_request(&e), "  then IN 0x14", "%s", describe(&e));
    }

    /* memory slots: alias, guest write visible to the VMM, delete and move */
    answer_cmd(9);
    e = do_run();
    if (e.ret == 0 && e.port == P_INPUT) { uint32_t a = ALIAS_GPA; memcpy(run + e.data_off, &a, 4); }
    e = run_until_cmd();
    check(report_of(&e, &v) && v == 0xcafebabe, "read through the alias slot", "%#x", v);
    to_next_cmd();
    answer_cmd(12);
    e = do_run();
    if (e.ret == 0 && e.port == P_INPUT) { uint32_t a = 0x3000; memcpy(run + e.data_off, &a, 4); }
    e = do_run();
    if (e.ret == 0 && e.port == P_INPUT) { uint32_t a = 0x11223344; memcpy(run + e.data_off, &a, 4); }
    e = run_until_cmd();
    uint32_t seen;
    memcpy(&seen, ram + 0x3000, 4);
    check(is_cmd_request(&e) && seen == 0x11223344, "guest write seen in the VMM's mapping", "%#x", seen);
    check(set_region(1, 0, 0, ram + 0x100000) == 0 && set_region(1, MOVED_GPA, 0x10000, ram + 0x100000) == 0,
          "delete slot 1, re-add at 512 MiB", NULL);
    answer_cmd(9);
    e = do_run();
    if (e.ret == 0 && e.port == P_INPUT) { uint32_t a = MOVED_GPA; memcpy(run + e.data_off, &a, 4); }
    e = run_until_cmd();
    check(report_of(&e, &v) && v == 0xcafebabe, "read through the moved slot", "%#x", v);
    to_next_cmd();
    answer_cmd(9);
    e = do_run();
    if (e.ret == 0 && e.port == P_INPUT) { uint32_t a = ALIAS_GPA; memcpy(run + e.data_off, &a, 4); }
    e = do_run();
    int gone = e.ret == 0 && e.reason == EXIT_MMIO && !e.mmio_write && e.mmio_addr == ALIAS_GPA;
    if (gone) { uint64_t x = 0x600d; memcpy(run + RP_UNION + 8, &x, 8); }
    e = run_until_cmd();
    check(gone && report_of(&e, &v) && v == 0x600d, "old alias address is MMIO now", "%#x", v);
    to_next_cmd();

    /* SSE state from SET_XSAVE reaches the guest */
    e = command(13);
    check(report_of(&e, &v) && v == 0x7f80, "guest MXCSR = SET_XSAVE's", "%#x", v);
    to_next_cmd();

    /* ioeventfd: an MMIO doorbell and a port doorbell, neither exits */
    {
        int efd = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC), pfd = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
        struct ioevent iev = {.addr = DOORBELL_GPA, .len = 4, .fd = efd};
        check(io(vmfd, R_IOEVENTFD, &iev) == 0, "IOEVENTFD mmio, len 4", NULL);
        struct ioevent pev = {.datamatch = 0x77, .addr = P_DOORBELL, .len = 2, .fd = pfd, .flags = 3};
        check(io(vmfd, R_IOEVENTFD, &pev) == 0, "IOEVENTFD pio, datamatch", NULL);
        e = command(11);
        uint64_t cnt = 0;
        check(is_cmd_request(&e) && read(efd, &cnt, 8) == 8 && cnt == 1, "  mmio doorbell signals, no exit", "%s", describe(&e));
        e = command(14);
        cnt = 0;
        check(is_cmd_request(&e) && read(pfd, &cnt, 8) == 8 && cnt == 1, "  port doorbell signals, no exit", "%s", describe(&e));
        iev.flags = 4;
        pev.flags = 7;
        check(io(vmfd, R_IOEVENTFD, &iev) == 0 && io(vmfd, R_IOEVENTFD, &pev) == 0, "  deassign both", NULL);
        answer_cmd(11);
        e = do_run();
        check(e.ret == 0 && e.reason == EXIT_MMIO && e.mmio_addr == DOORBELL_GPA, "  deassigned doorbell exits again", "%s", describe(&e));
        e = run_until_cmd();
    }

    /* interrupts: the 8259's output through INTERRUPT and the window exit */
    memset(vectors_seen, 0, sizeof vectors_seen);
    answer_cmd(6); /* sti; spin until a handler sets the flag */
    run[RP_REQUEST_IRQ_WINDOW] = 1;
    e = do_run();
    check(e.ret == 0 && e.reason == EXIT_IRQ_WINDOW_OPEN && run[RP_READY_FOR_IRQ] && run[RP_IF_FLAG],
          "request window -> IRQ_WINDOW_OPEN", "%s ready %u if %u", describe(&e), run[RP_READY_FOR_IRQ], run[RP_IF_FLAG]);
    run[RP_REQUEST_IRQ_WINDOW] = 0;
    uint32_t vec = 0x41;
    check(io(vcpufd, R_INTERRUPT, &vec) == 0, "INTERRUPT 0x41", NULL);
    e = run_until_cmd();
    check(report_of(&e, &v) && v == 0x41 && vectors_seen[0x41] == 1, "  handler 0x41 ran", "flag %#x", v);
    to_next_cmd();

    /* the local APIC: on, then MSI from another thread, IRQ_LINE through a route, irqfd, its timer */
    e = command(10);
    check(report_of(&e, &v) && (v & 0xff) != 0, "guest enables its LAPIC (SVR)", "version %#x", v);
    to_next_cmd();
    struct later lm = {.kind = 0, .delay = 20000, .arg = 0x40};
    pthread_t t = later_start(&lm);
    e = command(5); /* sti; hlt */
    pthread_join(t, NULL);
    check(report_of(&e, &v) && v == 0x40, "HLT, SIGNAL_MSI 0x40 from a thread wakes it", "%s flag %#x", describe(&e), v);
    to_next_cmd();
    {
        struct { uint32_t irq, level; } line = {5, 1};
        answer_cmd(6);
        check(io(vmfd, R_IRQ_LINE, &line) == 0, "IRQ_LINE gsi 5 high (route -> 0x42)", NULL);
        e = run_until_cmd();
        check(report_of(&e, &v) && v == 0x42, "  handler 0x42 ran", "%s", describe(&e));
        line.level = 0;
        io(vmfd, R_IRQ_LINE, &line);
        to_next_cmd();
    }
    {
        int efd = eventfd(0, EFD_CLOEXEC);
        struct irqfd_arg a = {.fd = efd, .gsi = 6};
        check(io(vmfd, R_IRQFD, &a) == 0, "IRQFD gsi 6 (route -> 0x43)", NULL);
        struct later li = {.kind = 1, .delay = 20000, .arg = (uint64_t)efd};
        t = later_start(&li);
        e = command(6);
        pthread_join(t, NULL);
        check(report_of(&e, &v) && v == 0x43, "  eventfd write from a thread delivers 0x43", "%s", describe(&e));
        to_next_cmd();
        a.flags = 1;
        check(io(vmfd, R_IRQFD, &a) == 0, "  IRQFD deassign", NULL);
    }
    {
        struct timespec t0, t1;
        clock_gettime(CLOCK_MONOTONIC, &t0);
        e = command(7);
        clock_gettime(CLOCK_MONOTONIC, &t1);
        long us = (t1.tv_sec - t0.tv_sec) * 1000000 + (t1.tv_nsec - t0.tv_nsec) / 1000;
        check(report_of(&e, &v) && v == 0x44, "LAPIC timer one-shot -> 0x44", "%s, %ld us", describe(&e), us);
        to_next_cmd();
    }

    /* leaving RUN: immediate_exit, and a signal while the guest spins with interrupts off */
    answer_cmd(8); /* the pending IN may be completed by the immediate-exit RUN itself */
    run[RP_IMMEDIATE_EXIT] = 1;
    long r = ioi(vcpufd, R_RUN, 0);
    check(r == -EINTR, "immediate_exit -> EINTR", "%ld", r);
    run[RP_IMMEDIATE_EXIT] = 0;
    {
        struct later lk = {.kind = 2, .delay = 30000};
        t = later_start(&lk);
        r = ioi(vcpufd, R_RUN, 0);
        pthread_join(t, NULL);
        check(r == -EINTR, "signal ends RUN of a spinning guest", "%ld reason %u", r, rp32(RP_EXIT_REASON));
    }

    printf("qemuprobe: %d passed, %d failed\n", passed, failed);
    return failed;
}
