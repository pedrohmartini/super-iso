// SPDX-License-Identifier: GPL-3.0-or-later
//! Leitura das extensões Rock Ridge (RRIP) na área de uso do sistema (SUSP) de cada
//! registro de diretório: nomes longos, permissões, links simbólicos e datas.

use crate::bytes::le_u32;
use crate::datetime::DateTime;

/// Lê `len` bytes a partir do bloco `lba`, deslocamento `off` (áreas de continuação `CE`).
pub(crate) type Fetch<'a> = dyn FnMut(u32, u32, u32) -> Option<Vec<u8>> + 'a;

/// Atributos POSIX de um arquivo ou diretório (Rock Ridge).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PosixInfo {
    /// Modo completo (tipo + permissões), ex.: `0o100644`.
    pub mode: Option<u32>,
    pub nlink: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    /// Destino, se for um link simbólico.
    pub symlink: Option<String>,
    pub atime: Option<DateTime>,
    pub ctime: Option<DateTime>,
    /// Setor do diretório real, se este registro for um marcador de diretório movido (`CL`).
    pub(crate) child_link: Option<u32>,
    /// Este diretório foi movido para `.rr_moved` (`RE`): não faz parte da árvore.
    pub(crate) relocated: bool,
}

/// O que foi lido da área de uso do sistema de um registro.
#[derive(Debug, Default)]
pub(crate) struct Parsed {
    pub name: Option<String>,
    pub posix: PosixInfo,
    pub mtime: Option<DateTime>,
    pub found: bool,
}

const MAX_CE: usize = 16;
const MAX_SU: usize = 256 * 1024;

pub(crate) fn parse_su(su: &[u8], fetch: &mut Fetch<'_>) -> Parsed {
    let mut area = su.to_vec();
    let mut out = Parsed::default();
    let mut name: Vec<u8> = Vec::new();
    let mut have_name = false;
    let mut ce_used = 0;
    let mut pos = 0usize;
    while pos + 4 <= area.len() {
        let (sig, len) = ([area[pos], area[pos + 1]], usize::from(area[pos + 2]));
        if len < 4 || pos + len > area.len() {
            break;
        }
        let body = area[pos + 4..pos + len].to_vec();
        match &sig {
            b"CE" if len >= 28 && ce_used < MAX_CE => {
                ce_used += 1;
                let (blk, off, n) = (
                    le_u32(&area, pos + 4),
                    le_u32(&area, pos + 12),
                    le_u32(&area, pos + 20),
                );
                if (n as usize) + area.len() <= MAX_SU {
                    if let Some(more) = fetch(blk, off, n) {
                        area.extend_from_slice(&more);
                    }
                }
            }
            b"NM" if !body.is_empty() => {
                // Bits 1 e 2: nomes "." e ".." (não usados); bit 0: continua no próximo NM.
                if body[0] & 0b110 == 0 {
                    name.extend_from_slice(&body[1..]);
                    have_name = true;
                }
            }
            b"PX" if body.len() >= 32 => {
                out.posix.mode = Some(le_u32(&body, 0));
                out.posix.nlink = Some(le_u32(&body, 8));
                out.posix.uid = Some(le_u32(&body, 16));
                out.posix.gid = Some(le_u32(&body, 24));
            }
            b"SL" if !body.is_empty() => {
                let text = parse_symlink(&body[1..]);
                match &mut out.posix.symlink {
                    Some(s) => s.push_str(&text),
                    None => out.posix.symlink = Some(text),
                }
            }
            b"TF" if !body.is_empty() => parse_tf(&body, &mut out),
            b"CL" if body.len() >= 4 => out.posix.child_link = Some(le_u32(&body, 0)),
            b"RE" => out.posix.relocated = true,
            b"ST" => break,
            _ => {}
        }
        if matches!(
            &sig,
            b"NM" | b"PX" | b"SL" | b"TF" | b"CL" | b"RE" | b"SP" | b"ER"
        ) {
            out.found = true;
        }
        pos += len;
    }
    if have_name {
        out.name = Some(String::from_utf8_lossy(&name).into_owned());
    }
    out
}

