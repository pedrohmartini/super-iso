// SPDX-License-Identifier: GPL-3.0-or-later
//! Ajuste da área de sistema (MBR/GPT híbridos) quando o layout de uma ISO muda.
//!
//! Uma ISO híbrida guarda posições de setores (de 512 bytes) das imagens de boot e do
//! fim do volume. Ao regravar a ISO com outro layout, essas posições são traduzidas
//! para o novo; o que não puder ser traduzido com segurança é deixado como está e
//! reportado em avisos.

use super::hybrid::crc32;
use crate::bytes::{le_u32, le_u64};
use std::collections::HashMap;

/// Tamanho da área de sistema que o ISO9660 reserva (16 setores de 2048).
pub(crate) const AREA_LEN: usize = 32 * 1024;
const SECT: usize = 512;
/// Até aqui (em setores de 512) fica a área de sistema: não se move.
const FIXED_BELOW: u64 = (AREA_LEN / SECT) as u64;

/// Tradução de posições (em setores de 512 bytes) do layout antigo para o novo.
pub(crate) struct Mapping {
    starts: HashMap<u64, u64>,
    ends: HashMap<u64, u64>,
    old_data_end: u64,
    old_total: u64,
    shift: i64,
}

impl Mapping {
    /// `moved`: `(setor antigo, setor novo, bytes)` de cada trecho que mudou de lugar,
    /// em setores de 2048. `*_data_end` e `*_total` também em setores de 2048.
    pub fn new(
        moved: &[(u32, u32, u64)],
        old_data_end: u32,
        new_data_end: u32,
        old_total: u32,
    ) -> Self {
        let (mut starts, mut ends) = (HashMap::new(), HashMap::new());
        for &(o, n, len) in moved {
            let (o, n) = (u64::from(o) * 4, u64::from(n) * 4);
            let b512 = len.div_ceil(512);
            let b2048 = len.div_ceil(2048) * 4;
            starts.insert(o, n);
            ends.insert(o + b512, n + b512);
            ends.insert(o + b2048, n + b2048);
        }
        Mapping {
            starts,
            ends,
            old_data_end: u64::from(old_data_end) * 4,
            old_total: u64::from(old_total) * 4,
            shift: (i64::from(new_data_end) - i64::from(old_data_end)) * 4,
        }
    }

    /// Posição de início de uma região (o fim de um trecho também serve, para o que
    /// começa logo depois dele).
    pub fn map_start(&self, v: u64) -> Option<u64> {
        let exact = self.starts.get(&v).or_else(|| self.ends.get(&v));
        self.finish(v, exact.copied())
    }

    /// Posição logo após o fim de uma região (exclusiva).
    pub fn map_end(&self, v: u64) -> Option<u64> {
        let exact = self.ends.get(&v).or_else(|| self.starts.get(&v));
        self.finish(v, exact.copied())
    }

    fn finish(&self, v: u64, exact: Option<u64>) -> Option<u64> {
        if exact.is_some() {
            return exact;
        }
        if v >= self.old_data_end && v <= self.old_total {
            return v.checked_add_signed(self.shift);
        }
        (v <= FIXED_BELOW).then_some(v)
    }
}

/// Atualiza `area` (MBR/GPT) e o GPT de reserva dentro de `trailing`.
/// Devolve avisos sobre o que não foi possível traduzir.
pub(crate) fn remap(
    area: &mut [u8],
    trailing: &mut [u8],
    m: &Mapping,
    new_total512: u64,
    x86_boot_lba: Option<u32>,
) -> Vec<String> {
    let mut warn = Vec::new();
    if area.len() < 1024 {
        return warn;
    }
    if area[510] == 0x55 && area[511] == 0xaa {
        remap_mbr(area, m, x86_boot_lba, &mut warn);
    }
    if &area[512..520] == b"EFI PART" {
        remap_gpt(area, trailing, m, new_total512, &mut warn);
    }
    warn
}

fn remap_mbr(area: &mut [u8], m: &Mapping, x86_boot_lba: Option<u32>, warn: &mut Vec<String>) {
    for i in 0..4usize {
        let at = 446 + i * 16;
        let start = u64::from(le_u32(area, at + 8));
        let count = u64::from(le_u32(area, at + 12));
        if count == 0 {
            continue;
        }
        match (m.map_start(start), m.map_end(start + count)) {
            (Some(s), Some(e)) if e > s && e <= u64::from(u32::MAX) => {
                area[at + 8..at + 12].copy_from_slice(&(s as u32).to_le_bytes());
                area[at + 12..at + 16].copy_from_slice(&((e - s) as u32).to_le_bytes());
            }
            _ => warn.push(format!(
                "partição MBR {} ({start}+{count}) não pôde ser ajustada ao novo layout",
                i + 1
            )),
        }
    }
    // O MBR do isolinux guarda o setor (de 512 B) de isolinux.bin em 432..436.
    if let Some(old) = x86_boot_lba {
        let stored = u64::from(le_u32(area, 432));
        if stored != 0 && stored == u64::from(old) * 4 && le_u32(area, 436) == 0 {
            if let Some(n) = m.map_start(stored).and_then(|n| u32::try_from(n).ok()) {
                area[432..436].copy_from_slice(&n.to_le_bytes());
            }
        }
    }
}

