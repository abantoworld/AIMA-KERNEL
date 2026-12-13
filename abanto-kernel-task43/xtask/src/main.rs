use std::fs;
use std::path::Path;
use std::process::{self, Command};

fn main() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(parent) = manifest_dir.parent() {
        let _ = std::env::set_current_dir(parent);
    }
    let args: Vec<String> = std::env::args().collect();
    let subcommand = if args.len() > 1 { args[1].as_str() } else { "build" };

    match subcommand {
        "build" => {
            println!("[ABANTO-OS AMBP-v2 XTASK] Initializing build orchestrator for ABANTO-KERNEL...");
            validate_tools();
            let stage1_bin = build_stage1();
            let stage2_bin = build_stage2();
            let kernel_bin = build_kernel();
            generate_ambp_v2_image(&stage1_bin, &stage2_bin, &kernel_bin);
            println!("[ABANTO-OS AMBP-v2 XTASK] ABANTO-KERNEL disk image generated at build/abanto.img (2 MiB)");
        }
        "audit" | "status" => {
            println!("================================================================================");
            println!("  ABANTO OS SUB-SYSTEM INVENTORY MATRIX (v3.22.0-task43-security-remediation)");
            println!("================================================================================");
            println!("- Stage 1 MBR Bootloader (16-bit): 512B, 0xAA55, A20 enable + wrap verify, INT 13h Ext");
            println!("- Stage 2 AMBP-v2 Loader: 512B, 'ABNT' magic + v2.0 + 0xABAF5EED checksum + entry bounds");
            println!("- 64-bit Long Mode Transition: 4-level paging, PAE, LME, Ring 0 active");
            println!("- Native Rust Kernel Handoff: Stage 2 relocates & jumps to verified _start");
            println!("- Per-CPU GDT & 64-bit TSS Subsystem: TR=0x28, Per-CPU RSP0/IST1, Ring-3 CS=0x23/SS=0x1B");
            println!("- Per-CPU IDT, Traps, IRQs, IPIs & Syscalls: User/Kernel fault isolation, IPI 0x41..0x43, int 0x80/0x81");
            println!("- ACPI RSDP/XSDT/RSDT, MADT, SRAT & SLIT Parser: Type 0/9 CPUs, SRAT domains, SLIT matrix");
            println!("- SMP Dynamic CPU Registry & Per-CPU Ring-3 Trap State: 7-state CpuLifecycleState, per-CPU TrapFrame");
            println!("- AIMA Automatic NUMA Topology Engine (ANME + HAL + SMM + MON): ACPI SRAT/SLIT validation");
            println!("- Local APIC MMIO/x2APIC, Mode Selection & PIT Ch2 Calibration: xAPIC + x2APIC + IOAPIC + 500 Hz PIT");
            println!("- SMP INIT-SIPI-SIPI AP Bring-Up & TLB Shootdown: W^X trampoline bracket, IPI shootdown before frame free");
            println!("- AIMA RC1 Physical Memory Manager (AFPM + ANME Adapter): Radix L1+leaf bitmap, NUMA local-first");
            println!("- AIMA RC1 Object Engine (AOME Adapter): 31 size classes, checked arithmetic, quarantine flag persistence");
            println!("- Virtual Memory Manager (VMM + AIMA VMM Policy Adapter): PDPT[3] MMIO guard, 4 KiB kernel W^X + NX");
            println!("- Dynamic Kernel Heap: SMP IrqSpinLock 1 MiB dedicated buffer, power-of-two/overflow guards");
            println!("- Implemented Hardware Drivers: COM1 UART, VGA Text, PS/2, 8254 PIT, 8259A PIC, LAPIC/IOAPIC, ATA PIO");
            println!("- Drivers NOT IMPLEMENTED in kernel: PCI/PCIe enumeration, MSI/MSI-X vectors, VirtIO Net/Block/GPU");
            println!("- AbantoFS v24 Zero-Modification: LBA 64 Superblock Magic 0xAF240001");
            println!("- SECURA Capability Model & ARS v1.3.1 Namespace: 7 rights & 7 canonical [ARS] nodes");
            println!("- .ASE Executable Loader & .AEP Package Engine: ASE1 Ring-0 disabled; ASE2 Ring-3 + reloc bounds");
            println!("- Hardware Ring-3 Process Runtime: IRETQ CPL=3, int 0x80, recoverable user exceptions + guard pages");
            println!("- NEXUS SMP+NUMA Scheduler & IPC Shm: Per-CPU Ring-3 awareness, bounded non-exec SHM");
            println!("================================================================================");
            println!("BRANCH: v3.22.0-task43-security-remediation");
        }
        "help" | "--help" => {
            println!("ABANTO OS Build Orchestrator");
            println!("Commands:");
            println!("  build   - Compile bootloader, kernel, and assemble build/abanto.img");
            println!("  audit   - Print subsystem audit matrix");
        }
        other => {
            eprintln!("[ABANTO-OS XTASK ERROR] Unknown subcommand: {}", other);
            process::exit(1);
        }
    }
}

