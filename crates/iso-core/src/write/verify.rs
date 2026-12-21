// SPDX-License-Identifier: GPL-3.0-or-later
//! Verificação da imagem gravada: reabre com o leitor e compara com o plano.

use super::layout::{Child, NsKind, NsPlan, Plan, SECTOR};
use crate::error::{Error, Result};
use crate::iso9660::{Iso, Namespace};
use std::collections::BTreeSet;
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
