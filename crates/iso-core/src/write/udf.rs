// SPDX-License-Identifier: GPL-3.0-or-later
//! Escrita de UDF 1.02 ("UDF bridge"): os mesmos dados do ISO9660, descritos também por
//! uma partição UDF. É o que o Windows usa para ler `install.wim` e arquivos acima de 4 GiB.
//!
//! Layout fixo (como nas ISOs da Microsoft): marcadores `BEA01`/`NSR02`/`TEA01` logo depois
//! do terminador ISO9660, sequência de descritores de volume em 32 (cópia em 48), integridade
//! em 64, âncora em 256 (e no último setor), e a partição começando em 257.

use super::layout::{Child, FlatDir, FlatFile, SECTOR};
use crate::datetime::DateTime;
use crate::error::{Error, Result};

pub(crate) const VDS_MAIN: u32 = 32;
pub(crate) const VDS_RESERVE: u32 = 48;
pub(crate) const VDS_SECTORS: u32 = 16;
pub(crate) const LVID_LBA: u32 = 64;
pub(crate) const AVDP_LBA: u32 = 256;
/// Primeiro setor da partição (e portanto do ISO9660 "de verdade" nas imagens com UDF).
pub(crate) const PART_START: u32 = 257;
/// Maior extensão de um descritor de alocação: múltiplo de 2048 abaixo de 1 GiB.
const MAX_EXTENT: u64 = 0x3FFF_F800;
const MAX_NAME_BYTES: usize = 255;
const SEC: usize = SECTOR as usize;

/// O que o plano guarda sobre o UDF de uma imagem.
pub(crate) struct UdfPlan {
    pub vrs_lba: u32,
    pub fsd_lba: u32,
    /// Segundo âncora (último setor), se houver.
    pub avdp2: Option<u32>,
    pub part_len: u32,
    pub dirs: Vec<UdfDir>,
    /// Setor do File Entry de cada arquivo (`0` para dados ocultos).
    pub file_fe: Vec<u32>,
    pub files: u32,
    pub dir_count: u32,
}

pub(crate) struct UdfDir {
    pub fe_lba: u32,
    pub data_lba: u32,
    pub data_len: u32,
    /// Filhos com o nome já codificado em OSTA: `(nome, filho)`.
    pub kids: Vec<(Vec<u8>, Child)>,
}

// ---------- codificação ----------

/// Texto OSTA ("compressed unicode"): id 8 se couber em Latin-1, senão 16 (UTF-16 BE).
pub(crate) fn osta(s: &str) -> Vec<u8> {
    if s.chars().all(|c| (c as u32) < 0x100) {
        let mut v = vec![8u8];
        v.extend(s.chars().map(|c| c as u8));
        v
    } else {
        let mut v = vec![16u8];
        v.extend(s.encode_utf16().flat_map(u16::to_be_bytes));
        v
    }
}

/// Campo `dstring` de `len` bytes: texto OSTA, zeros e, no último byte, o tamanho usado.
fn dstring(s: &str, len: usize) -> Vec<u8> {
    let mut enc = osta(s);
    if s.is_empty() {
        return vec![0; len];
    }
    let max = len - 1;
    if enc.len() > max {
        enc.truncate(max);
        if enc[0] == 16 && enc.len() % 2 == 0 {
            enc.pop(); // não corta um caractere de 16 bits no meio
        }
    }
    let used = enc.len();
    enc.resize(len, 0);
    enc[len - 1] = used as u8;
    enc
}

fn charspec() -> Vec<u8> {
    let mut v = vec![0u8; 64];
    v[1..1 + 23].copy_from_slice(b"OSTA Compressed Unicode");
    v
}

fn entity(id: &str, suffix: [u8; 8]) -> Vec<u8> {
    let mut v = vec![0u8; 32];
    v[1..1 + id.len()].copy_from_slice(id.as_bytes());
    v[24..32].copy_from_slice(&suffix);
    v
}

/// Sufixo de identificador de implementação: revisão UDF 1.02, SO "Unix".
fn impl_suffix() -> [u8; 8] {
    [0x02, 0x01, 4, 0, 0, 0, 0, 0]
}