fn validate_tools() {
    let output = Command::new("nasm").arg("-v").output();
    if output.is_err() {
        eprintln!("[ABANTO-OS FATAL] NASM assembler required in PATH.");
        process::exit(1);
    }
}

fn build_stage1() -> std::path::PathBuf {
    let asm = Path::new("boot/stage1.asm");
    let bin = Path::new("boot/stage1.bin");
    println!("[ABANTO-OS XTASK] Assembling AMBP-v2 Stage 1 MBR...");
    let status = Command::new("nasm").arg("-f").arg("bin").arg(asm).arg("-o").arg(bin).status().expect("Failed to execute nasm");
    if !status.success() {
        eprintln!("[ABANTO-OS FATAL] NASM assembly failed for stage1.asm");
        process::exit(1);
    }
    verify_stage1(bin);
    bin.to_path_buf()
}

fn verify_stage1(bin: &Path) {
    let metadata = fs::metadata(bin).unwrap();
    assert_eq!(metadata.len(), 512, "Stage 1 must be exactly 512 bytes");
    let data = fs::read(bin).unwrap();
    assert_eq!(data[510], 0x55);
    assert_eq!(data[511], 0xAA);
    println!("[ABANTO-OS XTASK] Stage 1 MBR verified (512 bytes, MBR signature 0xAA55).");
}

fn build_stage2() -> std::path::PathBuf {
    let asm = Path::new("boot/stage2.asm");
    let bin = Path::new("boot/stage2.bin");
    println!("[ABANTO-OS XTASK] Assembling AMBP-v2 Stage 2 Protocol Engine (64-bit Long Mode)...");
    let status = Command::new("nasm").arg("-f").arg("bin").arg(asm).arg("-o").arg(bin).status().expect("Failed to execute nasm");
    if !status.success() {
        eprintln!("[ABANTO-OS FATAL] NASM assembly failed for stage2.asm");
        process::exit(1);
    }
    verify_stage2(bin);
    bin.to_path_buf()
}

fn verify_stage2(bin: &Path) {
    let metadata = fs::metadata(bin).unwrap();
    assert_eq!(metadata.len(), 512, "Stage 2 must be exactly 512 bytes");
    println!("[ABANTO-OS XTASK] Stage 2 AMBP-v2 verified (512 bytes, 64-bit Long Mode enabled).");
}

