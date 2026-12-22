// SPDX-License-Identifier: GPL-3.0-or-later
//! Criação de imagens ISO: ISO9660 + Joliet + El Torito.
//!
//! O fluxo é: montar uma árvore virtual com [`IsoBuilder`], planejar o layout
//! e gravar de forma sequencial. [`IsoBuilder::write_file`] grava num arquivo
//! temporário, confere o resultado com o leitor e só então renomeia, de modo
//! que um erro nunca deixa uma imagem pela metade no destino.

mod emit;
mod hybrid;
mod layout;
mod names;
mod rockridge;
mod tree;
mod udf;
mod verify;

pub use hybrid::{HybridMode, HybridOptions, MbrCode};
pub use tree::{Attrs, HOLE, Source};

use crate::boot::Platform;
use crate::datetime::DateTime;
use crate::error::{Error, Result};
use layout::Plan;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tree::{DirNode, FileNode, Node};

/// Nível de nomes do ISO9660.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsoLevel {
    /// Nomes 8.3.
    L1,
    /// Nomes de até 31 caracteres.
    L2,
    /// Como o nível 2, e permite arquivos acima de 4 GiB (múltiplos extents).
    L3,
}

#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub volume_id: String,
    pub system_id: String,
    pub publisher_id: String,
    pub preparer_id: String,
    pub application_id: String,
    /// Gera a árvore Joliet (nomes longos/Unicode para o Windows).
    pub joliet: bool,
    pub level: IsoLevel,
    /// Data fixa para tudo (volume, arquivos, diretórios): imagens reproduzíveis.
    pub timestamp: Option<DateTime>,
    /// Conteúdo dos primeiros 32 KiB (ex.: MBR híbrido). `None` = zeros.
    pub system_area: Option<Vec<u8>>,
    /// Bytes gravados depois dos dados (preenchimento e GPT de reserva de ISOs híbridas).
    /// O tamanho da imagem é arredondado para setores de 2048.
    pub trailing: Vec<u8>,
    /// Grava Rock Ridge (nomes longos, permissões, links simbólicos) na árvore ISO9660.
    pub rock_ridge: bool,
    /// Grava também uma partição UDF 1.02 ("UDF bridge"), como nas ISOs do Windows.
    pub udf: bool,
    /// Gera o cabeçalho híbrido (MBR ou GPT) para gravar a ISO direto num pendrive.
    /// Tem precedência sobre `system_area` e exige `trailing` vazio.
    pub hybrid: Option<HybridOptions>,
}

impl Default for BuildOptions {
    fn default() -> Self {
        BuildOptions {
            volume_id: "CDROM".into(),
            system_id: String::new(),
            publisher_id: String::new(),
            preparer_id: String::new(),
            application_id: "SUPERISO".into(),
            joliet: true,
            level: IsoLevel::L3,
            timestamp: None,
            system_area: None,
            trailing: Vec::new(),
            rock_ridge: false,
            udf: false,
            hybrid: None,
        }
    }
}

/// Imagem de boot El Torito (sem emulação).
#[derive(Debug, Clone)]
pub struct BootImage {
    /// Caminho do arquivo dentro da árvore, ex.: `boot/etfsboot.com`.
    pub path: String,
    pub platform: Platform,
    /// Setores de 512 bytes a carregar. Padrão: 4 para BIOS, tamanho do arquivo para os demais.
    pub load_size: Option<u16>,
    /// Grava a "boot info table" (exigida pelo isolinux).
    pub boot_info_table: bool,
    /// Grava no offset 0x1B0 o setor (de 512 bytes) da própria imagem, como o GRUB2 espera.
    pub grub2_boot_info: bool,
}

/// Monta uma imagem a partir de uma árvore virtual.
#[derive(Debug)]
pub struct IsoBuilder {
    options: BuildOptions,
    root: DirNode,
    boot: Vec<BootImage>,
    /// Dados que ocupam setores mas não aparecem em nenhum diretório (imagens de boot ocultas).
    hidden: Vec<FileNode>,
}

/// Prefixo do "caminho" das entradas ocultas, usado em [`BootImage::path`].
pub const HIDDEN_PREFIX: &str = "<oculto>/";

/// Onde cada trecho de outra imagem foi parar no novo layout.
#[derive(Debug, Clone, Default)]
pub struct Layout {
    /// Tamanho total da imagem, em setores de 2048.
    pub total_sectors: u32,
    /// Setor logo após o último dado de arquivo (começo da parte final preservada).
    pub data_end_sector: u32,
    /// Para cada arquivo (ou dado oculto) que vem de [`Source::Image`] começando num
    /// setor: `(setor_antigo, setor_novo, tamanho_em_bytes)`.
    pub moved: Vec<(u32, u32, u64)>,
}

