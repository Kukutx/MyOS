# Kernel architecture
- boot-protocol: bounds-checked zero-copy Multiboot2 tag parser, no raw pointers.
- memory: page-aligned disjoint ranges, reservation and allocation with explicit capacity errors.
- hal: console, clock, network and block interfaces.
- storage: reference RAM block device and generic unaligned reads.
- scheduler: round-robin policy independent of hardware.
- net: structural Ethernet, IPv4 and UDP decoders.
- kernel: privileged startup, physical pointer validation and serial adapter.
All reusable crates forbid unsafe Rust. The x86_64 assembly/boot adapter owns the hardware trust boundary. Initial mapped region is 1 GiB; kernel is single-core, bootloader trusted, no userspace, no preemptive tasks or general address-space management yet. FramePool tracks live allocations and generation numbers, supports explicit release and rejects stale/double-release tokens. Pools must own disjoint physical ranges; tokens are pool-local and checked against a non-reusable domain identifier. RAM block device is not persistent storage. Packet parsers are not full protocol stacks.
Development gates: host unit tests and QEMU boot markers for memory initialization and startup. No performance claim without benchmarks. Remaining architecture work: general address spaces, scalable frame management, APIC and interrupt routing, task contexts and isolation, bus drivers, writable filesystems, persistent storage, transport stack, user ABI, SMP and additional boot platforms.

The x86 adapter installs a 256-entry IDT, masks all legacy IRQs except PIT IRQ0, and uses an assembly ISR to increment an atomic counter and acknowledge the PIC. All other vectors halt; exception recovery, APIC, SMP, high-resolution time and preemption are not implemented. Smoke boot requires three observed timer ticks. No performance measurements yet.

Networking codecs validate lengths and checksums; IPv4 fragmentation, ARP cache/resolution, routing, TCP, NIC I/O and retransmissions remain outside this layer. Scheduler lifecycle supports explicit spawn/dispatch/yield/block/wake/exit/reap, with policy selection validated before mutation; the x86 kernel integrates the policy with cooperative context switching.

Paging: the kernel uses one reserved 2 MiB virtual window at 1 GiB, with 4 KiB PTEs, supervisor-only mappings, CR0.WP and local TLB invalidation. QEMU smoke checks alias writes and unmapping; no NX policy, process isolation, arbitrary address spaces, SMP TLB shootdown or page-table reclamation. VFS: allocation-free mount routing with component boundaries and a read-only RAM filesystem; no symlinks, directory listing, writes, permissions or persistent backing yet.

Cooperative contexts save SysV callee-saved general registers and stack pointer; two static kernel stacks are exercised across multiple yields and exits. This is single-core, interrupt-disabled and same-address-space; no FPU/SIMD state, guard pages, arbitrary task creation or preemption. PCI: transport-independent read-only scanning with a legacy port-I/O adapter; smoke scans bus 0, not bridge topology, BAR allocation, DMA or device binding.

Writable RAM filesystem uses fixed capacities and implicit directories, zero-fills holes and checks bounds before mutation. It is not persistent or thread-safe; mount removal protects mounted descendants. IPC mailboxes implement nonblocking bounded FIFO, full/empty errors and stale-handle rejection within a mailbox registry and rejects foreign registry domains. Endpoint possession is not user-mode authentication; scheduler blocking/wake integration and synchronization remain future work.

The cooperative context smoke path exercises actual cross-task mailbox exchange on the boot CPU. No borrowed mailbox reference survives a context switch. The VFS smoke path tests writable mount operations in the kernel. These remain boot integration checks rather than general user-mode IPC or filesystem services.

Snapshot uses two banks, CRC32 for header and payload, increasing generations, ordered flushes and inactive-bank publication. On corruption it selects the newest valid bank; both blank means uninitialized, otherwise absence of a valid bank fails closed. BlockFs uses a fixed-size serialized image with bounded paths/files and publishes an entire image on each mutation. A device commit error poisons the mounted instance until reopen. Crash-recovery behavior depends on device write/flush semantics; CRC is not authentication. This is a small reference block filesystem, not a journaled scalable disk filesystem. The kernel tests remount on RAM-backed blocks, not a physical disk across reboot.

ATA PIO is a legacy primary-master adapter with bounded polling, 512-byte logical sectors, LBA28 and explicit cache flush. Disk smoke is a separately enabled feature, used only with a disposable QEMU image of exact geometry. It tests persistence across separate emulator processes, not physical-drive power-loss durability. No AHCI/NVMe, DMA, partition discovery or concurrent access. Do not boot this test image on physical hardware.

The disk test additionally requires a pre-seeded final-sector sentinel before writes. This is a test-media guard, not a general authentication mechanism.

PCI resource discovery decodes programmed BARs without destructive size probing, rejects malformed capability lists and walks configured bridge buses within subordinate limits. The driver match helper selects by caller-defined order, vendor/device/class/subclass/interface. No resource allocation, MSI/MSI-X programming, hotplug or driver binding lifecycle yet. Boot probe uses a bounded device inventory (64 entries).

Buddy allocation: caller-owned metadata stores each binary-tree node's largest available order. A successful allocation/release visits one root-to-leaf path (O(log arena pages)); initialization and metadata are O(arena pages). Metadata identity and invariant lifetime branding prevent cross-arena tokens and generation counters reject stale release. The arena must be exclusively reserved; the kernel exercises a 16-page arena then returns it to Regions. This is not yet a replacement for the complete physical allocator, NUMA zones or DMA policies. Bootstrap orchestration now has typed stage failures instead of nested conditionals.

Audit: page table linker symbols are declared as complete arrays to match their assembly allocation, rather than scalar objects addressed beyond their declared extent. IPv4 rejects reserved fragmentation flags and zero TTL. IPv6 fixed-header and UDP support is allocation-free and validates mandatory checksums; extension-chain processing and NIC integration are separate work. Package release numbers are omitted; compatibility guards in serialized formats are retained.

Capability identities use a shared no_std issuer with an atomic monotonic counter, allocated once per domain and checked alongside local generation. This closes cross-instance token collisions without a per-operation global counter. Identity is boot/process-local, not cryptographic or persistent; callers must still ensure physical arenas are disjoint, and user-mode authentication is separate. Requires native pointer-width atomics.
