// SPDX-License-Identifier: GPL-3.0-or-later
//! Geração do cabeçalho híbrido (MBR e/ou GPT) para a ISO poder ser gravada direto num
//! pendrive e iniciar em BIOS e UEFI.
//!
//! O que vai na área de sistema (primeiros 32 KiB, que o ISO9660 não usa):
//! - **MBR**: código de boot opcional, o setor da imagem de boot BIOS em 432..440 (o código
//!   do isolinux/GRUB lê daí) e a tabela de partições;
//! - **GPT** (modo [`HybridMode::Gpt`]): MBR protetivo, cabeçalho no setor 1 e entradas no 2.
//!   O GPT de reserva vai no fim da imagem, na "parte final" que o escritor preserva.

use crate::boot::hybrid_crc32 as crc32;
use crate::error::{Error, Result};

/// Código de MBR do isolinux (`isohdpfx.bin` do syslinux, GPL-2.0-or-later): carrega a
/// imagem de boot do isolinux a partir do setor guardado em 432..440 e a executa.
const ISOLINUX_MBR: &[u8; 432] = include_bytes!("../boot/isohdpfx.bin");

/// Tamanho da parte final com o GPT de reserva: 3 setores de preenchimento, 32 de entradas
/// e 1 de cabeçalho (em setores de 512 bytes), arredondado para 2048.
pub(crate) const GPT_TRAILING_BYTES: usize = 36 * 512;
const ENTRIES: usize = 128;
const ENTRY_SIZE: usize = 128;
const FIRST_USABLE: u64 = 64;

/// Como descrever a imagem para um disco.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HybridMode {
    /// Tabela de partições MBR: a ISO inteira (tipo 0x83) e a imagem EFI (tipo 0xEF).
    Mbr,
    /// MBR protetivo e GPT com a ISO e a partição de sistema EFI (UEFI moderno).
    Gpt,
}

/// Código colocado nos primeiros 432 bytes do MBR.
#[derive(Debug, Clone, Default)]
pub enum MbrCode {
    /// Sem código: a imagem só inicia em UEFI quando gravada num disco.
    #[default]
    None,
    /// Código do isolinux embutido (a imagem de boot BIOS precisa ser do isolinux, com
    /// a "boot info table").
    Isolinux,
    /// Código fornecido (até 432 bytes), por exemplo `boot_hybrid.img` do GRUB.
    Custom(Vec<u8>),
}

#[derive(Debug, Clone)]
pub struct HybridOptions {
    pub mode: HybridMode,
    pub mbr_code: MbrCode,
}

/// Dados do layout necessários para montar as tabelas (setores de 2048 bytes).
pub(crate) struct Layout<'a> {
    pub total_sectors: u32,
    pub data_end: u32,
    /// Setor e tamanho (bytes) da imagem de boot BIOS e da EFI, se houver.
    pub bios: Option<(u32, u64)>,
    pub efi: Option<(u32, u64)>,
    pub seed: &'a str,
}

pub(crate) struct Header {
    pub system_area: Vec<u8>,
    pub trailing: Vec<u8>,
}

pub(crate) fn generate(o: &HybridOptions, l: &Layout<'_>) -> Result<Header> {
    let total512 = u64::from(l.total_sectors) * 4;
    let mut area = vec![0u8; 16 * 2048];

    let code: &[u8] = match &o.mbr_code {
        MbrCode::None => &[],
        MbrCode::Isolinux => &ISOLINUX_MBR[..],
        MbrCode::Custom(c) => {
            if c.len() > 432 {
                return Err(Error::InvalidName(
                    "o código de MBR passa de 432 bytes".into(),
                ));
            }
            c
        }
    };
    area[..code.len()].copy_from_slice(code);
    let bootable = !code.is_empty();
    if let (true, Some((lba, _))) = (bootable, l.bios) {
        area[432..440].copy_from_slice(&(u64::from(lba) * 4).to_le_bytes());
    }

    let efi = l.efi.map(|(lba, size)| {
        let start = u64::from(lba) * 4;
        (start, size.div_ceil(512).max(1))
    });
    let iso_end512 = u64::from(l.data_end) * 4;

    let mut trailing = Vec::new();
    match o.mode {
        HybridMode::Mbr => {
            // 1: toda a imagem (ativa quando há código de boot); 2: a imagem EFI.
            mbr_entry(&mut area, 0, bootable, 0x83, 0, total512, true);
            if let Some((start, count)) = efi {
                mbr_entry(&mut area, 1, false, 0xef, start, count, false);
            }
        }
        HybridMode::Gpt => {
            // O firmware UEFI descarta entradas GPT que se sobrepõem, então a ISO é
            // dividida em volta da partição EFI (que fica dentro do volume).
            let last = iso_end512 - 1;
            let mut parts = Vec::new();
            match efi {
                Some((start, count)) if start >= FIRST_USABLE && start + count <= iso_end512 => {
                    let end = start + count;
                    if start > FIRST_USABLE {
                        parts.push(Part {
                            kind: BASIC_DATA,
                            name: "ISO9660",
                            first: FIRST_USABLE,
                            last: start - 1,
                        });
                    }
                    parts.push(Part {
                        kind: ESP,
                        name: "EFI System",
                        first: start,
                        last: end - 1,
                    });
                    if end <= last {
                        parts.push(Part {
                            kind: BASIC_DATA,
                            name: "ISO9660 (cont.)",
                            first: end,
                            last,
                        });
                    }
                }
                _ => parts.push(Part {
                    kind: BASIC_DATA,
                    name: "ISO9660",
                    first: FIRST_USABLE,
                    last,
                }),
            }
            // MBR protetivo cobrindo o disco todo.
            mbr_entry(&mut area, 0, false, 0xee, 1, total512 - 1, false);
            trailing = gpt(&mut area, &parts, total512, l.seed)?;
        }
    }
    area[510] = 0x55;
    area[511] = 0xaa;
    Ok(Header {
        system_area: area,
        trailing,
    })
}

