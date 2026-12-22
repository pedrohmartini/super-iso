// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(clippy::unwrap_used)]
//! Testes do gerador: a ISO criada é lida de volta pelo nosso leitor e validada
//! por ferramentas independentes (`isovfy`, `isoinfo`, `xorriso`).

use iso_core::{
    Attrs, BootImage, BuildOptions, DateTime, HybridMode, HybridOptions, Iso, IsoBuilder, IsoLevel,
    MbrCode, Namespace, Platform, Source,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;
use std::process::Command;

fn have(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok()
        || Command::new(tool).arg("-version").output().is_ok()
}

fn opts() -> BuildOptions {
    BuildOptions {
        volume_id: "TESTE_BUILD".into(),
        timestamp: Some(DateTime::from_unix(1_700_000_000)),
        ..BuildOptions::default()
    }
}

fn payload(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn sample_files() -> BTreeMap<String, Vec<u8>> {
    let mut m = BTreeMap::new();
    m.insert("README.TXT".to_string(), b"leia-me\n".to_vec());
    m.insert("vazio".to_string(), Vec::new());
    m.insert("sources/install.wim".to_string(), payload(3_000_000, 1));
    m.insert(
        "sources/pt-BR/mensagem ção ü.txt".to_string(),
        "olá, mundo\n".as_bytes().to_vec(),
    );
    m.insert("a/b/c/d/e/f/g/h/i/fundo.bin".to_string(), payload(4097, 2));
    m.insert("Exatamente 2048.bin".to_string(), payload(2048, 3));
    for i in 0..300 {
        m.insert(
            format!("muitos/arquivo_com_nome_comprido_numero_{i:04}.dat"),
            payload(i % 11, i as u8),
        );
    }
    m
}

fn build(files: &BTreeMap<String, Vec<u8>>, options: BuildOptions) -> IsoBuilder {
    let mut b = IsoBuilder::new(options);
    for (path, data) in files {
        b.add_file(path, Source::memory(data.clone())).unwrap();
    }
    b
}

fn to_bytes(b: &IsoBuilder) -> Vec<u8> {
    let mut out = Vec::new();
    b.write(&mut out, &mut |_, _| true).unwrap();
    out
}

fn read_all(iso: &mut Iso<Cursor<Vec<u8>>>) -> BTreeMap<String, Vec<u8>> {
    let root = iso.root();
    let mut files = Vec::new();
    iso.walk(&root, &mut |p, e| {
        if !e.is_dir {
            files.push((p.to_string(), e.clone()));
        }
        Ok(true)
    })
    .unwrap();
    files
        .into_iter()
        .map(|(p, e)| {
            let mut d = Vec::new();
            iso.open_file(&e).unwrap().read_to_end(&mut d).unwrap();
            (p, d)
        })
        .collect()
}

#[test]
fn joliet_tree_round_trips_with_our_reader() {
    let files = sample_files();
    let bytes = to_bytes(&build(&files, opts()));
    assert_eq!(bytes.len() % 2048, 0);
    let mut iso = Iso::open(Cursor::new(bytes)).unwrap();
    assert_eq!(iso.namespace(), Namespace::Joliet);
    assert_eq!(iso.info().volume_id, "TESTE_BUILD");
    assert_eq!(iso.info().joliet_level, Some(3));
    // Joliet preserva os nomes (menos os caracteres proibidos, ausentes aqui).
    assert_eq!(read_all(&mut iso), files);
}

#[test]
fn primary_tree_has_valid_8_3_style_names() {
    let files = sample_files();
    let bytes = to_bytes(&build(
        &files,
        BuildOptions {
            level: IsoLevel::L1,
            ..opts()
        },
    ));
    let mut iso = Iso::open(Cursor::new(bytes)).unwrap();
    iso.set_namespace(Namespace::Primary).unwrap();
    let got = read_all(&mut iso);
    // Mesma quantidade e mesmos conteúdos, com nomes saneados (únicos).
    assert_eq!(got.len(), files.len());
    let mut a: Vec<_> = got.values().collect();
    let mut b: Vec<_> = files.values().collect();
    a.sort();
    b.sort();
    assert_eq!(a, b);
    for path in got.keys() {
        for comp in path.split('/') {
            let (stem, ext) = comp.rsplit_once('.').unwrap_or((comp, ""));
            assert!(stem.len() <= 8 && ext.len() <= 3, "{path}");
            assert!(
                comp.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_' || c == '.'),
                "{path}"
            );
        }
    }
    assert!(got.contains_key("README.TXT"));
}

#[test]
fn output_is_reproducible_with_fixed_timestamp() {
    let files = sample_files();
    assert_eq!(
        to_bytes(&build(&files, opts())),
        to_bytes(&build(&files, opts()))
    );
}

#[test]
fn isovfy_and_isoinfo_accept_the_image() {
    if !have("isovfy") || !have("isoinfo") {
        eprintln!("isovfy/isoinfo ausentes: teste ignorado");
        return;
    }
    let files = sample_files();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.iso");
    build(&files, opts())
        .write_file(&path, true, &mut |_, _| true)
        .unwrap();

    let vfy = Command::new("isovfy").arg(&path).output().unwrap();
    let report =
        String::from_utf8_lossy(&vfy.stdout).to_string() + &String::from_utf8_lossy(&vfy.stderr);
    assert!(vfy.status.success(), "isovfy: {report}");
    assert!(report.contains("No errors found"), "isovfy: {report}");

    // isoinfo lê a árvore Joliet (-J) e a ISO9660 pura.
    let j = Command::new("isoinfo")
        .args(["-J", "-l", "-i"])
        .arg(&path)
        .output()
        .unwrap();
    let listing = String::from_utf8_lossy(&j.stdout);
    assert!(
        listing.contains("install.wim") && listing.contains("fundo.bin"),
        "{listing}"
    );
    let p = Command::new("isoinfo")
        .args(["-l", "-i"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&p.stdout).contains("INSTALL.WIM;1"));
    let d = Command::new("isoinfo")
        .args(["-d", "-i"])
        .arg(&path)
        .output()
        .unwrap();
    let info = String::from_utf8_lossy(&d.stdout);
    assert!(info.contains("Joliet with UCS level 3"), "{info}");
    assert!(info.contains("TESTE_BUILD"), "{info}");
}

#[test]
fn xorriso_extracts_identical_files() {
    if !have("xorriso") {
        eprintln!("xorriso ausente: teste ignorado");
        return;
    }
    let files = sample_files();
    let dir = tempfile::tempdir().unwrap();
    let iso = dir.path().join("t.iso");
    build(&files, opts())
        .write_file(&iso, true, &mut |_, _| true)
        .unwrap();
    let out = dir.path().join("out");
    let st = Command::new("xorriso")
        .args(["-osirrox", "on", "-indev"])
        .arg(&iso)
        .args(["-extract", "/"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(
        st.status.success(),
        "{}",
        String::from_utf8_lossy(&st.stderr)
    );
    for (path, data) in &files {
        // xorriso lê a árvore Joliet por padrão quando não há Rock Ridge.
        let got = fs::read(out.join(path))
            .or_else(|_| fs::read(out.join(path.to_uppercase())))
            .unwrap_or_else(|_| panic!("faltou {path}"));
        assert_eq!(&got, data, "{path}");
    }
}

#[test]
fn bootable_image_matches_xorriso_report() {
    let mut files = BTreeMap::new();
    files.insert("boot/etfsboot.com".to_string(), vec![0x90; 4096]);
    files.insert("efi/boot/efi.img".to_string(), vec![0u8; 65536]);
    files.insert("readme.txt".to_string(), b"oi\n".to_vec());
    // Arquivo vazio que vem antes e repete o endereço da primeira imagem de boot.
    files.insert("aaa_vazio".to_string(), Vec::new());
    let mut b = build(&files, opts());
    b.set_boot(vec![
        BootImage {
            path: "boot/etfsboot.com".into(),
            platform: Platform::X86,
            load_size: Some(8),
            boot_info_table: false,
            grub2_boot_info: false,
        },
        BootImage {
            path: "/efi/boot/efi.img".into(),
            platform: Platform::Efi,
            load_size: None,
            boot_info_table: false,
            grub2_boot_info: false,
        },
    ]);
    let bytes = to_bytes(&b);

    let mut iso = Iso::open(Cursor::new(bytes.clone())).unwrap();
    let boot = iso.boot_info().unwrap();
    assert!(boot.bios_bootable() && boot.uefi_bootable());
    let c = boot.el_torito.unwrap();
    assert!(c.checksum_ok && c.warnings.is_empty(), "{:?}", c.warnings);
    assert_eq!(c.entries[0].sector_count, 8);
    assert_eq!(c.entries[1].sector_count, 128);
    assert_eq!(c.entries[0].path.as_deref(), Some("/boot/etfsboot.com"));
    assert_eq!(c.entries[1].path.as_deref(), Some("/efi/boot/efi.img"));

    if have("xorriso") {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("b.iso");
        fs::write(&p, &bytes).unwrap();
        let r = Command::new("xorriso")
            .args(["-indev"])
            .arg(&p)
            .args(["-report_el_torito", "plain"])
            .output()
            .unwrap();
        let rep = String::from_utf8_lossy(&r.stdout);
        assert!(
            rep.contains("El Torito boot img :   1  BIOS  y   none"),
            "{rep}"
        );
        assert!(
            rep.contains("El Torito boot img :   2  UEFI  y   none"),
            "{rep}"
        );
        assert!(
            rep.contains("/boot/etfsboot.com") && rep.contains("/efi/boot/efi.img"),
            "{rep}"
        );
    }
}

#[test]
fn boot_info_table_is_patched_for_isolinux() {
    let mut files = BTreeMap::new();
    let isolinux = payload(5000, 7);
    files.insert("isolinux/isolinux.bin".to_string(), isolinux.clone());
    let mut b = build(&files, opts());
    b.set_boot(vec![BootImage {
        path: "isolinux/isolinux.bin".into(),
        platform: Platform::X86,
        load_size: None,
        boot_info_table: true,
        grub2_boot_info: false,
    }]);
    let bytes = to_bytes(&b);
    let mut iso = Iso::open(Cursor::new(bytes)).unwrap();
    let e = iso.lookup("isolinux/isolinux.bin").unwrap();
    let mut got = Vec::new();
    iso.open_file(&e).unwrap().read_to_end(&mut got).unwrap();
    let lba = e.extents[0].lba;
    assert_eq!(u32::from_le_bytes(got[8..12].try_into().unwrap()), 16);
    assert_eq!(u32::from_le_bytes(got[12..16].try_into().unwrap()), lba);
    assert_eq!(u32::from_le_bytes(got[16..20].try_into().unwrap()), 5000);
    let sum = isolinux[64..].chunks(4).fold(0u32, |a, w| {
        let mut x = [0u8; 4];
        x[..w.len()].copy_from_slice(w);
        a.wrapping_add(u32::from_le_bytes(x))
    });
    assert_eq!(u32::from_le_bytes(got[20..24].try_into().unwrap()), sum);
    assert_eq!(&got[..8], &isolinux[..8]);
    assert_eq!(&got[64..], &isolinux[64..]);
}

#[test]
fn files_above_4gib_use_multiple_extents() {
    // Nenhum byte é gravado: só o layout (o arquivo é feito de zeros).
    let size: u64 = 5 * 1024 * 1024 * 1024 + 123;
    let mut b = IsoBuilder::new(opts());
    b.add_file("grande.bin", Source::Zeros(size)).unwrap();
    b.add_file("pequeno.txt", Source::memory(b"x".to_vec()))
        .unwrap();
    let total = b.volume_size_bytes().unwrap();
    assert!(total > size && total < size + 1_000_000);

    // Com nível 1 ou 2 é recusado.
    let mut b1 = IsoBuilder::new(BuildOptions {
        level: IsoLevel::L2,
        ..opts()
    });
    b1.add_file("grande.bin", Source::Zeros(size)).unwrap();
    assert!(b1.volume_size_bytes().is_err());
}

#[test]
fn write_file_is_atomic_and_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("final.iso");
    fs::write(&dest, b"conteudo antigo").unwrap();

    // Cancelar no meio: o destino antigo fica intacto e não sobra temporário.
    let files = sample_files();
    let b = build(&files, opts());
    let mut calls = 0;
    let r = b.write_file(&dest, true, &mut |_, _| {
        calls += 1;
        calls < 3
    });
    assert!(matches!(r, Err(iso_core::Error::Cancelled)), "{r:?}");
    assert_eq!(fs::read(&dest).unwrap(), b"conteudo antigo");
    let leftovers: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(leftovers.len(), 1, "{leftovers:?}");

    // Origem em disco que some antes de gravar: erro, destino intacto.
    let src = dir.path().join("origem.bin");
    fs::write(&src, vec![1u8; 10_000]).unwrap();
    let mut b2 = IsoBuilder::new(opts());
    b2.add_file("x.bin", Source::path(&src)).unwrap();
    fs::write(&src, vec![1u8; 5]).unwrap(); // mudou de tamanho
    let r = b2.write_file(&dest, true, &mut |_, _| true);
    assert!(matches!(r, Err(iso_core::Error::SourceChanged(_))), "{r:?}");
    assert_eq!(fs::read(&dest).unwrap(), b"conteudo antigo");

    // Sucesso: substitui o destino.
    build(&files, opts())
        .write_file(&dest, true, &mut |_, _| true)
        .unwrap();
    assert!(Iso::open(Cursor::new(fs::read(&dest).unwrap())).is_ok());
}

#[test]
fn builder_rejects_bad_names_and_conflicts() {
    let mut b = IsoBuilder::new(opts());
    for bad in ["", "/", "a/../b", "..", "a\0b"] {
        assert!(b.add_file(bad, Source::memory(vec![1])).is_err(), "{bad:?}");
    }
    b.add_file("pasta/arquivo", Source::memory(vec![1]))
        .unwrap();
    assert!(b.add_file("pasta", Source::memory(vec![1])).is_err());
    assert!(
        b.add_file("pasta/arquivo/filho", Source::memory(vec![1]))
            .is_err()
    );
    assert!(b.remove("pasta/arquivo").unwrap());
    assert!(!b.remove("pasta/arquivo").unwrap());
    // Imagem de boot inexistente.
    b.set_boot(vec![BootImage {
        path: "nada".into(),
        platform: Platform::X86,
        load_size: None,
        boot_info_table: false,
        grub2_boot_info: false,
    }]);
    assert!(b.volume_size_bytes().is_err());
}

#[test]
fn add_dir_from_disk_imports_tree_and_skips_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir_all(src.join("sub/deep")).unwrap();
    fs::write(src.join("a.txt"), b"a").unwrap();
    fs::write(src.join("sub/deep/b.txt"), b"bb").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("a.txt", src.join("link")).unwrap();
    let mut b = IsoBuilder::new(opts());
    let warnings = b.add_dir_from_disk(&src, "").unwrap();
    #[cfg(unix)]
    assert_eq!(warnings.len(), 1);
    let mut iso = Iso::open(Cursor::new(to_bytes(&b))).unwrap();
    let got = read_all(&mut iso);
    assert_eq!(
        got.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["a.txt", "sub/deep/b.txt"]
    );
    let _ = Path::new("");
}

#[test]
fn empty_image_is_valid() {
    let b = IsoBuilder::new(opts());
    let mut iso = Iso::open(Cursor::new(to_bytes(&b))).unwrap();
    assert!(read_all(&mut iso).is_empty());
}

#[test]
fn rock_ridge_names_modes_and_symlinks() {
    let long = "x".repeat(200);
    let target = format!("/a/{}/c", "b".repeat(150));
    let mut b = IsoBuilder::new(BuildOptions {
        rock_ridge: true,
        ..opts()
    });
    b.add_file(&long, Source::memory(b"dados".to_vec()))
        .unwrap();
    b.add_file("dir/script.sh", Source::memory(b"#!/bin/sh\n".to_vec()))
        .unwrap();
    b.set_attrs(
        "dir/script.sh",
        Attrs {
            mode: Some(0o750),
            uid: 1234,
            gid: 56,
            ..Attrs::default()
        },
    )
    .unwrap();
    b.add_symlink("dir/curto", "script.sh").unwrap();
    b.add_symlink("longo", &target).unwrap();
    b.add_symlink("pai", "../fora/./x").unwrap();
    let mut buf = Vec::new();
    b.write(&mut buf, &mut |_, _| true).unwrap();

    let mut iso = Iso::open(Cursor::new(buf.clone())).unwrap();
    assert_eq!(iso.namespace(), Namespace::RockRidge);
    let e = iso.lookup(&long).unwrap();
    assert_eq!(e.size, 5);
    let s = iso.lookup("dir/script.sh").unwrap().posix.unwrap();
    assert_eq!(s.mode, Some(0o100_750));
    assert_eq!((s.uid, s.gid), (Some(1234), Some(56)));
    for (path, want) in [
        ("dir/curto", "script.sh"),
        ("longo", target.as_str()),
        ("pai", "../fora/./x"),
    ] {
        let e = iso.lookup(path).unwrap();
        assert!(e.is_symlink, "{path}");
        assert_eq!(e.posix.unwrap().symlink.as_deref(), Some(want), "{path}");
    }

    // Ferramentas independentes leem a mesma coisa.
    if have("xorriso") && have("isoinfo") {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rr.iso");
        fs::write(&path, &buf).unwrap();
        let out = Command::new("isoinfo")
            .args(["-R", "-l", "-i"])
            .arg(&path)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains(&long), "{text}");
        assert!(text.contains("script.sh"), "{text}");
        assert!(text.contains(&format!("longo -> {target}")), "{text}");
        let out = Command::new("xorriso")
            .args(["-indev"])
            .arg(&path)
            .args(["-lsl", "/dir"])
            .output()
            .unwrap();
        // O xorriso manda o resultado para a saída de erro quando não é um terminal.
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains("-rwxr-x---"), "{text}");
        assert!(text.contains("1234"), "{text}");
        assert!(text.contains("'curto' -> 'script.sh'"), "{text}");
    }
    if have("isovfy") {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rr.iso");
        fs::write(&path, &buf).unwrap();
        let out = Command::new("isovfy").arg(&path).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("No errors found"));
    }
}

