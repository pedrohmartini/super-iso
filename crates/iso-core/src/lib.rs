// SPDX-License-Identifier: GPL-3.0-or-later
//! `iso-core`: leitura de imagens ISO9660 (+ Joliet) e UDF, e criação de ISO9660/Joliet/El Torito.
//!
//! O parser trata a imagem como entrada **não confiável**: nenhum caminho de
//! leitura deve entrar em pânico, qualquer inconsistência vira [`Error::Corrupt`].

mod boot;
mod bytes;
mod datetime;
mod edit;
mod error;
mod iso9660;
mod udf;
mod write;

pub use boot::{
    BootEntry, BootInfo, BootMedia, ElTorito, Gpt, GptPartition, Hybrid, Mbr, MbrPartition,
    Platform, mbr_type_name,
};
pub use datetime::DateTime;
pub use edit::{EditOptions, IsoEditor};
pub use error::{Error, Result};
pub use iso9660::{Entry, Extent, FileReader, Iso, Namespace, PosixInfo, VolumeInfo};
pub use udf::UdfInfo;
pub use write::{
    Attrs, BootImage, BuildOptions, HIDDEN_PREFIX, HOLE, HybridMode, HybridOptions, IsoBuilder,
    IsoLevel, Layout, MbrCode, Source,
};