fn domain() -> Vec<u8> {
    entity("*OSTA UDF Compliant", [0x02, 0x01, 0, 0, 0, 0, 0, 0])
}

fn implementation() -> Vec<u8> {
    entity("*SuperISO", impl_suffix())
}

fn timestamp(t: DateTime) -> [u8; 12] {
    let mut b = [0u8; 12];
    let tz = (t.tz_offset_minutes as u16) & 0x0fff;
    b[..2].copy_from_slice(&(0x1000 | tz).to_le_bytes());
    b[2..4].copy_from_slice(&t.year.to_le_bytes());
    b[4] = t.month;
    b[5] = t.day;
    b[6] = t.hour;
    b[7] = t.minute;
    b[8] = t.second;
    b
}

fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Preenche o Descriptor Tag (ECMA-167 3/7.2): `d[16..16+body]` já está pronto.
fn tag(d: &mut [u8], id: u16, location: u32, body: usize) {
    d[0..2].copy_from_slice(&id.to_le_bytes());
    d[2..4].copy_from_slice(&2u16.to_le_bytes());
    d[5] = 0;
    d[6..8].copy_from_slice(&0u16.to_le_bytes());
    let crc = crc16(&d[16..16 + body]);
    d[8..10].copy_from_slice(&crc.to_le_bytes());
    d[10..12].copy_from_slice(&(body as u16).to_le_bytes());
    d[12..16].copy_from_slice(&location.to_le_bytes());
    d[4] = 0;
    d[4] = d[..16].iter().fold(0u8, |a, &x| a.wrapping_add(x));
}

fn put(d: &mut [u8], at: usize, data: &[u8]) {
    d[at..at + data.len()].copy_from_slice(data);
}

fn le32(d: &mut [u8], at: usize, v: u32) {
    d[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn long_ad(len: u32, lbn: u32, unique: u32) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&len.to_le_bytes());
    b[4..8].copy_from_slice(&lbn.to_le_bytes());
    // partição 0; uso da implementação: flags (2) + identificador único (4).
    b[12..16].copy_from_slice(&unique.to_le_bytes());
    b
}

// ---------- planejamento ----------

/// Tamanho em bytes de um File Identifier Descriptor com nome de `name_len` bytes.
fn fid_len(name_len: usize) -> usize {
    (38 + name_len + 3) & !3
}

/// Calcula o conteúdo (nomes) e o tamanho dos diretórios UDF. Os endereços vêm depois.
pub(crate) fn plan_dirs(dirs: &[FlatDir], files: &[FlatFile]) -> Result<Vec<UdfDir>> {
    let mut out = Vec::with_capacity(dirs.len());
    for d in dirs {
        let mut kids = Vec::with_capacity(d.children.len());
        let mut len = fid_len(0); // entrada do diretório pai
        for (name, child) in &d.children {
            if matches!(child, Child::File(f) if files[*f].attrs.symlink.is_some()) {
                continue; // links simbólicos só existem no Rock Ridge
            }
            let enc = osta(name);
            if enc.len() > MAX_NAME_BYTES {
                return Err(Error::Unsupported(format!(
                    "{name:?}: nome grande demais para o UDF (máximo de {MAX_NAME_BYTES} bytes)"
                )));
            }
            len += fid_len(enc.len());
            kids.push((enc, *child));
        }
        out.push(UdfDir {
            fe_lba: 0,
            data_lba: 0,
            data_len: u32::try_from(len)
                .map_err(|_| Error::Unsupported("diretório UDF grande demais".into()))?,
            kids,
        });
    }
    Ok(out)
}

pub(crate) fn dir_sectors(d: &UdfDir) -> u32 {
    d.data_len.div_ceil(SECTOR as u32).max(1)
}

// ---------- descritores de volume ----------

pub(crate) struct VolumeParams<'a> {
    pub label: &'a str,
    pub time: DateTime,
    pub part_len: u32,
    pub fsd_lbn: u32,
    pub files: u32,
    pub dirs: u32,
    pub next_unique: u32,
    pub total_sectors: u32,
}

