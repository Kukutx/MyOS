ENTRY(_start)
SECTIONS {
  . = 1M;
  __kernel_start = .;
  .multiboot2 ALIGN(8) : { KEEP(*(.multiboot2)) }
  .text ALIGN(4K) : { __text_start = .; *(.text.boot) *(.text .text.*) __text_end = .; }
  .rodata ALIGN(4K) : { __rodata_start = .; *(.rodata .rodata.*) __rodata_end = .; }
  .data ALIGN(4K) : { *(.data .data.*) *(.got .got.*) }
  .bss ALIGN(4K) : { *(.bss .bss.*) *(COMMON) }
  __kernel_end = .;
  ASSERT(__kernel_end <= 16M, "kernel exceeds protected bootstrap region")
  /DISCARD/ : { *(.eh_frame .eh_frame.*) *(.comment) *(.note*) }
}
