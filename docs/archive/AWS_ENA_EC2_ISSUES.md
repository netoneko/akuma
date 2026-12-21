# AWS ENA on EC2 — issues found during the first real-device contact (2026-12-21)

Status section of [the driver port notes](AWS_ENA_DRIVER.md); the experiment
ledger lives in [AKUMA_KERNEL_AMIS.md](AKUMA_KERNEL_AMIS.md). Session commit:
`ffbb0fd6` (create_cq layout fix + diagnostics) on top of the port commits
`04c29e1d`/`db00f8bb`.

What worked on the first contact: the PCI vendor dispatch (`1d0f:ec20` at
00:05.0, BAR at 0x80400000), the register probe, the reset handshake, admin
queue programming, and **five consecutive admin commands** (GET
DEVICE_ATTRIBUTES, GET MAX_QUEUES_EXT, GET AENQ_CONFIG, SET AENQ_CONFIG — all
completed SUCCESS by the device). The failure point is CREATE_CQ: status 6
(UNKNOWN_ERROR), extended status 0, DEV_STS stays READY (no fatal bit).

## Bug 1 — CREATE_CQ descriptor layout (FIXED)

The port packed `cq_depth:16 | msix_vector:16` into submission word 5. The
Amazon header (`ena_admin_aq_create_cq_cmd`) actually places:

- word 4 = byte 16 `cq_caps_1` (bit 5 interrupt-mode), byte 17 `cq_caps_2`
  (`cq_entry_size_words[4:0]`, **32-bit words**, valid 4 or 8), bytes 18-19
  `cq_depth`;
- word 5 = the whole 32-bit `msix_vector`;
- words 6-7 = `cq_ba` (`u32 low`, `u16 high`, `u16 MBZ`).

With the old layout the device read `cq_depth = 0` (not a power of two) —
exactly the UNKNOWN_ERROR observed. The simulated `model` enforced the same
misreading, so all 31 host tests passed against a wrong contract; the unit
test `create_cq_words_lay_out_the_amazon_command` now pins the header
layout. Lesson recorded for the port: **the model inherits the port's
reading of the header, so header-vs-code divergence is invisible until real
hardware**. Every struct should have been pinned against `/tmp/ena_ref/`
(the vendored amzn-drivers rev 77facd67 headers) by test at porting time;
CREATE_SQ, the caps registers, DeviceAttr, MaxQueues and CreatedCq were all
re-verified by hand against the header and are correct.

## Bug 2 — MAX_QUEUES_EXT parsed with the MAX_QUEUES_NUM layout (OPEN, prime suspect)

`supported_features` on this device (`0x14005986`) has bit 7 set, so
bring-up GETs MAX_QUEUES_EXT (feature 7) and parses it with the
`ena_admin_queue_feature_desc` (MAX_QUEUES_NUM) layout. But the EXT response
is `ena_admin_queue_ext_feature_desc`:

- word 0 = `version` byte (we read 1) + 3 reserved bytes;
- words 1-8 = per-direction queue **numbers and depths** (`max_tx_sq_num`,
  `max_tx_cq_num`, `max_rx_sq_num`, `max_rx_cq_num`, `max_tx_sq_depth`,
  `max_tx_cq_depth`, `max_rx_sq_depth`, `max_rx_cq_depth`);
- word 9 = `max_tx_header_size`; word 10 = per-packet descriptor limits.

