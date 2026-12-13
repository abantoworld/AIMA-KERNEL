ENTRY(_start)

PHDRS
{
    text   PT_LOAD FLAGS(5); /* PF_R | PF_X : AMBP-v2 manifest + executable kernel code */
    rodata PT_LOAD FLAGS(4); /* PF_R        : read-only constants & relro data */
    data   PT_LOAD FLAGS(6); /* PF_R | PF_W : initialized writable data + zeroed BSS */
}

SECTIONS
{
    . = 0x200000;
    __kernel_start = .;

    .ambp_v2_manifest 0x200000 : AT(0x200000)
    {
        KEEP(*(.ambp_v2_manifest))
    } :text

    . = ALIGN(16);
    .text : AT(ADDR(.text))
    {
        __text_start = .;
        KEEP(*(.text._start))
        *(.text .text.*)
        *(.iplt)
        __text_end = .;
    } :text

    . = ALIGN(4096);
    .rodata : AT(ADDR(.rodata))
    {
        __rodata_start = .;
        *(.rodata .rodata.* .lrodata .lrodata.*)
        *(.data.rel.ro .data.rel.ro.*)
        __rodata_end = .;
    } :rodata

    . = ALIGN(4096);
    .data : AT(ADDR(.data))
    {
        __data_start = .;
        *(.data .data.* .ldata .ldata.*)
        *(.sdata .sdata.*)
        *(.got .got.* .got.plt .igot.plt)
        __data_end = .;
    } :data

    __kernel_load_end = .;

    . = ALIGN(4096);
    .bss (NOLOAD) : AT(ADDR(.bss))
    {
        __bss_start = .;
        *(.bss .bss.* .lbss .lbss.*)
        *(.sbss .sbss.*)
        *(COMMON)
        . = ALIGN(4096);
        __bss_end = .;
    } :data

    /DISCARD/ :
    {
        *(.eh_frame*)
        *(.eh_frame_hdr*)
        *(.note*)
        *(.comment*)
        *(.llvm_addrsig*)
        *(.rela.got* .rela.iplt*)
        *(.ARM.exidx*)
        *(.ARM.extab*)
    }

    /* Explicit non-allocating ELF metadata sections to satisfy --orphan-handling=warn */
    .symtab 0 : { *(.symtab) }
    .strtab 0 : { *(.strtab) }
    .shstrtab 0 : { *(.shstrtab) }
}

ASSERT(ADDR(.ambp_v2_manifest) == 0x200000, "AMBP-v2 manifest must reside at 0x200000");
ASSERT(SIZEOF(.ambp_v2_manifest) == 32, "AMBP-v2 manifest must be 32 bytes");
ASSERT(ADDR(.text) == 0x200020, ".text must begin at 0x200020 immediately after AMBP-v2 manifest");
ASSERT(_start == 0x200020, "_start entry point must match AMBP-v2 manifest entry_point 0x200020");
ASSERT(__kernel_load_end - __kernel_start <= 172032, "Flat kernel image exceeds 168 KiB (LBA 256..591) window");
ASSERT(__bss_end <= 0x400000, "Kernel image + .bss exceeds 4 MiB PMM reserved floor");
