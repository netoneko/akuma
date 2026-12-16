/*
 * SPDX-License-Identifier: BSD-2-Clause
 *
 * hciprobe: checks Akuma's HCI user-channel socket against what a userspace
 * Bluetooth host needs from it, and drives a controller far enough to prove
 * the transport.
 *
 *   hciprobe             ABI checks, HCI_Reset, Read_Local_Version, Read_BD_ADDR
 *   hciprobe scan [s]    ... then an inquiry of about s seconds (default 5)
 *   hciprobe connect AA:BB:CC:DD:EE:FF
 *                        ... then an ACL link to the device and one L2CAP
 *                        Information Request / Response over it, which moves
 *                        ACL data both ways, then a disconnect
 *
 * Constants and layouts are the public Linux userspace ABI (AF_BLUETOOTH 31,
 * BTPROTO_HCI 1, struct sockaddr_hci of three u16s, HCI_CHANNEL_USER 1) and the
 * Bluetooth Core Specification (HCI commands and events, L2CAP signalling).
 * Each line printed is "ok <what>", "FAIL <what>" or "info <what>"; the exit
 * status is the number of failures.
 */
#include <errno.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#define AF_BT 31
#define BTPROTO_HCI 1
#define CH_RAW 0
#define CH_USER 1

struct sockaddr_hci { uint16_t family, dev, channel; };

static int fails;

static void check(int ok, const char *what) {
	printf("%s %s\n", ok ? "ok" : "FAIL", what);
	if (!ok) fails++;
}

