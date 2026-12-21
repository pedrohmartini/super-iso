// SPDX-License-Identifier: GPL-3.0-or-later
//! Leitor UDF (ECMA-167 / OSTA UDF 1.02 a 2.01) para imagens de 2048 bytes/bloco.
//!
//! Cobre o que as ISOs do Windows e o "UDF bridge" usam: partições físicas
//! (tipo 1 e sparable, sem remapeamento de defeitos), File Entry / Extended
//! File Entry, `short_ad`/`long_ad`/`ext_ad`, dados embutidos e continuações.
//! Partições virtuais (VAT) e de metadados (UDF 2.50+) retornam
//! [`Error::Unsupported`](crate::Error::Unsupported) apenas quando usadas.

mod icb;
mod tag;

use crate::bytes::{SECTOR_SIZE, le_u16, le_u32, read_sector};
use crate::error::{Error, Result, corrupt};
use crate::iso9660::Entry;
use icb::{Content, FILE_TYPE_DIRECTORY, FILE_TYPE_SYMLINK, FileEntry, read_file_entry};
use std::io::{Read, Seek, SeekFrom};
use tag::{
    LongAd, TAG_AVDP, TAG_FID, TAG_FSD, TAG_LVD, TAG_PD, TAG_TERMINATOR, TAG_VDP, decode_dstring,
    decode_ostacompressed, parse_tag,
};

const AVDP_SECTOR: u64 = 256;
const MAX_VDS_SECTORS: u32 = 1024;
const MAX_VDS_HOPS: usize = 8;
const FID_FIXED_LEN: usize = 38;

const CHAR_HIDDEN: u8 = 0x01;
const CHAR_DELETED: u8 = 0x04;
const CHAR_PARENT: u8 = 0x08;

/// Informações do volume UDF.
#[derive(Debug, Clone)]
pub struct UdfInfo {
    pub volume_id: String,
    /// Revisão do UDF declarada no volume, ex.: `0x0102` = UDF 1.02.
    pub revision: Option<u16>,
    pub block_size: u32,
    pub partition_count: usize,
}

impl UdfInfo {
    /// `"1.02"`, `"2.01"`…
    pub fn revision_string(&self) -> Option<String> {
        self.revision
            .map(|r| format!("{}.{:02x}", r >> 8, r & 0xff))
    }
}

#[derive(Debug, Clone)]
pub(crate) enum PartMap {
    /// Partição física: `start` é o setor absoluto onde ela começa.
    Physical {
        start: u32,
    },
    Unsupported(String),
}

#[derive(Debug, Clone)]
pub(crate) struct Parts(pub(crate) Vec<PartMap>);

impl Parts {
    /// Converte (referência de partição, bloco lógico) em setor absoluto.
    pub(crate) fn resolve(&self, part_ref: u16, lbn: u32) -> Result<u32> {
        match self.0.get(usize::from(part_ref)) {
            Some(PartMap::Physical { start }) => start
                .checked_add(lbn)
                .map_or_else(|| corrupt("endereço UDF fora do intervalo"), Ok),
            Some(PartMap::Unsupported(why)) => Err(Error::Unsupported(why.clone())),
            None => corrupt(format!("referência de partição inválida ({part_ref})")),
        }
    }
}

pub(crate) struct Udf {
    parts: Parts,
    root: Entry,
    info: UdfInfo,
}

struct PartitionDesc {
    number: u16,
    seq: u32,
    start: u32,
}

impl Udf {
    pub(crate) fn info(&self) -> &UdfInfo {
        &self.info
    }

    pub(crate) fn root(&self) -> &Entry {
        &self.root
    }

