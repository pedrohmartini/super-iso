// SPDX-License-Identifier: GPL-3.0-or-later
//! Verificação da imagem gravada: reabre com o leitor e compara com o plano.

use super::layout::{Child, NsKind, NsPlan, Plan, SECTOR};
use super::rockridge;
use crate::error::{Error, Result};
use crate::iso9660::{Iso, Namespace};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

type Listing = BTreeSet<(String, bool, u64)>;

fn fail<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::VerifyFailed(msg.into()))
}

fn expected(plan: &Plan, ns: &NsPlan) -> Listing {
    let mut out = Listing::new();
    let mut stack = vec![(0usize, String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        for e in &ns.entries[dir] {
            let path = if prefix.is_empty() {
                e.display.clone()
            } else {
                format!("{prefix}/{}", e.display)
            };
            match e.child {
                Child::Dir(c) => {
                    out.insert((path.clone(), true, u64::from(ns.dir_size[c])));
                    stack.push((c, path));
                }
                Child::File(f) => {
                    out.insert((path, false, plan.files[f].size));
                }
            }
        }
    }
    out
}

pub(crate) fn verify_image(plan: &Plan, path: &Path) -> Result<()> {
    let len = std::fs::metadata(path)?.len();
    if len != plan.total_bytes() {
        return fail(format!(
            "tamanho {len} difere do planejado {}",
            plan.total_bytes()
        ));
    }
    let mut iso = Iso::open(BufReader::new(File::open(path)?))
        .map_err(|e| Error::VerifyFailed(format!("a imagem não pôde ser reaberta: {e}")))?;
    if u64::from(iso.info().volume_space_blocks) * SECTOR != plan.total_bytes() {
        return fail("tamanho do volume no descritor primário incorreto");
    }

    for ns in plan.namespaces() {
        let (which, label) = match ns.kind {
            NsKind::Primary => (Namespace::Primary, "ISO9660"),
            NsKind::Joliet => (Namespace::Joliet, "Joliet"),
        };
        iso.set_namespace(which)?;
        let root = iso.root();
        let mut actual = Listing::new();
        iso.walk(&root, &mut |p, e| {
            actual.insert((p.to_string(), e.is_dir, e.size));
            Ok(true)
        })
        .map_err(|e| Error::VerifyFailed(format!("{label}: falha ao percorrer a árvore: {e}")))?;
        let want = expected(plan, ns);
        if actual != want {
            let missing = want.difference(&actual).next();
            let extra = actual.difference(&want).next();
            return fail(format!(
                "árvore {label} diferente (faltando: {missing:?}, sobrando: {extra:?})"
            ));
        }
    }

    if plan.options.rock_ridge {
        verify_rock_ridge(plan, &mut iso)?;
    }
    if plan.udf.is_some() {
        verify_udf(plan, &mut iso)?;
    }

    if !plan.boot.is_empty() {
        let boot = iso.boot_info()?;
        let Some(c) = boot.el_torito else {
            return fail("catálogo El Torito ausente");
        };
        if c.entries.len() != plan.boot.len() {
            return fail("quantidade de entradas de boot diferente do planejado");
        }
        for (got, want) in c.entries.iter().zip(&plan.boot) {
            if got.load_lba != plan.files[want.file].lba
                || got.platform.id() != want.platform_id
                || !c.checksum_ok
            {
                return fail("entrada de boot El Torito diferente do planejado");
            }
        }
    }
    Ok(())
}

/// Confere a árvore Rock Ridge: nomes longos, tamanhos, permissões e destinos de links.
fn verify_rock_ridge(plan: &Plan, iso: &mut Iso<BufReader<File>>) -> Result<()> {
    iso.set_namespace(Namespace::RockRidge)
        .map_err(|e| Error::VerifyFailed(format!("Rock Ridge não foi reconhecido: {e}")))?;
    // caminho -> (é diretório, tamanho, modo, destino do link)
    type Info = (bool, u64, u32, Option<String>);
    let mut want: BTreeMap<String, Info> = BTreeMap::new();
    let mut stack = vec![(0usize, String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        for (name, child) in &plan.dirs[dir].children {
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            match *child {
                Child::Dir(c) => {
                    let d = &plan.dirs[c];
                    let subdirs = d
                        .children
                        .iter()
                        .filter(|(_, k)| matches!(k, Child::Dir(_)))
                        .count() as u32;
                    let p = rockridge::resolve(&d.attrs, true, subdirs, d.mtime);
                    want.insert(
                        path.clone(),
                        (true, u64::from(plan.primary.dir_size[c]), p.mode, None),
                    );
                    stack.push((c, path));
                }
                Child::File(f) => {
                    let file = &plan.files[f];
                    let p = rockridge::resolve(&file.attrs, false, 0, file.mtime);
                    want.insert(path, (false, file.size, p.mode, p.symlink));
                }
            }
        }
    }
    let mut got: BTreeMap<String, Info> = BTreeMap::new();
    let root = iso.root();
    iso.walk(&root, &mut |p, e| {
        let (mode, link) = e
            .posix
            .as_ref()
            .map_or((0, None), |x| (x.mode.unwrap_or(0), x.symlink.clone()));
        got.insert(p.to_string(), (e.is_dir, e.size, mode, link));
        Ok(true)
    })
    .map_err(|e| Error::VerifyFailed(format!("Rock Ridge: falha ao percorrer a árvore: {e}")))?;
    if got != want {
        let diff = want
            .iter()
            .find(|(k, v)| got.get(*k) != Some(v))
            .map(|(k, v)| format!("{k}: esperado {v:?}, lido {:?}", got.get(k)));
        return fail(format!("árvore Rock Ridge diferente ({diff:?})"));
    }
    Ok(())
}

/// Confere a árvore UDF: nomes, tamanhos e onde começam os dados de cada arquivo.
fn verify_udf(plan: &Plan, iso: &mut Iso<BufReader<File>>) -> Result<()> {
    iso.set_namespace(Namespace::Udf)
        .map_err(|e| Error::VerifyFailed(format!("UDF não foi reconhecido: {e}")))?;
    // caminho -> (é diretório, tamanho, setor inicial dos dados)
    type Info = (bool, u64, Option<u32>);
    let mut want: BTreeMap<String, Info> = BTreeMap::new();
    let mut stack = vec![(0usize, String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        for (name, child) in &plan.dirs[dir].children {
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            match *child {
                Child::Dir(c) => {
                    want.insert(path.clone(), (true, 0, None));
                    stack.push((c, path));
                }
                Child::File(f) => {
                    let file = &plan.files[f];
                    if file.attrs.symlink.is_some() {
                        continue;
                    }
                    let lba = (file.size > 0).then_some(file.lba);
                    want.insert(path, (false, file.size, lba));
                }
            }
        }
    }
    let mut got: BTreeMap<String, Info> = BTreeMap::new();
    let root = iso.root();
    iso.walk(&root, &mut |p, e| {
        let lba = e
            .extents
            .first()
            .filter(|_| !e.is_dir && e.size > 0)
            .map(|x| x.lba);
        got.insert(
            p.to_string(),
            (e.is_dir, if e.is_dir { 0 } else { e.size }, lba),
        );
        Ok(true)
    })
    .map_err(|e| Error::VerifyFailed(format!("UDF: falha ao percorrer a árvore: {e}")))?;
    if got != want {
        let diff = want
            .iter()
            .find(|(k, v)| got.get(*k) != Some(v))
            .map(|(k, v)| format!("{k}: esperado {v:?}, lido {:?}", got.get(k)));
        return fail(format!("árvore UDF diferente ({diff:?})"));
    }
    Ok(())
}