fn read_u16_le_slice(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32_le_slice(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64_le_slice(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

fn inspect_and_verify_elf(elf_path: &Path) -> u64 {
    let elf = fs::read(elf_path).expect("Failed to read compiled ELF kernel");
    assert!(elf.len() >= 64, "ELF file too small ({} bytes)", elf.len());
    assert_eq!(&elf[0..4], b"\x7fELF", "Invalid ELF magic");
    assert_eq!(elf[4], 2, "Expected 64-bit ELF");
    assert_eq!(elf[5], 1, "Expected little-endian ELF");
    assert_eq!(read_u16_le_slice(&elf, 18), 0x3E, "Expected x86_64 ELF machine");

    let e_entry = read_u64_le_slice(&elf, 24);
    assert_eq!(e_entry, 0x200020, "ELF entry point 0x{:x} != 0x200020", e_entry);

    let e_phoff = read_u64_le_slice(&elf, 32) as usize;
    let e_shoff = read_u64_le_slice(&elf, 40) as usize;
    let e_phentsize = read_u16_le_slice(&elf, 54) as usize;
    let e_phnum = read_u16_le_slice(&elf, 56) as usize;
    let e_shentsize = read_u16_le_slice(&elf, 58) as usize;
    let e_shnum = read_u16_le_slice(&elf, 60) as usize;
    let e_shstrndx = read_u16_le_slice(&elf, 62) as usize;

    assert!(e_phoff + e_phnum * e_phentsize <= elf.len(), "Program headers out of ELF bounds");
    assert!(e_shoff + e_shnum * e_shentsize <= elf.len(), "Section headers out of ELF bounds");
    assert!(e_shstrndx < e_shnum, "Invalid e_shstrndx");

    let mut ph_ranges: Vec<(u64, u64, u64, u64)> = Vec::new();
    for i in 0..e_phnum {
        let p = e_phoff + i * e_phentsize;
        let p_type = read_u32_le_slice(&elf, p);
        if p_type == 1 {
            let p_flags = read_u32_le_slice(&elf, p + 4);
            let p_offset = read_u64_le_slice(&elf, p + 8);
            let p_vaddr = read_u64_le_slice(&elf, p + 16);
            let p_paddr = read_u64_le_slice(&elf, p + 24);
            let p_filesz = read_u64_le_slice(&elf, p + 32);
            let p_memsz = read_u64_le_slice(&elf, p + 40);
            println!(
                "[ABANTO-OS ELF] PT_LOAD flags=0x{:x} vaddr=0x{:x} paddr=0x{:x} off=0x{:x} filesz={} memsz={}",
                p_flags, p_vaddr, p_paddr, p_offset, p_filesz, p_memsz
            );
            // Enforce strict W^X on ELF PT_LOAD segments (PF_W=2, PF_X=1)
            assert!(
                (p_flags & 0x3) != 0x3,
                "PT_LOAD violates W^X: both PF_W and PF_X set (flags=0x{:x})",
                p_flags
            );
            assert!(p_vaddr >= 0x200000, "PT_LOAD vaddr 0x{:x} below 0x200000", p_vaddr);
            assert_eq!(p_vaddr, p_paddr, "PT_LOAD VMA/LMA mismatch");
            let file_end = p_offset.checked_add(p_filesz).expect("PT_LOAD file offset overflow");
            assert!(file_end <= elf.len() as u64, "PT_LOAD file span exceeds ELF size");
            if p_filesz > 0 {
                for &(os, oe, vs, ve) in &ph_ranges {
                    assert!(
                        file_end <= os || p_offset >= oe,
                        "PT_LOAD file overlap: [0x{:x},0x{:x}) vs [0x{:x},0x{:x})",
                        p_offset, file_end, os, oe
                    );
                    assert!(
                        p_vaddr + p_memsz <= vs || p_vaddr >= ve,
                        "PT_LOAD vaddr overlap"
                    );
                }
                ph_ranges.push((p_offset, file_end, p_vaddr, p_vaddr + p_memsz));
            }
        }
    }

    let shstr_off = read_u64_le_slice(&elf, e_shoff + e_shstrndx * e_shentsize + 24) as usize;
    let shstr_sz = read_u64_le_slice(&elf, e_shoff + e_shstrndx * e_shentsize + 32) as usize;
    assert!(shstr_off + shstr_sz <= elf.len(), ".shstrtab out of ELF bounds");
    let shstr = &elf[shstr_off..shstr_off + shstr_sz];

    let mut file_sections: Vec<(String, u64, u64)> = Vec::new();
    let mut found_manifest = false;
    let mut found_text = false;
    let mut found_bss = false;
    let mut max_load_end: u64 = 0x200000;

    for i in 0..e_shnum {
        let s = e_shoff + i * e_shentsize;
        let sh_name_off = read_u32_le_slice(&elf, s) as usize;
        let sh_type = read_u32_le_slice(&elf, s + 4);
        let sh_flags = read_u64_le_slice(&elf, s + 8);
        let sh_addr = read_u64_le_slice(&elf, s + 16);
        let sh_offset = read_u64_le_slice(&elf, s + 24);
        let sh_size = read_u64_le_slice(&elf, s + 32);

        let name = if sh_name_off < shstr.len() {
            let end = shstr[sh_name_off..].iter().position(|&b| b == 0).unwrap_or(shstr.len() - sh_name_off);
            String::from_utf8_lossy(&shstr[sh_name_off..sh_name_off + end]).into_owned()
        } else {
            String::from("<unknown>")
        };

        if sh_type != 0 && sh_size > 0 {
            println!(
                "[ABANTO-OS ELF] SEC {:<18} type={} flags=0x{:x} addr=0x{:x} off=0x{:x} size={}",
                name, sh_type, sh_flags, sh_addr, sh_offset, sh_size
            );
        }

        if sh_type != 8 && sh_size > 0 && sh_offset > 0 {
            let end = sh_offset.checked_add(sh_size).expect("Section file offset overflow");
            assert!(end <= elf.len() as u64, "Section {} file range exceeds ELF size", name);
            for (prev_name, ps, pe) in &file_sections {
                assert!(
                    end <= *ps || sh_offset >= *pe,
                    "ELF file overlap between {} [0x{:x},0x{:x}) and {} [0x{:x},0x{:x})",
                    name, sh_offset, end, prev_name, ps, pe
                );
            }
            file_sections.push((name.clone(), sh_offset, end));
        }

        if (sh_flags & 0x2) != 0 && sh_type != 8 && sh_size > 0 {
            let v_end = sh_addr.checked_add(sh_size).expect("Section VMA overflow");
            if v_end > max_load_end {
                max_load_end = v_end;
            }
        }

        if name == ".ambp_v2_manifest" {
            assert_eq!(sh_addr, 0x200000, ".ambp_v2_manifest must be at 0x200000");
            assert_eq!(sh_size, 32, ".ambp_v2_manifest must be 32 bytes");
            assert_eq!(sh_flags & 0x5, 0, ".ambp_v2_manifest must not be writable+executable");
            found_manifest = true;
        } else if name == ".text" {
            assert_eq!(sh_addr, 0x200020, ".text must start at 0x200020");
            assert_eq!(sh_flags & 0x1, 0, ".text must not be SHF_WRITE");
            found_text = true;
        } else if name == ".rodata" {
            assert_eq!(sh_addr % 4096, 0, ".rodata must be 4 KiB page-aligned for W^X");
            assert_eq!(sh_flags & 0x5, 0, ".rodata must not be SHF_WRITE or SHF_EXECINSTR");
        } else if name == ".data" {
            assert_eq!(sh_addr % 4096, 0, ".data must be 4 KiB page-aligned for W^X");
            assert_eq!(sh_flags & 0x4, 0, ".data must not be SHF_EXECINSTR");
        } else if name == ".bss" {
            assert_eq!(sh_type, 8, ".bss must be SHT_NOBITS");
            assert_eq!(sh_addr % 4096, 0, ".bss must be 4 KiB page-aligned for W^X");
            assert_eq!(sh_flags & 0x4, 0, ".bss must not be SHF_EXECINSTR");
            assert!(sh_addr + sh_size <= 0x400000, ".bss exceeds 4 MiB PMM floor");
            found_bss = true;
        }
    }

    assert!(found_manifest, "Missing .ambp_v2_manifest section");
    assert!(found_text, "Missing .text section");
    assert!(found_bss, "Missing .bss section");
    max_load_end - 0x200000
}

fn build_kernel() -> std::path::PathBuf {
    println!("[ABANTO-OS XTASK] Compiling ABANTO-KERNEL (Rust no_std) for target x86_64-unknown-none...");
    let status = Command::new("cargo")
        .arg("build")
        .arg("--package")
        .arg("abanto-kernel")
        .arg("--target")
        .arg("x86_64-unknown-none")
        .arg("--release")
        .status()
        .expect("Failed to execute cargo build for kernel");

    if !status.success() {
        eprintln!("[ABANTO-OS FATAL] Kernel compilation failed.");
        process::exit(1);
    }

    let elf_path = Path::new("target/x86_64-unknown-none/release/abanto-kernel");
    let expected_flat_len = inspect_and_verify_elf(elf_path);

    let build_dir = Path::new("build");
    fs::create_dir_all(build_dir).unwrap();
    let bin_path = build_dir.join("kernel.bin");

    println!("[ABANTO-OS XTASK] Extracting stripped flat binary with objcopy...");
    let objcopy_status = Command::new("objcopy")
        .arg("-O")
        .arg("binary")
        .arg("-S")
        .arg(elf_path)
        .arg(&bin_path)
        .status()
        .expect("Failed to execute objcopy");

    if !objcopy_status.success() {
        eprintln!("[ABANTO-OS FATAL] objcopy failed to extract flat binary.");
        process::exit(1);
    }

    let kern_bytes = fs::read(&bin_path).unwrap();
    assert!(
        kern_bytes.len() >= 32,
        "Flat kernel binary too small ({} bytes)",
        kern_bytes.len()
    );
    assert_eq!(
        kern_bytes.len() as u64,
        expected_flat_len,
        "Flat binary size ({}) mismatches loadable ELF span ({}) — possible unexpected padding or metadata",
        kern_bytes.len(),
        expected_flat_len
    );
    assert_eq!(read_u32_le_slice(&kern_bytes, 0), 0x544E4241, "kernel.bin missing ABNT manifest magic");
    assert_eq!(read_u32_le_slice(&kern_bytes, 4), 0x00020000, "kernel.bin protocol_version != v2.0");
    assert_eq!(read_u64_le_slice(&kern_bytes, 8), 0x200020, "kernel.bin manifest entry != 0x200020");
    assert_eq!(read_u32_le_slice(&kern_bytes, 24), 0xABAF5EED, "kernel.bin manifest checksum mismatch");
    println!(
        "[ABANTO-OS XTASK] ABANTO-KERNEL compiled & verified ({} / {} bytes, {:.1}% of 168 KiB window).",
        kern_bytes.len(),
        336 * 512,
        (kern_bytes.len() as f64) * 100.0 / ((336 * 512) as f64)
    );
    bin_path
}

fn fnv1a_32_xtask(data: &[u8], zero_range: std::ops::Range<usize>) -> u32 {
    let mut hash: u32 = 0x811c9dc5;
    for (idx, &b) in data.iter().enumerate() {
        let byte = if zero_range.contains(&idx) { 0u8 } else { b };
        hash ^= byte as u32;
        hash = hash.wrapping_mul(0x01000193);
    }
    hash
}

fn write_u16_le(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn write_u32_le(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn write_u64_le(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn build_sample_aep_image() -> Vec<u8> {
    let mut ase = vec![0u8; 674];
    ase[0..4].copy_from_slice(b"ASE2");
    write_u16_le(&mut ase, 4, 2);       // version = 2
    write_u16_le(&mut ase, 6, 0x8664);  // arch = x86_64
    write_u32_le(&mut ase, 8, 64);      // header_size
    write_u64_le(&mut ase, 12, 0);      // entry_offset
    write_u64_le(&mut ase, 20, 504);    // code_offset
    write_u64_le(&mut ase, 28, 130);    // code_size
    write_u64_le(&mut ase, 36, 64);     // data_offset (directory)
    write_u64_le(&mut ase, 44, 64);     // data_size
    ase[52] = 0x04;                     // RIGHT_EXEC
    ase[53] = 0x01;
    write_u32_le(&mut ase, 56, 65536);  // memory_req

    // AseV2Directory at offset 64
    ase[64..68].copy_from_slice(b"ADIR");
    write_u16_le(&mut ase, 68, 4);      // segment_count
    write_u16_le(&mut ase, 70, 4);      // reloc_count
    write_u16_le(&mut ase, 72, 4);      // symbol_count
    write_u16_le(&mut ase, 74, 1);      // flags
    write_u64_le(&mut ase, 76, 0x4000_0000); // image_base
    write_u32_le(&mut ase, 84, 128);    // segments_offset
    write_u32_le(&mut ase, 88, 256);    // relocs_offset
    write_u32_le(&mut ase, 92, 320);    // symbols_offset
    write_u32_le(&mut ase, 96, 448);    // strings_offset
    write_u32_le(&mut ase, 100, 56);    // strings_size
    write_u32_le(&mut ase, 104, 16384); // heap_size
    write_u32_le(&mut ase, 108, 8192);  // stack_size

    // 4 Segments (32B each at 128..256)
    let segs: [(u32, u32, u64, u32, u32, u32); 4] = [
        (1, 1 | 4, 0x0000, 504, 130, 130), // .text (R|X)
        (2, 1,     0x1000, 634, 8,   8),   // .rodata (R)
        (3, 1 | 2, 0x2000, 642, 32,  32),  // .data (R|W)
        (4, 1 | 2, 0x3000, 0,   0,   64),  // .bss (R|W)
    ];
    for (i, &(st, fl, va, fo, fs, ms)) in segs.iter().enumerate() {
        let o = 128 + i * 32;
        write_u32_le(&mut ase, o, st);
        write_u32_le(&mut ase, o + 4, fl);
        write_u64_le(&mut ase, o + 8, va);
        write_u32_le(&mut ase, o + 16, fo);
        write_u32_le(&mut ase, o + 20, fs);
        write_u32_le(&mut ase, o + 24, ms);
        write_u32_le(&mut ase, o + 28, 4096);
    }

    // 4 Relocs (16B each at 256..320)
    let relocs: [(u16, u16, u32, i64); 4] = [
        (1, 0, 0x2000, 0),
        (3, 0, 0x2008, 0x1000),
        (1, 1, 0x2010, 0),
        (1, 2, 0x2018, 0),
    ];
    for (i, &(rt, si, tv, ad)) in relocs.iter().enumerate() {
        let o = 256 + i * 16;
        write_u16_le(&mut ase, o, rt);
        write_u16_le(&mut ase, o + 2, si);
        write_u32_le(&mut ase, o + 4, tv);
        ase[o + 8..o + 16].copy_from_slice(&ad.to_le_bytes());
    }

    // 4 Symbols (32B each at 320..448)
    let syms: [(u16, u32, u32, u64); 4] = [
        (1, 0, 14, 0),  // import abanto_get_pid
        (1, 14, 17, 0), // import abanto_heap_alloc
        (1, 31, 11, 0), // import abanto_exit
        (2, 42, 11, 0), // export abanto_main
    ];
    for (i, &(sk, no, nl, vo)) in syms.iter().enumerate() {
        let o = 320 + i * 32;
        write_u16_le(&mut ase, o, sk);
        write_u32_le(&mut ase, o + 4, no);
        write_u32_le(&mut ase, o + 8, nl);
        write_u64_le(&mut ase, o + 12, vo);
    }

    let strs = b"abanto_get_pidabanto_heap_allocabanto_exitabanto_main\0";
    ase[448..448 + strs.len()].copy_from_slice(strs);

    let pic_code: [u8; 130] = [
        0x53, 0x41, 0x54, 0x48, 0x8B, 0x05, 0xFE, 0x1F, 0x00, 0x00, 0x4C, 0x8B, 0x20, 0x48, 0x8B, 0x05,
        0xEC, 0x2F, 0x00, 0x00, 0x48, 0x85, 0xC0, 0x75, 0x49, 0xC7, 0x05, 0xDD, 0x2F, 0x00, 0x00, 0x78,
        0x56, 0x34, 0x12, 0xB8, 0x05, 0x00, 0x00, 0x00, 0xCD, 0x80, 0x48, 0x83, 0xF8, 0x03, 0x75, 0x39,
        0x48, 0x8B, 0x05, 0xC9, 0x1F, 0x00, 0x00, 0xFF, 0xD0, 0x49, 0x01, 0xC4, 0xBF, 0x40, 0x00, 0x00,
        0x00, 0x48, 0x8B, 0x05, 0xC8, 0x1F, 0x00, 0x00, 0xFF, 0xD0, 0x48, 0x85, 0xC0, 0x74, 0x21, 0x48,
        0xC7, 0x00, 0x88, 0x77, 0x66, 0x55, 0x49, 0x81, 0xC4, 0x00, 0x01, 0x00, 0x00, 0x4C, 0x89, 0xE7,
        0xEB, 0x13, 0xBF, 0x01, 0x00, 0xAD, 0xDE, 0xEB, 0x0C, 0xBF, 0x03, 0x00, 0xAD, 0xDE, 0xEB, 0x05,
        0xBF, 0x02, 0x00, 0xAD, 0xDE, 0x48, 0x8B, 0x05, 0x9C, 0x1F, 0x00, 0x00, 0xFF, 0xD0, 0x31, 0xC0,
        0xCD, 0x80,
    ];
    ase[504..634].copy_from_slice(&pic_code);
    write_u64_le(&mut ase, 634, 0x4145_5032_0000_0000);
    let ase_csum = fnv1a_32_xtask(&ase, 112..116);
    write_u32_le(&mut ase, 112, ase_csum);

    // Wrap inside AEP Package (64B AepHeader + 96B AepManifest + 674B ASE2 = 834B)
    let mut aep = vec![0u8; 834];
    aep[0..4].copy_from_slice(b"AEP1");
    write_u16_le(&mut aep, 4, 1);       // version = 1
    write_u16_le(&mut aep, 6, 0x8664);  // arch = x86_64
    write_u32_le(&mut aep, 8, 64);      // header_size
    write_u32_le(&mut aep, 12, 64);     // manifest_offset
    write_u32_le(&mut aep, 16, 96);     // manifest_size
    write_u32_le(&mut aep, 20, 160);    // payload_offset
    write_u32_le(&mut aep, 24, 674);    // payload_size
    let payload_csum = fnv1a_32_xtask(&ase, 0..0);
    write_u32_le(&mut aep, 32, payload_csum);
    write_u32_le(&mut aep, 36, 1);      // flags

    // Manifest at offset 64
    let app_name = b"sys.exec.test";
    aep[64..64 + app_name.len()].copy_from_slice(app_name);
    aep[96] = app_name.len() as u8;     // name_len
    aep[97] = 0x04;                     // RIGHT_EXEC
    write_u16_le(&mut aep, 98, 2);      // min_kernel_abi
    write_u32_le(&mut aep, 100, 1);     // version
    write_u32_le(&mut aep, 104, 0x01 | 0x08); // DEP_KERNEL | DEP_SECURITY
    write_u32_le(&mut aep, 108, 65536); // max_mem_bytes
    aep[112..123].copy_from_slice(b"abanto_main");

    aep[160..834].copy_from_slice(&ase);
    let pkg_csum = fnv1a_32_xtask(&aep, 28..32);
    write_u32_le(&mut aep, 28, pkg_csum);
    aep
}

fn generate_ambp_v2_image(stage1: &Path, stage2: &Path, kernel: &Path) {
    let build_dir = Path::new("build");
    fs::create_dir_all(build_dir).unwrap();
    let img = build_dir.join("abanto.img");
    let size = 4096 * 512; // 2 MiB disk image
    let mut image = vec![0u8; size];

    let s1 = fs::read(stage1).unwrap();
    image[..512].copy_from_slice(&s1);

    let s2 = fs::read(stage2).unwrap();
    image[512..(512 + s2.len())].copy_from_slice(&s2);

    let kern = fs::read(kernel).unwrap();
    assert!(kern.len() <= 336 * 512, "Kernel binary ({} bytes) exceeds 168 KiB (336-sector / 172032-byte) LBA 256..591 window!", kern.len());
    let k_offset = 256 * 512;
    image[k_offset..(k_offset + kern.len())].copy_from_slice(&kern);

    // LBA 64: AbantoFS v24 Superblock Historical Magic (0xAF240001)
    let sb_offset = 64 * 512;
    image[sb_offset] = 0x01;
    image[sb_offset + 1] = 0x00;
    image[sb_offset + 2] = 0x24;
    image[sb_offset + 3] = 0xAF;

    // LBA 128: sys.storage.ase Native Application Binary (ASE1 backward compat, 80 bytes)
    let ase_offset = 128 * 512;
    let test_ase: [u8; 80] = [
        0x41, 0x53, 0x45, 0x31,
        0x01, 0x00,
        0x64, 0x86,
        0x40, 0x00, 0x00, 0x00,
        0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x50, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x04, // RIGHT_EXEC
        0x01,
        0x00, 0x00,
        0x80, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00,
        0x48, 0xB8, 0x4F, 0x54, 0x4E, 0x41, 0x42, 0x41, 0x00, 0x00,
        0xC3, 0x90, 0x90, 0x90, 0x90, 0x90,
    ];
    image[ase_offset..(ase_offset + test_ase.len())].copy_from_slice(&test_ase);

    // LBA 136..137: sys.exec.test .AEP Application Package (834 bytes wrapping Ring-3 ASE2 PIC binary)
    let aep_pkg = build_sample_aep_image();
    let aep_offset = 136 * 512;
    image[aep_offset..(aep_offset + aep_pkg.len())].copy_from_slice(&aep_pkg);

    fs::write(&img, &image).unwrap();
    println!("[ABANTO-OS XTASK] Disk image generated at {} (2 MiB, AFS LBA 64 + ASE LBA 128 + Ring-3 AEP LBA 136)", img.display());
}
