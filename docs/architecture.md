# Heimdall architecture

Heimdall is a single-CPU x86_64 kernel written in Rust. Hardware-independent logic lives in `no_std` library crates that forbid `unsafe` and are tested on the host; the `kernel` crate is the only place that touches hardware. Every boot runs a fixed sequence of integration probes and reports each stage on the serial port, so a QEMU boot is also a test run.

This document describes the current design and its limits. It is not a roadmap.

## Workspace

| Crate | Responsibility |
| --- | --- |
| `heimdall-identity` | Non-reusable, boot-local capability domains shared by allocators, mailboxes, volumes and process managers. |
| `heimdall-boot-protocol` | Bounded, zero-copy Multiboot2 parser (memory map, modules). |
| `heimdall-memory` | Physical frame accounting: `Regions`, `FramePool` and the caller-backed `Buddy` allocator. |
| `heimdall-scheduler` | Lifecycle scheduler, bounded mailboxes, deadline heap and the cooperative `TaskSystem`. |
| `heimdall-hal` | Device traits (console, clock, block, network), PCI enumeration and resource discovery, ATA status polling. |
| `heimdall-storage` | Block-device guards, byte-range I/O, `Volume`, dual-bank `Snapshot`, MBR/EBR and GPT discovery. |
| `heimdall-vfs` | Path validation, mount routing, directory cursors and three reference filesystems. |
| `heimdall-net` | Allocation-free Ethernet, ARP, IPv4, IPv6, UDP and ICMP echo codecs. |
| `heimdall-executable` | Static ELF64 validation and the reference user ABI definition. |
| `heimdall-kernel` | Boot assembly, paging, interrupts, user mode, process manager and device adapters. |

All workspace packages are private (`publish = false`) and carry no release numbers. The minimum supported Rust version is 1.85.

## Boot and platform

GRUB loads `heimdall.elf` through Multiboot2. `boot/start.S` builds a temporary 1 GiB identity map with 2 MiB pages, enables long mode with NX and write protection, and calls `kernel_main`. The linker script places the image at 1 MiB and asserts that it ends below 16 MiB.

`startup::run` executes ordered stages and stops at the first failure, printing `HEIMDALL_FAIL_<STAGE>`:

1. **Protection.** The first 16 MiB is remapped with 4 KiB pages using linker section bounds: text is read-only and executable, rodata read-only and NX, writable data NX. Page zero and the guard pages below the boot, task and TSS stacks are left unmapped. The rest of the identity map is writable and NX. NX support is required.
2. **Boot information.** The Multiboot2 structure is validated before use. Usable memory excludes low memory, the kernel image, the boot information and modules.
3. **Memory.** The buddy allocator and frame pool are exercised and their frames returned. A reserved 2 MiB window at 1 GiB maps single frames through supervisor-only, NX aliases.
4. **Interrupts.** A 256-entry IDT routes PIT IRQ0 through the legacy PIC; every other vector halts unless a user-mode gate is installed later. `PitClock` derives monotonic nanoseconds from the tick count.
5. **User mode**, **processes**, **cooperative tasks**, **PCI** and **VFS** probes, described below.

SYSCALL and SYSENTER are disabled during user setup, so the only privilege transitions are the IDT gates. Kernel-mode faults halt the machine. NMI, double fault and machine check have no recovery path.

## Physical memory

- `Regions` keeps sorted, disjoint, page-aligned free intervals with transactional updates and cached free-frame accounting. Rounding handles the end of the 64-bit address space without overflow.
- `FramePool` hands out single frames with generation-checked tokens bound to an identity domain. Release and lookup are O(1); stale, duplicate and foreign tokens are rejected. `allocate_batch` and `release_batch` are all-or-nothing.
- `Buddy` manages an exclusively reserved power-of-two arena with caller-owned metadata. It supports first-fit and exact-address allocation and in-place resize, all in O(log pages).

## Address spaces and user mode

Each `AddressSpace` owns three root frames (PML4, PDPT, directory) and shares the two supervisor-only PDPT entries for the identity map and alias window. The private user window is 1 GiB starting at 2 GiB. Leaf tables are created on the first mapping in their 2 MiB range and freed with their last mapping. Table and leaf records have fixed capacities (16 and 32 for the process instance), and an optional frame ceiling covers roots, tables and leaves.

Before loading CR3, `with_active` verifies the owning pool, the root tokens, the private root links and the shared supervisor entries. Mapping, unmapping and teardown check hardware entries against software ownership first, so an inconsistent page table produces an error instead of a partial release.

