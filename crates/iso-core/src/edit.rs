// SPDX-License-Identifier: GPL-3.0-or-later
//! Edição de uma ISO existente: adicionar, remover e renomear arquivos mantendo o boot.
//!
//! A ISO original nunca é alterada: a árvore é carregada para uma [`IsoBuilder`]
//! cujos arquivos apontam para trechos da imagem original, as edições valem só na
//! árvore virtual e [`IsoEditor::save`] grava uma imagem nova (de forma atômica).
//! As imagens de boot e o cabeçalho híbrido (MBR/GPT) são preservados e ajustados
//! ao novo layout.

use crate::boot::remap::{AREA_LEN, Mapping, remap};
use crate::boot::{BootMedia, Platform};
use crate::error::{Error, Result};
use crate::iso9660::PosixInfo;
use crate::iso9660::{Iso, Namespace};
use crate::write::{Attrs, BootImage, BuildOptions, HOLE, IsoBuilder, IsoLevel, Layout, Source};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const SECTOR: u64 = 2048;
/// Limite para o que vem depois dos dados (preenchimento, GPT de reserva, partições anexadas).
const MAX_TRAILING: u64 = 64 * 1024 * 1024;

/// Como abrir a imagem para edição.
#[derive(Debug, Clone, Copy, Default)]
pub struct EditOptions {
    /// Em ISOs com Rock Ridge, **descarta** nomes longos, permissões e links simbólicos
    /// (a imagem gravada terá só ISO9660 + Joliet). Sem isto, o Rock Ridge é preservado.
    pub drop_rock_ridge: bool,
}

/// Uma ISO aberta para edição.
pub struct IsoEditor {
    source: PathBuf,
    builder: IsoBuilder,
    warnings: Vec<String>,
    old_system_area: Vec<u8>,
    old_trailing: Vec<u8>,
    old_data_end: u32,
    old_total: u32,
    x86_boot_lba: Option<u32>,
}

impl std::fmt::Debug for IsoEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IsoEditor")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

struct Partition512 {
    start: u64,
    count: u64,
}