#[test]
fn reads_rock_ridge_made_by_genisoimage() {
    if !have("genisoimage") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("t");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("Arquivo Com Nome Longo.txt"), "oi").unwrap();
    fs::write(tree.join("sub/exec"), "x").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        fs::set_permissions(tree.join("sub/exec"), fs::Permissions::from_mode(0o751)).unwrap();
        symlink("sub/exec", tree.join("atalho")).unwrap();
    }
    let path = dir.path().join("g.iso");
    let st = Command::new("genisoimage")
        .args(["-R", "-quiet", "-o"])
        .arg(&path)
        .arg(&tree)
        .status()
        .unwrap();
    assert!(st.success());
    let mut iso = Iso::open(std::io::BufReader::new(fs::File::open(&path).unwrap())).unwrap();
    assert_eq!(iso.namespace(), Namespace::RockRidge);
    assert!(iso.lookup("Arquivo Com Nome Longo.txt").is_ok());
    #[cfg(unix)]
    {
        let p = iso.lookup("sub/exec").unwrap().posix.unwrap();
        assert_eq!(p.mode.map(|m| m & 0o7777), Some(0o751));
        let l = iso.lookup("atalho").unwrap();
        assert_eq!(l.posix.unwrap().symlink.as_deref(), Some("sub/exec"));
    }
}