impl IsoBuilder {
    pub fn new(options: BuildOptions) -> Self {
        IsoBuilder {
            options,
            root: DirNode::default(),
            boot: Vec::new(),
            hidden: Vec::new(),
        }
    }

    pub fn options(&self) -> &BuildOptions {
        &self.options
    }

    pub fn options_mut(&mut self) -> &mut BuildOptions {
        &mut self.options
    }

    /// Cria um diretório (e os pais que faltarem).
    pub fn add_dir(&mut self, path: &str) -> Result<()> {
        self.root.add_dir(path)
    }

    /// Adiciona (ou substitui) um arquivo, criando os diretórios necessários.
    pub fn add_file(&mut self, path: &str, source: Source) -> Result<()> {
        let (size, mtime) = match &source {
            Source::Path(p) => {
                let meta = fs::metadata(p)?;
                if !meta.is_file() {
                    return Err(Error::InvalidName(format!(
                        "{} não é um arquivo",
                        p.display()
                    )));
                }
                (
                    meta.len(),
                    meta.modified().ok().map(DateTime::from_system_time),
                )
            }
            Source::Memory(m) => (m.len() as u64, None),
            Source::Zeros(n) => (*n, None),
            Source::Image { ranges, .. } => (ranges.iter().map(|r| r.1).sum(), None),
        };
        self.root.add_file(
            path,
            FileNode {
                source,
                size,
                mtime,
                attrs: Attrs::default(),
            },
        )
    }

    /// Adiciona um link simbólico (precisa de `rock_ridge`; sem ele o link vira um arquivo vazio).
    pub fn add_symlink(&mut self, path: &str, target: &str) -> Result<()> {
        self.root.add_file(
            path,
            FileNode {
                source: Source::Memory(Arc::from(&[][..])),
                size: 0,
                mtime: None,
                attrs: Attrs {
                    symlink: Some(target.to_string()),
                    ..Attrs::default()
                },
            },
        )
    }

    /// Define as permissões, o dono etc. de um arquivo ou diretório já existente na árvore.
    pub fn set_attrs(&mut self, path: &str, attrs: Attrs) -> Result<()> {
        let comps: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
        let Some((last, parents)) = comps.split_last() else {
            self.root.attrs = attrs;
            return Ok(());
        };
        let mut cur = &mut self.root;
        for c in parents {
            cur = match cur.children.get_mut(*c) {
                Some(Node::Dir(d)) => d,
                _ => return Err(Error::NotFound(path.to_string())),
            };
        }
        match cur.children.get_mut(*last) {
            Some(n) => {
                *n.attrs_mut() = attrs;
                Ok(())
            }
            None => Err(Error::NotFound(path.to_string())),
        }
    }

    /// Copia uma pasta do disco para `dest` na imagem (`""` = raiz).
    /// Devolve avisos sobre o que foi ignorado (links simbólicos etc.).
    pub fn add_dir_from_disk(&mut self, disk: &Path, dest: &str) -> Result<Vec<String>> {
        let mut warnings = Vec::new();
        let rr = self.options.rock_ridge;
        self.root.add_from_disk(disk, dest, &mut warnings, rr)?;
        Ok(warnings)
    }

    /// Remove um arquivo ou diretório. Devolve `false` se não existia.
    pub fn remove(&mut self, path: &str) -> Result<bool> {
        self.root.remove(path)
    }

    pub fn set_boot(&mut self, images: Vec<BootImage>) {
        self.boot = images;
    }

    /// Adiciona um arquivo com data e tamanho já conhecidos (usado ao carregar uma ISO).
    pub(crate) fn add_existing(
        &mut self,
        path: &str,
        source: Source,
        size: u64,
        mtime: Option<DateTime>,
        attrs: Attrs,
    ) -> Result<()> {
        self.root.add_file(
            path,
            FileNode {
                source,
                size,
                mtime,
                attrs,
            },
        )
    }

    pub(crate) fn set_dir_mtime(&mut self, path: &str, mtime: Option<DateTime>) -> Result<()> {
        self.root.dir_mut(path)?.mtime = mtime;
        Ok(())
    }

    /// Reserva setores para dados que não aparecem em nenhum diretório e devolve o
    /// "caminho" para usar em [`BootImage::path`].
    pub fn add_hidden(&mut self, source: Source, size: u64) -> String {
        self.hidden.push(FileNode {
            source,
            size,
            mtime: None,
            attrs: Attrs::default(),
        });
        format!("{HIDDEN_PREFIX}{}", self.hidden.len() - 1)
    }

