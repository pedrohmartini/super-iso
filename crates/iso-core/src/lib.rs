//! `iso-core`: leitura de imagens ISO9660 (+ Joliet), com detecção de El Torito e UDF.
//!
//! O parser trata a imagem como entrada **não confiável**: nenhum caminho de
//! leitura deve entrar em pânico, qualquer inconsistência vira [`Error::Corrupt`].

mod datetime;
mod error;
mod iso9660;

pub use datetime::DateTime;
pub use error::{Error, Result};
pub use iso9660::{Entry, Extent, FileReader, Iso, Namespace, VolumeInfo};
