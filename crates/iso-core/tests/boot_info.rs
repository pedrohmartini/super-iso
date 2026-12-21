// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(clippy::unwrap_used)]
//! Testes de `boot_info`: El Torito (BIOS/UEFI) e cabeçalho híbrido MBR/GPT.

use iso_core::{Iso, Namespace, Platform};
use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::process::Command;

fn have(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok()
}

fn make_src(src: &Path) {
    fs::create_dir_all(src.join("boot")).unwrap();
    fs::create_dir_all(src.join("efi/boot")).unwrap();
    fs::write(src.join("boot/etfsboot.com"), vec![0x90; 4096]).unwrap();
    fs::write(src.join("efi/boot/efi.img"), vec![0u8; 65536]).unwrap();
    fs::write(src.join("readme.txt"), b"oi\n").unwrap();
}

/// BIOS + UEFI via El Torito; `hybrid` acrescenta MBR e GPT.
fn xorriso_image(hybrid: bool) -> Option<Vec<u8>> {
    if !have("xorriso") {
        eprintln!("xorriso ausente: teste ignorado");
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    make_src(&src);
    let mbr = dir.path().join("mbr.bin");
    fs::write(
        &mbr,
        (0..432u32).map(|i| (i % 250 + 1) as u8).collect::<Vec<_>>(),
    )
    .unwrap();
    let out = dir.path().join("b.iso");
    let mut cmd = Command::new("xorriso");
    cmd.args([
        "-as",
        "mkisofs",
        "-quiet",
        "-V",
        "BOOTTEST",
        "-b",
        "boot/etfsboot.com",
    ]);
    cmd.args([
        "-no-emul-boot",
        "-boot-load-size",
        "8",
        "-eltorito-alt-boot",
    ]);
    cmd.args(["-e", "efi/boot/efi.img", "-no-emul-boot"]);
    if hybrid {
        cmd.arg("-isohybrid-mbr")
            .arg(&mbr)
            .arg("-isohybrid-gpt-basdat");
    }
    assert!(
        cmd.arg("-o")
            .arg(&out)
            .arg(&src)
            .status()
            .unwrap()
            .success()
    );
    Some(fs::read(out).unwrap())
}

#[test]
fn el_torito_bios_and_uefi_with_paths() {
    let Some(img) = xorriso_image(false) else {
        return;
    };
    let mut iso = Iso::open(Cursor::new(img)).unwrap();
    let b = iso.boot_info().unwrap();
    assert!(b.bios_bootable() && b.uefi_bootable());
    assert!(!b.is_hybrid());
    assert!(b.hybrid.mbr.is_none() && b.hybrid.gpt.is_none() && !b.hybrid.system_area_used);

    let c = b.el_torito.unwrap();
    assert!(c.checksum_ok, "{:?}", c.warnings);
    assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.entries.len(), 2);
    assert_eq!(c.entries[0].platform, Platform::X86);
    assert_eq!(c.entries[0].sector_count, 8);
    assert_eq!(c.entries[1].platform, Platform::Efi);
    assert_eq!(c.entries[1].sector_count, 128);
    // O xorriso grava Rock Ridge, então os nomes vêm com a caixa original.
    assert_eq!(c.entries[0].path.as_deref(), Some("/boot/etfsboot.com"));
    assert_eq!(c.entries[1].path.as_deref(), Some("/efi/boot/efi.img"));
}

#[test]
fn hybrid_mbr_and_gpt() {
    let Some(img) = xorriso_image(true) else {
        return;
    };
    let mut iso = Iso::open(Cursor::new(img)).unwrap();
    let b = iso.boot_info().unwrap();
    assert!(b.is_hybrid());
    let mbr = b.hybrid.mbr.as_ref().unwrap();
    assert!(mbr.bootcode_present);
    assert_eq!(mbr.partitions.len(), 2);
    assert!(mbr.partitions[0].active);
    assert_eq!(
        (
            mbr.partitions[1].kind,
            mbr.partitions[1].start_lba,
            mbr.partitions[1].sector_count
        ),
        (0xef, 144, 128)
    );

    let gpt = b.hybrid.gpt.as_ref().unwrap();
    assert!(gpt.crc_ok);
    assert_eq!(gpt.partitions.len(), 2);
    assert_eq!(gpt.partitions[0].name, "ISOHybrid");
    assert_eq!(gpt.partitions[1].name, "ISOHybrid1");
    assert_eq!(gpt.partitions[1].type_name, Some("Microsoft basic data"));
    assert_eq!(
        (gpt.partitions[1].first_lba, gpt.partitions[1].last_lba),
        (144, 271)
    );
}

#[test]
fn boot_paths_are_found_through_udf() {
    if !have("genisoimage") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    make_src(&src);
    let out = dir.path().join("w.iso");
    let st = Command::new("genisoimage")
        .args([
            "-quiet",
            "-udf",
            "-b",
            "boot/etfsboot.com",
            "-no-emul-boot",
            "-o",
        ])
        .arg(&out)
        .arg(&src)
        .status()
        .unwrap();
    assert!(st.success());
    let mut iso = Iso::open(Cursor::new(fs::read(&out).unwrap())).unwrap();
    assert_eq!(iso.namespace(), Namespace::Udf);
    let b = iso.boot_info().unwrap();
    assert!(b.bios_bootable() && !b.uefi_bootable());
    assert_eq!(
        b.el_torito.unwrap().entries[0].path.as_deref(),
        Some("/boot/etfsboot.com")
    );
}

#[test]
fn image_without_boot() {
    if !have("genisoimage") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    make_src(&src);
    let out = dir.path().join("n.iso");
    assert!(
        Command::new("genisoimage")
            .args(["-quiet", "-o"])
            .arg(&out)
            .arg(&src)
            .status()
            .unwrap()
            .success()
    );
    let mut iso = Iso::open(Cursor::new(fs::read(&out).unwrap())).unwrap();
    let b = iso.boot_info().unwrap();
    assert!(b.el_torito.is_none() && b.el_torito_error.is_none());
    assert!(!b.bios_bootable() && !b.uefi_bootable() && !b.is_hybrid());
}

/// Corrompe catálogo, MBR e GPT: `boot_info` nunca deve entrar em pânico.
#[test]
fn corrupted_boot_structures_never_panic() {
    let Some(base) = xorriso_image(true) else {
        return;
    };
    let mut seed: u64 = 0xD1B5_4A32_D192_ED03;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    // MBR/GPT (0..4 KiB), descritores (16..40) e catálogo (setor 33).
    let regions: [(usize, usize); 3] = [(0, 4096), (16 * 2048, 40 * 2048), (33 * 2048, 34 * 2048)];
    for round in 0..1000 {
        let mut img = base.clone();
        let (lo, hi) = regions[round % regions.len()];
        for _ in 0..(1 + next() % 12) {
            let pos = lo + (next() as usize) % (hi - lo);
            if pos < img.len() {
                img[pos] = next() as u8;
            }
        }
        if round % 9 == 0 {
            img.truncate((next() as usize) % img.len());
        }
        if let Ok(mut iso) = Iso::open(Cursor::new(img)) {
            let _ = iso.boot_info();
        }
    }
}
