// SPDX-License-Identifier: GPL-3.0-or-later
//! Planejamento do layout: decide onde cada estrutura e cada arquivo vai ficar.

use super::hybrid;
use super::names;
use super::rockridge::{self, Su};
use super::tree::{Attrs, DirNode, Node, Source};
use super::udf::{self, UdfPlan};
use super::{BootImage, BuildOptions, IsoLevel};
use crate::datetime::DateTime;
use crate::error::{Error, Result};
use std::collections::HashMap;

pub(crate) const SECTOR: u64 = 2048;
/// Maior extent de um registro de diretório (múltiplo de 2048 abaixo de 4 GiB).
pub(crate) const MAX_EXTENT: u64 = 0xFFFF_F800;
const SYSTEM_AREA_SECTORS: u32 = 16;
const MAX_DIRS: usize = 65_535;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Child {
    Dir(usize),
    File(usize),
}

pub(crate) struct FlatDir {
    pub parent: usize,
    pub mtime: DateTime,
    pub attrs: Attrs,
    pub children: Vec<(String, Child)>,
}

pub(crate) struct FlatFile {
    pub path: String,
    pub source: Source,
    pub size: u64,
    pub mtime: DateTime,
    pub attrs: Attrs,
    pub lba: u32,
    pub boot_info_table: bool,
    pub grub2_info: bool,
    /// Compartilha os setores de outro arquivo com os mesmos dados (hard links de uma ISO editada).
    pub alias_of: Option<usize>,
}

impl FlatFile {
    pub fn sectors(&self) -> u32 {
        sectors_for(self.size)
    }

    /// Quantos registros de diretório (extents) o arquivo ocupa.
    pub fn extent_count(&self) -> u64 {
        if self.size == 0 {
            1
        } else {
            self.size.div_ceil(MAX_EXTENT)
        }
    }
}

pub(crate) fn sectors_for(bytes: u64) -> u32 {
    u32::try_from(bytes.div_ceil(SECTOR)).unwrap_or(u32::MAX)
}

pub(crate) struct NsEntry {
    pub ident: Vec<u8>,
    /// Nome como o leitor o mostrará (sem `;1` nem `.` final).
    pub display: String,
    pub child: Child,
    /// Rock Ridge (só na árvore ISO9660, quando ligado).
    pub su: Su,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NsKind {
    Primary,
    Joliet,
}

/// Uma árvore de nomes (ISO9660 ou Joliet) sobre a mesma estrutura de diretórios.
pub(crate) struct NsPlan {
    pub kind: NsKind,
    pub dir_ident: Vec<Vec<u8>>,
    pub entries: Vec<Vec<NsEntry>>,
    pub dir_lba: Vec<u32>,
    pub dir_size: Vec<u32>,
    /// Diretórios na ordem da tabela de caminhos.
    pub path_order: Vec<usize>,
    /// Número (1-based) de cada diretório na tabela de caminhos.
    pub path_num: Vec<u16>,
    pub pt_size: u32,
    pub pt_l_lba: u32,
    pub pt_m_lba: u32,
    /// Rock Ridge dos registros `.` e `..` de cada diretório.
    pub dot_su: Vec<Su>,
    pub dotdot_su: Vec<Su>,
}

pub(crate) struct BootEntryPlan {
    pub platform_id: u8,
    pub file: usize,
    pub sector_count: u16,
}

pub(crate) struct Plan {
    pub options: BuildOptions,
    pub timestamp: DateTime,
    pub dirs: Vec<FlatDir>,
    pub files: Vec<FlatFile>,
    pub primary: NsPlan,
    pub joliet: Option<NsPlan>,
    pub boot: Vec<BootEntryPlan>,
    pub pvd_lba: u32,
    pub boot_record_lba: Option<u32>,
    pub svd_lba: Option<u32>,
    pub terminator_lba: u32,
    pub catalog_lba: Option<u32>,
    /// Área de continuação do Rock Ridge (entradas que não couberam nos registros).
    pub ce_lba: u32,
    pub ce_data: Vec<u8>,
    pub udf: Option<UdfPlan>,
    /// Conteúdo final dos primeiros 32 KiB (vazio = zeros) e da parte final.
    pub system_area: Vec<u8>,
    pub trailing: Vec<u8>,
    /// Setor logo após o último dado de arquivo.
    pub data_end: u32,
    pub total_sectors: u32,
}

impl Plan {
    pub fn total_bytes(&self) -> u64 {
        u64::from(self.total_sectors) * SECTOR
    }