    pub(crate) fn open<R: Read + Seek>(r: &mut R) -> Result<Udf> {
        let total_sectors = r.seek(SeekFrom::End(0))? / SECTOR_SIZE;
        let avdp = find_avdp(r, total_sectors)?;

        // Sequência principal; se falhar, usa a reserva.
        let (main_len, main_loc) = (le_u32(&avdp, 16), le_u32(&avdp, 20));
        let (res_len, res_loc) = (le_u32(&avdp, 24), le_u32(&avdp, 28));
        let vds = read_vds(r, main_loc, main_len)
            .or_else(|e| read_vds(r, res_loc, res_len).map_err(|_| e))?;

        let (lvd, pds) = (vds.lvd, vds.partitions);
        let block_size = le_u32(&lvd, 212);
        if u64::from(block_size) != SECTOR_SIZE {
            return Err(Error::Unsupported(format!(
                "UDF com blocos de {block_size} bytes"
            )));
        }
        let parts = build_partition_maps(&lvd, &pds)?;

        // File Set Descriptor -> diretório raiz.
        let Some(fsd_ad) = LongAd::parse(lvd.get(248..264).unwrap_or(&[])) else {
            return corrupt("Logical Volume Descriptor truncado");
        };
        if fsd_ad.length() == 0 {
            return corrupt("File Set Descriptor ausente");
        }
        let fsd_sector = parts.resolve(fsd_ad.part, fsd_ad.lbn)?;
        let fsd = read_sector(r, u64::from(fsd_sector))?;
        if parse_tag(&fsd).map(|t| t.id) != Some(TAG_FSD) {
            return corrupt("File Set Descriptor inválido");
        }
        let Some(root_ad) = LongAd::parse(&fsd[400..416]) else {
            return corrupt("FSD truncado");
        };
        let root_sector = parts.resolve(root_ad.part, root_ad.lbn)?;
        let fe = read_file_entry(&parts, r, root_sector, root_ad.part)?;
        if fe.file_type != FILE_TYPE_DIRECTORY {
            return corrupt("a raiz do UDF não é um diretório");
        }
        let root = entry_from(String::new(), false, fe, root_sector);

        let revision = Some(le_u16(&lvd, 240)).filter(|&v| v != 0);
        let info = UdfInfo {
            volume_id: decode_dstring(lvd.get(84..212).unwrap_or(&[])),
            revision,
            block_size,
            partition_count: parts.0.len(),
        };
        Ok(Udf { parts, root, info })
    }

    /// Interpreta o conteúdo de um diretório (sequência de File Identifier
    /// Descriptors) e lê o File Entry de cada filho.
    pub(crate) fn parse_dir<R: Read + Seek>(&self, r: &mut R, data: &[u8]) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos + FID_FIXED_LEN <= data.len() {
            let rec = &data[pos..];
            let Some(t) = parse_tag(rec) else {
                // Preenchimento de zeros no fim do diretório é normal.
                if rec.iter().all(|&b| b == 0) {
                    break;
                }
                return corrupt("File Identifier Descriptor inválido");
            };
            if t.id != TAG_FID {
                return corrupt(format!(
                    "esperava File Identifier Descriptor, achei tag {}",
                    t.id
                ));
            }
            let characteristics = rec[18];
            let l_fi = usize::from(rec[19]);
            let l_iu = usize::from(le_u16(rec, 36));
            let total = (FID_FIXED_LEN + l_iu + l_fi + 3) & !3;
            if total > rec.len() {
                return corrupt("File Identifier Descriptor ultrapassa o diretório");
            }
            pos += total;

            if characteristics & (CHAR_PARENT | CHAR_DELETED) != 0 || l_fi == 0 {
                continue;
            }
            let Some(icb) = LongAd::parse(&rec[20..36]) else {
                continue;
            };
            if icb.length() == 0 {
                continue;
            }
            let name =
                decode_ostacompressed(&rec[FID_FIXED_LEN + l_iu..FID_FIXED_LEN + l_iu + l_fi]);
            let sector = self.parts.resolve(icb.part, icb.lbn)?;
            let fe = read_file_entry(&self.parts, r, sector, icb.part)?;
            // O tipo (arquivo/diretório) vem do File Entry, não do bit do FID.
            out.push(entry_from(
                name,
                characteristics & CHAR_HIDDEN != 0,
                fe,
                sector,
            ));
        }
        Ok(out)
    }
}

fn entry_from(name: String, hidden: bool, fe: FileEntry, icb_sector: u32) -> Entry {
    let (extents, inline_data) = match fe.content {
        Content::Inline(d) => (Vec::new(), Some(d)),
        Content::Extents(e) => (e, None),
    };
    Entry {
        name,
        is_dir: fe.file_type == FILE_TYPE_DIRECTORY,
        hidden,
        size: fe.info_len,
        extents,
        inline_data,
        modified: fe.modified,
        is_symlink: fe.file_type == FILE_TYPE_SYMLINK,
        node: u64::from(icb_sector),
        posix: None,
    }
}

/// Localiza o Anchor Volume Descriptor Pointer: setor 256, N-256 ou N.
fn find_avdp<R: Read + Seek>(r: &mut R, total_sectors: u64) -> Result<[u8; 2048]> {
    let last = total_sectors.saturating_sub(1);
    let mut candidates = vec![AVDP_SECTOR];
    if last >= 256 {
        candidates.push(last - 256);
    }
    candidates.push(last);
    for sector in candidates {
        if sector >= total_sectors {
            continue;
        }
        let d = read_sector(r, sector)?;
        if parse_tag(&d).is_some_and(|t| t.id == TAG_AVDP) {
            return Ok(d);
        }
    }
    corrupt("Anchor Volume Descriptor Pointer não encontrado")
}

