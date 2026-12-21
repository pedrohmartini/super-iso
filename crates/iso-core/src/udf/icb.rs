// SPDX-License-Identifier: GPL-3.0-or-later
//! File Entry / Extended File Entry e descritores de alocação.

use super::Parts;
use super::tag::{TAG_AED, TAG_EFE, TAG_FE, parse_tag};
use crate::bytes::{le_u16, le_u32, le_u64, read_sector};
use crate::datetime::DateTime;
use crate::error::{Error, Result, corrupt};
use crate::iso9660::Extent;
use std::io::{Read, Seek, SeekFrom};

const MAX_EXTENTS: usize = 1 << 20;
const MAX_CONTINUATIONS: usize = 4096;
/// Tamanho máximo lido para um Allocation Extent Descriptor.
const MAX_AED_BYTES: u32 = 1 << 20;

pub(super) const FILE_TYPE_DIRECTORY: u8 = 4;
pub(super) const FILE_TYPE_SYMLINK: u8 = 12;

pub(super) enum Content {
    Inline(Vec<u8>),
    Extents(Vec<Extent>),
}

pub(super) struct FileEntry {
    pub file_type: u8,
    pub info_len: u64,
    pub modified: Option<DateTime>,
    pub content: Content,
}

/// Lê o File Entry (ou Extended File Entry) no setor absoluto `sector`.
/// `part_ref` é a partição do ICB: os `short_ad` herdam essa partição.
pub(super) fn read_file_entry<R: Read + Seek>(
    parts: &Parts,
    r: &mut R,
    sector: u32,
    part_ref: u16,
) -> Result<FileEntry> {
    let d = read_sector(r, u64::from(sector))?;
    let Some(tag) = parse_tag(&d) else {
        return corrupt(format!("File Entry inválido no setor {sector}"));
    };
    let (mod_off, l_ea_off) = match tag.id {
        TAG_FE => (84, 168),
        TAG_EFE => (92, 208),
        other => {
            return corrupt(format!(
                "setor {sector}: esperava File Entry, achei tag {other}"
            ));
        }
    };
    let file_type = d[27];
    let alloc_kind = le_u16(&d, 34) & 7;
    let info_len = le_u64(&d, 56);
    let l_ea = le_u32(&d, l_ea_off) as usize;
    let l_ad = le_u32(&d, l_ea_off + 4) as usize;
    let ad_start = l_ea_off + 8 + l_ea;
    let Some(ads) = ad_start
        .checked_add(l_ad)
        .and_then(|end| d.get(ad_start..end))
    else {
        return corrupt(format!(
            "File Entry no setor {sector}: descritores de alocação fora do bloco"
        ));
    };
    let content = if alloc_kind == 3 {
        let n = usize::try_from(info_len)
            .unwrap_or(usize::MAX)
            .min(ads.len());
        Content::Inline(ads[..n].to_vec())
    } else {
        Content::Extents(collect_extents(
            parts, r, alloc_kind, ads, part_ref, info_len,
        )?)
    };
    Ok(FileEntry {
        file_type,
        info_len,
        modified: DateTime::from_udf(d.get(mod_off..mod_off + 12).unwrap_or(&[])),
        content,
    })
}