    pub fn namespaces(&self) -> impl Iterator<Item = &NsPlan> {
        std::iter::once(&self.primary).chain(self.joliet.as_ref())
    }
}

struct Flattener<'a> {
    dirs: Vec<FlatDir>,
    files: Vec<FlatFile>,
    now: DateTime,
    fixed: Option<&'a DateTime>,
}

impl Flattener<'_> {
    fn time(&self, t: Option<DateTime>) -> DateTime {
        self.fixed.copied().or(t).unwrap_or(self.now)
    }

    fn walk(&mut self, node: &DirNode, me: usize, prefix: &str) {
        let mut kids = Vec::with_capacity(node.children.len());
        for (name, child) in &node.children {
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            match child {
                Node::Dir(d) => {
                    let idx = self.dirs.len();
                    let mtime = self.time(d.mtime);
                    self.dirs.push(FlatDir {
                        parent: me,
                        mtime,
                        attrs: d.attrs.clone(),
                        children: Vec::new(),
                    });
                    self.walk(d, idx, &path);
                    kids.push((name.clone(), Child::Dir(idx)));
                }
                Node::File(f) => {
                    let idx = self.files.len();
                    let mtime = self.time(f.mtime);
                    self.files.push(FlatFile {
                        path,
                        source: f.source.clone(),
                        size: f.size,
                        mtime,
                        attrs: f.attrs.clone(),
                        lba: 0,
                        boot_info_table: false,
                        grub2_info: false,
                        alias_of: None,
                    });
                    kids.push((name.clone(), Child::File(idx)));
                }
            }
        }
        self.dirs[me].children = kids;
    }
}

fn utf16be(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

/// Tamanho de um registro de diretório com identificador de `ident_len` bytes.
pub(crate) fn record_len(ident_len: usize) -> usize {
    (33 + ident_len + 1) & !1
}

/// Posição inicial de um registro de `len` bytes: registros não cruzam setores.
pub(crate) fn place(pos: usize, len: usize) -> usize {
    let s = SECTOR as usize;
    if pos % s + len > s {
        (pos / s + 1) * s
    } else {
        pos
    }
}

fn build_ns(
    dirs: &[FlatDir],
    files: &[FlatFile],
    kind: NsKind,
    level: IsoLevel,
    rr: bool,
) -> Result<NsPlan> {
    let n = dirs.len();
    let mut entries: Vec<Vec<NsEntry>> = Vec::with_capacity(n);
    entries.resize_with(n, Vec::new);
    let mut dir_ident = vec![vec![0u8]; n];
    let rr = rr && kind == NsKind::Primary;
    let mut dot_su = vec![Su::default(); n];
    let mut dotdot_su = vec![Su::default(); n];
    let posix_of = |child: Child| match child {
        Child::Dir(c) => {
            let subdirs = dirs[c]
                .children
                .iter()
                .filter(|(_, k)| matches!(k, Child::Dir(_)))
                .count() as u32;
            rockridge::resolve(&dirs[c].attrs, true, subdirs, dirs[c].mtime)
        }
        Child::File(f) => rockridge::resolve(&files[f].attrs, false, 0, files[f].mtime),
    };

    for (i, d) in dirs.iter().enumerate() {
        if rr {
            dot_su[i] =
                rockridge::su_for(None, &posix_of(Child::Dir(i)), i == 0, rockridge::budget(1));
            dotdot_su[i] = rockridge::su_for(
                None,
                &posix_of(Child::Dir(d.parent)),
                false,
                rockridge::budget(1),
            );
        }
        let kids: Vec<(&str, bool)> = d
            .children
            .iter()
            .map(|(name, c)| (name.as_str(), matches!(c, Child::Dir(_))))
            .collect();
        let names = match kind {
            NsKind::Primary => names::iso9660_names(&kids, level),
            NsKind::Joliet => names::joliet_names(&kids),
        };
        let mut list: Vec<(Vec<u8>, NsEntry)> = Vec::with_capacity(kids.len());
        for ((tree_name, child), nm) in d.children.iter().zip(names) {
            let is_dir = matches!(child, Child::Dir(_));
            let (key, ident, display) = match kind {
                NsKind::Primary => {
                    let ident = if is_dir {
                        nm.clone().into_bytes()
                    } else {
                        format!("{nm};1").into_bytes()
                    };
                    let display = if nm.len() > 1 {
                        nm.strip_suffix('.').unwrap_or(&nm).to_string()
                    } else {
                        nm.clone()
                    };
                    (nm.clone().into_bytes(), ident, display)
                }
                NsKind::Joliet => {
                    let ident = utf16be(&nm);
                    (ident.clone(), ident, nm)
                }
            };
            let su = if rr {
                let name = tree_name.as_str();
                rockridge::su_for(
                    Some(name),
                    &posix_of(*child),
                    false,
                    rockridge::budget(ident.len()),
                )
            } else {
                Su::default()
            };
            list.push((
                key,
                NsEntry {
                    ident,
                    display,
                    child: *child,
                    su,
                },
            ));
        }
        list.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, e) in &list {
            if let Child::Dir(c) = e.child {
                dir_ident[c].clone_from(&e.ident);
            }
        }
        entries[i] = list.into_iter().map(|(_, e)| e).collect();
    }

    // Tamanho de cada diretório, simulando a disposição dos registros.
    let mut dir_size = Vec::with_capacity(n);
    for (dir_i, list) in entries.iter().enumerate() {
        let mut pos = 0usize;
        for su in [&dot_su[dir_i], &dotdot_su[dir_i]] {
            let len = record_len(1) + su.len();
            pos = place(pos, len) + len;
        }
        for e in list {
            let (len, count) = match e.child {
                Child::Dir(_) => (record_len(e.ident.len()) + e.su.len(), 1),
                Child::File(f) => {
                    let file = &files[f];
                    if file.size > u64::from(u32::MAX) && level != IsoLevel::L3 {
                        return Err(Error::Unsupported(format!(
                            "{}: arquivos acima de 4 GiB exigem o nível ISO 3",
                            file.path
                        )));
                    }
                    (record_len(e.ident.len()) + e.su.len(), file.extent_count())
                }
            };
            for _ in 0..count {
                pos = place(pos, len) + len;
            }
        }
        let size = pos.div_ceil(SECTOR as usize).max(1) * SECTOR as usize;
        dir_size.push(
            u32::try_from(size)
                .map_err(|_| Error::Unsupported("diretório grande demais".into()))?,
        );
    }

    // Ordem da tabela de caminhos: por nível, depois pela ordem do pai.
    let mut path_order = vec![0usize];
    let mut i = 0;
    while i < path_order.len() {
        let dir = path_order[i];
        for e in &entries[dir] {
            if let Child::Dir(c) = e.child {
                path_order.push(c);
            }
        }
        i += 1;
    }
    if path_order.len() > MAX_DIRS {
        return Err(Error::Unsupported(format!("mais de {MAX_DIRS} diretórios")));
    }
    let mut path_num = vec![0u16; n];
    for (pos, &d) in path_order.iter().enumerate() {
        path_num[d] = (pos + 1) as u16;
    }
    let pt_size: usize = path_order
        .iter()
        .map(|&d| {
            let l = dir_ident[d].len();
            8 + l + (l & 1)
        })
        .sum();

    Ok(NsPlan {
        kind,
        dir_ident,
        entries,
        dir_lba: vec![0; n],
        dir_size,
        path_order,
        path_num,
        pt_size: pt_size as u32,
        pt_l_lba: 0,
        pt_m_lba: 0,
        dot_su,
        dotdot_su,
    })
}

