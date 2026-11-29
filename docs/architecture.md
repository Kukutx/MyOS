# Kernel architecture
- boot-protocol: bounds-checked zero-copy Multiboot2 tag parser, no raw pointers.
- memory: page-aligned disjoint ranges, reservation and allocation with explicit capacity errors.
- hal: console, clock, network and block interfaces.
- storage: reference RAM block device and generic unaligned reads.
- scheduler: round-robin policy independent of hardware.
- net: structural Ethernet, IPv4 and UDP decoders.
- kernel: privileged startup, physical pointer validation and serial adapter.
All reusable crates forbid unsafe Rust. The x86_64 assembly/boot adapter owns the hardware trust boundary. Initial mapped region is 1 GiB; kernel is single-core, bootloader trusted, no userspace, no real task switching or dynamic page-table management yet. FramePool tracks live allocations and generation numbers, supports explicit release and rejects stale/double-release tokens. Pools must own disjoint physical ranges; tokens are pool-local. RAM block device is not persistent storage. Packet parsers are not full protocol stacks.
Development gates: host unit tests and QEMU boot markers for memory initialization and startup. No performance claim without benchmarks. Remaining architecture work: paging, scalable frame management, APIC and interrupt routing, task contexts and isolation, bus drivers, VFS, persistent storage, transport stack, user ABI, SMP and additional boot platforms.

The x86 adapter installs a 256-entry IDT, masks all legacy IRQs except PIT IRQ0, and uses an assembly ISR to increment an atomic counter and acknowledge the PIC. All other vectors halt; exception recovery, APIC, SMP, high-resolution time and preemption are not implemented. Smoke boot requires three observed timer ticks. No performance measurements yet.

Networking codecs validate lengths and checksums; IPv4 fragmentation, ARP cache/resolution, routing, TCP, NIC I/O and retransmissions remain outside this layer. Scheduler lifecycle supports explicit spawn/dispatch/yield/block/wake/exit/reap, with policy selection validated before mutation; context switching remains a platform integration task.
