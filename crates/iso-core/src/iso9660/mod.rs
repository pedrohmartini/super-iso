//! Leitor ISO9660 / Joliet.

mod descriptor;
mod directory;
mod reader;

pub use descriptor::VolumeInfo;
pub use directory::{Entry, Extent};
pub use reader::{FileReader, Iso, Namespace};

/// Tamanho do setor usado pelos descritores de volume (sempre 2048).
pub(crate) const DESCRIPTOR_SECTOR: u64 = 2048;
/// Primeiro setor com descritores de volume.
pub(crate) const FIRST_DESCRIPTOR_SECTOR: u64 = 16;
