; ============================================================================
; ABANTO OS — Proprietary Native Stage 2 AMBP-v2 Protocol Engine & Relocator
; Validates 'ABNT' manifest, builds 4-level paging, switches to 64-bit Long Mode,
; relocates ABANTO-KERNEL to 0x200000, and jumps to _start (0x200020).
; Exactly 512 bytes.
; ============================================================================

[org 0x0000]
[bits 16]

stage2_entry:
    cli
    xor ax, ax
    mov ss, ax
    mov sp, 0x7C00                  ; Safe real-mode stack (0x05000..0x07BFF), clear of kernel.bin (0x10200..0x3A200)
    mov ax, cs
    mov ds, ax
    mov es, ax

    ; AMBP-v2 Protocol Verification: Check magic, version, checksum, and entry bounds at 0x10200
    cmp dword [0x200], 0x544E4241     ; 'ABNT' magic (0x544E4241)
    jne ambp_err
    cmp dword [0x204], 0x00020000     ; AMBP protocol_version v2.0
    jne ambp_err
    cmp dword [0x218], 0xABAF5EED     ; AMBP manifest checksum
    jne ambp_err
    cmp dword [0x20C], 0              ; Upper 32 bits of 64-bit entry_point must be 0
    jne ambp_err
    mov eax, [0x208]                  ; Entry point must sit inside loaded 168 KiB kernel window
    cmp eax, 0x200020
    jb ambp_err
    cmp eax, 0x22A000
    jae ambp_err

    ; Verify CPUID and 64-bit Long Mode capability via Extended CPUID (0x80000001)
    mov eax, 0x80000000
    cpuid
    cmp eax, 0x80000001
    jb ambp_err
    mov eax, 0x80000001
    cpuid
    test edx, 1 << 29                 ; EDX bit 29 = Long Mode (LM)
    jz ambp_err

    mov si, msg_s2
    call puts_s2

    ; Initialize 4-level identity page tables at 0x2000 (12 KiB total)
    xor ax, ax
    mov es, ax
    mov di, 0x2000
    xor eax, eax
    mov cx, 3072
    rep stosd

    ; PML4[0] (at 0x2000) points to PDPT (at 0x3000) [Present | Writable = 0x03]
    mov dword [es:0x2000], 0x3003
    ; PDPT[0] (at 0x3000) points to PDT (at 0x4000) [Present | Writable = 0x03]
    mov dword [es:0x3000], 0x4003

    ; Map first 16 MiB with 2 MiB huge pages in PDT (0x4000) [Present | Writable | Huge = 0x83]
    mov di, 0x4000
    mov eax, 0x000083
    mov cx, 8
.map_pdt:
    mov [es:di], eax
    mov dword [es:di+4], 0
    add eax, 0x200000
    add di, 8
    loop .map_pdt

    ; Enable Physical Address Extension (PAE) in CR4
    mov eax, cr4
    bts eax, 5
    mov cr4, eax

    ; Set CR3 to point to PML4 base (0x2000)
    mov eax, 0x2000
    mov cr3, eax

    ; Enable Long Mode in IA32_EFER MSR (0xC0000080, bit 8 = LME)
    mov ecx, 0xC0000080
    rdmsr
    bts eax, 8
    wrmsr

    ; Load 64-bit Global Descriptor Table (GDT64)
    lgdt [cs:gdt64_ptr]

    ; Enable Paging (PG) and Protected Mode (PE) in CR0
    mov eax, cr0
    or eax, 0x80000001
    mov cr0, eax

    ; Far jump to 64-bit Long Mode Code Segment (0x08)
    jmp dword 0x08:(0x10000 + long_mode_start)

ambp_err:
    mov si, msg_err
    call puts_s2
    cli
.freeze:
    hlt
    jmp .freeze

puts_s2:
    lodsb
    test al, al
    jz .done
    mov dx, 0x3F8
    out dx, al
    mov ah, 0x0E
    int 10h
    jmp puts_s2
.done:
    ret

align 16
gdt64:
    dq 0x0000000000000000             ; 0x00: Null descriptor
.code:
    dq 0x00209A0000000000             ; 0x08: 64-bit Code descriptor (L=1, D=0, Ring 0)
.data:
    dq 0x0000920000000000             ; 0x10: 64-bit Data descriptor (Writable, Ring 0)
gdt64_end:

gdt64_ptr:
    dw gdt64_end - gdt64 - 1
    dd 0x10000 + gdt64

msg_s2:  db "[AMBP-v2] S2: LM64...", 13, 10, 0
msg_err: db "[AMBP-FATAL]", 13, 10, 0

; ----------------------------------------------------------------------------
; 64-BIT RING 0 EXECUTION & KERNEL HANDOVER
; ----------------------------------------------------------------------------
[bits 64]
long_mode_start:
    ; Reload 64-bit data segments
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov rsp, 0x80000                  ; Dedicated 64-bit stack

    ; Mirror 64-bit handover confirmation over COM1 UART
    mov rsi, 0x10000 + msg_lm
    mov dx, 0x3F8
.s_out:
    lodsb
    test al, al
    jz .copy_kernel
    out dx, al
    jmp .s_out

.copy_kernel:
    ; Relocate ABANTO-KERNEL binary from physical 0x10200 to 0x200000 (2 MiB)
    mov rsi, 0x10200
    mov rdi, 0x200000
    mov rcx, (336 * 512) / 8          ; 168 KiB buffer window (matches 3 x 112-sector DAP bursts)
    cld
    rep movsq

    ; Re-verify AMBP-v2 entry point bounds at 0x200008 and jump without unsafe fallback
    mov rax, [0x200008]
    cmp rax, 0x200020
    jb .bad_entry
    cmp rax, 0x22A000
    jae .bad_entry
    jmp rax
.bad_entry:
    cli
    hlt
    jmp .bad_entry

msg_lm:  db "[AMBP-v2] LM64->Kernel", 13, 10, 0

times 512 - ($ - $$) db 0
