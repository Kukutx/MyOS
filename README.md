# Heimdall

Heimdall is a modular x86_64 kernel written in Rust. The kernel crate handles boot, paging, interrupts and ring-3 execution; memory accounting, scheduling, IPC, storage, the VFS, networking codecs and ELF validation live in separate `no_std` crates that forbid `unsafe` code and are tested on the host.

Each boot runs a fixed set of integration probes and prints a marker per stage to the serial port, so a QEMU boot doubles as an end-to-end test.

## What it does

- Multiboot2 boot with section-aware W^X protection and guard pages for every stack.
- Physical memory through a generation-checked frame pool and a buddy allocator.
- Private address spaces with ring-3 execution, timer preemption and per-task x87/SSE state.
- A static ELF64 loader and a small versioned system-call ABI (`int 0x81`): write, sleep, IPC send/receive, anonymous memory, read-only file descriptors.
- A bounded process manager with frame quotas, execution budgets, deadlines and mailbox IPC.
- Block storage with dual-bank snapshots, MBR/EBR and GPT discovery, a VFS with RAM and block-backed filesystems, and an ATA PIO driver used only by the disk test.

See [docs/architecture.md](docs/architecture.md) for the design, the ABI table and the current limits.

## Build and test (Linux)

Requirements: Rust 1.85 or newer, GNU binutils, GRUB BIOS tools (`grub-pc-bin`, `grub-common`), `mtools`, `xorriso`, QEMU (`qemu-system-x86`) and `make`.

```sh
rustup target add x86_64-unknown-none
make test          # host unit tests
make smoke         # boot in QEMU and check every stage marker
make disk-smoke    # two boots against a disposable disk image
make run           # boot with the serial console on stdout
make clean
```

`make disk-smoke` builds a separate test kernel into `target-disk/` and `build-disk/`. It writes only to a temporary image that carries the `HEIMDALL_DISK_TEST_ONLY_OK` marker in its last sector, and normal builds do not contain the disk-writing code. Do not boot the disk-test ISO on real hardware.

Output directories can be overridden with `TARGET_DIR` and `BUILD` (normal build) and `DISK_TARGET_DIR` and `DISK_BUILD` (disk test). Keep them separate.

## Layout

```text
boot/      Multiboot2 header, long-mode entry, interrupt and user-mode assembly, linker script
kernel/    hardware integration and boot probes (heimdall-kernel)
crates/    identity, boot-protocol, memory, scheduler, hal, storage, vfs, net, executable
docs/      architecture
```

## Continuous integration

GitHub Actions runs host checks with warnings denied, debug and release tests, both QEMU gates and an output-separation check on the latest stable Rust, and a separate check and test job on Rust 1.85.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT), at your option.
