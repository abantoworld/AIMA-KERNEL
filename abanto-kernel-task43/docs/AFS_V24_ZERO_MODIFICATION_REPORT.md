# AbantoFS v24 Zero-Modification Report
- Historical AFS v24 Magic: `0xAF240001` (Verified at LBA 64 in QEMU)
- Protected LBA Region: `24800-65535`
- Reserved Extension Region: `24640-24799`
- Application Test Sectors: `LBA 128` (`sys.storage.ase`), `LBA 136..137` (`sys.exec.test` `.aep`)
