# `box run` — containers from OCI images

How a `box run` container is assembled, and where it differs from `docker run`.

Procedure and troubleshooting: [`../../../docs/runbooks/run-docker-image.md`](../../../docs/runbooks/run-docker-image.md).
Kernel side: [`../../../docs/reference/subsystems/containers.md`](../../../docs/reference/subsystems/containers.md)
-> "OCI images and the overlay root".

## Startup sequence

```
box run [--rm] [-d] [-i] [--name X] [-w dir] [-u user[:group]] [--entrypoint P] [-e K=V] [--uname M] <image> [cmd …]
  │
  ├─ resolve image → /var/lib/box/images/<store>/{oci-config.json,layers}
  ├─ read `layers` (base-first) → reverse → overlay lowerdirs (topmost-first)
  ├─ verify every layer directory exists
  ├─ mkdir /var/lib/box/containers/<id>/upper
  ├─ inject runtime/etc/resolv.conf (copied from the host) + runtime/etc/hosts
  │     — a separate directory, the overlay's TOPMOST LOWER, so a committed
  │       upper never contains them (docs/BOX_BUILD.md)
  ├─ MOUNT_IN_NS(box_id, "/proc", "proc")     — host-only, so it happens here
  ├─ REGISTER_BOX(box_id, root=/var/lib/box/containers/<id>)
  │     → kernel creates the namespace with a SubdirFs jail at /
  ├─ SET_BOX_OPTION(box_id, uname, mode)      — `--uname`, else the image's label, else linux
  ├─ MOUNT_IN_NS(box_id, "/", "overlay", "lowerdir=<runtime>:<layers…>,upperdir=…")
  │     → replaces that jail with the union. One-shot: only works while the
  │       root is still the pristine jail and the box has no processes.
  ├─ compose argv: Entrypoint + (command line ? command line : Cmd)
  ├─ resolve argv[0] against the container's PATH dirs if it has no slash
  ├─ SPAWN_EXT into the box, reattach, wait
  └─ --rm → KILL_BOX + delete the container directory
```

`box_id` is a hash of the container id, so a `--name`d container is stable
across runs and an unnamed one (`<image>-<uptime>`) is unique.

## Docker compatibility

| Behaviour | Status |
|---|---|
| `docker run image ARGS` replaces **Cmd**, keeps Entrypoint | ✅ |
| `--entrypoint` replaces the Entrypoint and drops Cmd | ✅ |
| `WorkingDir`, `-w` | ✅ |
| Image layers read-only and shared; per-container writable layer | ✅ |
| OCI whiteouts (`.wh.`, `.wh..wh..opq`) | ✅ |
| `/etc/resolv.conf`, `/etc/hosts` injected | ✅ |
| Image `Env` (notably `PATH`) | ✅ (2026-08-20) — `SpawnOptions` carries `env_ptr`/`env_len`. `box` still resolves a bare Entrypoint against the standard `PATH` directories itself, since the kernel's spawn takes a path, not a name |
| `-e KEY=VALUE`, repeatable, overriding image `Env` **by name** | ✅ (2026-08-20) |
| `-e KEY` passthrough from `box`'s own environment | ✅ — an unset name is dropped, not passed empty |
| Script (shebang) Entrypoint | ✅ (2026-08-16) — `resolve_shebang_chain`, inside the box's namespace |
| `-p` port mapping, `-v` volumes | ❌ |
| `USER` / `-u user[:group]` | ✅ (2026-10-14) — resolved against the image's own `/etc/passwd` and `/etc/group`; an unknown name refuses to start. Enforced only while `/proc/dac` is `1` — [`../../../docs/reference/subsystems/permissions.md`](../../../docs/reference/subsystems/permissions.md) |
| Layer file owners and directory modes | ✅ (2026-10-14) — images pulled earlier are root-owned; re-pull |
| `--uname akuma\|linux\|host` | Akuma only: what `uname -r` answers inside: `0.0.x`, `6.6.6-akuma-0.0.x` (the default) or the host's answer. An image can ask with `LABEL sh.akuma.uname=akuma`; the flag wins, and an unknown label value refuses to start |
| `--device /dev/gpu0` | ✅ a mount of fstype `device` in the box (`docs/reference/subsystems/containers.md`); no other device, no `host:container` form |
| cgroups, capabilities, seccomp | ❌ — isolation here is namespace + network-stack |
| Docker-in-docker | ❌ **by design** — see below |
| Interactive (`-i`), including from an SSH login shell | ✅ (fixed 2026-08-11 — a container's exit used to close the login shell; see the archive doc) |
| `/proc` in the container | ✅ mounted by `box run`; `ps` sees only the container |

## No nested OCI images

A container root is an overlay mount, and **a boxed process may not mount at
all** (`sys_mount` / `sys_umount2` are box-0-only, `MOUNT_IN_NS` likewise). So a
container cannot build a container.

This is deliberate. A mount table is a box's entire view of the filesystem;
anything a box can mount it can mount *over*, including its own `/proc`. Keeping
composition outside means a box's isolation is described by what its creator set
up rather than by whatever it did last. Nested **boxes** are unaffected — they
are process and network-stack grouping, and a box may still register a child box
rooted inside its own subtree.

Docker-in-docker can be revisited if something needs it; nothing does today.

## Layer sharing

Layers are content-addressed, so pulling two images that share a base extracts
that base once, and `box run` points both containers' overlays at the same
directory. Nothing reclaims a layer when the last image referencing it goes
away — there is no `box rmi` yet.

## Inspecting a container

Run without `--rm` and look at the writable layer:

```
# find /var/lib/box/containers/<id>/upper -type f      (the container's own writes only)
…/upper/etc/passwd          copied up when the container appended to it
…/upper/etc/.wh.group       the container deleted /etc/group
```

That listing is the complete diff between the image and the container.
`resolv.conf` and `hosts` are injected into `…/runtime/etc/`, a separate
directory stacked as the overlay's topmost lower, so they appear in the listing
only if a process rewrote them (before 2026-10-15 they were written into `upper`).
