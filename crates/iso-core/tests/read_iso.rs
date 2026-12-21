// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(clippy::unwrap_used)]
//! Testes de integração: geram ISOs reais com `genisoimage`/`xorriso` e as leem de volta.
//! Se a ferramenta não estiver instalada, o teste é ignorado (com aviso).

use iso_core::{Error, Iso, Namespace};
use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;
use std::process::Command;

fn have(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok()
}

/// Cria a árvore de teste e devolve os bytes da ISO gerada.
fn build_iso(extra_args: &[&str]) -> Option<Vec<u8>> {
    if !have("genisoimage") {
        eprintln!("genisoimage ausente: teste ignorado");
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir_all(src.join("sources/deep/er")).unwrap();
    fs::write(src.join("README.TXT"), b"ola mundo\n").unwrap();
    fs::write(src.join("arquivo com nome longo.txt"), b"nome longo\n").unwrap();
    fs::write(src.join("sources/boot.wim"), vec![0xAB; 5000]).unwrap();
    fs::write(src.join("sources/deep/er/fundo.bin"), vec![7u8; 3000]).unwrap();
    fs::create_dir_all(src.join("vazio")).unwrap();
    let out = dir.path().join("t.iso");
    let st = Command::new("genisoimage")
        .args(["-quiet", "-V", "TESTE_VOL"])
        .args(extra_args)
        .arg("-o")
        .arg(&out)
        .arg(&src)
        .status()
        .unwrap();
    assert!(st.success());
    Some(fs::read(Path::new(&out)).unwrap())
}

fn list(iso: &mut Iso<Cursor<Vec<u8>>>) -> Vec<(String, bool, u64)> {
    let root = iso.root();
    let mut v = Vec::new();
    iso.walk(&root, &mut |p, e| {
        v.push((p.to_string(), e.is_dir, e.size));
        Ok(true)
    })
    .unwrap();
    v.sort();
    v
}

#[test]
fn reads_joliet_tree_and_contents() {
    let Some(bytes) = build_iso(&["-J"]) else {
        return;
    };
    let mut iso = Iso::open(Cursor::new(bytes)).unwrap();
    assert_eq!(iso.namespace(), Namespace::Joliet);
    assert_eq!(iso.info().volume_id, "TESTE_VOL");
    assert!(iso.info().joliet_level.is_some());
    assert!(!iso.info().is_bootable());
    assert!(!iso.info().has_udf());

    let files = list(&mut iso);
    assert!(files.contains(&("README.TXT".into(), false, 10)));
    assert!(files.contains(&("arquivo com nome longo.txt".into(), false, 11)));
    assert!(files.contains(&("sources/boot.wim".into(), false, 5000)));
    assert!(files.contains(&("sources/deep/er/fundo.bin".into(), false, 3000)));
    assert!(files.contains(&("vazio".into(), true, 2048)));

    let e = iso.lookup("/sources/boot.wim").unwrap();
    let mut data = Vec::new();
    iso.open_file(&e).unwrap().read_to_end(&mut data).unwrap();
    assert_eq!(data, vec![0xAB; 5000]);

    // Busca ignorando maiúsculas/minúsculas.
    assert!(iso.lookup("SOURCES/BOOT.WIM").is_ok());
    assert!(matches!(iso.lookup("/nao/existe"), Err(Error::NotFound(_))));
    let f = iso.lookup("/README.TXT").unwrap();
    assert!(matches!(iso.read_dir(&f), Err(Error::NotADirectory(_))));
}

#[test]
fn primary_namespace_strips_versions() {
    let Some(bytes) = build_iso(&["-J"]) else {
        return;
    };
    let mut iso = Iso::open(Cursor::new(bytes)).unwrap();
    iso.set_namespace(Namespace::Primary).unwrap();
    let names: Vec<String> = list(&mut iso).into_iter().map(|t| t.0).collect();
    assert!(names.contains(&"README.TXT".to_string()), "{names:?}");
    assert!(
        names.iter().any(|n| n.starts_with("SOURCES/BOOT.WIM")),
        "{names:?}"
    );
    assert!(names.iter().all(|n| !n.contains(';')), "{names:?}");
}

#[test]
fn without_joliet_cannot_select_it() {
    let Some(bytes) = build_iso(&[]) else { return };
    let mut iso = Iso::open(Cursor::new(bytes)).unwrap();
    assert_eq!(iso.namespace(), Namespace::Primary);
    assert!(matches!(
        iso.set_namespace(Namespace::Joliet),
        Err(Error::NoJoliet)
    ));
}

#[test]
fn detects_bootable() {
    if !have("xorriso") {
        eprintln!("xorriso ausente: teste ignorado");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir_all(src.join("boot")).unwrap();
    fs::write(src.join("boot/boot.img"), vec![0x90; 2048]).unwrap();
    let out = dir.path().join("b.iso");
    let st = Command::new("xorriso")
        .args([
            "-as",
            "mkisofs",
            "-quiet",
            "-J",
            "-b",
            "boot/boot.img",
            "-no-emul-boot",
            "-o",
        ])
        .arg(&out)
        .arg(&src)
        .status()
        .unwrap();
    assert!(st.success());
    let iso = Iso::open(Cursor::new(fs::read(&out).unwrap())).unwrap();
    assert!(iso.info().is_bootable());
}

#[test]
fn detects_udf_bridge() {
    if !have("genisoimage") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("a.txt"), b"x").unwrap();
    let out = dir.path().join("u.iso");
    let st = Command::new("genisoimage")
        .args(["-quiet", "-udf", "-o"])
        .arg(&out)
        .arg(&src)
        .status()
        .unwrap();
    assert!(st.success());
    let iso = Iso::open(Cursor::new(fs::read(&out).unwrap())).unwrap();
    assert!(
        iso.info().has_udf(),
        "marcadores: {:?}",
        iso.info().udf_markers
    );
}

#[test]
fn rejects_non_iso() {
    let r = Iso::open(Cursor::new(vec![0u8; 100_000]));
    assert!(matches!(r, Err(Error::NotIso9660)));
    let r = Iso::open(Cursor::new(Vec::new()));
    assert!(matches!(r, Err(Error::NotIso9660)));
}

/// Corrompe bytes de forma determinística e garante que nada entra em pânico
/// nem trava (a lista de erros é aceitável; pânico não).
#[test]
fn corrupted_images_never_panic() {
    let Some(base) = build_iso(&["-J"]) else {
        return;
    };
    let mut seed: u64 = 0x2545F4914F6CDD1D;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for round in 0..600 {
        let mut img = base.clone();
        let flips = 1 + (next() % 24) as usize;
        for _ in 0..flips {
            // Concentra a corrupção nos descritores/diretórios (início da imagem).
            let limit = if round % 3 == 0 { img.len() } else { 60 * 2048 };
            let pos = (next() as usize) % limit.min(img.len());
            img[pos] = next() as u8;
        }
        if round % 5 == 0 {
            img.truncate((next() as usize) % img.len());
        }
        if let Ok(mut iso) = Iso::open(Cursor::new(img)) {
            for ns in [Namespace::Primary, Namespace::Joliet] {
                if iso.set_namespace(ns).is_err() {
                    continue;
                }
                let root = iso.root();
                let mut files = Vec::new();
                let _ = iso.walk(&root, &mut |_, e| {
                    if !e.is_dir {
                        files.push(e.clone());
                    }
                    Ok(true)
                });
                for f in files.iter().take(8) {
                    if let Ok(mut r) = iso.open_file(f) {
                        let _ = std::io::copy(&mut r, &mut std::io::sink());
                    }
                }
                let _ = iso.lookup("/sources/boot.wim");
            }
        }
    }
}