    /// Move ou renomeia um arquivo ou diretório. Falha se o destino já existir.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let (f, t) = (from.trim_matches('/'), to.trim_matches('/'));
        if t == f || t.starts_with(&format!("{f}/")) {
            return Err(Error::InvalidName(format!(
                "não é possível mover {from:?} para dentro de si mesmo"
            )));
        }
        let node = self
            .root
            .take(from)?
            .ok_or_else(|| Error::NotFound(from.to_string()))?;
        let backup = node.clone();
        if let Err(e) = self.root.put(to, node) {
            // Devolve ao lugar de origem: nada muda em caso de erro.
            self.root.put(from, backup)?;
            return Err(e);
        }
        // Se a imagem de boot foi movida, o caminho acompanha.
        for b in &mut self.boot {
            let p = b.path.trim_matches('/');
            if p == f {
                b.path = t.to_string();
            } else if let Some(rest) = p.strip_prefix(&format!("{f}/")) {
                b.path = format!("{t}/{rest}");
            }
        }
        Ok(())
    }

    /// `true` se `path` existe na árvore (arquivo ou diretório).
    pub fn exists(&self, path: &str) -> bool {
        let mut cur = &self.root;
        let comps: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
        for (i, c) in comps.iter().enumerate() {
            match cur.children.get(*c) {
                Some(Node::Dir(d)) => cur = d,
                Some(Node::File(_)) => return i + 1 == comps.len(),
                None => return false,
            }
        }
        true
    }

    /// `true` se `path` existe e é um diretório (a raiz conta).
    pub fn is_dir(&self, path: &str) -> bool {
        let mut cur = &self.root;
        for c in path.split('/').filter(|c| !c.is_empty()) {
            match cur.children.get(c) {
                Some(Node::Dir(d)) => cur = d,
                _ => return false,
            }
        }
        true
    }

    fn plan(&self) -> Result<Plan> {
        Plan::new(&self.options, &self.root, &self.boot, &self.hidden)
    }

    /// Calcula o layout sem gravar nada.
    pub fn layout(&self) -> Result<Layout> {
        let plan = self.plan()?;
        let moved = plan
            .files
            .iter()
            .filter(|f| f.size > 0)
            .filter_map(|f| match &f.source {
                Source::Image { ranges, .. } => match ranges.first() {
                    Some(&(off, _)) if off != HOLE && off % 2048 == 0 => {
                        Some(((off / 2048) as u32, f.lba, f.size))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect();
        Ok(Layout {
            total_sectors: plan.total_sectors,
            data_end_sector: plan.data_end,
            moved,
        })
    }

    /// Tamanho que a imagem terá, em bytes.
    pub fn volume_size_bytes(&self) -> Result<u64> {
        Ok(self.plan()?.total_bytes())
    }

    /// Grava a imagem em `out`. `progress(feito, total)` devolve `false` para cancelar.
    pub fn write<W: Write>(
        &self,
        out: W,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<()> {
        emit::write_image(&self.plan()?, out, progress)
    }

    /// Grava com segurança em `path`: arquivo temporário vizinho, `fsync`,
    /// verificação com o leitor (se `verify`) e só então `rename`.
    /// Em qualquer falha o temporário é removido e o destino fica intacto.
    pub fn write_file(
        &self,
        path: &Path,
        verify: bool,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<()> {
        self.write_file_checked(path, verify, progress, &|_| Ok(()))
    }

    /// Como [`write_file`](Self::write_file), com uma conferência extra sobre o arquivo
    /// temporário, feita antes do `rename`.
    pub fn write_file_checked(
        &self,
        path: &Path,
        verify: bool,
        progress: &mut dyn FnMut(u64, u64) -> bool,
        extra_check: &dyn Fn(&Path) -> Result<()>,
    ) -> Result<()> {
        let plan = self.plan()?;
        let tmp = temp_path(path)?;
        let result = (|| -> Result<()> {
            let file = File::create(&tmp)?;
            let mut w = BufWriter::with_capacity(1 << 20, file);
            emit::write_image(&plan, &mut w, progress)?;
            w.flush()?;
            w.get_ref().sync_all()?;
            drop(w);
            if verify {
                verify::verify_image(&plan, &tmp)?;
                extra_check(&tmp)?;
            }
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

/// `dir/.nome.iso.tmp`, no mesmo diretório para o `rename` ser atômico.
fn temp_path(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| Error::InvalidName(format!("destino inválido: {}", path.display())))?;
    Ok(path.with_file_name(format!(".{name}.tmp")))
}