fn sector() -> Vec<u8> {
    vec![0u8; SEC]
}

fn vds(p: &VolumeParams<'_>, base_seq: u32, loc: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(VDS_SECTORS as usize * SEC);
    let set_id = format!(
        "{:016X}SUPERISO",
        u64::from(p.total_sectors) ^ 0x5355_5045_5249_534f
    );

    // Primary Volume Descriptor
    let mut d = sector();
    le32(&mut d, 16, base_seq);
    le32(&mut d, 20, 0);
    put(&mut d, 24, &dstring(p.label, 32));
    d[56..58].copy_from_slice(&1u16.to_le_bytes());
    d[58..60].copy_from_slice(&1u16.to_le_bytes());
    d[60..62].copy_from_slice(&2u16.to_le_bytes());
    d[62..64].copy_from_slice(&3u16.to_le_bytes());
    le32(&mut d, 64, 1);
    le32(&mut d, 68, 1);
    put(&mut d, 72, &dstring(&set_id, 128));
    put(&mut d, 200, &charspec());
    put(&mut d, 264, &charspec());
    put(&mut d, 344, &implementation());
    put(&mut d, 376, &timestamp(p.time));
    put(&mut d, 388, &implementation());
    tag(&mut d, 1, loc, 496);
    out.extend(d);

    // Implementation Use Volume Descriptor
    let mut d = sector();
    le32(&mut d, 16, base_seq + 1);
    put(&mut d, 20, &entity("*UDF LV Info", impl_suffix()));
    put(&mut d, 52, &charspec());
    put(&mut d, 116, &dstring(p.label, 128));
    put(&mut d, 352, &implementation());
    tag(&mut d, 4, loc + 1, 496);
    out.extend(d);

    // Partition Descriptor
    let mut d = sector();
    le32(&mut d, 16, base_seq + 2);
    d[20..22].copy_from_slice(&1u16.to_le_bytes());
    d[22..24].copy_from_slice(&0u16.to_le_bytes());
    put(&mut d, 24, &entity("+NSR02", [0; 8]));
    le32(&mut d, 184, 1); // somente leitura
    le32(&mut d, 188, PART_START);
    le32(&mut d, 192, p.part_len);
    put(&mut d, 196, &implementation());
    tag(&mut d, 5, loc + 2, 496);
    out.extend(d);

    // Logical Volume Descriptor
    let mut d = sector();
    le32(&mut d, 16, base_seq + 3);
    put(&mut d, 20, &charspec());
    put(&mut d, 84, &dstring(p.label, 128));
    le32(&mut d, 212, SECTOR as u32);
    put(&mut d, 216, &domain());
    put(&mut d, 248, &long_ad(SECTOR as u32, p.fsd_lbn, 0));
    le32(&mut d, 264, 6);
    le32(&mut d, 268, 1);
    put(&mut d, 272, &implementation());
    le32(&mut d, 432, 2 * SECTOR as u32);
    le32(&mut d, 436, LVID_LBA);
    // Mapa de partição tipo 1: volume 1, partição 0.
    put(&mut d, 440, &[1, 6, 1, 0, 0, 0]);
    tag(&mut d, 6, loc + 3, 430);
    out.extend(d);

    // Unallocated Space Descriptor
    let mut d = sector();
    le32(&mut d, 16, base_seq + 4);
    tag(&mut d, 7, loc + 4, 8);
    out.extend(d);

    // Terminating Descriptor
    let mut d = sector();
    tag(&mut d, 8, loc + 5, 496);
    out.extend(d);

    out.resize(VDS_SECTORS as usize * SEC, 0);
    out
}

/// Sequência principal e cópia de reserva (setores 32..64).
pub(crate) fn volume_descriptors(p: &VolumeParams<'_>) -> Vec<u8> {
    let mut v = vds(p, 0, VDS_MAIN);
    v.extend(vds(p, 0, VDS_RESERVE));
    v
}

