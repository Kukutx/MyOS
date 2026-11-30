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

.macro SAVE_USER_CONTEXT reason
    # Save the full integer register set, then the hardware return frame.
    pushq %rax
    pushq %rbx
    pushq %rcx
    pushq %rdx
    pushq %rsi
    pushq %rdi
    pushq %rbp
    pushq %r8
    pushq %r9
    pushq %r10
    pushq %r11
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    movq USER_CONTEXT(%rip), %rdi
    testq %rdi, %rdi
    jz heimdall_fatal_isr
    movq %rsp, %rsi
    movl $20, %ecx
    cld
    rep movsq
    movl $\reason, %eax
    jmp .Luser_finish
.endm

.global heimdall_timer_isr
.type heimdall_timer_isr,@function
heimdall_timer_isr:
    pushq %rax
    lock incq TIMER_TICKS(%rip)
    movb $0x20, %al
    outb %al, $0x20
    testb $3, 16(%rsp)
    jnz .Luser_timer
    popq %rax
    iretq
.Luser_timer:
    popq %rax
    SAVE_USER_CONTEXT 3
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

# SysV arg: validated integer context followed by a 16-byte-aligned
# FXSAVE64 image. Save the kernel image on its own stack before entry.
.global heimdall_enter_user
.type heimdall_enter_user,@function
heimdall_enter_user:
    pushq %rbp
    pushq %rbx
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    subq $520, %rsp
    fxsave64 (%rsp)
    movq %rsp, USER_SAVED_RSP(%rip)
    movq %rdi, USER_CONTEXT(%rip)
    fxrstor64 160(%rdi)
    # No user TLS yet. Both selectors start at the null descriptor.
    xorl %eax, %eax
    movw %ax, %fs
    movw %ax, %gs
    pushq 152(%rdi)
    pushq 144(%rdi)
    pushq 136(%rdi)
    pushq 128(%rdi)
    pushq 120(%rdi)
    movq 0(%rdi), %r15
    movq 8(%rdi), %r14
    movq 16(%rdi), %r13
    movq 24(%rdi), %r12
    movq 32(%rdi), %r11
    movq 40(%rdi), %r10
    movq 48(%rdi), %r9
    movq 56(%rdi), %r8
    movq 64(%rdi), %rbp
    movq 80(%rdi), %rsi
    movq 88(%rdi), %rdx
    movq 96(%rdi), %rcx
    movq 104(%rdi), %rbx
    movq 112(%rdi), %rax
    movq 72(%rdi), %rdi
    iretq
.size heimdall_enter_user, .-heimdall_enter_user

.global heimdall_user_exit_isr
.type heimdall_user_exit_isr,@function
heimdall_user_exit_isr:
    testb $3, 8(%rsp)
    jz heimdall_fatal_isr
    movq %rax, USER_VALUE(%rip)
    xorl %eax, %eax
    jmp .Luser_finish
.size heimdall_user_exit_isr, .-heimdall_user_exit_isr

.global heimdall_user_call_isr
.type heimdall_user_call_isr,@function
heimdall_user_call_isr:
    testb $3, 8(%rsp)
    jz heimdall_fatal_isr
    SAVE_USER_CONTEXT 5
.size heimdall_user_call_isr, .-heimdall_user_call_isr

.global heimdall_user_pf_isr
.type heimdall_user_pf_isr,@function
heimdall_user_pf_isr:
    testb $3, 16(%rsp)
    jz heimdall_fatal_isr
    movq (%rsp), %rax
    movq %rax, USER_ERROR(%rip)
    movq %cr2, %rax
    movq %rax, USER_VALUE(%rip)
    movl $1, %eax
    jmp .Luser_finish
.size heimdall_user_pf_isr, .-heimdall_user_pf_isr

.global heimdall_user_gp_isr
.type heimdall_user_gp_isr,@function
heimdall_user_gp_isr:
    testb $3, 16(%rsp)
    jz heimdall_fatal_isr
    movq (%rsp), %rax
    movq %rax, USER_ERROR(%rip)
    movl $2, %eax
    jmp .Luser_finish
.size heimdall_user_gp_isr, .-heimdall_user_gp_isr

