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

The first correction separated `cq_depth` and the 32-bit MSI-X vector.
The next EC2 boot still failed because the driver placed the entire
`CREATE_CQ` body after the three words reserved for a control buffer in
feature commands. The queue command structs have a four-byte common
descriptor followed directly by their fields.

- Entry word 1 holds `cq_caps_1`, `cq_caps_2`, and `cq_depth`.
- Entry word 2 holds the full MSI-X vector.
- Entry words 3 and 4 hold the DMA base address.
- `CREATE_SQ` also begins at word 1. GET and SET FEATURE keep their feature
  descriptor at word 4.

The writer emits the common word, writes each command body from word 1, and
clears unused words. The serialization test verifies the byte offsets in the
DMA entry. The completion stride follows the reference driver: eight bytes
for TX and sixteen bytes for base RX completions.

## Bug 2 — MAX_QUEUES_EXT parsed with the MAX_QUEUES_NUM layout (FIXED)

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
depth 8. The driver now requests extended format version 1 when advertised,
checks the response version, and limits TX and RX independently using the
smaller SQ/CQ depth in each direction. The legacy layout still works for
devices without the extended feature. The reference driver uses the
extended depths as entry counts. The model exercises the original
`1, 8, 8, 8` response prefix, asymmetric ring limits, and packet I/O across
wraparound at the negotiated depths.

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

## EC2 verification

The corrected queue commands initialized ENA. The receive path then needed
one further fix to accept complete base RX completions with BUFFER clear,
while still validating the request ID. The final t3.nano boot acquired a
DHCP lease and ran a root SSH command at **2026-12-21 13:19:13 UTC**.
The [experiment log](AKUMA_KERNEL_AMIS.md#first-successful-ec2-ssh) records
the deployment and evidence.