/// Converte a lista de descritores de alocação em extents absolutos,
/// seguindo continuações e cortando no tamanho de informação do arquivo.
pub(super) fn collect_extents<R: Read + Seek>(
    parts: &Parts,
    r: &mut R,
    kind: u16,
    first: &[u8],
    part_ref: u16,
    info_len: u64,
) -> Result<Vec<Extent>> {
    let step = match kind {
        0 => 8,
        1 => 16,
        2 => 20,
        other => return Err(Error::Unsupported(format!("tipo de alocação UDF {other}"))),
    };
    let mut out: Vec<Extent> = Vec::new();
    let mut remaining = info_len;
    let mut queue: Vec<Vec<u8>> = vec![first.to_vec()];
    let mut continuations = 0usize;

    'lists: while let Some(list) = queue.pop() {
        for ad in list.chunks_exact(step) {
            let raw = le_u32(ad, 0);
            let (ty, len) = (raw >> 30, raw & 0x3fff_ffff);
            if len == 0 {
                continue 'lists; // fim desta lista
            }
            let (lbn, part) = match kind {
                0 => (le_u32(ad, 4), part_ref),
                1 => (le_u32(ad, 4), le_u16(ad, 8)),
                _ => (le_u32(ad, 12), le_u16(ad, 16)),
            };
            if ty == 3 {
                continuations += 1;
                if continuations > MAX_CONTINUATIONS || len > MAX_AED_BYTES {
                    return corrupt("continuação de descritores de alocação inválida");
                }
                let start = parts.resolve(part, lbn)?;
                let mut buf = vec![0u8; len as usize];
                r.seek(SeekFrom::Start(u64::from(start) * 2048))?;
                r.read_exact(&mut buf)?;
                if parse_tag(&buf).map(|t| t.id) != Some(TAG_AED) {
                    return corrupt("esperava Allocation Extent Descriptor");
                }
                let n = (le_u32(&buf, 20) as usize).min(buf.len().saturating_sub(24));
                queue.push(buf[24..24 + n].to_vec());
                continue 'lists;
            }
            if remaining == 0 {
                break 'lists;
            }
            let take = u64::from(len).min(remaining);
            remaining -= take;
            if out.len() >= MAX_EXTENTS {
                return corrupt("arquivo com extents demais");
            }
            // `take` <= len < 2^30, cabe em u32.
            let take = take as u32;
            out.push(if ty == 0 {
                Extent {
                    lba: parts.resolve(part, lbn)?,
                    len: take,
                    sparse: false,
                }
            } else {
                // 1 = alocado e não gravado, 2 = não alocado: ambos leem como zeros.
                Extent {
                    lba: 0,
                    len: take,
                    sparse: true,
                }
            });
        }
    }
    if remaining != 0 {
        return corrupt("extents menores que o tamanho do arquivo");
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::udf::PartMap;
    use std::io::Cursor;

    fn parts() -> Parts {
        Parts(vec![
            PartMap::Physical { start: 100 },
            PartMap::Physical { start: 5000 },
        ])
    }

    fn short(ty: u32, len: u32, lbn: u32) -> Vec<u8> {
        let mut v = ((ty << 30) | len).to_le_bytes().to_vec();
        v.extend(lbn.to_le_bytes());
        v
    }

    #[test]
    fn short_ads_are_resolved_and_clipped() {
        let mut ads = short(0, 4096, 10);
        ads.extend(short(0, 2048, 20));
        let mut r = Cursor::new(Vec::new());
        // O arquivo tem 5000 bytes: o último extent é cortado em 904.
        let ex = collect_extents(&parts(), &mut r, 0, &ads, 0, 5000).unwrap();
        assert_eq!(ex.len(), 2);
        assert_eq!((ex[0].lba, ex[0].len), (110, 4096));
        assert_eq!((ex[1].lba, ex[1].len), (120, 904));
    }

    #[test]
    fn sparse_and_terminator() {
        let mut ads = short(1, 2048, 0); // alocado, não gravado
        ads.extend(short(0, 0, 0)); // terminador
        ads.extend(short(0, 2048, 99)); // depois do terminador: ignorado
        let mut r = Cursor::new(Vec::new());
        let ex = collect_extents(&parts(), &mut r, 0, &ads, 0, 2048).unwrap();
        assert_eq!(ex.len(), 1);
        assert!(ex[0].sparse);
    }

    #[test]
    fn long_ads_use_their_own_partition() {
        let mut ad = (2048u32).to_le_bytes().to_vec();
        ad.extend(7u32.to_le_bytes());
        ad.extend(1u16.to_le_bytes());
        ad.extend([0u8; 6]);
        let mut r = Cursor::new(Vec::new());
        let ex = collect_extents(&parts(), &mut r, 1, &ad, 0, 2048).unwrap();
        assert_eq!(ex[0].lba, 5007);
    }

    #[test]
    fn short_extents_rejected_when_file_is_longer() {
        let ads = short(0, 2048, 1);
        let mut r = Cursor::new(Vec::new());
        assert!(collect_extents(&parts(), &mut r, 0, &ads, 0, 9999).is_err());
    }

    #[test]
    fn bad_partition_reference_is_an_error() {
        let ads = short(0, 2048, 1);
        let mut r = Cursor::new(Vec::new());
        assert!(collect_extents(&parts(), &mut r, 0, &ads, 9, 2048).is_err());
    }

    #[test]
    fn continuation_is_followed() {
        // AED no setor absoluto 103 (partição 0 começa em 100, lbn 3).
        let mut img = vec![0u8; 104 * 2048];
        let aed = &mut img[103 * 2048..104 * 2048];
        let ads = short(0, 2048, 50);
        aed[..2].copy_from_slice(&TAG_AED.to_le_bytes());
        aed[20..24].copy_from_slice(&(ads.len() as u32).to_le_bytes());
        aed[24..24 + ads.len()].copy_from_slice(&ads);
        let sum = aed[..16]
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 4)
            .fold(0u8, |a, (_, &x)| a.wrapping_add(x));
        aed[4] = sum;

        let mut first = short(0, 2048, 49);
        first.extend(short(3, 2048, 3)); // continuação
        let mut r = Cursor::new(img);
        let ex = collect_extents(&parts(), &mut r, 0, &first, 0, 4096).unwrap();
        assert_eq!(ex.iter().map(|e| e.lba).collect::<Vec<_>>(), vec![149, 150]);
    }
}
