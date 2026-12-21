// SPDX-License-Identifier: GPL-3.0-or-later
//! Auxiliares de leitura de campos little-endian sem risco de pânico.

use std::io::{self, Read, Seek, SeekFrom};

/// Tamanho do setor de mídia óptica.
pub(crate) const SECTOR_SIZE: u64 = 2048;

pub(crate) fn le_u16(b: &[u8], off: usize) -> u16 {
    b.get(off..off + 2)
        .map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
}

pub(crate) fn le_u32(b: &[u8], off: usize) -> u32 {
    b.get(off..off + 4)
        .map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

pub(crate) fn le_u64(b: &[u8], off: usize) -> u64 {
    b.get(off..off + 8).map_or(0, |s| {
        u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
    })
}

/// Lê o setor `sector` (2048 bytes) da imagem.
pub(crate) fn read_sector<R: Read + Seek>(r: &mut R, sector: u64) -> io::Result<[u8; 2048]> {
    let mut buf = [0u8; 2048];
    r.seek(SeekFrom::Start(sector * SECTOR_SIZE))?;
    r.read_exact(&mut buf)?;
    Ok(buf)
}
