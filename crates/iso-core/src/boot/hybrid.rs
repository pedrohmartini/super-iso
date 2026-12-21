// SPDX-License-Identifier: GPL-3.0-or-later
//! Cabeçalho híbrido: MBR e GPT nos primeiros setores da imagem (isohybrid).

use crate::bytes::{le_u16, le_u32, le_u64};
use crate::error::Result;
use std::io::{Read, Seek, SeekFrom};

/// Área de sistema do ISO9660: 16 setores de 2048 bytes.
const SYSTEM_AREA: usize = 16 * 2048;
const SECTOR: u64 = 512;
const MAX_GPT_ENTRIES: u32 = 256;

#[derive(Debug, Clone, Default)]
pub struct Hybrid {
    /// Os primeiros 32 KiB contêm dados (não são só zeros).
    pub system_area_used: bool,
    pub mbr: Option<Mbr>,
    pub gpt: Option<Gpt>,
}

#[derive(Debug, Clone)]
pub struct Mbr {
    /// Os 440 primeiros bytes têm código de boot (ex.: isohdpfx do isolinux).
    pub bootcode_present: bool,
    /// Somente as entradas em uso.
    pub partitions: Vec<MbrPartition>,
}

#[derive(Debug, Clone)]
pub struct MbrPartition {
    /// Posição na tabela (1 a 4).
    pub index: u8,
    pub active: bool,
    pub kind: u8,
    /// Primeiro setor (512 bytes).
    pub start_lba: u32,
    pub sector_count: u32,
}

#[derive(Debug, Clone)]
pub struct Gpt {
    pub disk_guid: String,
    /// CRC do cabeçalho e da tabela de partições conferem.
    pub crc_ok: bool,
    pub partitions: Vec<GptPartition>,
}

#[derive(Debug, Clone)]
pub struct GptPartition {
    pub type_guid: String,
    pub type_name: Option<&'static str>,
    pub name: String,
    /// Setores de 512 bytes, intervalo fechado.
    pub first_lba: u64,
    pub last_lba: u64,
}

pub fn mbr_type_name(kind: u8) -> Option<&'static str> {
    Some(match kind {
        0x00 => "vazio/protetivo",
        0x07 => "NTFS/exFAT",
        0x0b | 0x0c => "FAT32",
        0x0e => "FAT16 (LBA)",
        0x17 => "NTFS oculto (isohybrid)",
        0x82 => "Linux swap",
        0x83 => "Linux",
        0x96 => "CD-ROM (ISO9660)",
        0xaf => "HFS/HFS+",
        0xee => "GPT protetivo",
        0xef => "EFI System",
        _ => return None,
    })
}

fn gpt_type_name(guid: &str) -> Option<&'static str> {
    Some(match guid {
        "C12A7328-F81F-11D2-BA4B-00A0C93EC93B" => "EFI System",
        "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7" => "Microsoft basic data",
        "E3C9E316-0B5C-4DB8-817D-F92DF00215AE" => "Microsoft reserved",
        "0FC63DAF-8483-4772-8E79-3D69D8477DE4" => "Linux filesystem",
        "21686148-6449-6E6F-744E-656564454649" => "BIOS boot",
        "48465300-0000-11AA-AA11-00306543ECAC" => "Apple HFS+",
        "024DEE41-33E7-11D3-9D69-0008C781F39F" => "MBR partition scheme",
        _ => return None,
    })
}

/// CRC-32 (IEEE 802.3), como usado pela GPT.
pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// GUID em formato textual (os três primeiros campos são little-endian).
fn guid_string(b: &[u8]) -> String {
    let g = |i: usize| b.get(i).copied().unwrap_or(0);
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        g(3),
        g(2),
        g(1),
        g(0),
        g(5),
        g(4),
        g(7),
        g(6),
        g(8),
        g(9),
        g(10),
        g(11),
        g(12),
        g(13),
        g(14),
        g(15)
    )
}