// ---------- UDF ----------

fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Percorre todos os setores e confere cada Descriptor Tag UDF: soma de verificação,
/// CRC e endereço. Devolve quantos descritores conferiram.
fn check_udf_tags(img: &[u8], part_start: usize) -> usize {
    let mut found = 0;
    for (sector, chunk) in img.chunks_exact(2048).enumerate() {
        let id = u16::from_le_bytes([chunk[0], chunk[1]]);
        let version = u16::from_le_bytes([chunk[2], chunk[3]]);
        if !matches!(id, 1..=9 | 256..=261) || version != 2 {
            continue;
        }
        let sum = chunk[..16]
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 4)
            .fold(0u8, |a, (_, &x)| a.wrapping_add(x));
        if sum != chunk[4] {
            continue; // não é um descritor (dado de arquivo parecido)
        }
        let crc_len = usize::from(u16::from_le_bytes([chunk[10], chunk[11]]));
        let crc = u16::from_le_bytes([chunk[8], chunk[9]]);
        assert_eq!(
            crc16(&chunk[16..16 + crc_len]),
            crc,
            "CRC do tag {id} no setor {sector}"
        );
        let loc = u32::from_le_bytes(chunk[12..16].try_into().unwrap()) as usize;
        // Descritores da partição usam endereço relativo a ela; os demais, o setor absoluto.
        let want = if matches!(id, 256 | 257 | 258 | 261) {
            sector - part_start
        } else {
            sector
        };
        // Terminadores aparecem nos dois mundos.
        if id == 8 && loc != sector && loc != sector.wrapping_sub(part_start) {
            panic!("terminador no setor {sector} com endereço {loc}");
        }
        if id != 8 {
            assert_eq!(loc, want, "endereço do tag {id} no setor {sector}");
        }
        found += 1;
    }
    found
}