impl IsoEditor {
    /// Abre `path` e carrega a árvore (Joliet, se houver; senão ISO9660).
    pub fn open(path: &Path, opts: EditOptions) -> Result<Self> {
        let file_len = std::fs::metadata(path)?.len();
        let mut iso = Iso::open(BufReader::new(File::open(path)?))?;
        let info = iso.info().clone();

        if info.block_size != SECTOR as u32 {
            return Err(Error::Unsupported(format!(
                "blocos de {} bytes (só 2048 são suportados na edição)",
                info.block_size
            )));
        }
        let has_udf = info.has_udf();
        if has_udf && iso.udf_info().is_none() {
            return Err(Error::Unsupported(format!(
                "o UDF desta imagem não pôde ser lido ({}); não é seguro regravar",
                iso.udf_error().unwrap_or("motivo desconhecido")
            )));
        }
        let mut warnings = Vec::new();
        let keep_rr = iso.has_rock_ridge() && !opts.drop_rock_ridge;
        if iso.has_rock_ridge() && opts.drop_rock_ridge {
            warnings.push(
                "Rock Ridge descartado: nomes longos, permissões e links simbólicos não foram mantidos"
                    .into(),
            );
        }

        let ns = if keep_rr {
            Namespace::RockRidge
        } else if has_udf {
            Namespace::Udf
        } else if iso.has_joliet() {
            Namespace::Joliet
        } else {
            Namespace::Primary
        };
        iso.set_namespace(ns)?;

        let options = BuildOptions {
            volume_id: info.volume_id.clone(),
            system_id: info.system_id.clone(),
            publisher_id: info.publisher_id.clone(),
            preparer_id: info.preparer_id.clone(),
            application_id: info.application_id.clone(),
            joliet: iso.has_joliet(),
            level: IsoLevel::L3,
            timestamp: None,
            system_area: None,
            trailing: Vec::new(),
            rock_ridge: keep_rr,
            udf: has_udf,
            hybrid: None,
        };
        let mut builder = IsoBuilder::new(options);

        // Árvore: cada arquivo aponta para os trechos da imagem original.
        let mut data_end: u64 = 17; // depois dos descritores
        let root = iso.root();
        let mut entries = Vec::new();
        iso.walk(&root, &mut |p, e| {
            entries.push((p.to_string(), e.clone()));
            Ok(true)
        })?;
        // `.rr_moved` (diretórios movidos por profundidade) fica vazio depois de resolvidos
        // os links `CL`: não precisa ser mantido.
        let moved_dirs: Vec<String> = entries
            .iter()
            .filter(|(p, e)| {
                keep_rr
                    && e.is_dir
                    && (p == "rr_moved" || p == ".rr_moved")
                    && !entries.iter().any(|(q, _)| q.starts_with(&format!("{p}/")))
            })
            .map(|(p, _)| p.clone())
            .collect();
        for (p, e) in &entries {
            if moved_dirs.contains(p) {
                continue;
            }
            let attrs = e.posix.as_ref().map(attrs_from).unwrap_or_default();
            if e.is_symlink {
                match &attrs.symlink {
                    Some(_) if keep_rr => {
                        builder.add_existing(
                            p,
                            Source::Memory(Vec::new().into()),
                            0,
                            e.modified,
                            attrs,
                        )?;
                    }
                    _ => warnings.push(format!("link simbólico ignorado: {p}")),
                }
                continue;
            }
            for x in &e.extents {
                if !x.sparse {
                    data_end = data_end.max(u64::from(x.lba) + u64::from(x.len).div_ceil(SECTOR));
                }
            }
            if e.is_dir {
                builder.add_dir(p)?;
                builder.set_dir_mtime(p, e.modified)?;
                builder.set_attrs(p, attrs)?;
                continue;
            }
            let ranges: Vec<(u64, u64)> = e
                .extents
                .iter()
                .map(|x| {
                    (
                        if x.sparse {
                            HOLE
                        } else {
                            u64::from(x.lba) * SECTOR
                        },
                        u64::from(x.len),
                    )
                })
                .collect();
            for &(off, len) in &ranges {
                if off != HOLE && off.saturating_add(len) > file_len {
                    return Err(Error::Corrupt(format!("{p}: dados além do fim do arquivo")));
                }
            }
            // UDF pode guardar arquivos pequenos dentro do próprio File Entry.
            let source = match &e.inline_data {
                Some(data) => Source::Memory(data.clone().into()),
                None => Source::image(path, ranges),
            };
            builder.add_existing(p, source, e.size, e.modified, attrs)?;
        }

        // Boot.
        let boot = iso.boot_info()?;
        if let Some(msg) = &boot.el_torito_error {
            return Err(Error::Unsupported(format!(
                "catálogo El Torito ilegível ({msg}); não é seguro regravar"
            )));
        }
        let partitions = partitions512(&boot);
        let mut images = Vec::new();
        let mut hidden: Vec<(u32, String)> = Vec::new();
        let mut x86_boot_lba = None;
        let mut raw = File::open(path)?;
        if let Some(et) = &boot.el_torito {
            data_end = data_end.max(u64::from(et.catalog_lba) + 1);
            for e in &et.entries {
                if !e.bootable {
                    warnings.push(format!(
                        "entrada de boot não inicializável ignorada (setor {})",
                        e.load_lba
                    ));
                    continue;
                }
                if e.media != BootMedia::NoEmulation {
                    return Err(Error::Unsupported(format!(
                        "entrada de boot com emulação ({}); só 'sem emulação' é suportada",
                        e.media
                    )));
                }
                if e.platform == Platform::X86 && x86_boot_lba.is_none() {
                    x86_boot_lba = Some(e.load_lba);
                }
                let at = u64::from(e.load_lba) * SECTOR;
                let path_in_iso = match &e.path {
                    Some(p) => p.trim_start_matches('/').to_string(),
                    None => {
                        if let Some((_, p)) = hidden.iter().find(|(l, _)| *l == e.load_lba) {
                            p.clone()
                        } else {
                            let mut size = hidden_size(e.load_lba, e.sector_count, &partitions);
                            // Imagem FAT (ex.: efisys.bin do Windows): o tamanho está no BPB,
                            // pois a entrada El Torito só declara o que a BIOS carrega.
                            if let Some(fat) = fat_image_size(&mut raw, at)? {
                                if at + fat <= file_len {
                                    size = size.max(fat);
                                }
                            }
                            if at + size > file_len {
                                return Err(Error::Corrupt(format!(
                                    "imagem de boot no setor {} passa do fim do arquivo",
                                    e.load_lba
                                )));
                            }
                            data_end = data_end.max(u64::from(e.load_lba) + size.div_ceil(SECTOR));
                            let p = builder.add_hidden(Source::image(path, vec![(at, size)]), size);
                            hidden.push((e.load_lba, p.clone()));
                            p
                        }
                    }
                };
                let (table, grub2) = boot_markers(&mut raw, e.load_lba)?;
                images.push(BootImage {
                    path: path_in_iso,
                    platform: e.platform,
                    load_size: Some(e.sector_count),
                    boot_info_table: table,
                    grub2_boot_info: grub2,
                });
            }
        }
        builder.set_boot(images);

        // Área de sistema e parte final (depois do último dado).
        let mut area = vec![0u8; AREA_LEN];
        raw.seek(SeekFrom::Start(0))?;
        let n = raw.read(&mut area)?;
        area.truncate(n.max(16 * SECTOR as usize));
        area.resize(16 * SECTOR as usize, 0);
        let hybrid = boot.is_hybrid();
        let old_data_end = u32::try_from(data_end)
            .map_err(|_| Error::Corrupt("fim dos dados fora do intervalo".into()))?;
        let tail_start = u64::from(old_data_end) * SECTOR;
        // As estruturas UDF são regeneradas; só o GPT de reserva de uma ISO híbrida precisa
        // da parte final.
        let tail_len = if has_udf && !hybrid {
            0
        } else {
            file_len.saturating_sub(tail_start)
        };
        if tail_len > MAX_TRAILING {
            return Err(Error::Unsupported(format!(
                "há {} MiB de dados depois do volume (partição anexada?); não suportado",
                tail_len >> 20
            )));
        }
        let mut trailing = vec![0u8; tail_len as usize];
        raw.seek(SeekFrom::Start(tail_start))?;
        raw.read_exact(&mut trailing)?;
        trailing.resize(
            trailing.len().div_ceil(SECTOR as usize) * SECTOR as usize,
            0,
        );
        let old_total = old_data_end + (trailing.len() as u64 / SECTOR) as u32;
        builder.options_mut().trailing.clone_from(&trailing);
        if !hybrid && area.iter().all(|&b| b == 0) {
            area.clear();
        }
        Ok(IsoEditor {
            source: path.to_path_buf(),
            builder,
            warnings,
            old_system_area: area,
            old_trailing: trailing,
            old_data_end,
            old_total,
            x86_boot_lba,
        })
    }

