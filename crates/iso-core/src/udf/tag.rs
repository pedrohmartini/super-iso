// SPDX-License-Identifier: GPL-3.0-or-later
//! Descriptor Tag (ECMA-167 3/7.2) e estruturas de endereçamento comuns.

use crate::bytes::{le_u16, le_u32};

pub(super) const TAG_AVDP: u16 = 2;
pub(super) const TAG_VDP: u16 = 3;
pub(super) const TAG_PD: u16 = 5;
pub(super) const TAG_LVD: u16 = 6;
pub(super) const TAG_TERMINATOR: u16 = 8;
pub(super) const TAG_FSD: u16 = 256;
pub(super) const TAG_FID: u16 = 257;
pub(super) const TAG_AED: u16 = 258;
pub(super) const TAG_FE: u16 = 261;
pub(super) const TAG_EFE: u16 = 266;

pub(super) struct Tag {
    pub id: u16,
}

/// Valida a soma de verificação do tag (bytes 0..16, exceto o byte 4).
pub(super) fn parse_tag(b: &[u8]) -> Option<Tag> {
    let h = b.get(..16)?;
    let id = le_u16(h, 0);
    if id == 0 {
        return None;
    }
    let sum = h
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != 4)
        .fold(0u8, |acc, (_, &x)| acc.wrapping_add(x));
    (sum == h[4]).then_some(Tag { id })
}

/// `long_ad` (16 bytes): extensão com número de partição.
#[derive(Debug, Clone, Copy)]
pub(super) struct LongAd {
    /// Tipo (2 bits altos) + comprimento em bytes (30 bits baixos).
    pub raw_len: u32,
    pub lbn: u32,
    pub part: u16,
}

impl LongAd {
    pub(super) fn parse(b: &[u8]) -> Option<LongAd> {
        let b = b.get(..16)?;
        Some(LongAd {
            raw_len: le_u32(b, 0),
            lbn: le_u32(b, 4),
            part: le_u16(b, 8),
        })
    }

    pub(super) fn length(&self) -> u32 {
        self.raw_len & 0x3fff_ffff
    }
}

/// Decodifica uma string UDF/OSTA (primeiro byte = ID de compressão: 8 ou 16 bits).
pub(super) fn decode_ostacompressed(b: &[u8]) -> String {
    let Some((&comp, rest)) = b.split_first() else {
        return String::new();
    };
    match comp {
        8 => rest.iter().map(|&c| char::from(c)).collect(),
        16 => {
            let units = rest
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]));
            char::decode_utf16(units)
                .map(|r| r.unwrap_or('\u{fffd}'))
                .collect()
        }
        // 254/255 aparecem em implementações UTF-8; tolera o resto como UTF-8.
        _ => String::from_utf8_lossy(rest).into_owned(),
    }
}

/// `dstring` de tamanho fixo: o último byte guarda o comprimento utilizado.
pub(super) fn decode_dstring(field: &[u8]) -> String {
    let Some((&len, _)) = field.split_last() else {
        return String::new();
    };
    let used = usize::from(len).min(field.len().saturating_sub(1));
    decode_ostacompressed(field.get(..used).unwrap_or(&[]))
        .trim_matches(|c: char| c == '\0' || c == ' ')
        .to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn make_tag(id: u16) -> [u8; 16] {
        let mut t = [0u8; 16];
        t[..2].copy_from_slice(&id.to_le_bytes());
        t[2] = 2;
        t[4] = t
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 4)
            .fold(0u8, |a, (_, &x)| a.wrapping_add(x));
        t
    }

    #[test]
    fn tag_checksum() {
        let t = make_tag(261);
        assert_eq!(parse_tag(&t).map(|t| t.id), Some(261));
        let mut bad = t;
        bad[0] ^= 1;
        assert!(parse_tag(&bad).is_none());
        assert!(parse_tag(&[0u8; 16]).is_none());
        assert!(parse_tag(&[1, 2, 3]).is_none());
    }

    #[test]
    fn osta_strings() {
        assert_eq!(decode_ostacompressed(&[8, b'a', 0xe7, b'o']), "aço");
        assert_eq!(decode_ostacompressed(&[16, 0x00, b'a', 0x00, 0xe7]), "aç");
        assert_eq!(decode_ostacompressed(&[]), "");
        // dstring de 8 bytes com 4 bytes usados ("\x08abc")
        assert_eq!(decode_dstring(&[8, b'a', b'b', b'c', 0, 0, 0, 4]), "abc");
        // comprimento absurdo não estoura
        assert_eq!(decode_dstring(&[8, b'a', 0, 0xff]), "a");
    }
}