#[test]
fn udf_bridge_roundtrip_and_descriptor_checks() {
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    files.insert("leia-me.txt".into(), b"ola\n".to_vec());
    files.insert("vazio".into(), Vec::new());
    files.insert(
        "日本語/ファイル.txt".into(),
        "konnichiwa".as_bytes().to_vec(),
    );
    files.insert("acentuação/ção ü.txt".into(), b"acentos".to_vec());
    files.insert(format!("{}.dat", "n".repeat(150)), payload(100, 4));
    files.insert("sources/install.wim".into(), payload(3_000_000, 7));
    // Muitos arquivos num só diretório: os FIDs atravessam vários setores.
    for i in 0..400 {
        files.insert(
            format!("muitos/arquivo_numero_{i:05}_com_nome_um_pouco_longo.txt"),
            payload(i % 13, i as u8),
        );
    }
    let b = build(
        &files,
        BuildOptions {
            udf: true,
            volume_id: "UDF_TESTE".into(),
            ..opts()
        },
    );
    let mut img = Vec::new();
    b.write(&mut img, &mut |_, _| true).unwrap();

    // Todos os descritores UDF têm tag válido.
    let n = check_udf_tags(&img, 257);
    assert!(n > 420, "poucos descritores conferidos: {n}");

    let mut iso = Iso::open(Cursor::new(img.clone())).unwrap();
    assert_eq!(iso.namespace(), Namespace::Udf);
    let udf = iso.udf_info().unwrap();
    assert_eq!(udf.volume_id, "UDF_TESTE");
    assert_eq!(udf.revision_string().as_deref(), Some("1.02"));
    for ns in [Namespace::Udf, Namespace::Joliet] {
        iso.set_namespace(ns).unwrap();
        for (path, data) in &files {
            // O Joliet limita nomes a 64 caracteres; só o UDF guarda o nome inteiro.
            if ns == Namespace::Joliet && path.len() > 100 {
                continue;
            }
            let e = iso
                .lookup(path)
                .unwrap_or_else(|e| panic!("{ns:?} {path}: {e}"));
            let mut got = Vec::new();
            iso.open_file(&e).unwrap().read_to_end(&mut got).unwrap();
            assert_eq!(&got, data, "{ns:?} {path}");
        }
    }
}

