// SPDX-License-Identifier: GPL-3.0-or-later
//! Catálogo de boot El Torito ("El Torito Bootable CD-ROM Format", 1995).

use crate::bytes::{le_u16, le_u32, read_sector};
use crate::error::{Result, corrupt};
use std::fmt;
use std::io::{Read, Seek};

const ENTRY_LEN: usize = 32;
/// O catálogo costuma ter 1 setor; aceitamos até 16 (512 entradas).
const MAX_CATALOG_SECTORS: u64 = 16;

const HEADER_MORE: u8 = 0x90;
const HEADER_FINAL: u8 = 0x91;
const EXTENSION: u8 = 0x44;
const BOOTABLE: u8 = 0x88;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// 0x00: x86 (BIOS)
    X86,
    /// 0x01
    PowerPc,
    /// 0x02
    Mac,
    /// 0xEF
    Efi,
    Other(u8),
}

impl Platform {
    /// Identificador gravado no catálogo.
    pub fn id(self) -> u8 {
        match self {
            Platform::X86 => 0x00,
            Platform::PowerPc => 0x01,
            Platform::Mac => 0x02,
            Platform::Efi => 0xef,
            Platform::Other(id) => id,
        }
    }

    fn from_id(id: u8) -> Self {
        match id {
            0x00 => Platform::X86,
            0x01 => Platform::PowerPc,
            0x02 => Platform::Mac,
            0xef => Platform::Efi,
            other => Platform::Other(other),
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Platform::X86 => f.write_str("BIOS (x86)"),
            Platform::PowerPc => f.write_str("PowerPC"),
            Platform::Mac => f.write_str("Mac"),
            Platform::Efi => f.write_str("UEFI"),
            Platform::Other(id) => write!(f, "plataforma 0x{id:02X}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootMedia {
    NoEmulation,
    Floppy1_2M,
    Floppy1_44M,
    Floppy2_88M,
    HardDisk,
    Other(u8),
}

impl BootMedia {
    fn from_id(id: u8) -> Self {
        match id & 0x0f {
            0 => BootMedia::NoEmulation,
            1 => BootMedia::Floppy1_2M,
            2 => BootMedia::Floppy1_44M,
            3 => BootMedia::Floppy2_88M,
            4 => BootMedia::HardDisk,
            other => BootMedia::Other(other),
        }
    }
}

impl fmt::Display for BootMedia {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BootMedia::NoEmulation => f.write_str("sem emulação"),
            BootMedia::Floppy1_2M => f.write_str("disquete 1,2 MB"),
            BootMedia::Floppy1_44M => f.write_str("disquete 1,44 MB"),
            BootMedia::Floppy2_88M => f.write_str("disquete 2,88 MB"),
            BootMedia::HardDisk => f.write_str("disco rígido"),
            BootMedia::Other(id) => write!(f, "mídia 0x{id:X}"),
        }
    }
}

/// Uma entrada de boot (padrão ou de seção).
#[derive(Debug, Clone)]
pub struct BootEntry {
    pub platform: Platform,
    pub bootable: bool,
    pub media: BootMedia,
    /// Segmento de carga; 0 significa o padrão 0x07C0.
    pub load_segment: u16,
    /// Tipo de partição da imagem (relevante para emulação de disco rígido).
    pub system_type: u8,
    /// Setores virtuais (512 bytes) carregados na memória.
    pub sector_count: u16,
    /// Setor (2048 bytes) onde começa a imagem de boot.
    pub load_lba: u32,
    /// Identificador da seção, quando houver.
    pub section_id: String,
    /// Caminho do arquivo que contém a imagem, se localizado na árvore.
    pub path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ElTorito {
    /// Setor do catálogo.
    pub catalog_lba: u32,
    /// Plataforma declarada na validation entry.
    pub validation_platform: Platform,
    /// Texto identificador do criador da imagem (campo "ID string").
    pub validation_id: String,
    pub checksum_ok: bool,
    pub entries: Vec<BootEntry>,
    /// Inconsistências encontradas que não impedem a leitura.
    pub warnings: Vec<String>,
}

impl ElTorito {
    pub fn has_platform(&self, p: Platform) -> bool {
        self.entries.iter().any(|e| e.platform == p && e.bootable)
    }
}

fn text_field(b: &[u8]) -> String {
    let s: String = b
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| {
            if (0x20..0x7f).contains(&c) {
                c as char
            } else {
                '?'
            }
        })
        .collect();
    s.trim().to_string()
}

fn parse_entry(b: &[u8], platform: Platform, section_id: &str) -> BootEntry {
    BootEntry {
        platform,
        bootable: b[0] == BOOTABLE,
        media: BootMedia::from_id(b[1]),
        load_segment: le_u16(b, 2),
        system_type: b[4],
        sector_count: le_u16(b, 6),
        load_lba: le_u32(b, 8),
        section_id: section_id.to_string(),
        path: None,
    }
}

/// Lê e interpreta o catálogo no setor `lba`.
pub(crate) fn read_catalog<R: Read + Seek>(
    r: &mut R,
    lba: u32,
    volume_blocks: u32,
) -> Result<ElTorito> {
    let mut data = Vec::new();
    for i in 0..MAX_CATALOG_SECTORS {
        match read_sector(r, u64::from(lba) + i) {
            Ok(s) => data.extend_from_slice(&s),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        }
    }
    let mut chunks = data.chunks_exact(ENTRY_LEN);

    // Validation entry: indicador 1, assinatura 55 AA, soma das palavras = 0.
    let Some(v) = chunks
        .next()
        .filter(|v| v[0] == 1 && v[30] == 0x55 && v[31] == 0xaa)
    else {
        return corrupt("catálogo El Torito sem validation entry");
    };
    let sum = v.chunks_exact(2).fold(0u16, |a, w| {
        a.wrapping_add(u16::from_le_bytes([w[0], w[1]]))
    });
    let mut warnings = Vec::new();
    let checksum_ok = sum == 0;
    if !checksum_ok {
        warnings.push("checksum da validation entry incorreto".to_string());
    }
    let validation_platform = Platform::from_id(v[1]);

    let mut entries: Vec<BootEntry> = Vec::new();

    // Entrada padrão (initial/default): usa a plataforma da validation entry.
    match chunks.next() {
        Some(d) if d[0] == BOOTABLE || d[0] == 0 => {
            if d[0] == BOOTABLE || d[8..12] != [0; 4] {
                entries.push(parse_entry(d, validation_platform, ""));
            }
        }
        Some(_) => warnings.push("entrada padrão com indicador desconhecido".to_string()),
        None => warnings.push("catálogo truncado".to_string()),
    }

    // Seções: cabeçalho (0x90/0x91) seguido de N entradas (+ extensões).
    let mut ended = false;
    while let Some(h) = chunks.next() {
        if h[0] != HEADER_MORE && h[0] != HEADER_FINAL {
            break; // fim do catálogo (entrada zerada ou lixo)
        }
        let platform = Platform::from_id(h[1]);
        let count = usize::from(le_u16(h, 2));
        let id = text_field(&h[4..32]);
        for _ in 0..count {
            let Some(e) = chunks.next() else {
                warnings.push("seção do catálogo truncada".to_string());
                ended = true;
                break;
            };
            entries.push(parse_entry(e, platform, &id));
            // Entradas de extensão (0x44) seguem a entrada e são ignoradas.
            while chunks.clone().next().is_some_and(|x| x[0] == EXTENSION) {
                chunks.next();
            }
        }
        if ended || h[0] == HEADER_FINAL {
            break;
        }
    }

    for (i, e) in entries.iter().enumerate() {
        if e.load_lba >= volume_blocks && volume_blocks != 0 {
            warnings.push(format!(
                "entrada {}: imagem de boot fora do volume (setor {})",
                i + 1,
                e.load_lba
            ));
        }
        if !e.bootable {
            warnings.push(format!(
                "entrada {} não está marcada como inicializável",
                i + 1
            ));
        }
    }

    Ok(ElTorito {
        catalog_lba: lba,
        validation_platform,
        validation_id: text_field(&v[4..28]),
        checksum_ok,
        entries,
        warnings,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn validation(platform: u8) -> [u8; 32] {
        let mut v = [0u8; 32];
        v[0] = 1;
        v[1] = platform;
        v[30] = 0x55;
        v[31] = 0xaa;
        let sum = v.chunks_exact(2).fold(0u16, |a, w| {
            a.wrapping_add(u16::from_le_bytes([w[0], w[1]]))
        });
        v[28..30].copy_from_slice(&0u16.wrapping_sub(sum).to_le_bytes());
        v
    }

    fn entry(indicator: u8, media: u8, count: u16, lba: u32) -> [u8; 32] {
        let mut e = [0u8; 32];
        e[0] = indicator;
        e[1] = media;
        e[6..8].copy_from_slice(&count.to_le_bytes());
        e[8..12].copy_from_slice(&lba.to_le_bytes());
        e
    }

    fn image(entries: &[[u8; 32]]) -> Cursor<Vec<u8>> {
        let mut img = vec![0u8; 2048 * 2];
        for (i, e) in entries.iter().enumerate() {
            img[2048 + i * 32..2048 + (i + 1) * 32].copy_from_slice(e);
        }
        Cursor::new(img)
    }

    #[test]
    fn bios_plus_uefi() {
        let mut hdr = [0u8; 32];
        hdr[0] = HEADER_FINAL;
        hdr[1] = 0xef;
        hdr[2] = 1;
        hdr[4..8].copy_from_slice(b"UEFI");
        let mut r = image(&[
            validation(0),
            entry(0x88, 0, 8, 50),
            hdr,
            entry(0x88, 0, 128, 60),
        ]);
        let c = read_catalog(&mut r, 1, 1000).unwrap();
        assert!(c.checksum_ok && c.warnings.is_empty(), "{:?}", c.warnings);
        assert_eq!(c.entries.len(), 2);
        assert_eq!(c.entries[0].platform, Platform::X86);
        assert_eq!(c.entries[0].load_lba, 50);
        assert_eq!(c.entries[1].platform, Platform::Efi);
        assert_eq!(c.entries[1].section_id, "UEFI");
        assert!(c.has_platform(Platform::Efi));
    }

    #[test]
    fn bad_checksum_and_out_of_range_are_warnings() {
        let mut v = validation(0);
        v[28] ^= 0xff;
        let mut r = image(&[v, entry(0x88, 0, 4, 5000)]);
        let c = read_catalog(&mut r, 1, 100).unwrap();
        assert!(!c.checksum_ok);
        assert_eq!(c.warnings.len(), 2);
    }

    #[test]
    fn missing_validation_entry_is_an_error() {
        let mut r = image(&[entry(0x88, 0, 4, 5)]);
        assert!(read_catalog(&mut r, 1, 100).is_err());
        let mut r = Cursor::new(Vec::new());
        assert!(read_catalog(&mut r, 1, 100).is_err());
    }

    #[test]
    fn section_count_beyond_catalog_does_not_loop_or_panic() {
        let mut hdr = [0u8; 32];
        hdr[0] = HEADER_MORE;
        hdr[2..4].copy_from_slice(&u16::MAX.to_le_bytes());
        let mut r = image(&[validation(0), entry(0x88, 0, 4, 5), hdr]);
        let c = read_catalog(&mut r, 1, 100).unwrap();
        assert!(c.warnings.iter().any(|w| w.contains("truncada")));
    }
}
