// SPDX-License-Identifier: GPL-3.0-or-later
use super::rockridge::{Fetch, PosixInfo, parse_su};
use crate::bytes::le_u32;
use crate::datetime::DateTime;
use crate::error::{Result, corrupt};

pub(crate) const FLAG_HIDDEN: u8 = 0x01;
pub(crate) const FLAG_DIRECTORY: u8 = 0x02;
pub(crate) const FLAG_MULTI_EXTENT: u8 = 0x80;
const MIN_RECORD_LEN: usize = 34;

/// Trecho contíguo de dados na imagem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    /// Primeiro bloco lógico.
    pub lba: u32,
    /// Tamanho em bytes.
    pub len: u32,
    /// Trecho sem dados gravados (UDF): lê-se como zeros e `lba` é ignorado.
    pub sparse: bool,
}

/// Arquivo ou diretório da imagem.
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub hidden: bool,
    /// Tamanho total em bytes (soma dos extents).
    pub size: u64,
    pub extents: Vec<Extent>,
    /// Conteúdo embutido no próprio descritor (UDF); quando presente, `extents` fica vazio.
    pub inline_data: Option<Vec<u8>>,
    pub modified: Option<DateTime>,
    /// Link simbólico (UDF); o conteúdo não é um arquivo comum.
    pub is_symlink: bool,
    /// Identificador do nó dentro da imagem (usado para detectar laços).
    pub node: u64,
    /// Atributos POSIX do Rock Ridge (permissões, dono, destino de link simbólico).
    pub posix: Option<PosixInfo>,
}

/// Como decodificar nomes: ASCII (ISO9660) ou UCS-2 big-endian (Joliet).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NameEncoding {
    Ascii,
    Ucs2,
}

impl Entry {
    /// Registro raiz embutido no descritor de volume (34 bytes).
    pub(crate) fn parse_root(rec: &[u8], block_size: u32) -> Result<Entry> {
        match parse_record(rec, block_size)? {
            Some(ParsedRecord { entry_template, .. }) => Ok(Entry {
                name: String::new(),
                is_dir: true,
                ..entry_template
            }),
            None => corrupt("registro do diretório raiz inválido"),
        }
    }
}

struct ParsedRecord {
    entry_template: Entry,
    flags: u8,
    raw_name: Vec<u8>,
}

fn parse_record(rec: &[u8], block_size: u32) -> Result<Option<ParsedRecord>> {
    let len = usize::from(*rec.first().unwrap_or(&0));
    if len < MIN_RECORD_LEN || len > rec.len() {
        return corrupt(format!(
            "registro de diretório com tamanho inválido ({len})"
        ));
    }
    let xar_blocks = u32::from(rec[1]);
    let lba = le_u32(rec, 2);
    let size = le_u32(rec, 10);
    let flags = rec[25];
    let name_len = usize::from(rec[32]);
    if 33 + name_len > len {
        return corrupt("nome de arquivo ultrapassa o registro");
    }
    // Os dados começam depois do registro de atributos estendidos.
    let Some(lba) = lba.checked_add(xar_blocks) else {
        return corrupt("endereço de extent fora do intervalo");
    };
    let _ = block_size;
    Ok(Some(ParsedRecord {
        entry_template: Entry {
            name: String::new(),
            is_dir: flags & FLAG_DIRECTORY != 0,
            hidden: flags & FLAG_HIDDEN != 0,
            size: u64::from(size),
            extents: vec![Extent {
                lba,
                len: size,
                sparse: false,
            }],
            inline_data: None,
            modified: DateTime::from_record(&rec[18..25]),
            is_symlink: false,
            node: u64::from(lba),
            posix: None,
        },
        flags,
        raw_name: rec[33..33 + name_len].to_vec(),
    }))
}

fn decode_name(raw: &[u8], enc: NameEncoding) -> String {
    let mut s = match enc {
        NameEncoding::Ascii => raw.iter().map(|&c| char::from(c)).collect::<String>(),
        NameEncoding::Ucs2 => {
            let units = raw
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]));
            char::decode_utf16(units)
                .map(|r| r.unwrap_or('\u{fffd}'))
                .collect()
        }
    };
    // Remove o número de versão (";1").
    if let Some(i) = s.rfind(';') {
        if s[i + 1..].bytes().all(|b| b.is_ascii_digit()) {
            s.truncate(i);
        }
    }
    // "ARQUIVO." (sem extensão) vira "ARQUIVO".
    if s.len() > 1 && s.ends_with('.') {
        s.pop();
    }
    s
}

/// Interpreta o conteúdo bruto de um diretório e devolve suas entradas
/// (sem `.` e `..`). Une registros de múltiplos extents (arquivos > 4 GiB).
pub(crate) fn parse_directory(
    data: &[u8],
    block_size: u32,
    enc: NameEncoding,
    mut rock: Option<&mut Fetch<'_>>,
) -> Result<Vec<Entry>> {
    let bs = block_size as usize;
    let mut out: Vec<Entry> = Vec::new();
    let mut pending: Option<Entry> = None;
    let mut pos = 0usize;

    while pos < data.len() {
        let len = usize::from(data[pos]);
        if len == 0 {
            // Registros não cruzam blocos: o resto do bloco é preenchimento.
            pos = (pos / bs + 1) * bs;
            continue;
        }
        if pos % bs + len > bs {
            return corrupt("registro de diretório cruza o limite do bloco");
        }
        let Some(rec) = data.get(pos..pos + len) else {
            return corrupt("registro de diretório truncado");
        };
        pos += len;

        let Some(parsed) = parse_record(rec, block_size)? else {
            continue;
        };
        // 0x00 = "." e 0x01 = ".."
        if parsed.raw_name == [0] || parsed.raw_name == [1] {
            continue;
        }
        let mut entry = parsed.entry_template;
        entry.name = decode_name(&parsed.raw_name, enc);
        if let Some(fetch) = rock.as_deref_mut() {
            // A área de uso do sistema começa depois do nome, em posição par.
            let mut at = 33 + parsed.raw_name.len();
            at += at % 2;
            let su = rec.get(at..).unwrap_or(&[]);
            let rr = parse_su(su, fetch);
            if rr.found {
                if let Some(n) = rr.name {
                    entry.name = n;
                }
                if rr.mtime.is_some() {
                    entry.modified = rr.mtime;
                }
                if rr.posix.relocated {
                    continue;
                }
                if rr.posix.symlink.is_some() {
                    entry.is_symlink = true;
                }
                entry.posix = Some(rr.posix);
            }
        }
        let multi = parsed.flags & FLAG_MULTI_EXTENT != 0;

        match pending.take() {
            Some(mut p) if p.name == entry.name => {
                p.size += entry.size;
                p.extents.extend(entry.extents);
                if multi {
                    pending = Some(p);
                } else {
                    out.push(p);
                }
            }
            other => {
                if let Some(p) = other {
                    out.push(p);
                }
                if multi {
                    pending = Some(entry);
                } else {
                    out.push(entry);
                }
            }
        }
    }
    out.extend(pending);
    Ok(out)
}