    /// Avisos do carregamento e dos ajustes (o que não pôde ser mantido).
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn options(&self) -> &BuildOptions {
        self.builder.options()
    }

    pub fn options_mut(&mut self) -> &mut BuildOptions {
        self.builder.options_mut()
    }

    pub fn exists(&self, path: &str) -> bool {
        self.builder.exists(path)
    }

    pub fn is_dir(&self, path: &str) -> bool {
        self.builder.is_dir(path)
    }

    pub fn add_dir(&mut self, path: &str) -> Result<()> {
        self.builder.add_dir(path)
    }

    /// Adiciona ou substitui um arquivo.
    pub fn add_file(&mut self, path: &str, source: Source) -> Result<()> {
        self.builder.add_file(path, source)
    }

    pub fn add_dir_from_disk(&mut self, disk: &Path, dest: &str) -> Result<Vec<String>> {
        self.builder.add_dir_from_disk(disk, dest)
    }

    pub fn remove(&mut self, path: &str) -> Result<bool> {
        self.builder.remove(path)
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.builder.rename(from, to)
    }

    /// Tamanho que a imagem terá, em bytes.
    pub fn size_bytes(&self) -> Result<u64> {
        self.builder.volume_size_bytes()
    }

    /// Prepara área de sistema e GPT de reserva para o layout atual.
    fn prepare(&mut self) -> Result<(Layout, Vec<String>)> {
        let layout = self.builder.layout()?;
        let mut area = self.old_system_area.clone();
        let mut trailing = self.old_trailing.clone();
        let mut warnings = Vec::new();
        if !area.is_empty() {
            let m = Mapping::new(
                &layout.moved,
                self.old_data_end,
                layout.data_end_sector,
                self.old_total,
            );
            warnings = remap(
                &mut area,
                &mut trailing,
                &m,
                u64::from(layout.total_sectors) * 4,
                self.x86_boot_lba,
            );
        }
        let o = self.builder.options_mut();
        o.system_area = (!area.is_empty()).then_some(area);
        o.trailing = trailing;
        Ok((layout, warnings))
    }

