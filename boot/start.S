.section .multiboot2,"a"
.balign 8
header:
.long 0xe85250d6
.long 0
.long header_end - header
.long -(0xe85250d6 + (header_end - header))
.short 0, 0
.long 8
header_end:

.section .text.boot,"ax"
.code32
.global _start
_start:
    cli
    cld
    movl %eax, boot_magic
    movl %ebx, boot_info
    movl $stack_top, %esp
    xorl %eax, %eax
    movl $pml4, %edi
    movl $(3*4096/4), %ecx
    rep stosl
    movl $pdpt, %eax
    orl $3, %eax
    movl %eax, pml4
    movl $pd, %eax
    orl $3, %eax
    movl %eax, pdpt
    xorl %ecx, %ecx
1:
    movl %ecx, %eax
    shll $21, %eax
    orl $0x83, %eax
    movl %eax, pd(,%ecx,8)
    incl %ecx
    cmpl $512, %ecx
    jne 1b
    movl %cr4, %eax
    orl $0x20, %eax
    movl %eax, %cr4
    movl $pml4, %eax
    movl %eax, %cr3
    movl $0xc0000080, %ecx
    rdmsr
    orl $0x100, %eax
    wrmsr
    movl %cr0, %eax
    orl $0x80010000, %eax
    movl %eax, %cr0
    lgdt gdt_ptr
    ljmp $0x08, $long_mode

.code64
long_mode:
    movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw %ax, %fs
    movw %ax, %gs
    leaq stack_top(%rip), %rsp
    xorq %rbp, %rbp
    movl boot_magic(%rip), %edi
    movl boot_info(%rip), %esi
    call kernel_main
2:  cli
    hlt
    jmp 2b

.global heimdall_timer_isr
.type heimdall_timer_isr,@function
heimdall_timer_isr:
    pushq %rax
    lock incq TIMER_TICKS(%rip)
    movb $0x20, %al
    outb %al, $0x20
    popq %rax
    iretq
.size heimdall_timer_isr, .-heimdall_timer_isr

.global heimdall_fatal_isr
.type heimdall_fatal_isr,@function
heimdall_fatal_isr:
    cli
3:  hlt
    jmp 3b
.size heimdall_fatal_isr, .-heimdall_fatal_isr

.global heimdall_context_switch
.type heimdall_context_switch,@function
heimdall_context_switch:
    pushq %rbp
    pushq %rbx
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    movq %rsp, (%rdi)
    movq (%rsi), %rsp
    popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %rbx
    popq %rbp
    ret
.size heimdall_context_switch, .-heimdall_context_switch

.section .rodata
.balign 8
gdt:
.quad 0
.quad 0x00af9a000000ffff
.quad 0x00cf92000000ffff
gdt_end:
gdt_ptr:
.word gdt_end-gdt-1
.long gdt

.section .bss
.balign 4096
pml4: .skip 4096
.global heimdall_pdpt
heimdall_pdpt:
pdpt: .skip 4096
.global heimdall_identity_pd
heimdall_identity_pd:
pd: .skip 4096
.global heimdall_identity_pts
heimdall_identity_pts: .skip 32768
.global heimdall_window_pd
heimdall_window_pd: .skip 4096
.global heimdall_window_pt
heimdall_window_pt: .skip 4096
.balign 4096
.global heimdall_boot_stack_guard
heimdall_boot_stack_guard: .skip 4096
stack_bottom: .skip 65536
stack_top:
boot_magic: .skip 4
boot_info: .skip 4
.section .note.GNU-stack,"",@progbits