#[test]
fn udf_is_optional_and_off_by_default() {
    let mut files = BTreeMap::new();
    files.insert("a.txt".to_string(), b"a".to_vec());
    let b = build(&files, opts());
    let mut img = Vec::new();
    b.write(&mut img, &mut |_, _| true).unwrap();
    let iso = Iso::open(Cursor::new(img)).unwrap();
    assert!(iso.udf_info().is_none());
    assert!(!iso.info().has_udf());
}

#[test]
fn udf_file_over_4gib_uses_several_extents() {
    // Arquivo de 4,5 GiB com dados "virtuais": só confere o layout e o que dá para ler sem gravar tudo.
    let mut b = IsoBuilder::new(BuildOptions {
        udf: true,
        ..opts()
    });
    b.add_file(
        "grande.bin",
        Source::Zeros(4 * 1024 * 1024 * 1024 + 123_456),
    )
    .unwrap();
    b.add_file("pequeno.txt", Source::memory(b"ok".to_vec()))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("g.iso");
    // Grava só os metadados lendo o início da imagem: o escritor é sequencial, então
    // cancelamos depois de passar da área de metadados.
    let mut tail = Vec::new();
    let res = b.write(
        BoundedSink {
            data: &mut tail,
            limit: 6 * 1024 * 1024,
        },
        &mut |_, _| true,
    );
    assert!(res.is_err() || !tail.is_empty());
    let _ = path;
    let mut iso = Iso::open(Cursor::new(tail)).unwrap();
    assert_eq!(iso.namespace(), Namespace::Udf);
    let e = iso.lookup("grande.bin").unwrap();
    assert_eq!(e.size, 4 * 1024 * 1024 * 1024 + 123_456);
    assert!(e.extents.len() >= 5, "{:?}", e.extents);
    assert!(e.extents.iter().all(|x| u64::from(x.len) <= 0x3FFF_F800));
}

