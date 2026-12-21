// SPDX-License-Identifier: GPL-3.0-or-later
//! Geração das entradas Rock Ridge (RRIP 1.09/1.12) para a área de uso do sistema.

use super::tree::Attrs;
use crate::datetime::DateTime;

const CE_LEN: usize = 28;
/// Tamanho máximo de cada pedaço de nome em uma entrada `NM`.
const NM_CHUNK: usize = 100;
/// Maior registro de diretório (par, abaixo de 255).
pub(crate) const MAX_RECORD: usize = 254;

/// Atributos já resolvidos (com os padrões aplicados).
pub(crate) struct Posix {
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub mtime: DateTime,
    pub atime: DateTime,
    pub ctime: DateTime,
    pub symlink: Option<String>,
}

pub(crate) fn resolve(attrs: &Attrs, is_dir: bool, subdirs: u32, mtime: DateTime) -> Posix {
    let (kind, default_perm) = if attrs.symlink.is_some() {
        (0o120_000, 0o777)
    } else if is_dir {
        (0o040_000, 0o755)
    } else {
        (0o100_000, 0o644)
    };
    let perm = attrs.mode.map_or(default_perm, |m| m & 0o7777);
    Posix {
        mode: kind | perm,
        nlink: attrs.nlink.unwrap_or(if is_dir { 2 + subdirs } else { 1 }),
        uid: attrs.uid,
        gid: attrs.gid,
        mtime,
        atime: attrs.atime.unwrap_or(mtime),
        ctime: attrs.ctime.unwrap_or(mtime),
        symlink: attrs.symlink.clone(),
    }
}

/// Área de uso do sistema de um registro: o que cabe no registro e o que vai para uma
/// área de continuação (`CE`).
#[derive(Debug, Clone, Default)]
pub(crate) struct Su {
    pub inline: Vec<u8>,
    pub overflow: Vec<u8>,
    /// Posição da continuação, relativa ao início da área de continuação.
    pub ce_sector: u32,
    pub ce_off: u32,
}

impl Su {
    /// Bytes ocupados no registro (com a entrada `CE`, se houver), já em tamanho par.
    pub fn len(&self) -> usize {
        let n = self.inline.len() + if self.overflow.is_empty() { 0 } else { CE_LEN };
        n + n % 2
    }

    pub fn bytes(&self, ce_base_lba: u32) -> Vec<u8> {
        let mut v = self.inline.clone();
        if !self.overflow.is_empty() {
            let mut body = Vec::with_capacity(24);
            for x in [
                ce_base_lba + self.ce_sector,
                self.ce_off,
                self.overflow.len() as u32,
            ] {
                body.extend_from_slice(&both32(x));
            }
            v.extend(entry(b"CE", &body));
        }
        if v.len() % 2 == 1 {
            v.push(0);
        }
        v
    }
}

fn both32(v: u32) -> [u8; 8] {
    let mut b = [0u8; 8];
    b[..4].copy_from_slice(&v.to_le_bytes());
    b[4..].copy_from_slice(&v.to_be_bytes());
    b
}

fn entry(sig: &[u8; 2], body: &[u8]) -> Vec<u8> {
    let mut v = vec![sig[0], sig[1], (body.len() + 4) as u8, 1];
    v.extend_from_slice(body);
    v
}

fn px(p: &Posix) -> Vec<u8> {
    let mut b = Vec::with_capacity(32);
    for x in [p.mode, p.nlink, p.uid, p.gid] {
        b.extend_from_slice(&both32(x));
    }
    entry(b"PX", &b)
}

fn tf(p: &Posix) -> Vec<u8> {
    // Modificação, acesso e mudança de atributos, no formato curto de 7 bytes.
    let mut b = vec![0x02 | 0x04 | 0x08];
    for t in [p.mtime, p.atime, p.ctime] {
        b.extend_from_slice(&t.to_record());
    }
    entry(b"TF", &b)
}

fn nm(name: &str) -> Vec<Vec<u8>> {
    let bytes = name.as_bytes();
    let n = bytes.len().div_ceil(NM_CHUNK).max(1);
    (0..n)
        .map(|i| {
            let part =
                &bytes[(i * NM_CHUNK).min(bytes.len())..((i + 1) * NM_CHUNK).min(bytes.len())];
            let mut b = vec![u8::from(i + 1 < n)];
            b.extend_from_slice(part);
            entry(b"NM", &b)
        })
        .collect()
}

/// Componentes `(flags, bytes)` do destino de um link simbólico.
fn sl_components(target: &str) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    let rest = if let Some(r) = target.strip_prefix('/') {
        out.push((0x08, Vec::new()));
        r
    } else {
        target
    };
    for c in rest.split('/').filter(|c| !c.is_empty()) {
        match c {
            "." => out.push((0x02, Vec::new())),
            ".." => out.push((0x04, Vec::new())),
            _ => {
                let b = c.as_bytes();
                let n = b.len().div_ceil(200);
                for (i, part) in b.chunks(200).enumerate() {
                    out.push((u8::from(i + 1 < n), part.to_vec()));
                }
            }
        }
    }
    out
}

fn sl(target: &str) -> Vec<Vec<u8>> {
    // Cada entrada `SL` leva componentes inteiros até ~200 bytes; as seguintes continuam.
    let mut groups: Vec<Vec<u8>> = vec![Vec::new()];
    for (flags, data) in sl_components(target) {
        let need = 2 + data.len();
        if groups.last().is_some_and(|g| g.len() + need > 200) {
            groups.push(Vec::new());
        }
        if let Some(g) = groups.last_mut() {
            g.push(flags);
            g.push(data.len() as u8);
            g.extend_from_slice(&data);
        }
    }
    let n = groups.len();
    groups
        .into_iter()
        .enumerate()
        .map(|(i, g)| {
            let mut b = vec![u8::from(i + 1 < n)];
            b.extend(g);
            entry(b"SL", &b)
        })
        .collect()
}

/// Entradas de um registro. `root_dot` acrescenta `SP` e `ER` (só o `.` da raiz).
pub(crate) fn su_for(name: Option<&str>, p: &Posix, root_dot: bool, budget: usize) -> Su {
    let mut items: Vec<Vec<u8>> = Vec::new();
    if root_dot {
        items.push(entry(b"SP", &[0xbe, 0xef, 0]));
        // Identificador da extensão; as descrições são opcionais.
        let id = b"RRIP_1991A";
        let mut er = vec![id.len() as u8, 0, 0, 1];
        er.extend_from_slice(id);
        items.push(entry(b"ER", &er));
    }
    items.push(px(p));
    items.push(tf(p));
    if let Some(n) = name {
        items.extend(nm(n));
    }
    if let Some(t) = &p.symlink {
        items.extend(sl(t));
    }
    let total: usize = items.iter().map(Vec::len).sum();
    let mut su = Su::default();
    if total <= budget {
        su.inline = items.concat();
        return su;
    }
    // Não cabe: o começo fica no registro (deixando espaço para o `CE`), o resto vai
    // para a área de continuação.
    let mut used = 0;
    for it in items {
        if su.overflow.is_empty() && used + it.len() <= budget.saturating_sub(CE_LEN) {
            used += it.len();
            su.inline.extend(it);
        } else {
            su.overflow.extend(it);
        }
    }
    su
}

/// Orçamento de bytes de uso do sistema para um registro com identificador de `ident_len` bytes.
pub(crate) fn budget(ident_len: usize) -> usize {
    MAX_RECORD - ((33 + ident_len + 1) & !1)
}