/// Integridade lógica (setor 64) e seu terminador (65).
pub(crate) fn integrity(p: &VolumeParams<'_>) -> Vec<u8> {
    let mut d = sector();
    put(&mut d, 16, &timestamp(p.time));
    le32(&mut d, 28, 1); // fechado
    d[40..48].copy_from_slice(&u64::from(p.next_unique).to_le_bytes());
    le32(&mut d, 72, 1);
    le32(&mut d, 76, 46);
    le32(&mut d, 80, 0); // espaço livre
    le32(&mut d, 84, p.part_len); // tamanho da partição
    put(&mut d, 88, &implementation());
    le32(&mut d, 120, p.files);
    le32(&mut d, 124, p.dirs);
    d[128..130].copy_from_slice(&0x0102u16.to_le_bytes());
    d[130..132].copy_from_slice(&0x0102u16.to_le_bytes());
    d[132..134].copy_from_slice(&0x0102u16.to_le_bytes());
    tag(&mut d, 9, LVID_LBA, 118);
    let mut t = sector();
    tag(&mut t, 8, LVID_LBA + 1, 496);
    d.extend(t);
    d
}

/// Anchor Volume Descriptor Pointer em `at`.
pub(crate) fn anchor(at: u32) -> Vec<u8> {
    let mut d = sector();
    le32(&mut d, 16, VDS_SECTORS * SECTOR as u32);
    le32(&mut d, 20, VDS_MAIN);
    le32(&mut d, 24, VDS_SECTORS * SECTOR as u32);
    le32(&mut d, 28, VDS_RESERVE);
    tag(&mut d, 2, at, 496);
    d
}

/// Marcadores `BEA01`, `NSR02` e `TEA01` (um setor cada).
pub(crate) fn vrs() -> Vec<u8> {
    let mut v = Vec::with_capacity(3 * SEC);
    for id in [b"BEA01", b"NSR02", b"TEA01"] {
        let mut d = sector();
        d[1..6].copy_from_slice(id);
        d[6] = 1;
        v.extend(d);
    }
    v
}

// ---------- árvore de arquivos ----------

/// File Set Descriptor (LBN `fsd`) e o terminador que o segue.
pub(crate) fn file_set(p: &VolumeParams<'_>, root_fe_lbn: u32) -> Vec<u8> {
    let mut d = sector();
    put(&mut d, 16, &timestamp(p.time));
    d[28..30].copy_from_slice(&3u16.to_le_bytes());
    d[30..32].copy_from_slice(&3u16.to_le_bytes());
    le32(&mut d, 32, 1);
    le32(&mut d, 36, 1);
    put(&mut d, 48, &charspec());
    put(&mut d, 112, &dstring(p.label, 128));
    put(&mut d, 240, &charspec());
    put(&mut d, 304, &dstring(p.label, 32));
    put(&mut d, 400, &long_ad(SECTOR as u32, root_fe_lbn, 0));
    put(&mut d, 416, &domain());
    tag(&mut d, 256, p.fsd_lbn, 496);
    let mut t = sector();
    tag(&mut t, 8, p.fsd_lbn + 1, 496);
    d.extend(t);
    d
}

/// Permissões UDF a partir de um modo Unix (ou o padrão: leitura e execução para todos).
pub(crate) fn permissions(mode: Option<u32>) -> u32 {
    let class = |m: u32, delete: bool| {
        let mut p = 0;
        if m & 4 != 0 {
            p |= 4; // leitura
        }
        if m & 2 != 0 {
            p |= 2 | 0x10; // escrita (+ excluir)
        }
        if m & 1 != 0 {
            p |= 1; // execução
        }
        if delete {
            p |= 8; // alterar atributos
        }
        p
    };
    let m = mode.unwrap_or(0o555);
    class(m, false) | class(m >> 3, false) << 5 | class(m >> 6, m & 0o200 != 0) << 10
}

pub(crate) struct FileEntry<'a> {
    pub lbn: u32,
    pub parent_lbn: u32,
    pub is_dir: bool,
    pub unique: u32,
    pub links: u16,
    pub size: u64,
    pub mtime: DateTime,
    pub atime: DateTime,
    pub perms: u32,
    /// `(tamanho, setor lógico)` das extensões de dados.
    pub extents: &'a [(u32, u32)],
}

