// SPDX-License-Identifier: GPL-3.0-or-later
//! Serialização: descritores, tabelas de caminhos, diretórios, catálogo e dados.

use super::layout::{Child, MAX_EXTENT, NsKind, NsPlan, Plan, SECTOR, place, record_len};
use super::tree::{HOLE, Source};
use super::udf;
use crate::error::{Error, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

const COPY_BUF: usize = 1 << 20;

/// Escritor que conta os bytes e reporta progresso.
struct Out<'a, W> {
    inner: W,
    pos: u64,
    total: u64,
    progress: &'a mut dyn FnMut(u64, u64) -> bool,
}

impl<W: Write> Out<'_, W> {
    fn put(&mut self, data: &[u8]) -> Result<()> {
        self.inner.write_all(data)?;
        self.pos += data.len() as u64;
        Ok(())
    }

    fn tick(&mut self) -> Result<()> {
        if (self.progress)(self.pos, self.total) {
            Ok(())
        } else {
            Err(Error::Cancelled)
        }
    }

    fn zeros(&mut self, mut n: u64) -> Result<()> {
        const Z: [u8; 8192] = [0; 8192];
        while n > 0 {
            let k = n.min(Z.len() as u64) as usize;
            self.put(&Z[..k])?;
            n -= k as u64;
        }
        Ok(())
    }

    fn pad_to_sector(&mut self) -> Result<()> {
        self.zeros((SECTOR - self.pos % SECTOR) % SECTOR)
    }

    /// Garante que a escrita está no setor planejado.
    fn expect_sector(&self, lba: u32, what: &str) -> Result<()> {
        if self.pos == u64::from(lba) * SECTOR {
            Ok(())
        } else {
            Err(Error::Corrupt(format!(
                "erro interno de layout em {what}: posição {} != setor {lba}",
                self.pos
            )))
        }
    }
}

// ---------- campos binários ----------

fn both32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
    b[off + 4..off + 8].copy_from_slice(&v.to_be_bytes());
}

fn both16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
    b[off + 2..off + 4].copy_from_slice(&v.to_be_bytes());
}

/// Campo de texto ASCII preenchido com espaços; caracteres inválidos viram `_`.
fn put_text(b: &mut [u8], off: usize, len: usize, s: &str) {
    b[off..off + len].fill(b' ');
    for (i, c) in s.chars().take(len).enumerate() {
        b[off + i] = if (' '..='~').contains(&c) {
            c as u8
        } else {
            b'_'
        };
    }
}

/// Campo UCS-2 (Joliet) preenchido com espaços.
fn put_ucs2(b: &mut [u8], off: usize, len: usize, s: &str) {
    for i in 0..len / 2 {
        b[off + 2 * i..off + 2 * i + 2].copy_from_slice(&0x0020u16.to_be_bytes());
    }
    let mut at = 0;
    for u in s.encode_utf16() {
        if at + 2 > len {
            break;
        }
        b[off + at..off + at + 2].copy_from_slice(&u.to_be_bytes());
        at += 2;
    }
}