static long now_ms(void) {
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int bind_to(int fd, uint16_t dev, uint16_t ch) {
	struct sockaddr_hci a = { AF_BT, dev, ch };
	return bind(fd, (struct sockaddr *)&a, sizeof a);
}

static int send_cmd(int fd, uint16_t op, const void *p, uint8_t n) {
	uint8_t b[260] = { 0x01, op & 0xff, op >> 8, n };
	memcpy(b + 4, p, n);
	return write(fd, b, 4 + n) == 4 + n ? 0 : -1;
}

/* Read packets until one matches; 0 on timeout. */
static int read_pkt(int fd, uint8_t *b, int cap, int ms) {
	long end = now_ms() + ms;
	for (;;) {
		long left = end - now_ms();
		if (left <= 0) return 0;
		struct pollfd p = { fd, POLLIN, 0 };
		if (poll(&p, 1, (int)left) <= 0) continue;
		int n = read(fd, b, cap);
		if (n > 0) return n;
		if (n < 0 && errno != EAGAIN) return -1;
	}
}

/* Wait for Command Complete (or Status) for `op`; return params after status. */
static int cmd_sync(int fd, uint16_t op, const void *p, uint8_t n, uint8_t *ret, int cap) {
	uint8_t b[300];
	if (send_cmd(fd, op, p, n)) return -1;
	long end = now_ms() + 3000;
	while (now_ms() < end) {
		int m = read_pkt(fd, b, sizeof b, 3000);
		if (m <= 0) return -1;
		if (b[0] == 0x04 && b[1] == 0x0e && m >= 7 && (b[4] | b[5] << 8) == op) {
			int k = m - 6 < cap ? m - 6 : cap;
			memcpy(ret, b + 6, k);
			return b[6] == 0 ? k : -(int)b[6];
		}
		if (b[0] == 0x04 && b[1] == 0x0f && m >= 7 && (b[5] | b[6] << 8) == op)
			return b[3] == 0 ? 0 : -(int)b[3];
	}
	return -1;
}

static void put_addr(const uint8_t *a) {
	printf("%02X:%02X:%02X:%02X:%02X:%02X", a[5], a[4], a[3], a[2], a[1], a[0]);
}

static int parse_addr(const char *s, uint8_t *a) {
	unsigned v[6];
	if (sscanf(s, "%x:%x:%x:%x:%x:%x", &v[0], &v[1], &v[2], &v[3], &v[4], &v[5]) != 6) return -1;
	for (int i = 0; i < 6; i++) a[5 - i] = (uint8_t)v[i];
	return 0;
}

static void abi_checks(int fd) {
	int s2 = socket(AF_BT, SOCK_RAW | SOCK_CLOEXEC, BTPROTO_HCI);
	check(s2 >= 0, "a second socket opens");
	errno = 0;
	check(bind_to(s2, 0, CH_RAW) < 0 && errno == EOPNOTSUPP, "HCI_CHANNEL_RAW is refused with EOPNOTSUPP");
	errno = 0;
	check(bind_to(s2, 3, CH_USER) < 0 && errno == ENODEV, "a missing controller is ENODEV");
	errno = 0;
	check(bind_to(s2, 0, CH_USER) < 0 && errno == EBUSY, "the user channel is exclusive (EBUSY)");
	close(s2);
	errno = 0;
	check(socket(AF_BT, SOCK_STREAM, BTPROTO_HCI) < 0, "SOCK_STREAM is refused");

	uint8_t b[300];
	errno = 0;
	check(read(fd, b, sizeof b) < 0 && errno == EAGAIN, "an empty nonblocking read is EAGAIN");
	uint8_t bad[] = { 0x01, 0x03, 0x0c, 0x01 };
	errno = 0;
	check(write(fd, bad, sizeof bad) < 0 && errno == EINVAL, "a command whose length lies is EINVAL");
	uint8_t ev[] = { 0x04, 0x0e, 0x00 };
	errno = 0;
	check(write(fd, ev, sizeof ev) < 0 && errno == EOPNOTSUPP, "writing an event is EOPNOTSUPP");

	struct sockaddr_hci a;
	socklen_t al = sizeof a;
	check(getsockname(fd, (struct sockaddr *)&a, &al) == 0 && a.family == AF_BT && a.dev == 0 && a.channel == CH_USER,
	      "getsockname names the binding");
}

static void readiness(int fd) {
	int ep = epoll_create1(EPOLL_CLOEXEC);
	struct epoll_event e = { .events = EPOLLIN | EPOLLET };
	e.data.fd = fd;
	check(ep >= 0 && epoll_ctl(ep, EPOLL_CTL_ADD, fd, &e) == 0, "epoll takes the socket (edge-triggered)");
	struct epoll_event out;
	check(epoll_wait(ep, &out, 1, 50) == 0, "nothing queued: epoll_wait times out");
	uint8_t no[1];
	check(send_cmd(fd, 0x1009, no, 0) == 0, "Read_BD_ADDR written");
	check(epoll_wait(ep, &out, 1, 2000) == 1 && (out.events & EPOLLIN), "its event makes the socket readable");
	uint8_t b[300];
	int n = read(fd, b, sizeof b);
	check(n >= 7 && b[0] == 0x04 && b[1] == 0x0e, "one read returns one whole event, type byte first");
	close(ep);
}

static void scan(int fd, int secs) {
	uint8_t inq[] = { 0x33, 0x8b, 0x9e, (uint8_t)((secs * 100 + 127) / 128), 0 };
	uint8_t mode = 1; /* inquiry results with RSSI */
	uint8_t r[8];
	cmd_sync(fd, 0x0c45, &mode, 1, r, sizeof r);
	check(send_cmd(fd, 0x0401, inq, sizeof inq) == 0, "HCI_Inquiry written");
	uint8_t b[300];
	int found = 0, done = 0;
	long end = now_ms() + secs * 1000 + 3000;
	while (!done && now_ms() < end) {
		int n = read_pkt(fd, b, sizeof b, 1000);
		if (n <= 0 || b[0] != 0x04) continue;
		if (b[1] == 0x01) done = 1;
		if ((b[1] == 0x02 || b[1] == 0x22 || b[1] == 0x2f) && n > 10) {
			printf("info found ");
			put_addr(b + 4);
			if (b[1] != 0x02) printf(" rssi %d", (int8_t)b[4 + 6 + 1 + 1 + 3 + 2]);
			printf(" class %02x%02x%02x\n", b[b[1] == 0x02 ? 14 : 13], b[b[1] == 0x02 ? 13 : 12],
			       b[b[1] == 0x02 ? 12 : 11]);
			found++;
		}
	}
	check(done, "Inquiry Complete arrived");
	printf("info %d inquiry result(s)\n", found);
}

static void connect_l2cap(int fd, const char *addr_s) {
	uint8_t p[13] = { 0 };
	if (parse_addr(addr_s, p)) { check(0, "address parses"); return; }
	p[6] = 0x18; p[7] = 0xcc; /* DM1..DH5 packet types */
	p[8] = 0x01;              /* page scan repetition R1 */
	p[11] = 0x01;             /* allow role switch */
	check(send_cmd(fd, 0x0405, p, 13) == 0, "HCI_Create_Connection written");
	uint8_t b[1100];
	int handle = -1;
	long end = now_ms() + 15000;
	while (handle < 0 && now_ms() < end) {
		int n = read_pkt(fd, b, sizeof b, 1000);
		if (n <= 0 || b[0] != 0x04) continue;
		if (b[1] == 0x0f && b[3] != 0) { printf("info create connection status 0x%02x\n", b[3]); break; }
		if (b[1] == 0x03) {
			if (b[3] == 0) handle = b[4] | (b[5] & 0x0f) << 8;
			else { printf("info connection failed 0x%02x\n", b[3]); break; }
		}
	}
	check(handle >= 0, "ACL link up (Connection Complete)");
	if (handle < 0) return;
	printf("info handle 0x%03x\n", handle);

	/* L2CAP Information Request (extended features) on the signalling channel. */
	uint8_t acl[] = { 0x02, handle & 0xff, (handle >> 8) | 0x20, 10, 0, /* ACL hdr, PB=start */
	                  6, 0, 1, 0,                                     /* L2CAP len 6, CID 1 */
	                  0x0a, 0x42, 2, 0, 2, 0 };                       /* Info Req id 0x42 type 2 */
	check(write(fd, acl, sizeof acl) == sizeof acl, "ACL packet written (L2CAP Information Request)");
	int got = 0;
	end = now_ms() + 5000;
	while (!got && now_ms() < end) {
		int n = read_pkt(fd, b, sizeof b, 1000);
		if (n > 13 && b[0] == 0x02 && b[9] == 0x0b && b[10] == 0x42) {
			printf("info L2CAP Information Response result %d features 0x%02x%02x%02x%02x\n",
			       b[15] | b[16] << 8, n > 20 ? b[20] : 0, n > 19 ? b[19] : 0, n > 18 ? b[18] : 0, n > 17 ? b[17] : 0);
			got = 1;
		} else if (n > 0 && b[0] == 0x02) {
			printf("info ACL in, %d bytes, L2CAP code 0x%02x\n", n, n > 9 ? b[9] : 0);
		}
	}
	check(got, "ACL packet received (L2CAP Information Response)");
	uint8_t d[3] = { handle & 0xff, handle >> 8, 0x13 };
	send_cmd(fd, 0x0406, d, 3);
	end = now_ms() + 5000;
	int gone = 0;
	while (!gone && now_ms() < end) {
		int n = read_pkt(fd, b, sizeof b, 1000);
		if (n > 3 && b[0] == 0x04 && b[1] == 0x05) gone = 1;
	}
	check(gone, "Disconnection Complete");
}

int main(int argc, char **argv) {
	int fd = socket(AF_BT, SOCK_RAW | SOCK_NONBLOCK | SOCK_CLOEXEC, BTPROTO_HCI);
	check(fd >= 0, "socket(AF_BLUETOOTH, SOCK_RAW, BTPROTO_HCI)");
	if (fd < 0) { printf("info errno %d\n", errno); return 1; }
	check(bind_to(fd, 0, CH_USER) == 0, "bind hci0 on HCI_CHANNEL_USER");
	if (fails) { printf("info errno %d\n", errno); return fails; }

	abi_checks(fd);

	uint8_t r[64];
	check(cmd_sync(fd, 0x0c03, r, 0, r, sizeof r) >= 0, "HCI_Reset completes");
	int n = cmd_sync(fd, 0x1001, r, 0, r, sizeof r);
	check(n >= 9, "Read_Local_Version_Information completes");
	if (n >= 9)
		printf("info HCI %u rev 0x%04x LMP %u manufacturer 0x%04x subversion 0x%04x\n", r[1], r[2] | r[3] << 8,
		       r[4], r[5] | r[6] << 8, r[7] | r[8] << 8);
	n = cmd_sync(fd, 0x1009, r, 0, r, sizeof r);
	check(n >= 7, "Read_BD_ADDR completes");
	if (n >= 7) { printf("info BD_ADDR "); put_addr(r + 1); printf("\n"); }

	readiness(fd);

	if (argc > 1 && !strcmp(argv[1], "scan")) scan(fd, argc > 2 ? atoi(argv[2]) : 5);
	if (argc > 2 && !strcmp(argv[1], "connect")) connect_l2cap(fd, argv[2]);

	close(fd);
	int again = socket(AF_BT, SOCK_RAW, BTPROTO_HCI);
	check(again >= 0 && bind_to(again, 0, CH_USER) == 0, "after close the controller can be bound again");
	close(again);
	printf("%s: %d failure(s)\n", fails ? "FAIL" : "PASS", fails);
	return fails;
}
