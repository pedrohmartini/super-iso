// SPDX-License-Identifier: GPL-3.0-or-later
//! Informações de boot de uma imagem: catálogo El Torito (BIOS/UEFI) e
//! cabeçalho híbrido (MBR/GPT) para gravar a ISO direto em um pendrive.

mod eltorito;
mod hybrid;
pub(crate) mod remap;

pub(crate) use eltorito::read_catalog;
pub use eltorito::{BootEntry, BootMedia, ElTorito, Platform};
pub(crate) use hybrid::crc32 as hybrid_crc32;
pub(crate) use hybrid::read_hybrid;
pub use hybrid::{Gpt, GptPartition, Hybrid, Mbr, MbrPartition, mbr_type_name};

/// Tudo o que a imagem declara sobre boot.
#[derive(Debug, Clone)]
pub struct BootInfo {
    /// Catálogo El Torito, se a imagem tiver um legível.
    pub el_torito: Option<ElTorito>,
    /// Por que o catálogo, presente na imagem, não pôde ser lido.
    pub el_torito_error: Option<String>,
    /// Área de sistema (primeiros 32 KiB): MBR e GPT.
    pub hybrid: Hybrid,
}

impl BootInfo {
    /// A imagem inicia em BIOS (El Torito x86).
    pub fn bios_bootable(&self) -> bool {
        self.el_torito
            .as_ref()
            .is_some_and(|e| e.has_platform(Platform::X86))
    }

    /// A imagem inicia em UEFI (El Torito EFI).
    pub fn uefi_bootable(&self) -> bool {
        self.el_torito
            .as_ref()
            .is_some_and(|e| e.has_platform(Platform::Efi))
    }

    /// A imagem tem MBR e/ou GPT, portanto funciona ao ser gravada em pendrive.
    pub fn is_hybrid(&self) -> bool {
        self.hybrid
            .mbr
            .as_ref()
            .is_some_and(|m| !m.partitions.is_empty())
            || self.hybrid.gpt.is_some()
    }
}
