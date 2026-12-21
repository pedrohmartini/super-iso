use super::{DESCRIPTOR_SECTOR, FIRST_DESCRIPTOR_SECTOR};
use crate::datetime::DateTime;
use crate::error::{Error, Result, corrupt};
use crate::iso9660::directory::Entry;
use std::io::{Read, Seek, SeekFrom};

const STANDARD_ID: &[u8; 5] = b"CD001";
const MAX_DESCRIPTORS: u64 = 256;
const UDF_SCAN_SECTORS: u64 = 16;

/// Metadados do volume, lidos do descritor primário.
#[derive(Debug, Clone, Default)]
pub struct VolumeInfo {
    pub system_id: String,
    pub volume_id: String,
    pub volume_set_id: String,
    pub publisher_id: String,
    pub preparer_id: String,
    pub application_id: String,
    /// Tamanho do volume em blocos lógicos.
    pub volume_space_blocks: u32,
    /// Tamanho do bloco lógico em bytes (normalmente 2048).
    pub block_size: u32,
    pub created: Option<DateTime>,
    pub modified: Option<DateTime>,
    /// Nível Joliet (1, 2 ou 3), se a imagem tiver a extensão.
    pub joliet_level: Option<u8>,
    /// Setor do catálogo de boot El Torito, se a imagem for bootável.
    pub boot_catalog_lba: Option<u32>,
    /// Marcadores UDF encontrados após o terminador (`BEA01`, `NSR02`, `NSR03`, `TEA01`).
    pub udf_markers: Vec<String>,
}

impl VolumeInfo {
    pub fn has_udf(&self) -> bool {
        self.udf_markers
            .iter()
            .any(|m| m == "NSR02" || m == "NSR03")
    }
    pub fn is_bootable(&self) -> bool {
        self.boot_catalog_lba.is_some()
    }
    /// Tamanho total do volume em bytes.
    pub fn volume_size_bytes(&self) -> u64 {
        u64::from(self.volume_space_blocks) * u64::from(self.block_size)
    }
}

/// Resultado da leitura dos descritores.
pub(crate) struct Descriptors {
    pub info: VolumeInfo,
    pub root_primary: Entry,
    pub root_joliet: Option<Entry>,
}

pub(crate) fn le_u16(b: &[u8], off: usize) -> u16 {
    b.get(off..off + 2)
        .map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
}

pub(crate) fn le_u32(b: &[u8], off: usize) -> u32 {
    b.get(off..off + 4)
        .map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn ascii_field(b: &[u8]) -> String {
    let s: String = b
        .iter()
        .map(|&c| {
            if (0x20..0x7f).contains(&c) {
                c as char
            } else {
                ' '
            }
        })
        .collect();
    s.trim().to_string()
}

fn ucs2_field(b: &[u8]) -> String {
    let units = b.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]));
    let s: String = char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{fffd}'))
        .collect();
    s.trim_matches(|c: char| c == ' ' || c == '\0').to_string()
}

fn read_sector<R: Read + Seek>(r: &mut R, sector: u64) -> std::io::Result<[u8; 2048]> {
    let mut buf = [0u8; 2048];
    r.seek(SeekFrom::Start(sector * DESCRIPTOR_SECTOR))?;
    r.read_exact(&mut buf)?;
    Ok(buf)
}

pub(crate) fn read_descriptors<R: Read + Seek>(r: &mut R) -> Result<Descriptors> {
    let mut info: Option<VolumeInfo> = None;
    let mut root_primary: Option<Entry> = None;
    let mut joliet: Option<(u8, Entry, VolumeInfoJoliet)> = None;
    let mut boot_catalog_lba = None;
    let mut last_sector = FIRST_DESCRIPTOR_SECTOR;
    let mut terminated = false;

    for i in 0..MAX_DESCRIPTORS {
        let sector = FIRST_DESCRIPTOR_SECTOR + i;
        last_sector = sector;
        let d = match read_sector(r, sector) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        };
        if &d[1..6] != STANDARD_ID {
            break;
        }
        match d[0] {
            0 => {
                // Boot Record: El Torito guarda o setor do catálogo em 71..75.
                if d[7..39].starts_with(b"EL TORITO SPECIFICATION") {
                    boot_catalog_lba = Some(le_u32(&d, 71));
                }
            }
            1 if info.is_none() => {
                let block_size = u32::from(le_u16(&d, 128));
                if !block_size.is_power_of_two() || !(512..=65536).contains(&block_size) {
                    return corrupt(format!("tamanho de bloco lógico inválido: {block_size}"));
                }
                let root = Entry::parse_root(&d[156..190], block_size)?;
                info = Some(VolumeInfo {
                    system_id: ascii_field(&d[8..40]),
                    volume_id: ascii_field(&d[40..72]),
                    volume_space_blocks: le_u32(&d, 80),
                    block_size,
                    volume_set_id: ascii_field(&d[190..318]),
                    publisher_id: ascii_field(&d[318..446]),
                    preparer_id: ascii_field(&d[446..574]),
                    application_id: ascii_field(&d[574..702]),
                    created: DateTime::from_volume(&d[813..830]),
                    modified: DateTime::from_volume(&d[830..847]),
                    ..VolumeInfo::default()
                });
                root_primary = Some(root);
            }
            2 if joliet.is_none() => {
                if let Some(level) = joliet_level(&d[88..120]) {
                    let block_size = u32::from(le_u16(&d, 128));
                    if block_size.is_power_of_two() && (512..=65536).contains(&block_size) {
                        let root = Entry::parse_root(&d[156..190], block_size)?;
                        joliet = Some((
                            level,
                            root,
                            VolumeInfoJoliet {
                                volume_id: ucs2_field(&d[40..72]),
                            },
                        ));
                    }
                }
            }
            255 => {
                terminated = true;
                break;
            }
            _ => {}
        }
    }

    let (Some(mut info), Some(root_primary)) = (info, root_primary) else {
        return Err(Error::NotIso9660);
    };
    info.boot_catalog_lba = boot_catalog_lba;
    let root_joliet = joliet.map(|(level, root, extra)| {
        info.joliet_level = Some(level);
        if info.volume_id.is_empty() {
            info.volume_id = extra.volume_id;
        }
        root
    });

    if terminated {
        info.udf_markers = scan_udf_markers(r, last_sector + 1);
    }
    Ok(Descriptors {
        info,
        root_primary,
        root_joliet,
    })
}

struct VolumeInfoJoliet {
    volume_id: String,
}

/// Sequências de escape Joliet: `%/@` (nível 1), `%/C` (2), `%/E` (3).
fn joliet_level(escapes: &[u8]) -> Option<u8> {
    escapes.windows(3).find_map(|w| match w {
        b"%/@" => Some(1),
        b"%/C" => Some(2),
        b"%/E" => Some(3),
        _ => None,
    })
}

/// Procura os marcadores UDF (ECMA-167) logo depois do terminador ISO9660.
fn scan_udf_markers<R: Read + Seek>(r: &mut R, start: u64) -> Vec<String> {
    const KNOWN: [&[u8; 5]; 4] = [b"BEA01", b"NSR02", b"NSR03", b"TEA01"];
    let mut found = Vec::new();
    for sector in start..start + UDF_SCAN_SECTORS {
        let Ok(d) = read_sector(r, sector) else { break };
        let id = &d[1..6];
        if let Some(k) = KNOWN.iter().find(|k| k.as_slice() == id) {
            found.push(String::from_utf8_lossy(&k[..]).into_owned());
            if id == b"TEA01" {
                break;
            }
        }
    }
    found
}