    /// Grava a imagem editada em `out` (atômico). Se `out` for a própria ISO aberta,
    /// ela só é substituída depois de a nova imagem ser gravada e conferida.
    pub fn save(
        &mut self,
        out: &Path,
        verify: bool,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<Vec<String>> {
        let (layout, mut warnings) = self.prepare()?;
        let total512 = u64::from(layout.total_sectors) * 4;
        let had_hybrid = !self.old_system_area.is_empty();
        self.builder
            .write_file_checked(out, verify, progress, &|tmp| {
                check_hybrid(tmp, total512, had_hybrid)
            })?;
        warnings.splice(0..0, self.warnings.iter().cloned());
        Ok(warnings)
    }
}

/// Conferência final do cabeçalho híbrido da imagem gravada.
fn check_hybrid(path: &Path, total512: u64, expected: bool) -> Result<()> {
    let mut iso = Iso::open(BufReader::new(File::open(path)?))?;
    let boot = iso.boot_info()?;
    if expected && !boot.is_hybrid() {
        return Err(Error::VerifyFailed("o cabeçalho híbrido sumiu".into()));
    }
    if let Some(m) = &boot.hybrid.mbr {
        for p in &m.partitions {
            if u64::from(p.start_lba) + u64::from(p.sector_count) > total512 {
                return Err(Error::VerifyFailed(format!(
                    "partição MBR {} passa do fim da imagem",
                    p.index
                )));
            }
        }
    }
    if let Some(g) = &boot.hybrid.gpt {
        if !g.crc_ok {
            return Err(Error::VerifyFailed("CRC do GPT inválido".into()));
        }
        if g.partitions.iter().any(|p| p.last_lba >= total512) {
            return Err(Error::VerifyFailed(
                "partição GPT passa do fim da imagem".into(),
            ));
        }
    }
    Ok(())
}

fn partitions512(boot: &crate::boot::BootInfo) -> Vec<Partition512> {
    let mut v = Vec::new();
    if let Some(m) = &boot.hybrid.mbr {
        v.extend(m.partitions.iter().map(|p| Partition512 {
            start: u64::from(p.start_lba),
            count: u64::from(p.sector_count),
        }));
    }
    if let Some(g) = &boot.hybrid.gpt {
        v.extend(g.partitions.iter().map(|p| Partition512 {
            start: p.first_lba,
            count: p.last_lba.saturating_sub(p.first_lba) + 1,
        }));
    }
    v
}

/// Tamanho de uma imagem de boot fora da árvore: o da partição híbrida que começa
/// nela, ou o que a BIOS carrega.
fn hidden_size(lba: u32, sector_count: u16, partitions: &[Partition512]) -> u64 {
    let start512 = u64::from(lba) * 4;
    let from_part = partitions
        .iter()
        .find(|p| p.start == start512 && p.count > 0)
        .map(|p| p.count * 512);
    from_part
        .unwrap_or(u64::from(sector_count.max(1)) * 512)
        .max(512)
}

/// Detecta a "boot info table" do isolinux e a marca do GRUB2 na imagem de boot.
fn boot_markers(raw: &mut File, lba: u32) -> Result<(bool, bool)> {
    let at = u64::from(lba) * SECTOR;
    let mut head = [0u8; 0x1b8];
    raw.seek(SeekFrom::Start(at))?;
    let n = raw.read(&mut head)?;
    if n < head.len() {
        return Ok((false, false));
    }
    let word = |o: usize| u32::from_le_bytes([head[o], head[o + 1], head[o + 2], head[o + 3]]);
    let table = word(8) == 16 && word(12) == lba;
    let grub2 =
        u64::from_le_bytes(head[0x1b0..0x1b8].try_into().unwrap_or([0; 8])) == u64::from(lba) * 4;
    Ok((table, grub2))
}

fn attrs_from(p: &PosixInfo) -> Attrs {
    Attrs {
        mode: p.mode,
        nlink: p.nlink,
        uid: p.uid.unwrap_or(0),
        gid: p.gid.unwrap_or(0),
        atime: p.atime,
        ctime: p.ctime,
        symlink: p.symlink.clone(),
    }
}

/// Tamanho de uma imagem FAT a partir do setor de boot (BPB), se houver uma em `at`.
fn fat_image_size(raw: &mut File, at: u64) -> Result<Option<u64>> {
    let mut b = [0u8; 512];
    raw.seek(SeekFrom::Start(at))?;
    if raw.read(&mut b)? < b.len() || b[510] != 0x55 || b[511] != 0xaa {
        return Ok(None);
    }
    let bytes_per_sector = u64::from(u16::from_le_bytes([b[11], b[12]]));
    let total16 = u64::from(u16::from_le_bytes([b[19], b[20]]));
    let total32 = u64::from(u32::from_le_bytes([b[32], b[33], b[34], b[35]]));
    let sectors = if total16 != 0 { total16 } else { total32 };
    let plausible = matches!(bytes_per_sector, 512 | 1024 | 2048 | 4096)
        && sectors > 0
        && bytes_per_sector * sectors <= 512 << 20;
    Ok(plausible.then_some(bytes_per_sector * sectors))
}