The boot log's diag showed the misparse directly: `maxq_resp =
{00000001, 00000008, 00000008, 00000008}` became `max_sq_num=1` (the
version byte!), `max_sq_depth=8` (actually a queue *count*), `max_cq_num=8`,
`max_cq_depth=8`. The guards passed (1 ≥ 1, 8 ≥ MIN_IO_DEPTH 8), so the
driver computed **tx/rx depth = min(32, 8) = 8** and issued CREATE_CQ with
depth 8. Still OPEN: the surviving UNKNOWN_ERROR on CREATE_CQ is most likely
this — depth 8, and/or the EXT depths possibly being log2-encoded (check the
Linux ena_com usage of the EXT fields before trusting raw values). Fix
options, in order of preference: parse the EXT layout properly (per the
header, checking `version == ENA_FEATURE_MAX_QUEUE_EXT_VER`); or skip EXT
entirely and always fall through to MAX_QUEUES_NUM (direct values, already
hand-verified). Either way, re-run the t3.nano boot afterwards.

## Finding — interrupt-mode bit set unconditionally (mirrored from ena_com)

`ena_com_create_io_cq` ORs
`ENA_ADMIN_AQ_CREATE_CQ_CMD_INTERRUPT_MODE_ENABLED_MASK` into `cq_caps_1`
**unconditionally**, even for polling drivers — they simply never write the
unmask register, so no interrupt fires while completions still DMA. FreeBSD
binds IO CQs to real vectors starting at 1 (`ENA_IO_IRQ_IDX(0) = 1`; vector
0 belongs to the AENQ/admin). The driver now sends interrupt-mode + vector
1 and the model requires it. Whether the bit is actually required by EC2
firmware is **unproven** — every attempt that varied it also carried the
depth-8 bug, so the data is confounded. If CREATE_CQ still fails after Bug 2
is fixed, try interrupt_mode=0 (polling) and msix_vector=0 before assuming
worse.

## Process/infrastructure issues hit this session

1. **Security group created without its ingress rule.** The transfer SG
   existed with only the default egress; TCP/22 from the workstation was
   silently dropped (10 s hangs), which the custom ssh wrapper misreported
   as "Connection refused". `describe-security-groups` showed
   `"ingress": []`. Verify ingress rules exist, not just the group.
2. **`/bin/ssh` on Akuma is a minimal client, not OpenSSH** (125 KiB,
   ed25519-only): `-o` is rejected (parsed as a hostname), `-y` accepts a
   new host key, its known-hosts store is private, and its retry logic
   masks real errors. `~/.ssh/known_hosts` pre-seeding is ignored. Use
   `ssh -y -i key user@host`. The helper AMI logs in as **ec2-user** (not
   root) — the first failures were simply that. Host keys can be verified
   out-of-band from `aws ec2 get-console-output` (cloud-init prints them).
   stdin pipes through, which is the 1 GiB disk transfer channel
   (`gzip -c disk.raw | ssh ... 'cat > /tmp/x.gz'` — 1 GiB → 11.7 MB).
3. **The EBS volume was deleted before its snapshot existed** (round 3).
   Snapshot FIRST (`wait snapshot-completed`), then delete the volume, the
   helper, and the SG. Cost: one full re-transfer cycle.
4. **`akuma-comconsole` gates `puts` on its own `PRESENT` flag**, set only
   by `akuma_comconsole::init()`. The kernel uses its own serial module, so
   glue trace output was silently dropped until the kernel inits comconsole
   beside its own serial (now done in both boot paths). Same shape as the
   kernel's `putb_raw` — remember the sibling consoles are independent.
5. **Region discipline.** The CLI's default region is il-central-1 (the
   operator's akuma-stack host lives there). Every call passes `--region
   us-east-1`; one SG was created in the wrong region earlier and deleted.
   The lab, all snapshots, AMIs and instances live in us-east-1 / us-east-1a.
6. **Terraform `aws_internet_gateway` without `vpc_id`** creates an
   unattached gateway and `CreateRoute` then fails with "route table and
   gateway belong to different networks". Fixed in
   `../akuma-terraform/akuma-ami-lab/main.tf` (IGW carries `vpc_id`).
7. **`tofu`/AWS CLI query pitfalls:** `--query '.Status'` (leading dot) and
   nested `[[]]` flattens are parse errors that abort before the call runs
   (the attach never happened once); `aws ec2 wait volume-attached` does not
   exist (`volume-in-use` is the one). `stage-ssh-root.sh` wants options
   before DEST, refuses an existing DEST, and `--build-disk` shells out to
   `build-amd64.sh`, which refuses an existing output.

## Where the next session picks up

- Fix Bug 2 (parse EXT properly or skip to MAX_QUEUES_NUM), re-test against
  the model, then one more disk → snapshot → `tofu apply` → serial console
  round. Expected outcome: ENA up (MAC + DMA layout line), DHCP on eth0,
  then `ssh -i target/akuma-ami/ssh/lab-key root@<public-ip>` (sshd already
  binds port 22 in every boot; only the NIC was missing).
- If CREATE_CQ still errors: the diag line now prints VERSION/CAPS/DEV_STS,
  the DEVICE_ATTRIBUTES and queue-limit response words, and the failing
  completion's response words — read them before changing code.
