# PCI config word writes cleared their neighbour's status bits (2026-12-18)

**Symptom.** None observed. Found by review (`PCIE_IDLE_RESEARCH.md` §2) the day `aspm=` landed.

**Cause.** `pci::write_u16_config` on amd64 wrote a 16-bit register as a dword read-modify-write
through `0xCFC`: read the dword, replace one half, write the dword back. The other half was written
with what had just been read. Where that half holds write-1-to-clear bits, every set bit was
cleared: Link Status bits 14/15 (bandwidth management, autonomous bandwidth) beside Link Control,
which `aspm=` writes, and the Status register's error bits beside Command. The HDA and MT7925
drivers' PMCSR and HDA's 0x44/0x78 writes went through the same helper.

**Fix.** `akuma_port::PciConfigPorts::{read_word, write_word}`: select the dword through `0xCF8`,
then move 16 bits through `0xCFC + (offset & 2)`. `read_u16_config`/`write_u16_config` use them,
so the other half is never written. `pci-config-data` in the port registry now admits widths
4 and 2; `in ax`/`out ax` are the crate's two new `unsafe` sites (budget 4 -> 6).

**Verified.** `akuma-port` host tests (a word access logs one dword select and one 2-byte move at
the right half), headless clippy; under KVM the self-tests 820/0, and on q35 with an NVMe and an
e1000e behind PCIe root ports both ASPM checks pass.

**Open.** Dword writes (`write_u32`) still write all four bytes; a caller writing a dword that
contains W1C status must mask it itself.

## Background

- [`PCIE_IDLE_RESEARCH.md`](PCIE_IDLE_RESEARCH.md) §2, where it was pointed out.
- [`POWER_EXPERIMENT_YOGA7.md`](POWER_EXPERIMENT_YOGA7.md) § PCIe ASPM.