/// Guarda só os primeiros `limit` bytes e falha depois, para ler os metadados de imagens enormes.
struct BoundedSink<'a> {
    data: &'a mut Vec<u8>,
    limit: usize,
}

impl std::io::Write for BoundedSink<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.data.len() >= self.limit {
            return Err(std::io::Error::other("limite"));
        }
        let n = buf.len().min(self.limit - self.data.len());
        self.data.extend_from_slice(&buf[..n]);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hybrid_image(mode: HybridMode, code: MbrCode) -> Vec<u8> {
    let mut files = BTreeMap::new();
    files.insert("boot/boot.bin".to_string(), vec![0x90; 4096]);
    files.insert("efi/efi.img".to_string(), vec![0u8; 64 * 1024]);
    files.insert("depois.bin".to_string(), payload(300_000, 7));
    let mut b = build(
        &files,
        BuildOptions {
            hybrid: Some(HybridOptions {
                mode,
                mbr_code: code,
            }),
            ..opts()
        },
    );
    b.set_boot(vec![
        BootImage {
            path: "boot/boot.bin".into(),
            platform: Platform::X86,
            load_size: Some(4),
            boot_info_table: false,
            grub2_boot_info: false,
        },
        BootImage {
            path: "efi/efi.img".into(),
            platform: Platform::Efi,
            load_size: None,
            boot_info_table: false,
            grub2_boot_info: false,
        },
    ]);
    to_bytes(&b)
}

