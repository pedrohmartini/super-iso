// SPDX-License-Identifier: GPL-3.0-or-later
use std::io;

/// Erros do `iso-core`. O parser trata toda ISO como entrada não confiável:
/// dados malformados viram `Error::Corrupt`, nunca pânico.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("erro de E/S: {0}")]
    Io(#[from] io::Error),

    #[error("não é uma imagem ISO9660 válida (descritor primário não encontrado)")]
    NotIso9660,

    #[error("imagem corrompida: {0}")]
    Corrupt(String),

    #[error("não encontrado: {0}")]
    NotFound(String),

    #[error("não é um diretório: {0}")]
    NotADirectory(String),

    #[error("é um diretório: {0}")]
    IsADirectory(String),

    #[error("a imagem não possui a extensão Joliet")]
    NoJoliet,

    #[error("a imagem não possui UDF utilizável{}", .0.as_deref().map(|r| format!(": {r}")).unwrap_or_default())]
    NoUdf(Option<String>),

    #[error("recurso não suportado: {0}")]
    Unsupported(String),

    #[error("nome ou caminho inválido: {0}")]
    InvalidName(String),

    #[error("a origem mudou durante a gravação: {0}")]
    SourceChanged(String),

    #[error("operação cancelada")]
    Cancelled,

    #[error("a imagem gerada não confere com o planejado: {0}")]
    VerifyFailed(String),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn corrupt<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Corrupt(msg.into()))
}
