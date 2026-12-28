# GPU driver review: seven fixes, checked on the yoga7 (2026-12-28)

A read-through of `akuma-amdgpu`, `userspace/{gpu,gpu-run,hip}` and `/dev/gpu0` against AMD's MIT-licensed driver (the copy in
OpenBSD's tree) found ten differences. These seven were real and are fixed; the numbers are the review's.

| | Problem | Fix |
|---|---|---|
| D1 | HIP's launch-configuration stack was one per process. A launch is push, pop, launch: two threads could take each other's grid | The stack and the last error are per thread |
| D2 | A page fault stays latched in `GCVM_L2_PROTECTION_FAULT_STATUS`, so every later process reported it as its own | Read it AMD's way (one dummy read first), then clear it; one left by an earlier process is logged and dropped at start |
| D3 | `close("/dev/gpu0")` gave up ownership while the mappings lived on, so a second process could drive the same ring | Ownership ends at process exit |
| D6 | A shader that never ends, or one stopped by a fault, could only be cleared by a reboot | `queue_stop`: dequeue; after 100 ms, dequeue 2 and `SPI_COMPUTE_QUEUE_RESET` with the RLC in safe mode |
| D6b | `gpu queue` zeroed the ring while the old queue could still read it | It stops the old queue first |
| D7 | The 64-bit write pointer was published as two stores | One store |
| D9 | `gpu gart` pointed the GPU at its table before the writes were known to have arrived | It reads the table back first |

## What the hardware showed

`hurt.hip` (`overlays/yoga7/tests/hurt.hip`) launches from four threads, reads an unmapped page, or never ends.

- **Threads.** 2,000 launches from each of four threads, each with its own grid: the old library left 38,080 and 38,400 wrong
  values, with no error reported. The new one left none in three runs. llama.cpp launches from one thread, so its results were
  never affected.
- **Recovery.** After a page fault or an endless shader the forced reset ends the old queue, but the *next* queue takes doorbells
  and fetches nothing. This sequence brought the GPU back 4 times out of 4 (2 faults, 2 endless shaders), without a reboot:

  ```
  gpu queue; gpu gart; gpu ping      # ping fails: that is expected
  gpu queue; gpu gart
  ```

  `gpu queue` prints it when it had to force a reset. What was tried and is **not** enough: loading the queue twice, waiting
  12 s, `gart` between two loads, and ringing the doorbell before the GART is back (20 ms and 1.5 s). Resetting the MEC pipe
  (`CP_MEC_CNTL.MEC_ME1_PIPE0_RESET`) was tried too, and the first queue after it was just as dead. **Why the sequence works is
  not known**; AMD's driver lets the MES firmware map the queue, which Akuma does not run.

## Open

- D3 needs a kernel on the yoga that has it; the change is built for no machine yet. A forked child that holds the mappings
  still keeps them after its parent exits.
- D4: `/dev/gpu0` lets a process map the page with the PSP and SMU mailboxes. D5: everything runs in VMID 0. D8 and D10 are small.
- A failed process does not recover the queue by itself: someone has to run the sequence.