struct Vds {
    lvd: Vec<u8>,
    partitions: Vec<PartitionDesc>,
}

/// Percorre a Volume Descriptor Sequence guardando, de cada tipo, a versão de
/// maior número de sequência.
fn read_vds<R: Read + Seek>(r: &mut R, mut loc: u32, mut len: u32) -> Result<Vds> {
    let mut lvd: Option<(u32, Vec<u8>)> = None;
    let mut partitions: Vec<PartitionDesc> = Vec::new();
    let mut hops = 0;

    'extent: loop {
        let count = (len / 2048).min(MAX_VDS_SECTORS);
        for i in 0..count {
            let d = read_sector(r, u64::from(loc) + u64::from(i))?;
            let Some(t) = parse_tag(&d) else {
                break 'extent;
            };
            let seq = le_u32(&d, 16);
            match t.id {
                TAG_PD => {
                    let pd = PartitionDesc {
                        number: le_u16(&d, 22),
                        seq,
                        start: le_u32(&d, 188),
                    };
                    match partitions.iter_mut().find(|p| p.number == pd.number) {
                        Some(old) if old.seq >= pd.seq => {}
                        Some(old) => *old = pd,
                        None => partitions.push(pd),
                    }
                }
                TAG_LVD => {
                    if lvd.as_ref().is_none_or(|(s, _)| seq > *s) {
                        lvd = Some((seq, d.to_vec()));
                    }
                }
                TAG_VDP => {
                    // Ponteiro para a continuação da sequência.
                    hops += 1;
                    if hops > MAX_VDS_HOPS {
                        return corrupt("Volume Descriptor Sequence com ponteiros demais");
                    }
                    len = le_u32(&d, 20);
                    loc = le_u32(&d, 24);
                    continue 'extent;
                }
                TAG_TERMINATOR => break 'extent,
                _ => {}
            }
        }
        break;
    }
    match lvd {
        Some((_, lvd)) if !partitions.is_empty() => Ok(Vds { lvd, partitions }),
        _ => corrupt("Volume Descriptor Sequence sem Logical Volume ou Partition"),
    }
}

/// Monta a tabela de partições a partir dos mapas do Logical Volume Descriptor.
fn build_partition_maps(lvd: &[u8], pds: &[PartitionDesc]) -> Result<Parts> {
    let n_maps = le_u32(lvd, 268) as usize;
    let table_len = (le_u32(lvd, 264) as usize).min(lvd.len().saturating_sub(440));
    let table = &lvd[440..440 + table_len];
    let physical = |number: u16| -> PartMap {
        pds.iter().find(|p| p.number == number).map_or_else(
            || PartMap::Unsupported(format!("partição UDF {number} não encontrada")),
            |p| PartMap::Physical { start: p.start },
        )
    };

    let mut maps = Vec::new();
    let mut pos = 0usize;
    for _ in 0..n_maps.min(64) {
        let (Some(&ty), Some(&len)) = (table.get(pos), table.get(pos + 1)) else {
            return corrupt("tabela de mapas de partição truncada");
        };
        let len = usize::from(len);
        let Some(map) = table.get(pos..pos + len).filter(|_| len >= 6) else {
            return corrupt("mapa de partição inválido");
        };
        maps.push(match ty {
            1 => physical(le_u16(map, 4)),
            2 => {
                let id = map.get(5..28).unwrap_or(&[]);
                if id.starts_with(b"*UDF Sparable Partition") {
                    // Lê como partição física; a tabela de remapeamento de
                    // setores defeituosos não é aplicada (irrelevante em ISO).
                    physical(le_u16(map, 38))
                } else if id.starts_with(b"*UDF Metadata Partition") {
                    PartMap::Unsupported("partição de metadados do UDF 2.50+".into())
                } else if id.starts_with(b"*UDF Virtual Partition") {
                    PartMap::Unsupported("partição virtual (VAT) do UDF".into())
                } else {
                    PartMap::Unsupported("tipo de mapa de partição UDF desconhecido".into())
                }
            }
            other => PartMap::Unsupported(format!("mapa de partição tipo {other}")),
        });
        pos += len;
    }
    if maps.is_empty() {
        return corrupt("volume UDF sem mapas de partição");
    }
    Ok(Parts(maps))
}
