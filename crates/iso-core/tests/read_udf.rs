// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(clippy::unwrap_used)]
//! Testes de leitura UDF com imagens "UDF bridge" geradas pelo `genisoimage -udf`.

use iso_core::{Entry, Error, Iso, Namespace};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;
use std::process::Command;

fn have(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok()
}

/// Gera a árvore de teste em `src` e a ISO em `out` (UDF + extras).
fn build(src: &Path, out: &Path, extra: &[&str]) {
    let st = Command::new("genisoimage")
        .args(["-quiet", "-udf", "-V", "UDF_TESTE"])
        .args(extra)
        .arg("-o")
        .arg(out)
        .arg(src)
        .status()
        .unwrap();
    assert!(st.success());
}

fn make_tree(src: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut expected = BTreeMap::new();
    let mut put = |rel: &str, data: Vec<u8>| {
        let p = src.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, &data).unwrap();
        expected.insert(rel.to_string(), data);
    };
    put("README.TXT", b"leia-me\n".to_vec());
    put("vazio", Vec::new());
    put(
        "sources/install.wim",
        (0..3_000_000u32).map(|i| (i % 251) as u8).collect(),
    );
    put(
        "sources/pt-BR/mensagem ção ü.txt",
        "olá, mundo\n".as_bytes().to_vec(),
    );
    put("a/b/c/d/e/fundo.bin", vec![9; 4097]);
    // Diretório grande: força vários blocos de File Identifier Descriptors.
    for i in 0..400 {
        put(
            &format!("muitos/arquivo_com_nome_comprido_{i:04}.dat"),
            vec![i as u8; i % 7],
        );
    }
    expected
}

/// Lê toda a árvore (nome -> conteúdo) no namespace atual.
fn read_all(iso: &mut Iso<Cursor<Vec<u8>>>) -> BTreeMap<String, Vec<u8>> {
    let root = iso.root();
    let mut files: Vec<(String, Entry)> = Vec::new();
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
            let mut data = Vec::new();
            iso.open_file(&e).unwrap().read_to_end(&mut data).unwrap();
            assert_eq!(data.len() as u64, e.size, "{p}");
            (p, data)
        })
        .collect()
}

type Fixture = (tempfile::TempDir, BTreeMap<String, Vec<u8>>, Vec<u8>);

fn fixture(extra: &[&str]) -> Option<Fixture> {
    if !have("genisoimage") {
        eprintln!("genisoimage ausente: teste ignorado");
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    let expected = make_tree(&src);
    let out = dir.path().join("t.iso");
    build(&src, &out, extra);
    let bytes = fs::read(&out).unwrap();
    Some((dir, expected, bytes))
}

#[test]
fn udf_tree_matches_source_directory() {
    let Some((_d, expected, bytes)) = fixture(&[]) else {
        return;
    };
    let mut iso = Iso::open(Cursor::new(bytes)).unwrap();
    assert_eq!(iso.namespace(), Namespace::Udf);
    let udf = iso.udf_info().unwrap();
    assert_eq!(udf.volume_id, "UDF_TESTE");
    assert_eq!(udf.revision_string().as_deref(), Some("1.02"));
    assert_eq!(read_all(&mut iso), expected);
}

#[test]
fn udf_and_joliet_trees_agree() {
    let Some((_d, expected, bytes)) = fixture(&["-J"]) else {
        return;
    };
    let mut iso = Iso::open(Cursor::new(bytes)).unwrap();
    assert_eq!(iso.namespace(), Namespace::Udf);
    let via_udf = read_all(&mut iso);
    iso.set_namespace(Namespace::Joliet).unwrap();
    let via_joliet = read_all(&mut iso);
    assert_eq!(via_udf, via_joliet);
    assert_eq!(via_udf, expected);
}

#[test]
fn udf_lookup_and_errors() {
    let Some((_d, _e, bytes)) = fixture(&[]) else {
        return;
    };
    let mut iso = Iso::open(Cursor::new(bytes)).unwrap();
    let e = iso.lookup("/sources/INSTALL.WIM").unwrap();
    assert_eq!(e.size, 3_000_000);
    assert!(matches!(
        iso.lookup("/sources/nada"),
        Err(Error::NotFound(_))
    ));
    assert!(iso.lookup("/a/b/c/d/e").unwrap().is_dir);
}

#[test]
fn namespace_udf_unavailable_without_udf() {
    if !have("genisoimage") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("x"), b"x").unwrap();
    let out = dir.path().join("p.iso");
    let st = Command::new("genisoimage")
        .args(["-quiet", "-J", "-o"])
        .arg(&out)
        .arg(&src)
        .status()
        .unwrap();
    assert!(st.success());
    let mut iso = Iso::open(Cursor::new(fs::read(&out).unwrap())).unwrap();
    assert!(iso.udf_info().is_none());
    assert!(matches!(
        iso.set_namespace(Namespace::Udf),
        Err(Error::NoUdf(None))
    ));
}

/// UDF corrompido nunca derruba o programa: ou abre, ou cai no ISO9660.
#[test]
fn corrupted_udf_never_panics() {
    let Some((_d, _e, base)) = fixture(&[]) else {
        return;
    };
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    // Regiões úteis: descritores (setores 16..70), âncora (256) e metadados UDF (257..330).
    let regions: [(usize, usize); 3] = [(16, 70), (256, 258), (257, 330)];
    for round in 0..800 {
        let mut img = base.clone();
        let (lo, hi) = regions[round % regions.len()];
        for _ in 0..(1 + next() % 16) {
            let pos = lo * 2048 + (next() as usize) % ((hi - lo) * 2048);
            if pos < img.len() {
                img[pos] = next() as u8;
            }
        }
        if round % 7 == 0 {
            img.truncate((next() as usize) % img.len());
        }
        let Ok(mut iso) = Iso::open(Cursor::new(img)) else {
            continue;
        };
        for ns in [Namespace::Udf, Namespace::Primary] {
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
            for f in files.iter().take(6) {
                if let Ok(mut r) = iso.open_file(f) {
                    let _ = std::io::copy(&mut r.by_ref().take(1 << 20), &mut std::io::sink());
                }
            }
        }
    }
}