Ring 3 runs with a 64-bit TSS whose kernel stack has its own guard page. Entry saves the kernel FXSAVE image and restores the task's; every exit does the reverse. AVX, FSGSBASE and TLS are not supported. The saved RIP and RSP must be canonical before `iretq`, and the return flags are sanitized (no TF, IOPL or other privileged bits).

User exits are classified as:

| Kind | Source |
| --- | --- |
| 0 | Vector `0x80`, used only by the fixed user-boundary probes (value in RAX). Managed processes treat it as a fault. |
| 1 | Page fault (CR2 and error code). |
| 2 | General protection fault (error code). |
| 3 | Timer interrupt (preemption). |
| 4 | Other contained exceptions: #DE, #DB, #BP, #OF, #BR, #UD, #NM, #TS, #NP, #SS, #MF, #AC, #XM, #CP. |
| 5 | System call, vector `0x81`. |

## Executables

`heimdall-executable` validates static, little-endian x86-64 `ET_EXEC` images without allocating or dereferencing addresses: header bounds, at most 128 program headers, page congruence, non-overlapping load pages, W^X, an executable file-backed entry point, and the requested virtual range. Dynamic linking, interpreters, TLS and executable stacks are rejected.

The kernel loader counts every frame it needs, including page tables and the four stack pages, before allocating anything. It maps segments with their final permissions, copies file bytes through supervisor aliases, leaves BSS zeroed and keeps an unmapped guard below the stack.

## User ABI version 1

Calls use `int 0x81`. RAX holds the call number and receives the result; arguments are in RDI, RSI and RDX. Errors are negative errno values. Unknown numbers return `ENOSYS`.

| No. | Call | Arguments | Result |
| --- | --- | --- | --- |
| 0 | version | | `1` |
| 1 | yield | | `0` |
| 2 | exit | status | does not return |
| 3 | clock | | monotonic nanoseconds |
| 4 | write | address, length ≤ 256 | bytes written, `EFAULT`, `EIO` |
| 5 | sleep until | absolute deadline (ns) | `0` |
| 6 | send | grant index < 4, 64-bit payload | `0`, `EAGAIN` (queue full), `EACCES` (no live grant) |
| 7 | receive until | absolute deadline (ns), `0` = do not block | `0` with payload in RDI and sender ID in RSI, `EAGAIN`, `ETIMEDOUT` |
| 8 | map | page-aligned address, 1–8 pages | `0`, `EEXIST`, `ENOMEM`, `EINVAL` |
| 9 | unmap | address, pages | `0`, `EINVAL` |
| 10 | protect read-only | address, pages | `0`, `EINVAL` |
| 11 | protect read-write | address, pages | `0`, `EINVAL` |
| 12 | read | descriptor < 4, destination, length ≤ 256 | bytes read (0 at EOF), `EBADF`, `EINVAL`, `EFAULT`, `EIO` |
| 13 | close | descriptor | `0`, `EBADF` |
| 14 | seek | descriptor, absolute offset | `0`, `EBADF` |

User memory is never dereferenced through user virtual addresses. Every byte range is validated against live page ownership and PTE permissions first, and a failed check copies nothing. Anonymous mappings are private, zero-filled, user read/write and NX; ELF pages, the stack and its guard cannot be unmapped or reprotected.

## Process manager

`Manager` owns an exclusive borrow of the frame pool, a lifecycle scheduler, per-process records, a deadline heap and eight-word mailboxes.

- **Admission** loads an ELF transactionally. `spawn_limited` adds a physical-frame ceiling; `spawn_budgeted` adds a lifetime budget of user-mode entries. Handles combine the manager's identity domain, a never-reused task ID and the slot.
- **Dispatch** (`step`) wakes due deadlines, runs one process until its next timer interrupt, system call, exit or fault, and handles the event. If dispatcher-side handling fails while a process is running, the process is terminated with `DispatchError` and its resources are released.
- **Completion** (exit, fault, cancellation, exhausted budget, kernel error) releases the address space, mailbox, grants and descriptors immediately and keeps only the status until `reap`. Dropping the manager releases every live process.
- **IPC.** Send rights are kernel-installed grants (`grant_send`) addressed by a small local index; a grant cannot reach a reused slot. Delivery to a blocked receiver wakes it directly. Deadlines are re-evaluated with a fresh clock sample at delivery, so a receive that has already timed out keeps its timeout.
- **Files.** `grant_read` binds a descriptor to a backend and validated path for the lifetime of the process. Reads stage at most 256 bytes and advance the cursor only after a successful copy.

## Cooperative kernel tasks

