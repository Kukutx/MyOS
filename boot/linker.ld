ENTRY(_start)
SECTIONS {
  . = 1M;
  __kernel_start = .;
  .multiboot2 ALIGN(8) : { KEEP(*(.multiboot2)) }
  .text ALIGN(4K) : { *(.text.boot) *(.text .text.*) }
  .rodata ALIGN(4K) : { *(.rodata .rodata.*) }
  .data ALIGN(4K) : { *(.data .data.*) *(.got .got.*) }
  .bss ALIGN(4K) : { *(.bss .bss.*) *(COMMON) }
  __kernel_end = .;
  /DISCARD/ : { *(.eh_frame .eh_frame.*) *(.comment) *(.note*) }
}