/// Identificador de volume: letras maiúsculas, dígitos e `_`.
fn volume_ident(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn dir_record(extent: u32, len: u32, date: [u8; 7], flags: u8, ident: &[u8], su: &[u8]) -> Vec<u8> {
    let l = record_len(ident.len()) + su.len();
    let mut r = vec![0u8; l];
    r[0] = l as u8;
    both32(&mut r, 2, extent);
    both32(&mut r, 10, len);
    r[18..25].copy_from_slice(&date);
    r[25] = flags;
    both16(&mut r, 28, 1);
    r[32] = ident.len() as u8;
    r[33..33 + ident.len()].copy_from_slice(ident);
    let at = record_len(ident.len());
    r[at..at + su.len()].copy_from_slice(su);
    r
}

// ---------- descritores ----------

fn volume_descriptor(plan: &Plan, ns: &NsPlan) -> Vec<u8> {
    let joliet = ns.kind == NsKind::Joliet;
    let o = &plan.options;
    let mut d = vec![0u8; SECTOR as usize];
    d[0] = if joliet { 2 } else { 1 };
    d[1..6].copy_from_slice(b"CD001");
    d[6] = 1;
    let text = |d: &mut [u8], off: usize, len: usize, s: &str| {
        if joliet {
            put_ucs2(d, off, len, s)
        } else {
            put_text(d, off, len, s)
        }
    };
    let vol = if joliet {
        o.volume_id.clone()
    } else {
        volume_ident(&o.volume_id)
    };
    text(&mut d, 8, 32, &o.system_id);
    text(&mut d, 40, 32, &vol);
    both32(&mut d, 80, plan.total_sectors);
    if joliet {
        d[88..91].copy_from_slice(b"%/E");
    }
    both16(&mut d, 120, 1);
    both16(&mut d, 124, 1);
    both16(&mut d, 128, SECTOR as u16);
    both32(&mut d, 132, ns.pt_size);
    d[140..144].copy_from_slice(&ns.pt_l_lba.to_le_bytes());
    d[148..152].copy_from_slice(&ns.pt_m_lba.to_be_bytes());
    let root = dir_record(
        ns.dir_lba[0],
        ns.dir_size[0],
        plan.dirs[0].mtime.to_record(),
        2,
        &[0],
        &[],
    );
    d[156..156 + root.len()].copy_from_slice(&root);
    text(&mut d, 190, 128, "");
    text(&mut d, 318, 128, &o.publisher_id);
    text(&mut d, 446, 128, &o.preparer_id);
    text(&mut d, 574, 128, &o.application_id);
    text(&mut d, 702, 37, "");
    text(&mut d, 739, 37, "");
    text(&mut d, 776, 37, "");
    let created = plan.timestamp.to_volume();
    let unset = {
        let mut u = [b'0'; 17];
        u[16] = 0;
        u
    };
    d[813..830].copy_from_slice(&created);
    d[830..847].copy_from_slice(&created);
    d[847..864].copy_from_slice(&unset);
    d[864..881].copy_from_slice(&created);
    d[881] = 1;
    d
}

fn boot_record(catalog_lba: u32) -> Vec<u8> {
    let mut d = vec![0u8; SECTOR as usize];
    d[1..6].copy_from_slice(b"CD001");
    d[6] = 1;
    d[7..7 + 23].copy_from_slice(b"EL TORITO SPECIFICATION");
    d[71..75].copy_from_slice(&catalog_lba.to_le_bytes());
    d
}

fn terminator() -> Vec<u8> {
    let mut d = vec![0u8; SECTOR as usize];
    d[0] = 255;
    d[1..6].copy_from_slice(b"CD001");
    d[6] = 1;
    d
}

// ---------- tabelas de caminhos e diretórios ----------

fn path_table(plan: &Plan, ns: &NsPlan, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(ns.pt_size as usize);
    for &d in &ns.path_order {
        let ident = &ns.dir_ident[d];
        let parent = if d == 0 {
            1
        } else {
            ns.path_num[plan.dirs[d].parent]
        };
        out.push(ident.len() as u8);
        out.push(0);
        let (extent, parent) = if big_endian {
            (ns.dir_lba[d].to_be_bytes(), parent.to_be_bytes())
        } else {
            (ns.dir_lba[d].to_le_bytes(), parent.to_le_bytes())
        };
        out.extend_from_slice(&extent);
        out.extend_from_slice(&parent);
        out.extend_from_slice(ident);
        if ident.len() % 2 == 1 {
            out.push(0);
        }
    }
    out
}

fn directory_bytes(plan: &Plan, ns: &NsPlan, dir: usize) -> Vec<u8> {
    let mut buf = vec![0u8; ns.dir_size[dir] as usize];
    let mut pos = 0usize;
    let mut push = |rec: &[u8]| {
        pos = place(pos, rec.len());
        buf[pos..pos + rec.len()].copy_from_slice(rec);
        pos += rec.len();
    };
    let parent = plan.dirs[dir].parent;
    push(&dir_record(
        ns.dir_lba[dir],
        ns.dir_size[dir],
        plan.dirs[dir].mtime.to_record(),
        2,
        &[0],
        &ns.dot_su[dir].bytes(plan.ce_lba),
    ));
    push(&dir_record(
        ns.dir_lba[parent],
        ns.dir_size[parent],
        plan.dirs[parent].mtime.to_record(),
        2,
        &[1],
        &ns.dotdot_su[dir].bytes(plan.ce_lba),
    ));
    for e in &ns.entries[dir] {
        match e.child {
            Child::Dir(c) => {
                push(&dir_record(
                    ns.dir_lba[c],
                    ns.dir_size[c],
                    plan.dirs[c].mtime.to_record(),
                    2,
                    &e.ident,
                    &e.su.bytes(plan.ce_lba),
                ));
            }
            Child::File(f) => {
                let file = &plan.files[f];
                let date = file.mtime.to_record();
                let count = file.extent_count();
                for k in 0..count {
                    let start = k * MAX_EXTENT;
                    let len = (file.size - start).min(MAX_EXTENT) as u32;
                    let lba = file.lba + (k * (MAX_EXTENT / SECTOR)) as u32;
                    let flags = if k + 1 < count { 0x80 } else { 0 };
                    push(&dir_record(
                        lba,
                        len,
                        date,
                        flags,
                        &e.ident,
                        &e.su.bytes(plan.ce_lba),
                    ));
                }
            }
        }
    }
    buf
}

// ---------- catálogo El Torito ----------

fn boot_catalog(plan: &Plan) -> Vec<u8> {
    let mut c = vec![0u8; SECTOR as usize];
    let entry = |c: &mut [u8], at: usize, e: &super::layout::BootEntryPlan| {
        c[at] = 0x88;
        c[at + 6..at + 8].copy_from_slice(&e.sector_count.to_le_bytes());
        c[at + 8..at + 12].copy_from_slice(&plan.files[e.file].lba.to_le_bytes());
    };
    // Validation entry.
    c[0] = 1;
    c[1] = plan.boot[0].platform_id;
    c[4..12].copy_from_slice(b"SUPERISO");
    c[30] = 0x55;
    c[31] = 0xaa;
    let sum = c[..32].chunks_exact(2).fold(0u16, |a, w| {
        a.wrapping_add(u16::from_le_bytes([w[0], w[1]]))
    });
    c[28..30].copy_from_slice(&0u16.wrapping_sub(sum).to_le_bytes());
    // Entrada padrão e uma seção para cada imagem adicional.
    entry(&mut c, 32, &plan.boot[0]);
    let mut at = 64;
    let last = plan.boot.len() - 1;
    for (i, e) in plan.boot.iter().enumerate().skip(1) {
        if at + 64 > c.len() {
            break;
        }
        c[at] = if i == last { 0x91 } else { 0x90 };
        c[at + 1] = e.platform_id;
        c[at + 2..at + 4].copy_from_slice(&1u16.to_le_bytes());
        entry(&mut c, at + 32, e);
        at += 64;
    }
    c
}

// ---------- dados dos arquivos ----------

fn read_all(src: &Source, size: u64, label: &str) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    match src {
        Source::Path(p) => {
            File::open(p)?.take(size).read_to_end(&mut data)?;
        }
        Source::Memory(m) => data.extend_from_slice(m),
        Source::Zeros(n) => data.resize(*n as usize, 0),
        Source::Image { path, ranges } => {
            let mut f = File::open(path)?;
            for &(off, len) in ranges.iter() {
                if off == HOLE {
                    data.resize(data.len() + len as usize, 0);
                } else {
                    f.seek(SeekFrom::Start(off))?;
                    let before = data.len();
                    (&mut f).take(len).read_to_end(&mut data)?;
                    if (data.len() - before) as u64 != len {
                        return Err(Error::SourceChanged(label.to_string()));
                    }
                }
            }
        }
    }
    if data.len() as u64 != size {
        return Err(Error::SourceChanged(label.to_string()));
    }
    Ok(data)
}

