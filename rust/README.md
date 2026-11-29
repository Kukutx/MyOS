# MyOS — Rust rewrite

Independent implementation, retaining the original C++ source at repository root for comparison. The initial target is x86_64 BIOS/GRUB Multiboot2 in QEMU; the host-testable core is no_std and contains no unsafe code or external dependencies. Hardware access is confined to the kernel crate and the bootstrap assembly.

## Build and verification (Linux)
Install stable Rust, GNU binutils, GRUB utilities (including grub-pc-bin), mtools, xorriso, QEMU and make.
```sh
rustup target add x86_64-unknown-none
cd rust
make test
make smoke
make run
```
The smoke test requires the serial marker MYOS_RUST_BOOT_OK; the kernel intentionally halts after startup. Do not treat successful host tests as proof of hardware operation.

## Migration scope
- Implemented in this increment: boot path source, COM1 serial console, bounded frame allocation policy, round-robin run queue policy, device traits, Ethernet/IPv4/UDP structural packet parsing and IPv4 checksum, host tests and a QEMU smoke-test recipe.
- Not yet migrated: boot memory-map parsing/reservations, page-table management, heap, interrupts and timer, real context switching, PCI, PS/2, VGA/GUI, NIC drivers, ARP/ICMP/TCP, full UDP checksum/transport, filesystem, userspace or syscalls. The original C++ implementation remains available.
- Next dependency order: validate boot; parse and reserve the physical map; implement paging and interrupt tables; timer/context switching; driver discovery and input; networking and GUI. Keep architecture-neutral policies independent of physical I/O.
- No claim of compatibility with arbitrary hardware or a production OS. Initial source has not yet been executed in this authoring environment.
