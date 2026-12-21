// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(clippy::unwrap_used)]
//! Testes da edição de ISOs existentes: o conteúdo, o boot e o cabeçalho híbrido
//! sobrevivem, e a imagem original nunca é alterada.

use iso_core::{
    Attrs, BootImage, BuildOptions, EditOptions, Error, Iso, IsoBuilder, IsoEditor, Platform,
    Source,
};
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MARKER: &str = "SUPERISO-BOOT-OK";

fn have(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok()
        || Command::new(tool).arg("-version").output().is_ok()
}

/// Setor de boot que pula os bytes 8..64, onde fica a "boot info table".
fn boot_sector() -> Vec<u8> {
    let mut v = vec![0u8; 64];
    v[0] = 0xEB; // jmp short +0x3E (para o offset 0x40)
    v[1] = 0x3E;
    // Em 0x40: escreve a mensagem (em 0x7C00 + 0x40 + 22) na COM1 e para.
    let msg_addr = 0x7C00u16 + 64 + 22;
    v.extend_from_slice(&[
        0xFA,
        0x31,
        0xC0,
        0x8E,
        0xD8,
        0xBA,
        0xF8,
        0x03,
        0xBE,
        msg_addr as u8,
        (msg_addr >> 8) as u8,
        0xAC,
        0x84,
        0xC0,
        0x74,
        0x03,
        0xEE,
        0xEB,
        0xF8,
        0xF4,
        0xEB,
        0xFD,
    ]);
    v.extend_from_slice(MARKER.as_bytes());
    v.extend_from_slice(b"\n\0");
    v.resize(510, 0);
    v.extend_from_slice(&[0x55, 0xAA]);
    v
}