/// Patch da "boot info table" do isolinux (bytes 8..64 do arquivo de boot).
fn patch_boot_info_table(data: &mut [u8], pvd_lba: u32, file_lba: u32) {
    let checksum = data[64..].chunks(4).fold(0u32, |a, w| {
        let mut b = [0u8; 4];
        b[..w.len()].copy_from_slice(w);
        a.wrapping_add(u32::from_le_bytes(b))
    });
    data[8..12].copy_from_slice(&pvd_lba.to_le_bytes());
    data[12..16].copy_from_slice(&file_lba.to_le_bytes());
    let len = data.len() as u32;
    data[16..20].copy_from_slice(&len.to_le_bytes());
    data[20..24].copy_from_slice(&checksum.to_le_bytes());
    data[24..64].fill(0);
}

fn write_file_data<W: Write>(
    out: &mut Out<'_, W>,
    plan: &Plan,
    idx: usize,
    buf: &mut [u8],
) -> Result<()> {
    let f = &plan.files[idx];
    if f.size == 0 || f.alias_of.is_some() {
        return Ok(());
    }
    out.expect_sector(f.lba, &f.path)?;
    if f.boot_info_table || f.grub2_info {
        let mut data = read_all(&f.source, f.size, &f.path)?;
        if f.boot_info_table {
            patch_boot_info_table(&mut data, plan.pvd_lba, f.lba);
        }
        if f.grub2_info {
            let sector512 = u64::from(f.lba) * 4;
            data[0x1b0..0x1b8].copy_from_slice(&sector512.to_le_bytes());
        }
        out.put(&data)?;
    } else {
        match &f.source {
            Source::Memory(m) => {
                if m.len() as u64 != f.size {
                    return Err(Error::SourceChanged(f.path.clone()));
                }
                for chunk in m.chunks(COPY_BUF) {
                    out.put(chunk)?;
                    out.tick()?;
                }
            }
            Source::Zeros(n) => {
                let mut left = *n;
                while left > 0 {
                    let k = left.min(COPY_BUF as u64);
                    out.zeros(k)?;
                    left -= k;
                    out.tick()?;
                }
            }
            Source::Image { path, ranges } => {
                let mut file = File::open(path)?;
                let changed = || Error::SourceChanged(path.display().to_string());
                let file_len = file.metadata()?.len();
                for &(off, len) in ranges.iter() {
                    if off == HOLE {
                        let mut left = len;
                        while left > 0 {
                            let k = left.min(COPY_BUF as u64);
                            out.zeros(k)?;
                            left -= k;
                            out.tick()?;
                        }
                        continue;
                    }
                    if off.checked_add(len).is_none_or(|end| end > file_len) {
                        return Err(changed());
                    }
                    file.seek(SeekFrom::Start(off))?;
                    let mut left = len;
                    while left > 0 {
                        let want = left.min(buf.len() as u64) as usize;
                        let n = file.read(&mut buf[..want])?;
                        if n == 0 {
                            return Err(changed());
                        }
                        out.put(&buf[..n])?;
                        left -= n as u64;
                        out.tick()?;
                    }
                }
            }
            Source::Path(p) => {
                let mut file = File::open(p)?;
                if file.metadata()?.len() != f.size {
                    return Err(Error::SourceChanged(p.display().to_string()));
                }
                let mut left = f.size;
                while left > 0 {
                    let want = left.min(buf.len() as u64) as usize;
                    let n = file.read(&mut buf[..want])?;
                    if n == 0 {
                        return Err(Error::SourceChanged(p.display().to_string()));
                    }
                    out.put(&buf[..n])?;
                    left -= n as u64;
                    out.tick()?;
                }
            }
        }
    }
    out.pad_to_sector()
}

