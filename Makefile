TARGET := x86_64-unknown-none
BUILD ?= build
FEATURES ?=
TARGET_DIR ?= $(if $(CARGO_TARGET_DIR),$(CARGO_TARGET_DIR),target)
DISK_BUILD ?= build-disk
DISK_TARGET_DIR ?= target-disk
KERNEL := $(TARGET_DIR)/$(TARGET)/release/libheimdall_kernel.a
.PHONY: all test kernel iso run smoke disk-smoke clean
all: kernel
test:
	cargo test
kernel:
	cargo build --release -p heimdall-kernel --target $(TARGET) --target-dir "$(TARGET_DIR)" $(FEATURES)
	mkdir -p "$(BUILD)"
	as --64 boot/start.S -o "$(BUILD)/start.o"
	ld -m elf_x86_64 -nostdlib -z max-page-size=0x1000 --gc-sections -T boot/linker.ld -o "$(BUILD)/heimdall.elf" "$(BUILD)/start.o" "$(KERNEL)"
	grub-file --is-x86-multiboot2 "$(BUILD)/heimdall.elf"
iso: kernel
	mkdir -p "$(BUILD)/iso/boot/grub"
	cp "$(BUILD)/heimdall.elf" "$(BUILD)/iso/boot/"
	cp boot/grub.cfg "$(BUILD)/iso/boot/grub/"
	grub-mkrescue -d /usr/lib/grub/i386-pc -o "$(BUILD)/heimdall.iso" "$(BUILD)/iso"
run: iso
	qemu-system-x86_64 -m 128M -cdrom "$(BUILD)/heimdall.iso" -display none -serial stdio -no-reboot
smoke: iso
	@rm -f "$(BUILD)/serial.log"
	@status=0; timeout 15s qemu-system-x86_64 -m 128M -cdrom "$(BUILD)/heimdall.iso" -display none -serial file:"$(BUILD)/serial.log" -no-reboot -no-shutdown || status=$$?; test $$status -eq 124 || test $$status -eq 0
	cat "$(BUILD)/serial.log"
	grep -q HEIMDALL_PROTECTION_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_STACK_GUARDS_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_BUDDY_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_PAGING_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_ADDRESS_SPACES_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_SPARSE_PAGING_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_MEMORY_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_TIMER_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_USER_ISOLATION_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_USER_FAULT_BOUNDARY_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_USER_PREEMPTION_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_USER_FPU_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_ELF_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_SYSCALL_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_PROCESS_MANAGER_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_PROCESS_SLEEP_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_PROCESS_IPC_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_ANONYMOUS_MEMORY_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_PROCESS_FILES_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_PROCESS_QUOTA_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_EXECUTION_BUDGET_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_IPC_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_IPC_BLOCK_WAKE_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_DEADLINES_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_VFS_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_CONTEXT_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_PCI_OK "$(BUILD)/serial.log"
	grep -q HEIMDALL_RUST_BOOT_OK "$(BUILD)/serial.log"
disk-smoke:
	$(MAKE) iso BUILD="$(DISK_BUILD)" TARGET_DIR="$(DISK_TARGET_DIR)" FEATURES="--features disk-smoke"
	@set -eu; disk=$$(mktemp); trap 'rm -f "$$disk"' EXIT; truncate -s 2M "$$disk"; \
	printf 'HEIMDALL_DISK_TEST_ONLY_OK' | dd of="$$disk" bs=512 seek=4095 conv=notrunc status=none; \
	for pass in 1 2; do \
	  log="$(DISK_BUILD)/serial-$$pass.log"; trace="$(DISK_BUILD)/qemu-$$pass.log"; rm -f "$$log" "$$trace"; status=0; \
	  timeout 15s qemu-system-x86_64 -m 128M -boot d -cdrom "$(DISK_BUILD)/heimdall.iso" -drive file="$$disk",format=raw,if=ide,index=0,cache=directsync -display none -serial file:"$$log" -no-reboot -no-shutdown -d int,cpu_reset -D "$$trace" || status=$$?; \
	  cat "$$log"; \
	  if test "$$pass" -eq 1; then marker=HEIMDALL_DISK_WRITTEN; else marker=HEIMDALL_DISK_REOPENED; fi; \
	  if ! { { test "$$status" -eq 124 || test "$$status" -eq 0; } && grep -q HEIMDALL_PROTECTION_OK "$$log" && grep -q HEIMDALL_BUDDY_OK "$$log" && grep -q HEIMDALL_RUST_BOOT_OK "$$log" && grep -q "$$marker" "$$log"; }; then \
	    echo "disk smoke pass $$pass failed (status=$$status, expected $$marker)"; tail -n 100 "$$trace"; cargo run -q -p heimdall-vfs --example verify_disk_smoke -- "$$disk" || true; exit 1; \
	  fi; \
	  cargo run -q -p heimdall-vfs --example verify_disk_smoke -- "$$disk"; \
	done
clean:
	cargo clean --target-dir "$(TARGET_DIR)"
	cargo clean --target-dir "$(DISK_TARGET_DIR)"
	rm -rf -- "$(BUILD)" "$(DISK_BUILD)"