# User exceptions without a hardware error code. Unsupported kernel
# exceptions still fail closed; these cannot resume a faulting user task.
.macro USER_NOERR name, vector
.global \name
.type \name,@function
\name:
    testb $3, 8(%rsp)
    jz heimdall_fatal_isr
    movq $\vector, USER_VALUE(%rip)
    movl $4, %eax
    jmp .Luser_finish
.size \name, .-\name
.endm
USER_NOERR heimdall_user_de_isr, 0
USER_NOERR heimdall_user_db_isr, 1
USER_NOERR heimdall_user_bp_isr, 3
USER_NOERR heimdall_user_of_isr, 4
USER_NOERR heimdall_user_br_isr, 5
USER_NOERR heimdall_user_ud_isr, 6
USER_NOERR heimdall_user_nm_isr, 7
USER_NOERR heimdall_user_mf_isr, 16
USER_NOERR heimdall_user_xm_isr, 19

# Faults whose CPU return frame includes an error word.
.macro USER_ERR name, vector
.global \name
.type \name,@function
\name:
    testb $3, 16(%rsp)
    jz heimdall_fatal_isr
    movq (%rsp), %rax
    movq %rax, USER_ERROR(%rip)
    movq $\vector, USER_VALUE(%rip)
    movl $4, %eax
    jmp .Luser_finish
.size \name, .-\name
.endm
USER_ERR heimdall_user_ts_isr, 10
USER_ERR heimdall_user_np_isr, 11
USER_ERR heimdall_user_ss_isr, 12
USER_ERR heimdall_user_ac_isr, 17
USER_ERR heimdall_user_cp_isr, 21

.Luser_finish:
    cli
    cld
    cmpq $0, USER_SAVED_RSP(%rip)
    je heimdall_fatal_isr
    movq USER_CONTEXT(%rip), %rdx
    testq %rdx, %rdx
    jz heimdall_fatal_isr
    fxsave64 160(%rdx)
    movq USER_SAVED_RSP(%rip), %rsp
    fxrstor64 (%rsp)
    addq $520, %rsp
    movq $0, USER_SAVED_RSP(%rip)
    movq $0, USER_CONTEXT(%rip)
    movw $0x10, %dx
    movw %dx, %ds
    movw %dx, %es
    movw %dx, %ss
    movw %dx, %fs
    movw %dx, %gs
    popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %rbx
    popq %rbp
    ret

.section .rodata
# Position-independent instructions except for the fixed ELF fixture's
# data address. Copied into the user's read/execute segment at load time.
.global heimdall_syscall_fixture_start
.global heimdall_syscall_fixture_end
heimdall_syscall_fixture_start:
    movabs $0x80200000, %rbx
    xorl %eax, %eax
    int $0x81
    cmpq $1, %rax
    jne .Lfixture_fail
    movl $0x44434241, 4094(%rbx)
    movl $4, %eax
    leaq 4094(%rbx), %rdi
    movl $4, %esi
    int $0x81
    cmpq $4, %rax
    jne .Lfixture_fail
    movl $4, %eax
    movl $0x100000, %edi
    movl $4, %esi
    int $0x81
    cmpq $-14, %rax
    jne .Lfixture_fail
    movl $4, %eax
    leaq 8190(%rbx), %rdi
    movl $4, %esi
    int $0x81
    cmpq $-14, %rax
    jne .Lfixture_fail
    movl $4, %eax
    movq %rbx, %rdi
    movl $257, %esi
    int $0x81
    cmpq $-22, %rax
    jne .Lfixture_fail
    movl $99, %eax
    int $0x81
    cmpq $-38, %rax
    jne .Lfixture_fail
    movl $1, %eax
    int $0x81
    testq %rax, %rax
    jne .Lfixture_fail
    movl $3, %eax
    int $0x81
    testq %rax, %rax
    jz .Lfixture_fail
    movl $2, %eax
    movl $42, %edi
    int $0x81
.Lfixture_fail:
    movl $2, %eax
    movl $1, %edi
    int $0x81
    ud2
heimdall_syscall_fixture_end:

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
.balign 8
USER_SAVED_RSP: .skip 8
USER_CONTEXT: .skip 8
.global USER_VALUE
USER_VALUE: .skip 8
.global USER_ERROR
USER_ERROR: .skip 8
.section .note.GNU-stack,"",@progbits