/// Lê até `n` bytes a partir de `pos`; devolve o que existir.
fn read_up_to<R: Read + Seek>(r: &mut R, pos: u64, n: usize) -> std::io::Result<Vec<u8>> {
    r.seek(SeekFrom::Start(pos))?;
    let mut buf = Vec::new();
    r.take(n as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

pub(crate) fn read_hybrid<R: Read + Seek>(r: &mut R) -> Result<Hybrid> {
    let area = read_up_to(r, 0, SYSTEM_AREA)?;
    let system_area_used = area.iter().any(|&b| b != 0);

    let mbr = (area.len() >= 512 && area[510] == 0x55 && area[511] == 0xaa).then(|| {
        let partitions = (0..4usize)
            .filter_map(|i| {
                let e = &area[446 + i * 16..446 + (i + 1) * 16];
                let sector_count = le_u32(e, 12);
                (sector_count != 0).then(|| MbrPartition {
                    index: (i + 1) as u8,
                    active: e[0] == 0x80,
                    kind: e[4],
                    start_lba: le_u32(e, 8),
                    sector_count,
                })
            })
            .collect();
        Mbr {
            bootcode_present: area[..440].iter().any(|&b| b != 0),
            partitions,
        }
    });

    let gpt = if area.len() >= 1024 && &area[512..520] == b"EFI PART" {
        read_gpt(r, &area[512..1024])?
    } else {
        None
    };
    Ok(Hybrid {
        system_area_used,
        mbr,
        gpt,
    })
}

fn read_gpt<R: Read + Seek>(r: &mut R, sector1: &[u8]) -> Result<Option<Gpt>> {
    let header_size = le_u32(sector1, 12) as usize;
    if !(92..=512).contains(&header_size) {
        return Ok(None);
    }
    let entries_lba = le_u64(sector1, 72);
    let count = le_u32(sector1, 80).min(MAX_GPT_ENTRIES);
    let entry_size = le_u32(sector1, 84) as usize;
    if !(128..=1024).contains(&entry_size) || !entry_size.is_power_of_two() {
        return Ok(None);
    }
    let Some(pos) = entries_lba.checked_mul(SECTOR) else {
        return Ok(None);
    };

    // CRC do cabeçalho (campo de CRC zerado).
    let mut header = sector1[..header_size].to_vec();
    let header_crc = le_u32(&header, 16);
    header[16..20].fill(0);
    let mut crc_ok = crc32(&header) == header_crc;

    let table = read_up_to(r, pos, count as usize * entry_size)?;
    if table.len() == count as usize * entry_size {
        crc_ok &= crc32(&table) == le_u32(sector1, 88);
    } else {
        crc_ok = false;
    }

    let partitions = table
        .chunks_exact(entry_size)
        .filter(|e| e[..16].iter().any(|&b| b != 0))
        .map(|e| {
            let type_guid = guid_string(&e[..16]);
            let units = e[56..entry_size.min(128)]
                .chunks_exact(2)
                .map(|c| le_u16(c, 0))
                .take_while(|&u| u != 0);
            GptPartition {
                type_name: gpt_type_name(&type_guid),
                type_guid,
                name: char::decode_utf16(units)
                    .map(|c| c.unwrap_or('\u{fffd}'))
                    .collect(),
                first_lba: le_u64(e, 32),
                last_lba: le_u64(e, 40),
            }
        })
        .collect();
    Ok(Some(Gpt {
        disk_guid: guid_string(&sector1[56..72]),
        crc_ok,
        partitions,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn crc32_known_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn guid_is_mixed_endian() {
        let esp = [
            0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e,
            0xc9, 0x3b,
        ];
        assert_eq!(guid_string(&esp), "C12A7328-F81F-11D2-BA4B-00A0C93EC93B");
        assert_eq!(gpt_type_name(&guid_string(&esp)), Some("EFI System"));
    }

    #[test]
    fn empty_and_short_images() {
        let h = read_hybrid(&mut Cursor::new(Vec::new())).unwrap();
        assert!(!h.system_area_used && h.mbr.is_none() && h.gpt.is_none());
        let h = read_hybrid(&mut Cursor::new(vec![0u8; 600])).unwrap();
        assert!(h.mbr.is_none());
    }

    #[test]
    fn mbr_partitions_are_listed() {
        let mut img = vec![0u8; SYSTEM_AREA];
        img[510] = 0x55;
        img[511] = 0xaa;
        img[446] = 0x80;
        img[446 + 4] = 0x17;
        img[446 + 8..446 + 12].copy_from_slice(&0u32.to_le_bytes());
        img[446 + 12..446 + 16].copy_from_slice(&2048u32.to_le_bytes());
        let m = read_hybrid(&mut Cursor::new(img)).unwrap().mbr.unwrap();
        assert!(!m.bootcode_present);
        assert_eq!(m.partitions.len(), 1);
        assert!(m.partitions[0].active);
        assert_eq!(m.partitions[0].kind, 0x17);
    }

    #[test]
    fn gpt_with_absurd_sizes_is_ignored() {
        let mut img = vec![0u8; SYSTEM_AREA];
        img[512..520].copy_from_slice(b"EFI PART");
        img[512 + 12..512 + 16].copy_from_slice(&92u32.to_le_bytes());
        img[512 + 72..512 + 80].copy_from_slice(&u64::MAX.to_le_bytes());
        img[512 + 80..512 + 84].copy_from_slice(&u32::MAX.to_le_bytes());
        img[512 + 84..512 + 88].copy_from_slice(&128u32.to_le_bytes());
        let h = read_hybrid(&mut Cursor::new(img)).unwrap();
        assert!(h.gpt.is_none());
    }
}