/// Grava a imagem completa, de forma sequencial.
pub(crate) fn write_image<W: Write>(
    plan: &Plan,
    out: W,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<()> {
    let mut out = Out {
        inner: out,
        pos: 0,
        total: plan.total_bytes(),
        progress,
    };
    out.tick()?;

    // Área de sistema (16 setores): zeros ou o MBR/GPT fornecido.
    let area = plan.options.system_area.as_deref().unwrap_or(&[]);
    if area.len() > 16 * SECTOR as usize {
        return Err(Error::InvalidName("a área de sistema excede 32 KiB".into()));
    }
    out.put(area)?;
    out.zeros(16 * SECTOR - area.len() as u64)?;

    out.expect_sector(plan.pvd_lba, "descritor primário")?;
    out.put(&volume_descriptor(plan, &plan.primary))?;
    if let (Some(lba), Some(cat)) = (plan.boot_record_lba, plan.catalog_lba) {
        out.expect_sector(lba, "boot record")?;
        out.put(&boot_record(cat))?;
    }
    if let (Some(lba), Some(j)) = (plan.svd_lba, &plan.joliet) {
        out.expect_sector(lba, "descritor Joliet")?;
        out.put(&volume_descriptor(plan, j))?;
    }
    out.expect_sector(plan.terminator_lba, "terminador")?;
    out.put(&terminator())?;
    if let Some(u) = &plan.udf {
        write_udf_fixed(&mut out, plan, u)?;
    }

    for ns in plan.namespaces() {
        for (lba, big) in [(ns.pt_l_lba, false), (ns.pt_m_lba, true)] {
            out.expect_sector(lba, "tabela de caminhos")?;
            out.put(&path_table(plan, ns, big))?;
            out.pad_to_sector()?;
        }
    }
    for ns in plan.namespaces() {
        for d in 0..plan.dirs.len() {
            out.expect_sector(ns.dir_lba[d], "diretório")?;
            out.put(&directory_bytes(plan, ns, d))?;
        }
    }
    out.expect_sector(plan.ce_lba, "continuações Rock Ridge")?;
    out.put(&plan.ce_data)?;
    out.pad_to_sector()?;
    if let Some(lba) = plan.catalog_lba {
        out.expect_sector(lba, "catálogo de boot")?;
        out.put(&boot_catalog(plan))?;
    }
    if let Some(u) = &plan.udf {
        write_udf_tree(&mut out, plan, u)?;
    }
    out.tick()?;

    let mut buf = vec![0u8; COPY_BUF];
    for idx in 0..plan.files.len() {
        write_file_data(&mut out, plan, idx, &mut buf)?;
    }
    out.expect_sector(plan.data_end, "fim dos dados")?;
    out.put(&plan.options.trailing)?;
    out.pad_to_sector()?;
    if let Some(at) = plan.udf.as_ref().and_then(|u| u.avdp2) {
        out.expect_sector(at, "âncora UDF final")?;
        out.put(&udf::anchor(at))?;
    }
    out.expect_sector(plan.total_sectors, "fim da imagem")?;
    out.inner.flush()?;
    out.tick()
}

fn volume_params<'a>(plan: &'a Plan, u: &udf::UdfPlan) -> udf::VolumeParams<'a> {
    udf::VolumeParams {
        label: &plan.options.volume_id,
        time: plan.timestamp,
        part_len: u.part_len,
        fsd_lbn: u.fsd_lba - udf::PART_START,
        files: u.files,
        dirs: u.dir_count,
        next_unique: 16 + u.dir_count + u.files,
        total_sectors: plan.total_sectors,
    }
}

