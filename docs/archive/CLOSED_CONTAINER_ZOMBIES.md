# Every container that outlived its `box` stayed a zombie

2026-12-28, amd64 (the code is shared with AArch64). Found on yoga7 when `box build` was killed and its container closed.

**Symptom.** After `box run -d` + `box close`, or a killed `box run` + `box close`, the container's first process stayed in the table: state `Z`, parent 0, `kill -9` accepted and without effect. Other orphans, also those
inside a running box, were collected by init as they should be.

**Cause.** `spawn_ext` gives the spawner a `ChildStdout` descriptor. The registry entry behind it (`CHILD_CHANNELS`) holds two things: the output and whose child this is. Closing the descriptor removed the entry. An exiting
process closes its descriptors first and hands its children to init second (`finish_process`, steps 1 and 3), so there was nothing left to hand over, and `wait4(-1)` in init never saw the child.

**Fix.** `close_child_stdout` replaces the removal at all three places (`close`, `dup2`, `release_fd_entry`): it marks the output as having no reader and leaves the entry until a `wait*` reaps it. Unread output of a closed
descriptor no longer keeps a reaped entry alive.

**Verified.** `scripts/box_amd64_suite.py` § "closed containers leave no zombie": 2 before and 4 after on the old kernel, 0 and 0 on the new one, all other checks pass. Two host tests in `children.rs`. On yoga7: 0 after a close.

**Open.** The process row of a `spawn_ext` child still says parent 0 while the registry has the right one, so `ps` shows 0 for a container. Containers have no `--init` option; orphans inside a box go to the host's init.
