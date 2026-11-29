TARGET := x86_64-unknown-none
BUILD ?= build
FEATURES ?=
KERNEL := target/$(TARGET)/release/libheimdallos_kernel.a
.PHONY: all test kernel iso run smoke disk-smoke clean
all: kernel
test:
	cargo test
kernel:
	cargo build --release -p heimdallos-kernel --target $(TARGET) $(FEATURES)
	mkdir -p $(BUILD)
	as --64 boot/start.S -o $(BUILD)/start.o
	ld -m elf_x86_64 -nostdlib -z max-page-size=0x1000 --gc-sections -T boot/linker.ld -o $(BUILD)/heimdallos.elf $(BUILD)/start.o $(KERNEL)
	grub-file --is-x86-multiboot2 $(BUILD)/heimdallos.elf
iso: kernel
	mkdir -p $(BUILD)/iso/boot/grub
	cp $(BUILD)/heimdallos.elf $(BUILD)/iso/boot/
	cp boot/grub.cfg $(BUILD)/iso/boot/grub/
	grub-mkrescue -d /usr/lib/grub/i386-pc -o $(BUILD)/heimdallos.iso $(BUILD)/iso
run: iso
	qemu-system-x86_64 -m 128M -cdrom $(BUILD)/heimdallos.iso -display none -serial stdio -no-reboot
smoke: iso
	@rm -f $(BUILD)/serial.log
	@status=0; timeout 15s qemu-system-x86_64 -m 128M -cdrom $(BUILD)/heimdallos.iso -display none -serial file:$(BUILD)/serial.log -no-reboot -no-shutdown || status=$$?; test $$status -eq 124 || test $$status -eq 0
	grep -q HEIMDALLOS_PROTECTION_OK $(BUILD)/serial.log
	grep -q HEIMDALLOS_BUDDY_OK $(BUILD)/serial.log
	grep -q HEIMDALLOS_PAGING_OK $(BUILD)/serial.log
	grep -q HEIMDALLOS_MEMORY_OK $(BUILD)/serial.log
	grep -q HEIMDALLOS_TIMER_OK $(BUILD)/serial.log
	grep -q HEIMDALLOS_IPC_OK $(BUILD)/serial.log
	grep -q HEIMDALLOS_VFS_OK $(BUILD)/serial.log
	grep -q HEIMDALLOS_CONTEXT_OK $(BUILD)/serial.log
	grep -q HEIMDALLOS_PCI_OK $(BUILD)/serial.log
	grep -q HEIMDALLOS_RUST_BOOT_OK $(BUILD)/serial.log
disk-smoke:
	$(MAKE) iso BUILD=build-disk FEATURES="--features disk-smoke"
	@set -eu; disk=$$(mktemp); trap 'rm -f "$$disk"' EXIT; truncate -s 2M "$$disk"; \
	printf 'HEIMDALLOS_DISK_TEST_ONLY_OK' | dd of="$$disk" bs=512 seek=4095 conv=notrunc status=none; \
	for pass in 1 2; do \
	  log=build-disk/serial-$$pass.log; rm -f "$$log"; status=0; \
	  timeout 15s qemu-system-x86_64 -m 128M -boot d -cdrom build-disk/heimdallos.iso -drive file="$$disk",format=raw,if=ide,index=0,cache=directsync -display none -serial file:"$$log" -no-reboot -no-shutdown || status=$$?; \
	  cat "$$log"; \
	  test "$$status" -eq 124 || test "$$status" -eq 0; \
	  grep -q HEIMDALLOS_PROTECTION_OK "$$log"; grep -q HEIMDALLOS_BUDDY_OK "$$log"; grep -q HEIMDALLOS_RUST_BOOT_OK "$$log"; \
	  if test "$$pass" -eq 1; then grep -q HEIMDALLOS_DISK_WRITTEN "$$log"; else grep -q HEIMDALLOS_DISK_REOPENED "$$log"; fi; \
	done
clean:
	cargo clean
	rm -rf $(BUILD)