/// Marcadores, sequência de descritores, integridade e âncora (setores 19..257).
fn write_udf_fixed<W: Write>(out: &mut Out<'_, W>, plan: &Plan, u: &udf::UdfPlan) -> Result<()> {
    let p = volume_params(plan, u);
    out.expect_sector(u.vrs_lba, "marcadores UDF")?;
    out.put(&udf::vrs())?;
    out.zeros((u64::from(udf::VDS_MAIN) * SECTOR) - out.pos)?;
    out.put(&udf::volume_descriptors(&p))?;
    out.expect_sector(udf::LVID_LBA, "integridade UDF")?;
    out.put(&udf::integrity(&p))?;
    out.zeros((u64::from(udf::AVDP_LBA) * SECTOR) - out.pos)?;
    out.put(&udf::anchor(udf::AVDP_LBA))?;
    out.expect_sector(udf::PART_START, "início da partição UDF")
}

/// File Set, diretórios e File Entries dos arquivos.
fn write_udf_tree<W: Write>(out: &mut Out<'_, W>, plan: &Plan, u: &udf::UdfPlan) -> Result<()> {
    let p = volume_params(plan, u);
    let part = udf::PART_START;
    let ndirs = u.dir_count;
    let unique_dir = |c: usize| if c == 0 { 0 } else { 16 + c as u32 };
    let unique_file = |f: usize| 16 + ndirs + f as u32;
    let root_fe = u.dirs[0].fe_lba - part;

    out.expect_sector(u.fsd_lba, "File Set UDF")?;
    out.put(&udf::file_set(&p, root_fe))?;

    let subdirs = |d: &udf::UdfDir| {
        d.kids
            .iter()
            .filter(|(_, c)| matches!(c, Child::Dir(_)))
            .count() as u16
    };
    for (i, d) in u.dirs.iter().enumerate() {
        let parent = plan.dirs[i].parent;
        let parent_fe = u.dirs[parent].fe_lba - part;
        out.expect_sector(d.fe_lba, "diretório UDF")?;
        let attrs = &plan.dirs[i].attrs;
        let extents = [(d.data_len, d.data_lba - part)];
        out.put(&udf::file_entry(&udf::FileEntry {
            lbn: d.fe_lba - part,
            parent_lbn: parent_fe,
            is_dir: true,
            unique: unique_dir(i),
            links: 1 + subdirs(d),
            size: u64::from(d.data_len),
            mtime: plan.dirs[i].mtime,
            atime: attrs.atime.unwrap_or(plan.dirs[i].mtime),
            perms: udf::permissions(attrs.mode),
            extents: &extents,
        })?)?;
        let data = udf::dir_data(d, d.data_lba - part, parent_fe, |c| match c {
            Child::Dir(c) => (u.dirs[c].fe_lba - part, unique_dir(c)),
            Child::File(f) => (u.file_fe[f] - part, unique_file(f)),
        });
        out.put(&data)?;
        out.pad_to_sector()?;
    }
    let mut file_parent = vec![0usize; plan.files.len()];
    for (d, dir) in plan.dirs.iter().enumerate() {
        for (_, c) in &dir.children {
            if let Child::File(f) = c {
                file_parent[*f] = d;
            }
        }
    }
    for (i, &fe) in u.file_fe.iter().enumerate() {
        if fe == 0 {
            continue;
        }
        let f = &plan.files[i];
        let parent = file_parent[i];
        let extents = if f.size == 0 {
            Vec::new()
        } else {
            udf::file_extents(f.size, f.lba - part)
        };
        out.expect_sector(fe, "arquivo UDF")?;
        out.put(&udf::file_entry(&udf::FileEntry {
            lbn: fe - part,
            parent_lbn: u.dirs[parent].fe_lba - part,
            is_dir: false,
            unique: unique_file(i),
            links: 1,
            size: f.size,
            mtime: f.mtime,
            atime: f.attrs.atime.unwrap_or(f.mtime),
            perms: udf::permissions(f.attrs.mode),
            extents: &extents,
        })?)?;
    }
    Ok(())
}