fn parse_tf(body: &[u8], out: &mut Parsed) {
    let flags = body[0];
    let size = if flags & 0x80 != 0 { 17 } else { 7 };
    let mut at = 1;
    // Ordem: criação, modificação, acesso, atributos, backup, expiração, vigência.
    for bit in 0..7 {
        if flags & (1 << bit) == 0 {
            continue;
        }
        let Some(ts) = body.get(at..at + size) else {
            break;
        };
        at += size;
        let t = if size == 7 {
            DateTime::from_record(ts)
        } else {
            DateTime::from_volume(ts)
        };
        match bit {
            1 => out.mtime = t,
            2 => out.posix.atime = t,
            3 => out.posix.ctime = t,
            _ => {}
        }
    }
}

fn parse_symlink(mut comps: &[u8]) -> String {
    let mut out = String::new();
    // Continuação de um componente interrompido (flag 1) cola sem barra.
    let mut glue = true;
    while comps.len() >= 2 {
        let (flags, n) = (comps[0], usize::from(comps[1]));
        let Some(text) = comps.get(2..2 + n) else {
            break;
        };
        if !glue {
            out.push('/');
        }
        match flags & 0x0e {
            0x08 => out.push('/'),
            0x04 => out.push_str(".."),
            0x02 => out.push('.'),
            _ => out.push_str(&String::from_utf8_lossy(text)),
        }
        // Depois de "/" raiz não vai outra barra; depois de um componente com
        // continuação, também não.
        glue = flags & 0x08 != 0 || flags & 1 != 0;
        comps = &comps[2 + n..];
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn entry(sig: &[u8; 2], body: &[u8]) -> Vec<u8> {
        let mut v = vec![sig[0], sig[1], (body.len() + 4) as u8, 1];
        v.extend_from_slice(body);
        v
    }

    fn both32(v: u32) -> Vec<u8> {
        let mut b = v.to_le_bytes().to_vec();
        b.extend_from_slice(&v.to_be_bytes());
        b
    }

    #[test]
    fn parses_name_mode_and_symlink() {
        let mut su = entry(b"NM", &[&[0u8][..], b"arquivo longo.txt"].concat());
        let mut px = both32(0o100755);
        px.extend(both32(1));
        px.extend(both32(1000));
        px.extend(both32(100));
        su.extend(entry(b"PX", &px));
        // ../a/b.txt em dois componentes + um que continua
        let sl = [
            &[0u8][..],
            &[4, 0],
            &[0, 1, b'a'],
            &[1, 2, b'b', b'.'],
            &[0, 3, b't', b'x', b't'],
        ]
        .concat();
        su.extend(entry(b"SL", &sl));
        let p = parse_su(&su, &mut |_, _, _| None);
        assert_eq!(p.name.as_deref(), Some("arquivo longo.txt"));
        assert_eq!(p.posix.mode, Some(0o100755));
        assert_eq!((p.posix.uid, p.posix.gid), (Some(1000), Some(100)));
        assert_eq!(p.posix.symlink.as_deref(), Some("../a/b.txt"));
    }

    #[test]
    fn follows_continuation_area() {
        let nm1 = entry(b"NM", &[&[1u8][..], b"parte1-"].concat());
        let nm2 = entry(b"NM", &[&[0u8][..], b"parte2"].concat());
        let mut ce = both32(9);
        ce.extend(both32(4));
        ce.extend(both32(nm2.len() as u32));
        let mut su = nm1;
        su.extend(entry(b"CE", &ce));
        let p = parse_su(&su, &mut |lba, off, len| {
            assert_eq!((lba, off, len), (9, 4, nm2.len() as u32));
            Some(nm2.clone())
        });
        assert_eq!(p.name.as_deref(), Some("parte1-parte2"));
    }

    #[test]
    fn garbage_does_not_panic() {
        for seed in 0..200u32 {
            let mut x = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
            let junk: Vec<u8> = (0..120)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect();
            let _ = parse_su(&junk, &mut |_, _, _| Some(vec![0; 8]));
        }
    }
}