#[test]
fn hybrid_mbr_is_generated_and_matches_el_torito() {
    let bytes = hybrid_image(HybridMode::Mbr, MbrCode::Isolinux);
    let mut iso = Iso::open(Cursor::new(bytes.clone())).unwrap();
    let boot = iso.boot_info().unwrap();
    let el = boot.el_torito.clone().unwrap();
    let mbr = boot.hybrid.mbr.clone().unwrap();
    assert!(mbr.bootcode_present && boot.hybrid.gpt.is_none());
    assert_eq!(mbr.partitions.len(), 2);
    assert!(mbr.partitions[0].active && mbr.partitions[0].kind == 0x83);
    assert_eq!(
        u64::from(mbr.partitions[0].sector_count) * 512,
        bytes.len() as u64
    );
    assert_eq!(mbr.partitions[1].kind, 0xef);
    assert_eq!(
        u64::from(mbr.partitions[1].start_lba),
        u64::from(el.entries[1].load_lba) * 4
    );
    // O código de MBR lê o setor da imagem BIOS (em setores de 512 bytes) daqui.
    let lba = u64::from_le_bytes(bytes[432..440].try_into().unwrap());
    assert_eq!(lba, u64::from(el.entries[0].load_lba) * 4);
    assert_eq!(&bytes[510..512], &[0x55, 0xaa]);
}

