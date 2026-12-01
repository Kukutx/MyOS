# Heimdall
Rust-first, modular freestanding kernel foundation. This Rust implementation is a clean replacement of the legacy C++ project, preserved in Git history, not a compatibility layer.
## Build (Linux)
Install Rust (minimum declared version 1.85), GNU binutils, GRUB BIOS tools, mtools, xorriso, QEMU and make.
```sh
rustup target add x86_64-unknown-none
make test
make smoke
make run
```
Architecture: nine independent no_std crates (identity, boot protocol, memory, scheduler, HAL, network, storage, VFS, executable) and x86_64 kernel integration. The boot path now reads a validated memory map, reserves low memory, kernel, boot information, and modules, then checks frame allocation before reporting success.
See [architecture](docs/architecture.md) for safety boundaries and limitations.

The boot smoke test also exercises allocation/release accounting and actual PIT IRQ0 delivery via an x86_64 IDT and legacy PIC. A generic HAL clock exposes nominal monotonic time. Storage supports bounded cross-block reads and writes.

Networking now includes IPv4 and checksummed UDP encoding, validated UDP decoding, Ethernet/IPv4 ARP codecs and ICMP echo codecs. The independent scheduler exposes runnable/running/blocked/exited transitions and pluggable selection policy. The network layer is not yet connected to a physical NIC.

The x86_64 kernel now exercises a 4 KiB virtual mapping in a reserved window, verifies reads/writes through both aliases, unmaps and releases the backing frame. VFS provides mount routing and a read-only RAM filesystem with strict path validation.

The kernel now runs two cooperative tasks on separate stacks using a real assembly context switch and the scheduler lifecycle, then enumerates PCI topology starting at bus 0 through a transport-independent read-only configuration interface. Both are required by the QEMU smoke test.

Writable RAM filesystem supports bounded create/write/truncate/remove through the VFS; the original immutable backend remains available. The scheduler crate also provides bounded FIFO task mailboxes, sender identity and generation-checked endpoints.

QEMU integration now requires two independently scheduled kernel tasks to exchange three request/reply messages and drain their mailboxes, and verifies mounted RAM filesystem create, sparse write, read, truncate and remove before boot success.

Block storage now supports dual-bank checksummed snapshot publication and recovery. The bounded BlockFs VFS backend stores file images on any compatible BlockDevice and verifies them on reopen. QEMU exercises reopening on a RAM-backed block device; no physical disk is written at boot.

`make disk-smoke` builds a separate test-only kernel in `target-disk/` and `build-disk/` and boots twice using a disposable 2 MiB IDE disk image. The ATA PIO adapter checks IDENTIFY geometry, LBA28 bounds, status and flush support. The second boot must read back the file written during the first. Normal kernel builds exclude the disk-writing probe; never boot the disk-smoke ISO on real hardware.

The test image must also contain the exact `HEIMDALL_DISK_TEST_ONLY_OK` marker in its last sector before any write is permitted. The Makefile creates this marker only in its temporary disk.

PCI discovery now walks configured bridge topology, decodes programmed I/O and memory BARs, validates conventional capability chains, and offers explicit driver match predicates. Discovery is read-only and the kernel boot probe exercises it on the QEMU PCI bus.

Memory now includes a caller-backed binary buddy allocator for aligned contiguous page extents, logarithmic split/coalesce operations and generation-checked ownership tokens. The kernel reserves an arena from the boot memory map, exercises the allocator and restores the region before paging. Bootstrap stages report explicit failures and stop at the first failed prerequisite.

Workspace packages have no explicit release numbers and are not publishable. Protocol identifiers and on-disk compatibility guards remain internal. IPv6 fixed-header and UDP codecs validate mandatory pseudo-header checksums; extensions, fragmentation and jumbograms are not implemented.

A shared capability-domain identity component prevents foreign or retired allocator/mailbox handles from being accepted even when local generation and index values coincide. Domain identifiers are allocated lazily and never wrap within a boot/process.

Bootstrap hardening requires hardware NX support, replaces the initial large-page map for the first 16 MiB with section-aware 4 KiB permissions, removes page zero, and marks remaining identity pages and temporary data mappings non-executable. Code is read-only/executable; rodata is read-only/non-executable; writable data is non-executable. The boot test checks page-table flags and read-only alias access. This is kernel W^X groundwork, not independent user address spaces or a fault-injection proof.

Frame tracking uses an indexed free list and generation-checked slot tokens. Released frames are retained in free tracking slots, so returning a valid allocation never requires an additional region descriptor. Recycled pages are allocated before untouched ranges. IPC sends return the original payload on rejection; closing a mailbox with pending messages fails until drained or explicitly discarded. Persistent media format identifiers are preserved independently of project branding.


Mount topology rejects file ancestors and prevents unmounting a filesystem with active descendants. PCI discovery rejects overlapping sibling bridge bus ranges. Boot module command lines are validated as zero-terminated UTF-8.


TaskSystem integrates task admission, scheduling, generation-checked IPC identities, receive/block and send/wake transitions, and explicit mailbox cleanup on reap. The cooperative x86_64 context smoke uses this service for real cross-stack messages. Virtual directories above nested mounts are visible even when the underlying filesystem has no corresponding entries.

## Verification and repository portability
The stable Linux CI checks host and freestanding targets, debug/release host tests, normal QEMU boot and disposable-disk persistence. A separate job checks the declared minimum Rust toolchain. Normal and disk-test build outputs use separate Cargo and ISO directories by default; `make clean` removes both. The Makefile accepts `TARGET_DIR` (defaulting to `CARGO_TARGET_DIR` or `target`) and `BUILD` for normal artifacts; disk-test outputs use `DISK_TARGET_DIR` and `DISK_BUILD`. Keep these directories separate. Workflows follow branch pushes and pull requests rather than a particular default branch name. Package names, kernel symbols, boot markers and persistent format identifiers do not depend on the repository name.