fn payload(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

/// ISO de partida: arquivos, boot BIOS (com boot info table) e um monte de dados.
fn make_source(dir: &Path) -> std::path::PathBuf {
    let mut b = IsoBuilder::new(BuildOptions {
        volume_id: "ORIGINAL".into(),
        ..BuildOptions::default()
    });
    let mut boot = boot_sector();
    boot.resize(4096, 0xAA); // precisa de >= 64 bytes para a tabela
    boot[510] = 0x55;
    boot[511] = 0xAA;
    b.add_file("boot/boot.bin", Source::memory(boot)).unwrap();
    b.add_file("docs/a.txt", Source::memory(b"alfa\n".to_vec()))
        .unwrap();
    b.add_file("docs/grande.bin", Source::memory(payload(300_000, 5)))
        .unwrap();
    b.add_file(
        "docs/ção ü.txt",
        Source::memory("acentos\n".as_bytes().to_vec()),
    )
    .unwrap();
    b.set_boot(vec![BootImage {
        path: "boot/boot.bin".into(),
        platform: Platform::X86,
        load_size: Some(1),
        boot_info_table: true,
        grub2_boot_info: false,
    }]);
    let p = dir.join("origem.iso");
    b.write_file(&p, true, &mut |_, _| true).unwrap();
    p
}

fn read_file(iso: &mut Iso<BufReader<File>>, path: &str) -> Vec<u8> {
    let e = iso.lookup(path).unwrap();
    let mut data = Vec::new();
    iso.open_file(&e).unwrap().read_to_end(&mut data).unwrap();
    data
}

fn open(path: &Path) -> Iso<BufReader<File>> {
    Iso::open(BufReader::new(File::open(path).unwrap())).unwrap()
}

fn boots_in_qemu(iso: &Path) -> bool {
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

#[test]
fn add_remove_rename_keeps_everything_else() {
    let dir = tempfile::tempdir().unwrap();
    let src = make_source(dir.path());
    let before = fs::read(&src).unwrap();
    let extra = dir.path().join("novo.txt");
    fs::write(&extra, b"conteudo novo").unwrap();

    let mut ed = IsoEditor::open(&src, EditOptions::default()).unwrap();
    ed.remove("docs/a.txt").unwrap();
    ed.rename("docs/ção ü.txt", "docs/acentos.txt").unwrap();
    ed.add_file("docs/novo.txt", Source::path(&extra)).unwrap();
    ed.add_dir("vazia/sub").unwrap();
    let out = dir.path().join("editada.iso");
    ed.save(&out, true, &mut |_, _| true).unwrap();

    // A original não foi tocada.
    assert_eq!(fs::read(&src).unwrap(), before);

    let mut iso = open(&out);
    assert_eq!(iso.info().volume_id, "ORIGINAL");
    assert!(iso.lookup("docs/a.txt").is_err());
    assert_eq!(read_file(&mut iso, "docs/novo.txt"), b"conteudo novo");
    assert_eq!(
        read_file(&mut iso, "docs/acentos.txt"),
        "acentos\n".as_bytes()
    );
    assert_eq!(read_file(&mut iso, "docs/grande.bin"), payload(300_000, 5));
    assert!(iso.lookup("vazia/sub").unwrap().is_dir);

    // O boot continua apontando para a imagem de boot, com a tabela atualizada.
    let boot = iso.boot_info().unwrap();
    let et = boot.el_torito.unwrap();
    assert!(et.checksum_ok);
    assert_eq!(et.entries[0].path.as_deref(), Some("/boot/boot.bin"));
    let data = read_file(&mut iso, "boot/boot.bin");
    let lba = u32::from_le_bytes(data[12..16].try_into().unwrap());
    assert_eq!(lba, et.entries[0].load_lba);
    assert_eq!(&data[510..512], &[0x55, 0xAA]);
}

#[test]
fn edited_image_still_boots_in_qemu() {
    if !have("qemu-system-x86_64") {
        eprintln!("qemu ausente: teste ignorado");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = make_source(dir.path());
    assert!(boots_in_qemu(&src), "a ISO de partida deveria iniciar");

    let mut ed = IsoEditor::open(&src, EditOptions::default()).unwrap();
    // Arquivos novos antes e depois do boot deslocam o layout.
    ed.add_file("aaa/enorme.bin", Source::memory(payload(500_000, 9)))
        .unwrap();
    ed.remove("docs/grande.bin").unwrap();
    let out = dir.path().join("editada.iso");
    ed.save(&out, true, &mut |_, _| true).unwrap();
    assert!(boots_in_qemu(&out), "a ISO editada deixou de iniciar");
}

#[test]
fn in_place_replaces_only_after_success() {
    let dir = tempfile::tempdir().unwrap();
    let src = make_source(dir.path());
    let before = fs::read(&src).unwrap();

    // Cancelar no meio não altera nada e não deixa temporário.
    let mut ed = IsoEditor::open(&src, EditOptions::default()).unwrap();
    ed.add_file("x.bin", Source::memory(payload(100_000, 1)))
        .unwrap();
    let r = ed.save(&src, true, &mut |done, _| done == 0);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    assert_eq!(fs::read(&src).unwrap(), before);
    assert!(
        fs::read_dir(dir.path()).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp"))
    );

    // Gravar por cima da própria ISO funciona.
    ed.save(&src, true, &mut |_, _| true).unwrap();
    let mut iso = open(&src);
    assert_eq!(read_file(&mut iso, "x.bin"), payload(100_000, 1));
    assert_eq!(read_file(&mut iso, "docs/a.txt"), b"alfa\n");
}

#[test]
fn rename_errors_leave_tree_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let src = make_source(dir.path());
    let mut ed = IsoEditor::open(&src, EditOptions::default()).unwrap();
    assert!(ed.rename("docs", "docs/dentro").is_err());
    assert!(ed.rename("docs/a.txt", "docs/grande.bin").is_err());
    assert!(ed.rename("nao-existe", "x").is_err());
    assert!(ed.exists("docs/a.txt") && ed.exists("docs/grande.bin"));
}

/// ISO com UDF (como as do Windows): continua com UDF depois da edição, com o conteúdo e o boot.
#[test]
fn udf_is_preserved_when_editing() {
    let dir = tempfile::tempdir().unwrap();
    let mut boot = boot_sector();
    boot.resize(2048, 0);
    let mut b = IsoBuilder::new(BuildOptions {
        udf: true,
        volume_id: "WIN_TESTE".into(),
        ..BuildOptions::default()
    });
    b.add_file("boot/etfsboot.com", Source::memory(boot))
        .unwrap();
    b.add_file("sources/install.wim", Source::memory(payload(700_000, 3)))
        .unwrap();
    b.add_file("sources/pt-BR/ação.txt", Source::memory(b"acao".to_vec()))
        .unwrap();
    b.add_file("setup.exe", Source::memory(payload(5000, 8)))
        .unwrap();
    b.set_boot(vec![BootImage {
        path: "boot/etfsboot.com".into(),
        platform: Platform::X86,
        load_size: Some(4),
        boot_info_table: false,
        grub2_boot_info: false,
    }]);
    let src = dir.path().join("win.iso");
    b.write_file(&src, true, &mut |_, _| true).unwrap();

    let mut ed = IsoEditor::open(&src, EditOptions::default()).unwrap();
    assert!(ed.warnings().is_empty(), "{:?}", ed.warnings());
    ed.add_file("sources/novo.txt", Source::memory(b"novo".to_vec()))
        .unwrap();
    ed.remove("setup.exe").unwrap();
    ed.rename("sources/pt-BR", "sources/pt-PT").unwrap();
    let out = dir.path().join("win2.iso");
    ed.save(&out, true, &mut |_, _| true).unwrap();

    let mut iso = open(&out);
    assert_eq!(iso.namespace(), iso_core::Namespace::Udf);
    assert_eq!(iso.udf_info().unwrap().volume_id, "WIN_TESTE");
    assert_eq!(
        read_file(&mut iso, "sources/install.wim"),
        payload(700_000, 3)
    );
    assert_eq!(read_file(&mut iso, "sources/pt-PT/ação.txt"), b"acao");
    assert_eq!(read_file(&mut iso, "sources/novo.txt"), b"novo");
    assert!(iso.lookup("setup.exe").is_err());
    let boot = iso.boot_info().unwrap();
    assert_eq!(
        boot.el_torito.unwrap().entries[0].path.as_deref(),
        Some("/boot/etfsboot.com")
    );
    if have("qemu-system-x86_64") {
        assert!(
            boots_in_qemu(&out),
            "a ISO com UDF editada deixou de iniciar"
        );
    }
}

/// ISO com UDF feita por outra ferramenta (genisoimage), com Joliet, é editada sem perder o UDF.
#[test]
fn genisoimage_udf_image_can_be_edited() {
    if !have("genisoimage") {
        eprintln!("genisoimage ausente: teste ignorado");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("t");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("a.txt"), "a").unwrap();
    fs::write(tree.join("sub/Nome Longo.txt"), "b").unwrap();
    let iso = dir.path().join("x.iso");
    let st = Command::new("genisoimage")
        .args(["-udf", "-J", "-quiet", "-o"])
        .arg(&iso)
        .arg(&tree)
        .status()
        .unwrap();
    assert!(st.success());
    let mut ed = IsoEditor::open(&iso, EditOptions::default()).unwrap();
    ed.add_file("sub/novo.txt", Source::memory(b"n".to_vec()))
        .unwrap();
    let out = dir.path().join("y.iso");
    ed.save(&out, true, &mut |_, _| true).unwrap();
    let mut new = open(&out);
    assert!(new.udf_info().is_some());
    assert_eq!(read_file(&mut new, "sub/Nome Longo.txt"), b"b");
    assert_eq!(read_file(&mut new, "sub/novo.txt"), b"n");
}

/// ISO com Rock Ridge: nomes longos, permissões e links sobrevivem à edição.
#[test]
fn rock_ridge_is_preserved_when_editing() {
    let dir = tempfile::tempdir().unwrap();
    let long = "nome_muito_longo_".repeat(12) + ".txt";
    let mut b = IsoBuilder::new(BuildOptions {
        rock_ridge: true,
        ..BuildOptions::default()
    });
    b.add_file(&long, Source::memory(b"longo".to_vec()))
        .unwrap();
    b.add_file("bin/run.sh", Source::memory(b"#!/bin/sh\n".to_vec()))
        .unwrap();
    b.set_attrs(
        "bin/run.sh",
        Attrs {
            mode: Some(0o755),
            uid: 1000,
            gid: 100,
            ..Attrs::default()
        },
    )
    .unwrap();
    b.add_symlink("bin/atalho", "run.sh").unwrap();
    b.add_symlink("abs", "/usr/bin/env").unwrap();
    let src = dir.path().join("rr.iso");
    b.write_file(&src, true, &mut |_, _| true).unwrap();

    let mut ed = IsoEditor::open(&src, EditOptions::default()).unwrap();
    assert!(ed.warnings().is_empty(), "{:?}", ed.warnings());
    ed.add_file("novo.txt", Source::memory(b"n".to_vec()))
        .unwrap();
    ed.rename("bin/run.sh", "bin/executar.sh").unwrap();
    let out = dir.path().join("rr2.iso");
    ed.save(&out, true, &mut |_, _| true).unwrap();

    let mut iso = open(&out);
    assert_eq!(iso.namespace(), iso_core::Namespace::RockRidge);
    assert_eq!(read_file(&mut iso, &long), b"longo");
    let run = iso.lookup("bin/executar.sh").unwrap();
    let p = run.posix.unwrap();
    assert_eq!(p.mode, Some(0o100_755));
    assert_eq!((p.uid, p.gid), (Some(1000), Some(100)));
    let link = iso.lookup("bin/atalho").unwrap();
    assert!(link.is_symlink);
    assert_eq!(link.posix.unwrap().symlink.as_deref(), Some("run.sh"));
    let abs = iso.lookup("abs").unwrap();
    assert_eq!(abs.posix.unwrap().symlink.as_deref(), Some("/usr/bin/env"));

    // Descartar o Rock Ridge de propósito.
    let mut ed = IsoEditor::open(
        &src,
        EditOptions {
            drop_rock_ridge: true,
        },
    )
    .unwrap();
    assert!(ed.warnings().iter().any(|w| w.contains("Rock Ridge")));
    let dropped = dir.path().join("sem-rr.iso");
    ed.save(&dropped, true, &mut |_, _| true).unwrap();
    assert!(!open(&dropped).has_rock_ridge());
}

/// ISO híbrida com GPT e uma imagem EFI fora da árvore (como as ISOs do Ubuntu).
#[test]
fn hybrid_gpt_with_hidden_efi_image_is_remapped() {
    if !have("xorriso") {
        eprintln!("xorriso ausente: teste ignorado");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("src");
    fs::create_dir_all(tree.join("boot")).unwrap();
    fs::write(tree.join("boot/boot.bin"), boot_sector()).unwrap();
    fs::write(tree.join("leia.txt"), "leia\n").unwrap();
    let efi = payload(1 << 20, 77);
    let efi_path = dir.path().join("efi.img");
    fs::write(&efi_path, &efi).unwrap();

    let iso = dir.path().join("hib.iso");
    let out = Command::new("xorriso")
        .args(["-rockridge", "off", "-as", "mkisofs", "-o"])
        .arg(&iso)
        .args([
            "-J",
            "-V",
            "HIB",
            "-b",
            "boot/boot.bin",
            "-no-emul-boot",
            "-boot-load-size",
            "4",
            "-boot-info-table",
            "-eltorito-alt-boot",
            "-e",
            "--interval:appended_partition_2:all::",
            "-no-emul-boot",
            "-append_partition",
            "2",
            "0xef",
        ])
        .arg(&efi_path)
        .args(["-appended_part_as_gpt"])
        .arg(&tree)
        .output()
        .unwrap();
    assert!(
        iso.exists(),
        "xorriso falhou: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let mut ed = IsoEditor::open(&iso, EditOptions::default()).unwrap();
    ed.add_file("grande/dados.bin", Source::memory(payload(3_000_000, 4)))
        .unwrap();
    ed.remove("leia.txt").unwrap();
    let out_iso = dir.path().join("hib-editada.iso");
    ed.save(&out_iso, true, &mut |_, _| true).unwrap();

    let mut new = open(&out_iso);
    let boot = new.boot_info().unwrap();
    let et = boot.el_torito.as_ref().unwrap();
    let efi_entry = et
        .entries
        .iter()
        .find(|e| e.platform == Platform::Efi)
        .unwrap();
    // A imagem EFI foi copiada inteira para o novo lugar.
    let all = fs::read(&out_iso).unwrap();
    let at = efi_entry.load_lba as usize * 2048;
    assert_eq!(&all[at..at + efi.len()], &efi[..]);
    // O GPT confere, está dentro da imagem e a partição EFI acompanhou a imagem.
    let g = boot.hybrid.gpt.as_ref().unwrap();
    assert!(g.crc_ok);
    let part = g.partitions.iter().find(|p| p.name == "Appended2").unwrap();
    assert_eq!(part.first_lba, u64::from(efi_entry.load_lba) * 4);
    assert_eq!(part.last_lba - part.first_lba + 1, (efi.len() / 512) as u64);
    // O GPT de reserva está no último setor de 512 bytes.
    let n512 = all.len() / 512;
    assert_eq!(&all[(n512 - 1) * 512..(n512 - 1) * 512 + 8], b"EFI PART");
    // E uma ferramenta independente concorda.
    let rep = Command::new("xorriso")
        .args(["-indev"])
        .arg(&out_iso)
        .args(["-report_system_area", "plain", "-report_el_torito", "plain"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&rep.stdout);
    assert!(text.contains("GPT"), "{text}");
    assert!(text.contains(&format!("{}", efi_entry.load_lba)), "{text}");
}
