// SPDX-License-Identifier: GPL-3.0-or-later
//! Leitor ISO9660 / Joliet.

mod descriptor;
mod directory;
mod reader;

pub use descriptor::VolumeInfo;
pub use directory::{Entry, Extent};
pub use reader::{FileReader, Iso, Namespace};

/// Primeiro setor com descritores de volume.
pub(crate) const FIRST_DESCRIPTOR_SECTOR: u64 = 16;