impl Plan {
    pub(crate) fn new(
        options: &BuildOptions,
        root: &DirNode,
        boot_images: &[BootImage],
        hidden: &[super::tree::FileNode],
    ) -> Result<Plan> {
        let now = DateTime::now();
        let mut fl = Flattener {
            dirs: Vec::new(),
            files: Vec::new(),
            now,
            fixed: options.timestamp.as_ref(),
        };
        let root_time = fl.time(root.mtime);
        fl.dirs.push(FlatDir {
            parent: 0,
            mtime: root_time,
            attrs: root.attrs.clone(),
            children: Vec::new(),
        });
        fl.walk(root, 0, "");
        let (dirs, mut files) = (fl.dirs, fl.files);
        let tree_files = files.len();
        // Dados ocultos vêm depois dos arquivos, com um "caminho" reservado.
        for (i, h) in hidden.iter().enumerate() {
            files.push(FlatFile {
                path: format!("{}{i}", super::HIDDEN_PREFIX),
                source: h.source.clone(),
                size: h.size,
                mtime: now,
                attrs: Attrs::default(),
                lba: 0,
                boot_info_table: false,
                grub2_info: false,
                alias_of: None,
            });
        }

        // Imagens de boot: resolve o caminho na árvore.
        let by_path: HashMap<&str, usize> = files
            .iter()
            .enumerate()
            .map(|(i, f)| (f.path.as_str(), i))
            .collect();
        let mut boot = Vec::new();
        for b in boot_images {
            let wanted = b.path.trim_matches('/');
            let Some(&idx) = by_path.get(wanted) else {
                return Err(Error::InvalidName(format!(
                    "imagem de boot não encontrada na árvore: {:?}",
                    b.path
                )));
            };
            let size = files[idx].size;
            let sector_count = b.load_size.unwrap_or_else(|| {
                if b.platform == crate::boot::Platform::X86 {
                    4
                } else {
                    u16::try_from(size.div_ceil(512)).unwrap_or(u16::MAX)
                }
            });
            boot.push((
                b.platform.id(),
                idx,
                sector_count,
                b.boot_info_table,
                b.grub2_boot_info,
            ));
        }
        for &(_, idx, _, table, grub2) in &boot {
            if grub2 {
                if files[idx].size < 0x1b8 {
                    return Err(Error::InvalidName(format!(
                        "{}: pequeno demais para a informação de boot do GRUB2",
                        files[idx].path
                    )));
                }
                files[idx].grub2_info = true;
            }
            if table {
                if files[idx].size < 64 {
                    return Err(Error::InvalidName(format!(
                        "{}: boot info table exige ao menos 64 bytes",
                        files[idx].path
                    )));
                }
                files[idx].boot_info_table = true;
            }
        }
        let boot: Vec<BootEntryPlan> = boot
            .into_iter()
            .map(|(platform_id, file, sector_count, _, _)| BootEntryPlan {
                platform_id,
                file,
                sector_count,
            })
            .collect();

        let mut primary = build_ns(
            &dirs,
            &files,
            NsKind::Primary,
            options.level,
            options.rock_ridge,
        )?;
        let mut joliet = options
            .joliet
            .then(|| build_ns(&dirs, &files, NsKind::Joliet, options.level, false))
            .transpose()?;

        // Alocação de setores, na mesma ordem em que serão gravados.
        let mut cursor = SYSTEM_AREA_SECTORS;
        let pvd_lba = cursor;
        cursor += 1;
        let boot_record_lba = (!boot.is_empty()).then(|| {
            cursor += 1;
            cursor - 1
        });
        let svd_lba = joliet.is_some().then(|| {
            cursor += 1;
            cursor - 1
        });
        let terminator_lba = cursor;
        cursor += 1;
        // UDF: marcadores logo depois do terminador; o resto do ISO9660 começa na partição.
        let vrs_lba = cursor;
        if options.udf {
            cursor += 3;
            if cursor > udf::VDS_MAIN {
                return Err(Error::Unsupported(
                    "descritores ISO9660 demais para coexistir com o UDF".into(),
                ));
            }
            cursor = udf::PART_START;
        }

        for ns in std::iter::once(&mut primary).chain(joliet.as_mut()) {
            let pt_sectors = sectors_for(u64::from(ns.pt_size));
            ns.pt_l_lba = cursor;
            ns.pt_m_lba = cursor + pt_sectors;
            cursor = cursor.checked_add(2 * pt_sectors).ok_or_else(too_large)?;
        }
        for ns in std::iter::once(&mut primary).chain(joliet.as_mut()) {
            for d in 0..dirs.len() {
                ns.dir_lba[d] = cursor;
                cursor = cursor
                    .checked_add(ns.dir_size[d] / SECTOR as u32)
                    .ok_or_else(too_large)?;
            }
        }
        let ce_data = allocate_ce(&mut primary)?;
        let ce_lba = cursor;
        cursor = cursor
            .checked_add(sectors_for(ce_data.len() as u64))
            .ok_or_else(too_large)?;
        let catalog_lba = (!boot.is_empty()).then(|| {
            cursor += 1;
            cursor - 1
        });
        // Metadados UDF: File Set, e um File Entry (e dados) por diretório e por arquivo.
        let mut udf_dirs = None;
        let mut fsd_lba = 0;
        let mut file_fe = vec![0u32; files.len()];
        if options.udf {
            let mut ud = udf::plan_dirs(&dirs, &files)?;
            fsd_lba = cursor;
            cursor += 2;
            for d in &mut ud {
                d.fe_lba = cursor;
                d.data_lba = cursor + 1;
                cursor = cursor
                    .checked_add(1 + udf::dir_sectors(d))
                    .ok_or_else(too_large)?;
            }
            for (i, fe) in file_fe.iter_mut().enumerate().take(tree_files) {
                if files[i].attrs.symlink.is_none() {
                    *fe = cursor;
                    cursor += 1;
                }
            }
            udf_dirs = Some(ud);
        }

        // Arquivos de uma ISO editada que apontam para os mesmos trechos (hard links)
        // continuam compartilhando os dados.
        type Key<'a> = (&'a std::path::Path, &'a [(u64, u64)]);
        let mut seen: HashMap<Key<'_>, usize> = HashMap::new();
        let mut aliases = Vec::new();
        for (i, f) in files.iter().enumerate() {
            if let Source::Image { path, ranges } = &f.source {
                if f.size > 0 && !f.boot_info_table && !f.grub2_info {
                    match seen.entry((path.as_path(), &ranges[..])) {
                        std::collections::hash_map::Entry::Occupied(o) => {
                            aliases.push((i, *o.get()));
                        }
                        std::collections::hash_map::Entry::Vacant(v) => {
                            v.insert(i);
                        }
                    }
                }
            }
        }
        for (i, of) in aliases {
            files[i].alias_of = Some(of);
        }
        for i in 0..files.len() {
            if let Some(of) = files[i].alias_of {
                files[i].lba = files[of].lba;
                continue;
            }
            files[i].lba = cursor;
            cursor = cursor
                .checked_add(files[i].sectors())
                .ok_or_else(too_large)?;
        }
        let data_end = cursor;
        let trailing_len = match &options.hybrid {
            Some(h) if h.mode == hybrid::HybridMode::Gpt => {
                if !options.trailing.is_empty() {
                    return Err(Error::InvalidName(
                        "o GPT híbrido gera a parte final sozinho".into(),
                    ));
                }
                hybrid::GPT_TRAILING_BYTES
            }
            _ => options.trailing.len(),
        };
        let trailing = sectors_for(trailing_len as u64);
        cursor = cursor.checked_add(trailing).ok_or_else(too_large)?;
        // Segunda âncora UDF no último setor (só quando não há parte final preservada).
        let avdp2 = (options.udf && trailing == 0).then(|| {
            cursor += 1;
            cursor - 1
        });
        let udf_plan = udf_dirs.map(|ud| UdfPlan {
            vrs_lba,
            fsd_lba,
            avdp2,
            part_len: cursor - udf::PART_START - u32::from(avdp2.is_some()),
            dirs: ud,
            file_fe,
            files: tree_files as u32,
            dir_count: dirs.len() as u32,
        });

        let mut system_area = options.system_area.clone().unwrap_or_default();
        let mut trailing_bytes = options.trailing.clone();
        if let Some(h) = &options.hybrid {
            let find = |id: u8| {
                boot.iter()
                    .find(|b| b.platform_id == id)
                    .map(|b| (files[b.file].lba, files[b.file].size))
            };
            let seed = format!("{}-{}-{}", options.volume_id, now, cursor);
            let head = hybrid::generate(
                h,
                &hybrid::Layout {
                    total_sectors: cursor,
                    data_end,
                    bios: find(crate::boot::Platform::X86.id()),
                    efi: find(crate::boot::Platform::Efi.id()),
                    seed: &seed,
                },
            )?;
            system_area = head.system_area;
            trailing_bytes = head.trailing;
        }

        Ok(Plan {
            options: options.clone(),
            system_area,
            trailing: trailing_bytes,
            timestamp: options.timestamp.unwrap_or(now),
            dirs,
            files,
            primary,
            joliet,
            boot,
            pvd_lba,
            boot_record_lba,
            svd_lba,
            terminator_lba,
            catalog_lba,
            ce_lba,
            ce_data,
            udf: udf_plan,
            data_end,
            total_sectors: cursor,
        })
    }
}

fn too_large() -> Error {
    Error::Unsupported("a imagem excede o limite de 8 TiB do ISO9660".into())
}

/// Distribui as continuações do Rock Ridge numa área própria (sem cruzar setores).
fn allocate_ce(ns: &mut NsPlan) -> Result<Vec<u8>> {
    let sector = SECTOR as usize;
    let mut data: Vec<u8> = Vec::new();
    let all = ns
        .dot_su
        .iter_mut()
        .chain(ns.dotdot_su.iter_mut())
        .chain(ns.entries.iter_mut().flatten().map(|e| &mut e.su));
    for su in all {
        if su.overflow.is_empty() {
            continue;
        }
        if su.overflow.len() > sector {
            return Err(Error::Unsupported(
                "atributos Rock Ridge grandes demais (link simbólico com destino muito longo?)"
                    .into(),
            ));
        }
        if su.overflow.len() % 2 == 1 {
            su.overflow.push(0);
        }
        if data.len() % sector + su.overflow.len() > sector {
            data.resize(data.len().div_ceil(sector) * sector, 0);
        }
        su.ce_sector = (data.len() / sector) as u32;
        su.ce_off = (data.len() % sector) as u32;
        data.extend_from_slice(&su.overflow);
    }
    Ok(data)
}