fn mbr_entry(
    area: &mut [u8],
    index: usize,
    active: bool,
    kind: u8,
    start: u64,
    count: u64,
    first_chs: bool,
) {
    let at = 446 + index * 16;
    area[at] = if active { 0x80 } else { 0 };
    // CHS: o setor 0 (ISO inteira) usa 0/0/1; o resto, o valor "use LBA".
    let start_chs = if first_chs {
        [0, 1, 0]
    } else {
        [0xfe, 0xff, 0xff]
    };
    area[at + 1..at + 4].copy_from_slice(&start_chs);
    area[at + 4] = kind;
    area[at + 5..at + 8].copy_from_slice(&[0xfe, 0xff, 0xff]);
    let s = u32::try_from(start).unwrap_or(u32::MAX);
    let c = u32::try_from(count).unwrap_or(u32::MAX);
    area[at + 8..at + 12].copy_from_slice(&s.to_le_bytes());
    area[at + 12..at + 16].copy_from_slice(&c.to_le_bytes());
}

const BASIC_DATA: [u8; 16] = [
    0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99, 0xc7,
];
const ESP: [u8; 16] = [
    0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b,
];

struct Part {
    kind: [u8; 16],
    name: &'static str,
    first: u64,
    last: u64,
}

/// GUID determinístico (imagens reproduzíveis) derivado de `seed` e de um número.
fn guid(seed: &str, n: u8) -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ u64::from(n);
    for (i, chunk) in out.chunks_mut(8).enumerate() {
        for b in seed.bytes().chain([n, i as u8]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        chunk.copy_from_slice(&h.to_le_bytes());
    }
    out[7] = (out[7] & 0x0f) | 0x40; // versão 4
    out[8] = (out[8] & 0x3f) | 0x80; // variante RFC 4122
    out
}

/// Escreve o GPT primário na área de sistema e devolve a parte final com a cópia de reserva.
fn gpt(area: &mut [u8], parts: &[Part], total512: u64, seed: &str) -> Result<Vec<u8>> {
    let mut table = vec![0u8; ENTRIES * ENTRY_SIZE];
    for (i, p) in parts.iter().enumerate() {
        let e = &mut table[i * ENTRY_SIZE..(i + 1) * ENTRY_SIZE];
        e[..16].copy_from_slice(&p.kind);
        e[16..32].copy_from_slice(&guid(seed, 10 + i as u8));
        e[32..40].copy_from_slice(&p.first.to_le_bytes());
        e[40..48].copy_from_slice(&p.last.to_le_bytes());
        for (j, u) in p.name.encode_utf16().enumerate().take(36) {
            e[56 + j * 2..58 + j * 2].copy_from_slice(&u.to_le_bytes());
        }
    }
    let entries_sectors = (table.len() / 512) as u64;
    let last_usable = total512 - 2 - entries_sectors;
    let backup_entries = total512 - 1 - entries_sectors;
    let header = |current: u64, backup: u64, entries_lba: u64| {
        let mut h = vec![0u8; 92];
        h[..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&current.to_le_bytes());
        h[32..40].copy_from_slice(&backup.to_le_bytes());
        h[40..48].copy_from_slice(&FIRST_USABLE.to_le_bytes());
        h[48..56].copy_from_slice(&last_usable.to_le_bytes());
        h[56..72].copy_from_slice(&guid(seed, 1));
        h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        h[80..84].copy_from_slice(&(ENTRIES as u32).to_le_bytes());
        h[84..88].copy_from_slice(&(ENTRY_SIZE as u32).to_le_bytes());
        h[88..92].copy_from_slice(&crc32(&table).to_le_bytes());
        let c = crc32(&h);
        h[16..20].copy_from_slice(&c.to_le_bytes());
        h
    };
    let primary = header(1, total512 - 1, 2);
    area[512..512 + primary.len()].copy_from_slice(&primary);
    area[1024..1024 + table.len()].copy_from_slice(&table);

    let mut trailing = vec![0u8; GPT_TRAILING_BYTES];
    let end = trailing.len();
    trailing[end - 512 - table.len()..end - 512].copy_from_slice(&table);
    let backup = header(total512 - 1, 1, backup_entries);
    trailing[end - 512..end - 512 + backup.len()].copy_from_slice(&backup);
    Ok(trailing)
}