`TaskSystem` combines the lifecycle scheduler, mailboxes and deadline heap for kernel tasks that switch stacks with `heimdall_context_switch` (callee-saved registers only). It provides receive-or-block, timed receive, sleep, cancellation and reap with an explicit policy for pending messages. The boot probe runs two tasks on guarded static stacks and drives time from PIT ticks.

## Storage

- **Device contract.** `BlockDevice` exposes geometry, an optional media identity, a no-I/O state check and a no-I/O write-policy check. Byte I/O, `Volume` and `Snapshot` capture geometry and identity once and recheck them around every device callback. An observed change latches the binding invalid; reconstruction is required.
- **Volume** is an exclusive, range-checked view of a device with read-only or read-write access. Views nest.
- **Snapshot** stores a payload in two banks with CRC-32 over header and payload, increasing generations and ordered flushes. Loading picks the newest valid bank; two blank banks mean "no data", anything else without a valid bank fails closed. Publication arms a recovery-required state before the first write and clears it after the final flush. `commit_if` rejects a publication whose expected revision is no longer current. Headers start with the format identifier `HMDLSNP1`.
- **Partitions.** MBR primary tables, a single extended chain (up to 128 logical partitions) and GPT revision 1.0 (512–4096-byte sectors, 128–256 entries, both copies checked) are read-only. `gpt::Table::inspect` can report a degraded table but never opens a writable volume from it.
- **ATA PIO** (kernel, `disk-smoke` feature only) drives the primary master with LBA28, 512-byte sectors, explicit cache flush and PIT-bounded polling. A failed command marks the device not ready until it is reinitialized.

## Virtual file system

Paths are absolute, UTF-8, at most 4096 bytes, with components of 1–255 bytes and no `.`, `..` or NUL. `Vfs` routes operations to the longest mounted prefix, rejects mounts on files and refuses to unmount a filesystem with mounted descendants. Mount points and their ancestors are protected from create, remove and rename through any alias of the same backend. Directory enumeration is a cursor over names in UTF-8 byte order; it merges backend entries with mount-derived directories and is not a snapshot.

| Filesystem | Properties |
| --- | --- |
| `RamFs` | Immutable entries supplied by the caller. |
| `RamFsMut` | Fixed number of files with bounded paths and contents, implicit directories, create, write, truncate, replace, rename and remove. |
| `BlockFs` | A fixed-size image (identifier `HMDLFS01`) published as one snapshot per mutation. Failed publication poisons the instance until it is reopened; a refused write policy leaves the cache readable. |

None of the filesystems implement permissions, symbolic links, directory rename or concurrent access.

## Networking and PCI

`heimdall-net` validates lengths and checksums for Ethernet, ARP, IPv4 (including option syntax; source routing is rejected), IPv6 fixed headers, UDP over both IP versions and ICMP echo. It does not include fragmentation, routing, ARP resolution, TCP or a NIC driver.

PCI enumeration uses configuration mechanism 1 and walks bridge topology from bus 0 with disjoint subordinate ranges. Resource discovery decodes programmed BARs without size probing and validates capability lists; every result is revalidated against the device identity before it is returned. There are no configuration writes, MSI, hot-plug or driver binding.

## Verification

| Command | What it checks |
| --- | --- |
| `make test`, `cargo test --release` | Host unit and model-based tests for every library crate in debug and release builds. |
| `make smoke` | Boots the normal kernel in QEMU and requires every stage marker through `HEIMDALL_RUST_BOOT_OK`. |
| `make disk-smoke` | Builds a separate kernel with the `disk-smoke` feature into `target-disk/` and `build-disk/`, then boots it twice against a disposable 2 MiB IDE image. The first boot writes a file, the second must read it back, and a host program validates the image after each boot. |

The disk test refuses to write unless the image's last sector holds `HEIMDALL_DISK_TEST_ONLY_OK`, which only the Makefile's temporary image contains. Normal builds do not include the disk-writing code. Never boot the disk-test ISO on real hardware.

CI runs the host checks, both test profiles, both QEMU gates and an artifact-separation check on the latest stable Rust, plus a separate check and test job on Rust 1.85.

## Limits

Heimdall is a teaching and research kernel, not a general-purpose OS. It runs on one CPU with interrupts disabled outside controlled points, boots only through BIOS/Multiboot2, uses the legacy PIC and PIT, and has no SMP, APIC, demand paging, shared memory, signals, kernel preemption, networking hardware, or protection against arbitrary kernel memory corruption. The user boundary has been exercised under QEMU, not audited against arbitrary hostile native code on physical hardware.