#[test]
fn hybrid_gpt_has_valid_crcs_backup_and_no_overlap() {
    let bytes = hybrid_image(HybridMode::Gpt, MbrCode::None);
    let mut iso = Iso::open(Cursor::new(bytes.clone())).unwrap();
    let boot = iso.boot_info().unwrap();
    let gpt = boot.hybrid.gpt.clone().unwrap();
    assert!(gpt.crc_ok);
    assert!(
        gpt.partitions
            .iter()
            .any(|p| p.type_name == Some("EFI System"))
    );
    let mut ranges: Vec<_> = gpt
        .partitions
        .iter()
        .map(|p| (p.first_lba, p.last_lba))
        .collect();
    ranges.sort_unstable();
    for w in ranges.windows(2) {
        assert!(w[0].1 < w[1].0, "partições se sobrepõem: {ranges:?}");
    }
    let total = bytes.len() as u64 / 512;
    // Cabeçalho de reserva no último setor, apontando para o primário.
    let last = &bytes[(total as usize - 1) * 512..];
    assert_eq!(&last[..8], b"EFI PART");
    assert_eq!(
        u64::from_le_bytes(last[24..32].try_into().unwrap()),
        total - 1
    );
    assert_eq!(u64::from_le_bytes(last[32..40].try_into().unwrap()), 1);
    // Mesma tabela de entradas nas duas cópias.
    let backup_entries = u64::from_le_bytes(last[72..80].try_into().unwrap()) as usize;
    assert_eq!(
        &bytes[1024..1024 + 128 * 128],
        &bytes[backup_entries * 512..backup_entries * 512 + 128 * 128]
    );
    // O MBR protetivo cobre o disco.
    assert_eq!(bytes[446 + 4], 0xee);
    if have("xorriso") {
        let tmp = std::env::temp_dir().join(format!("superiso-hybrid-{}.iso", std::process::id()));
        fs::write(&tmp, &bytes).unwrap();
        let out = Command::new("xorriso")
            .args(["-indev"])
            .arg(&tmp)
            .args(["-report_system_area", "plain"])
            .output()
            .unwrap();
        let _ = fs::remove_file(&tmp);
        let text = String::from_utf8_lossy(&out.stdout).to_string()
            + &String::from_utf8_lossy(&out.stderr);
        assert!(text.contains("GPT lba range"), "{text}");
        assert!(text.contains("EFI System"), "{text}");
    }
}

#[test]
fn hybrid_gpt_still_reads_back_as_iso() {
    let bytes = hybrid_image(HybridMode::Gpt, MbrCode::None);
    let mut iso = Iso::open(Cursor::new(bytes)).unwrap();
    let files = read_all(&mut iso);
    assert_eq!(files["depois.bin"], payload(300_000, 7));
}
