// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(clippy::unwrap_used)]
//! Teste de boot real: uma ISO criada pelo `IsoBuilder` inicia no QEMU (BIOS)
//! pela entrada El Torito e o código de boot escreve um marcador na porta serial.
//! Ignorado quando o QEMU não está instalado.

use iso_core::{BootImage, BuildOptions, IsoBuilder, Platform, Source};
use std::fs;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MARKER: &str = "SUPERISO-BOOT-OK";

/// Setor de boot em modo real: escreve a mensagem na COM1 e para.
fn boot_sector() -> Vec<u8> {
    let mut code: Vec<u8> = vec![
        0xFA, // cli
        0x31, 0xC0, // xor ax,ax
        0x8E, 0xD8, // mov ds,ax
        0xBA, 0xF8, 0x03, // mov dx,0x3F8
        0xBE, 0x16, 0x7C, // mov si,0x7C16 (mensagem)
        0xAC, // loop: lodsb
        0x84, 0xC0, // test al,al
        0x74, 0x03, // jz hlt
        0xEE, // out dx,al
        0xEB, 0xF8, // jmp loop
        0xF4, // hlt: hlt
        0xEB, 0xFD, // jmp hlt
    ];
    assert_eq!(code.len(), 22);
    code.extend_from_slice(MARKER.as_bytes());
    code.extend_from_slice(b"\n\0");
    code.resize(510, 0);
    code.extend_from_slice(&[0x55, 0xAA]);
    code
}

fn boots_with_marker(iso: &std::path::Path, extra: &[&str]) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let serial = dir.path().join("serial.txt");
    let mut child = Command::new("qemu-system-x86_64")
        .args([
            "-m",
            "64",
            "-display",
            "none",
            "-no-reboot",
            "-boot",
            "d",
            "-cdrom",
        ])
        .arg(iso)
        .arg("-serial")
        .arg(format!("file:{}", serial.display()))
        .args(extra)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut ok = false;
    while Instant::now() < deadline {
        if fs::read_to_string(&serial).is_ok_and(|s| s.contains(MARKER)) {
            ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = child.kill();
    let _ = child.wait();
    ok
}

fn have_qemu() -> bool {
    Command::new("qemu-system-x86_64")
        .arg("--version")
        .output()
        .is_ok()
}

#[test]
fn built_iso_boots_in_qemu_bios() {
    if !have_qemu() {
        eprintln!("qemu ausente: teste ignorado");
        return;
    }
    let mut b = IsoBuilder::new(BuildOptions::default());
    b.add_file("boot/boot.bin", Source::memory(boot_sector()))
        .unwrap();
    b.add_file("readme.txt", Source::memory(b"oi".to_vec()))
        .unwrap();
    // Arquivos antes da imagem de boot deslocam seu endereço: o catálogo precisa acompanhar.
    b.add_file("aaa/grande.bin", Source::memory(vec![7u8; 100_000]))
        .unwrap();
    b.set_boot(vec![BootImage {
        path: "boot/boot.bin".into(),
        platform: Platform::X86,
        load_size: Some(1),
        boot_info_table: false,
        grub2_boot_info: false,
    }]);
    let dir = tempfile::tempdir().unwrap();
    let iso = dir.path().join("boot.iso");
    b.write_file(&iso, true, &mut |_, _| true).unwrap();
    assert!(
        boots_with_marker(&iso, &[]),
        "a ISO não iniciou no QEMU (BIOS)"
    );
}

/// Controle negativo: sem entrada de boot o marcador não pode aparecer,
/// o que mostra que o teste acima realmente depende do El Torito.
#[test]
fn iso_without_boot_entry_does_not_print_marker() {
    if !have_qemu() {
        return;
    }
    let mut b = IsoBuilder::new(BuildOptions::default());
    b.add_file("boot/boot.bin", Source::memory(boot_sector()))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let iso = dir.path().join("noboot.iso");
    b.write_file(&iso, true, &mut |_, _| true).unwrap();
    // Janela curta: basta o BIOS tentar e desistir.
    let serial = dir.path().join("s.txt");
    let mut child = Command::new("qemu-system-x86_64")
        .args([
            "-m",
            "32",
            "-display",
            "none",
            "-no-reboot",
            "-boot",
            "d",
            "-cdrom",
        ])
        .arg(&iso)
        .arg("-serial")
        .arg(format!("file:{}", serial.display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(6));
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        !fs::read_to_string(&serial)
            .unwrap_or_default()
            .contains(MARKER)
    );
}
