; ============================================================================
; ABANTO OS — Proprietary Native Stage 1 MBR Bootloader (16-bit Real Mode)
; AMBP-v2 High-Performance Sector Streamer & Drive Validator
; Exactly 512 bytes, ending with standard BIOS MBR boot signature 0xAA55.
; ============================================================================

[org 0x7C00]
[bits 16]

start:
    cli
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x7C00

    mov [boot_drv], dl

    ; High-speed COM1 Serial Initialization (0x3F8)
    mov dx, 0x3FB
    mov al, 0x80
    out dx, al
    mov dx, 0x3F8
    mov al, 0x01            ; 115200 Baud
    out dx, al
    mov dx, 0x3F9
    xor al, al
    out dx, al
    mov dx, 0x3FB
    mov al, 0x03            ; 8N1
    out dx, al

    mov si, msg_m1
    call puts

    ; Enable and verify A20 address line before loading payloads destined above 1 MiB
    call enable_a20

    ; Verify BIOS INT 13h Extensions
    mov ah, 0x41
    mov bx, 0x55AA
    mov dl, [boot_drv]
    int 13h
    jc boot_err
    cmp bx, 0xAA55
    jne boot_err

    ; AMBP-v2 High-Speed DAP Setup at 0x0600 (1: Stage 2 at LBA 1 -> 0x1000:0x0000)
    mov di, 0x0600
    mov byte [di], 16       ; DAP packet size
    mov byte [di+1], 0      ; Reserved
    mov word [di+2], 1      ; 1 sector (Stage 2)
    mov word [di+4], 0x0000 ; Destination offset
    mov word [di+6], 0x1000 ; Destination segment (0x10000 physical)
    mov dword [di+8], 1     ; Starting LBA 1
    mov dword [di+12], 0

    mov ah, 0x42
    mov dl, [boot_drv]
    mov si, 0x0600
    int 13h
    jc boot_err

    ; 2: ABANTO-KERNEL at LBA 256 (336 sectors / 168 KiB in three 112-sector DAP bursts -> 0x10200..0x3A200)
    mov word [di+2], 112    ; 112 sectors (56 KiB burst 1)
    mov word [di+4], 0x0200 ; Destination offset (0x10200 physical)
    mov dword [di+8], 256   ; Starting LBA 256
    mov ah, 0x42
    mov dl, [boot_drv]
    mov si, 0x0600
    int 13h
    jc boot_err

    mov word [di+2], 112    ; 112 sectors (56 KiB burst 2)
    mov word [di+4], 0x0000 ; Destination offset
    mov word [di+6], 0x1E20 ; Destination segment (0x1E200 physical)
    mov dword [di+8], 368   ; Starting LBA 368
    mov ah, 0x42
    mov dl, [boot_drv]
    mov si, 0x0600
    int 13h
    jc boot_err

    mov word [di+2], 112    ; 112 sectors (56 KiB burst 3)
    mov word [di+4], 0x0000 ; Destination offset
    mov word [di+6], 0x2C20 ; Destination segment (0x2C200 physical)
    mov dword [di+8], 480   ; Starting LBA 480
    mov ah, 0x42
    mov dl, [boot_drv]
    mov si, 0x0600
    int 13h
    jc boot_err

    mov si, msg_m2
    call puts

    ; Handoff to AMBP-v2 Stage 2 Loader at 0x1000:0x0000
    mov dl, [boot_drv]
    jmp 0x1000:0x0000

enable_a20:
    call check_a20
    jnz .ok
    mov ax, 0x2401          ; BIOS A20 Enable
    int 0x15
    call check_a20
    jnz .ok
    in al, 0x92             ; Fast A20 (preserve state, never assert bit 0 fast reset)
    test al, 0x02
    jnz .verify
    or al, 0x02
    and al, 0xFE
    out 0x92, al
.verify:
    call check_a20
    jz boot_err
.ok:
    ret

; Returns ZF=0 if A20 is enabled, ZF=1 if 0x100500 aliases 0x000500.
check_a20:
    push ds
    push es
    xor ax, ax
    mov es, ax              ; ES:0x0500 -> 0x000500
    not ax
    mov ds, ax              ; DS:0x0510 -> 0x100500
    mov al, [es:0x0500]
    mov ah, [ds:0x0510]
    push ax
    mov byte [es:0x0500], 0x00
    mov byte [ds:0x0510], 0xFF
    cmp byte [es:0x0500], 0xFF
    pop ax
    mov [ds:0x0510], ah
    mov [es:0x0500], al
    pop es
    pop ds
    ret

boot_err:
    mov si, msg_err
    call puts
    cli
.freeze:
    hlt
    jmp .freeze

puts:
    lodsb
    test al, al
    jz .done
    mov ah, 0x0E
    int 10h
    ; Mirror to COM1 serial (0x3F8)
    mov dx, 0x3F8
    out dx, al
    jmp puts
.done:
    ret

boot_drv: db 0
msg_m1:   db "[AMBP-v2] MBR Active", 13, 10, 0
msg_m2:   db "[AMBP-v2] A20+DAP OK->S2", 13, 10, 0
msg_err:  db "[AMBP-FATAL] Boot/A20 Err", 13, 10, 0

times 510 - ($ - $$) db 0
dw 0xAA55