fn remap_gpt(
    area: &mut [u8],
    trailing: &mut [u8],
    m: &Mapping,
    new_total512: u64,
    warn: &mut Vec<String>,
) {
    let hdr = &area[SECT..2 * SECT];
    let hsize = le_u32(hdr, 12) as usize;
    let entries_lba = le_u64(hdr, 72);
    let n = le_u32(hdr, 80) as usize;
    let esz = le_u32(hdr, 84) as usize;
    let old_backup = le_u64(hdr, 32);
    let table_len = n.saturating_mul(esz);
    let table_at = usize::try_from(entries_lba)
        .ok()
        .and_then(|l| l.checked_mul(SECT));
    let Some(table_at) = table_at.filter(|&a| {
        (92..=SECT).contains(&hsize)
            && esz >= 128
            && table_len > 0
            && a.checked_add(table_len).is_some_and(|e| e <= area.len())
    }) else {
        warn.push("GPT não está inteiro na área de sistema; mantido sem ajustes".into());
        return;
    };

    // Havia um GPT de reserva no último setor da imagem antiga?
    let had_backup = trailing.len() >= SECT
        && old_backup > 0
        && &trailing[trailing.len() - SECT..trailing.len() - SECT + 8] == b"EFI PART";

    for i in 0..n {
        let e = &mut area[table_at + i * esz..table_at + (i + 1) * esz];
        if e[..16].iter().all(|&b| b == 0) {
            continue;
        }
        let (first, last) = (le_u64(e, 32), le_u64(e, 40));
        match (m.map_start(first), m.map_end(last + 1)) {
            (Some(f), Some(l)) if l > f => {
                e[32..40].copy_from_slice(&f.to_le_bytes());
                e[40..48].copy_from_slice(&(l - 1).to_le_bytes());
            }
            _ => warn.push(format!(
                "partição GPT {} ({first}..{last}) não pôde ser ajustada ao novo layout",
                i + 1
            )),
        }
    }
    let table = area[table_at..table_at + table_len].to_vec();

    let hdr = &mut area[SECT..2 * SECT];
    let (first_usable, last_usable) = (le_u64(hdr, 40), le_u64(hdr, 48));
    if let Some(f) = m.map_start(first_usable) {
        hdr[40..48].copy_from_slice(&f.to_le_bytes());
    }
    if let Some(l) = m.map_end(last_usable + 1) {
        hdr[48..56].copy_from_slice(&(l - 1).to_le_bytes());
    }
    hdr[32..40].copy_from_slice(&(new_total512 - 1).to_le_bytes());
    hdr[88..92].copy_from_slice(&crc32(&table).to_le_bytes());
    hdr[16..20].fill(0);
    let c = crc32(&hdr[..hsize]);
    hdr[16..20].copy_from_slice(&c.to_le_bytes());
    let primary = hdr[..hsize].to_vec();

    if had_backup {
        let table_sectors = table_len.div_ceil(SECT);
        let need = (table_sectors + 1) * SECT;
        if trailing.len() < need {
            warn.push("sem espaço para o GPT de reserva; ele ficou como estava".into());
            return;
        }
        let end = trailing.len();
        let table_pos = end - need;
        trailing[table_pos..table_pos + table_len].copy_from_slice(&table);
        let mut h = primary;
        let backup_entries = new_total512 - 1 - table_sectors as u64;
        h[24..32].copy_from_slice(&(new_total512 - 1).to_le_bytes());
        h[32..40].copy_from_slice(&1u64.to_le_bytes());
        h[72..80].copy_from_slice(&backup_entries.to_le_bytes());
        h[16..20].fill(0);
        let c = crc32(&h);
        h[16..20].copy_from_slice(&c.to_le_bytes());
        let hdr_at = end - SECT;
        trailing[hdr_at..hdr_at + SECT].fill(0);
        trailing[hdr_at..hdr_at + h.len()].copy_from_slice(&h);
    } else if old_backup != 0 {
        warn.push(
            "o GPT de reserva da imagem original não foi encontrado; não será recriado".into(),
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn gpt_fixture() -> (Vec<u8>, Vec<u8>) {
        // Imagem antiga: 1000 setores de 2048; dados até o setor 900; resto é o GPT de reserva.
        let (old_total, old_data_end) = (1000u64, 900u64);
        let total512 = old_total * 4;
        let mut area = vec![0u8; AREA_LEN];
        // MBR: partição 1 = disco todo, partição 2 = arquivo em 100 (400 em 512), 20 setores.
        area[510] = 0x55;
        area[511] = 0xaa;
        let part = |a: &mut [u8], i: usize, s: u32, c: u32| {
            let at = 446 + i * 16;
            a[at + 4] = 0xef;
            a[at + 8..at + 12].copy_from_slice(&s.to_le_bytes());
            a[at + 12..at + 16].copy_from_slice(&c.to_le_bytes());
        };
        part(&mut area, 0, 0, total512 as u32);
        part(&mut area, 1, 400, 20);
        // GPT: entradas no setor 2 (512), 128 entradas de 128 bytes.
        let (n, esz) = (128usize, 128usize);
        let mut table = vec![0u8; n * esz];
        table[0] = 1;
        table[32..40].copy_from_slice(&64u64.to_le_bytes());
        table[40..48].copy_from_slice(&(old_data_end * 4 - 1).to_le_bytes());
        table[esz] = 2;
        table[esz + 32..esz + 40].copy_from_slice(&400u64.to_le_bytes());
        table[esz + 40..esz + 48].copy_from_slice(&419u64.to_le_bytes());
        area[1024..1024 + table.len()].copy_from_slice(&table);
        let mut h = vec![0u8; 92];
        h[..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&1u64.to_le_bytes());
        h[32..40].copy_from_slice(&(total512 - 1).to_le_bytes());
        h[40..48].copy_from_slice(&64u64.to_le_bytes());
        h[48..56].copy_from_slice(&(total512 - 34).to_le_bytes());
        h[72..80].copy_from_slice(&2u64.to_le_bytes());
        h[80..84].copy_from_slice(&(n as u32).to_le_bytes());
        h[84..88].copy_from_slice(&(esz as u32).to_le_bytes());
        h[88..92].copy_from_slice(&crc32(&table).to_le_bytes());
        let c = crc32(&h);
        h[16..20].copy_from_slice(&c.to_le_bytes());
        area[512..512 + 92].copy_from_slice(&h);
        // Parte final: 100 setores de 2048; no último setor de 512, o cabeçalho de reserva.
        let mut trailing = vec![0u8; ((old_total - old_data_end) * 2048) as usize];
        let end = trailing.len();
        trailing[end - 512..end - 512 + 8].copy_from_slice(b"EFI PART");
        (area, trailing)
    }

    #[test]
    fn remaps_mbr_and_gpt() {
        let (mut area, mut trailing) = gpt_fixture();
        // O arquivo do setor 100 foi para o 300; os dados agora terminam em 1500.
        let m = Mapping::new(&[(100, 300, 20 * 512)], 900, 1500, 1000);
        let new_total512 = (1500 + 100) * 4;
        let w = remap(&mut area, &mut trailing, &m, new_total512, None);
        assert!(w.is_empty(), "{w:?}");
        // MBR
        assert_eq!(le_u32(&area, 446 + 8), 0);
        assert_eq!(le_u32(&area, 446 + 12), new_total512 as u32);
        assert_eq!(le_u32(&area, 446 + 16 + 8), 1200);
        assert_eq!(le_u32(&area, 446 + 16 + 12), 20);
        // GPT: entrada 1 cobre os dados até o novo fim; a 2 acompanha o arquivo.
        assert_eq!(le_u64(&area, 1024 + 40), 1500 * 4 - 1);
        assert_eq!(le_u64(&area, 1024 + 128 + 32), 1200);
        assert_eq!(le_u64(&area, 1024 + 128 + 40), 1219);
        // Cabeçalho primário consistente.
        let hdr = area[512..512 + 92].to_vec();
        let mut z = hdr.clone();
        z[16..20].fill(0);
        assert_eq!(crc32(&z), le_u32(&hdr, 16));
        assert_eq!(crc32(&area[1024..1024 + 128 * 128]), le_u32(&hdr, 88));
        assert_eq!(le_u64(&hdr, 32), new_total512 - 1);
        // Reserva no fim do novo trecho final, apontando para o primário.
        let end = trailing.len();
        let b = &trailing[end - 512..end - 512 + 92];
        assert_eq!(&b[..8], b"EFI PART");
        assert_eq!(le_u64(b, 24), new_total512 - 1);
        assert_eq!(le_u64(b, 32), 1);
        assert_eq!(le_u64(b, 72), new_total512 - 1 - 32);
        let mut bz = b.to_vec();
        bz[16..20].fill(0);
        assert_eq!(crc32(&bz), le_u32(b, 16));
        assert_eq!(
            crc32(&trailing[end - 512 - 128 * 128..end - 512]),
            le_u32(b, 88)
        );
    }

    #[test]
    fn warns_on_unknown_boundary() {
        let (mut area, mut trailing) = gpt_fixture();
        // Partição MBR 2 termina no meio dos dados, sem ponto conhecido.
        area[446 + 16 + 12..446 + 16 + 16].copy_from_slice(&33u32.to_le_bytes());
        let m = Mapping::new(&[(100, 300, 20 * 512)], 900, 1500, 1000);
        let w = remap(&mut area, &mut trailing, &m, 6400, None);
        assert!(w.iter().any(|x| x.contains("MBR 2")), "{w:?}");
    }
}