/// File Entry (tag 261) com descritores de alocação curtos.
pub(crate) fn file_entry(e: &FileEntry<'_>) -> Result<Vec<u8>> {
    let mut d = sector();
    // ICB tag (16..36)
    d[20..22].copy_from_slice(&4u16.to_le_bytes()); // estratégia 4
    d[24..26].copy_from_slice(&1u16.to_le_bytes()); // no máximo uma entrada
    d[27] = if e.is_dir { 4 } else { 5 };
    d[28..32].copy_from_slice(&e.parent_lbn.to_le_bytes());
    // flags (34..36) = 0: descritores de alocação curtos
    le32(&mut d, 36, 0xFFFF_FFFF);
    le32(&mut d, 40, 0xFFFF_FFFF);
    le32(&mut d, 44, e.perms);
    d[48..50].copy_from_slice(&e.links.to_le_bytes());
    d[56..64].copy_from_slice(&e.size.to_le_bytes());
    let blocks = if e.is_dir {
        e.size.div_ceil(SECTOR)
    } else {
        e.extents
            .iter()
            .map(|x| u64::from(x.0).div_ceil(SECTOR))
            .sum()
    };
    d[64..72].copy_from_slice(&blocks.to_le_bytes());
    put(&mut d, 72, &timestamp(e.atime));
    put(&mut d, 84, &timestamp(e.mtime));
    put(&mut d, 96, &timestamp(e.mtime));
    le32(&mut d, 108, 1);
    put(&mut d, 128, &implementation());
    d[160..168].copy_from_slice(&u64::from(e.unique).to_le_bytes());
    let ads = e.extents.len() * 8;
    if 176 + ads > SEC {
        return Err(Error::Unsupported(
            "arquivo fragmentado demais para um File Entry UDF".into(),
        ));
    }
    le32(&mut d, 172, ads as u32);
    for (i, &(len, lbn)) in e.extents.iter().enumerate() {
        le32(&mut d, 176 + i * 8, len);
        le32(&mut d, 180 + i * 8, lbn);
    }
    tag(&mut d, 261, e.lbn, 160 + ads);
    Ok(d)
}

/// Extensões `(tamanho, setor lógico)` de um arquivo cujos dados começam em `lbn`.
pub(crate) fn file_extents(size: u64, lbn: u32) -> Vec<(u32, u32)> {
    let mut v = Vec::new();
    let mut left = size;
    let mut at = lbn;
    while left > 0 {
        let n = left.min(MAX_EXTENT);
        v.push((n as u32, at));
        at += (n / SECTOR) as u32;
        left -= n;
    }
    v
}

/// Conteúdo de um diretório: o pai e cada filho, como File Identifier Descriptors.
pub(crate) fn dir_data(
    d: &UdfDir,
    self_lbn: u32,
    parent_fe_lbn: u32,
    child_fe: impl Fn(Child) -> (u32, u32),
) -> Vec<u8> {
    let mut out = Vec::with_capacity(d.data_len as usize);
    let fid = |chars: u8, name: &[u8], icb_lbn: u32, unique: u32, out: &mut Vec<u8>| {
        let len = fid_len(name.len());
        let start = out.len();
        out.resize(start + len, 0);
        let b = &mut out[start..];
        b[16..18].copy_from_slice(&1u16.to_le_bytes());
        b[18] = chars;
        b[19] = name.len() as u8;
        b[20..36].copy_from_slice(&long_ad(SECTOR as u32, icb_lbn, unique));
        b[38..38 + name.len()].copy_from_slice(name);
        // O tag de um FID leva o setor lógico onde ele começa.
        let loc = self_lbn + (start / SEC) as u32;
        tag(b, 257, loc, len - 16);
    };
    fid(0x0a, &[], parent_fe_lbn, 0, &mut out);
    for (name, child) in &d.kids {
        let (lbn, unique) = child_fe(*child);
        let chars = if matches!(child, Child::Dir(_)) {
            0x02
        } else {
            0
        };
        fid(chars, name, lbn, unique, &mut out);
    }
    out
}
