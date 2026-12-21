// SPDX-License-Identifier: GPL-3.0-or-later
//! Criação de imagens ISO: ISO9660 + Joliet + El Torito.
//!
//! O fluxo é: montar uma árvore virtual com [`IsoBuilder`], planejar o layout
//! e gravar de forma sequencial. [`IsoBuilder::write_file`] grava num arquivo
//! temporário, confere o resultado com o leitor e só então renomeia, de modo
//! que um erro nunca deixa uma imagem pela metade no destino.

mod emit;
mod layout;
mod names;
mod tree;
mod verify;

pub use tree::Source;

use crate::boot::Platform;
use crate::datetime::DateTime;
use crate::error::{Error, Result};
use layout::Plan;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use tree::{DirNode, FileNode};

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
}

/// Monta uma imagem a partir de uma árvore virtual.
#[derive(Debug)]
pub struct IsoBuilder {
    options: BuildOptions,
    root: DirNode,
    boot: Vec<BootImage>,
}

impl IsoBuilder {
    pub fn new(options: BuildOptions) -> Self {
        IsoBuilder {
            options,
            root: DirNode::default(),
            boot: Vec::new(),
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
        };
        self.root.add_file(
            path,
            FileNode {
                source,
                size,
                mtime,
            },
        )
    }

    /// Copia uma pasta do disco para `dest` na imagem (`""` = raiz).
    /// Devolve avisos sobre o que foi ignorado (links simbólicos etc.).
    pub fn add_dir_from_disk(&mut self, disk: &Path, dest: &str) -> Result<Vec<String>> {
        let mut warnings = Vec::new();
        self.root.add_from_disk(disk, dest, &mut warnings)?;
        Ok(warnings)
    }

    /// Remove um arquivo ou diretório. Devolve `false` se não existia.
    pub fn remove(&mut self, path: &str) -> Result<bool> {
        self.root.remove(path)
    }

    pub fn set_boot(&mut self, images: Vec<BootImage>) {
        self.boot = images;
    }

    fn plan(&self) -> Result<Plan> {
        Plan::new(&self.options, &self.root, &self.boot)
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
