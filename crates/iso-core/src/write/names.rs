// SPDX-License-Identifier: GPL-3.0-or-later
//! Geração de identificadores ISO9660 e Joliet a partir dos nomes originais.

use super::IsoLevel;
use std::collections::HashSet;

/// Letras latinas acentuadas (U+00C0..U+00FF) dobradas para ASCII.
/// `*` marca os símbolos × e ÷, que viram `_`.
const LATIN1_FOLD: &[u8; 64] = b"AAAAAAACEEEEIIIIDNOOOOO*OUUUUYPsaaaaaaaceeeeiiiidnooooo*ouuuuypy";

fn fold(c: char) -> char {
    match c {
        '\u{c0}'..='\u{ff}' => LATIN1_FOLD[(c as usize) - 0xc0] as char,
        other => other,
    }
}

/// Caractere permitido em identificadores ISO9660 (A-Z, 0-9, _).
fn d_char(c: char) -> char {
    let c = fold(c);
    if c.is_ascii_alphanumeric() {
        c.to_ascii_uppercase()
    } else {
        '_'
    }
}

fn truncated(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// (stem, ext) já saneados e truncados conforme o nível.
fn split_file(name: &str, level: IsoLevel) -> (String, String) {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    };
    let mut stem: String = stem.chars().map(d_char).collect();
    let mut ext: String = ext.chars().map(d_char).collect();
    if stem.is_empty() {
        stem.push('_');
    }
    match level {
        IsoLevel::L1 => {
            stem = truncated(&stem, 8);
            ext = truncated(&ext, 3);
        }
        IsoLevel::L2 | IsoLevel::L3 => {
            ext = truncated(&ext, 29);
            stem = truncated(&stem, 30 - ext.chars().count());
        }
    }
    (stem, ext)
}

fn max_total(level: IsoLevel) -> usize {
    if level == IsoLevel::L1 { 8 } else { 30 }
}

/// Nomes ISO9660 (sem o `;1`) para os filhos de um diretório, na mesma ordem
/// da entrada e únicos entre si. Arquivos sempre têm `.` (ex.: `README.`).
pub(crate) fn iso9660_names(children: &[(&str, bool)], level: IsoLevel) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    children
        .iter()
        .map(|&(name, is_dir)| {
            // `stem` saneado, `ext` (vazia em diretórios) e o espaço máximo do `stem`.
            let (stem, ext, max_stem) = if is_dir {
                let max = if level == IsoLevel::L1 { 8 } else { 31 };
                let s: String = name.chars().map(d_char).collect();
                (
                    truncated(if s.is_empty() { "_" } else { &s }, max),
                    String::new(),
                    max,
                )
            } else {
                let (stem, ext) = split_file(name, level);
                let max = max_total(level).saturating_sub(ext.chars().count());
                (stem, ext, max.max(1))
            };
            let build = |stem: &str| {
                if is_dir {
                    stem.to_string()
                } else {
                    format!("{stem}.{ext}")
                }
            };

            let mut candidate = build(&stem);
            let mut n = 0u32;
            while !used.insert(candidate.clone()) && n < 1_000_000 {
                n += 1;
                // Sempre parte do nome saneado e reserva espaço para o sufixo.
                let suffix = format!("_{n}");
                let keep = max_stem.saturating_sub(suffix.len()).max(1);
                candidate = build(&format!("{}{suffix}", truncated(&stem, keep)));
            }
            candidate
        })
        .collect()
}

/// Nomes Joliet: Unicode (UTF-16), até 64 unidades, sem `* / : ; ? \`.
pub(crate) fn joliet_names(children: &[(&str, bool)]) -> Vec<String> {
    const MAX_UNITS: usize = 64;
    let mut used: HashSet<String> = HashSet::new();
    children
        .iter()
        .map(|&(name, _)| {
            let clean: String = name
                .chars()
                .map(|c| {
                    if "*/:;?\\".contains(c) || (c as u32) < 0x20 || c as u32 == 0x7f {
                        '_'
                    } else {
                        c
                    }
                })
                .collect();
            let clean = clean.trim_end_matches(['.', ' ']);
            let clean = if clean.is_empty() { "_" } else { clean };
            let units = |s: &str| s.encode_utf16().count();
            let (stem, ext) = match clean.rfind('.') {
                Some(i) if i > 0 => (&clean[..i], &clean[i..]),
                _ => (clean, ""),
            };
            let fit = |stem: &str, suffix: &str| -> String {
                let room = MAX_UNITS.saturating_sub(units(ext) + units(suffix)).max(1);
                let mut out = String::new();
                for c in stem.chars() {
                    if units(&out) + c.len_utf16() > room {
                        break;
                    }
                    out.push(c);
                }
                format!("{out}{suffix}{ext}")
            };
            let mut candidate = fit(stem, "");
            let mut n = 0u32;
            // Windows trata maiúsculas e minúsculas como iguais.
            while !used.insert(candidate.to_lowercase()) {
                n += 1;
                candidate = fit(stem, &format!("_{n}"));
                if n > 100_000 {
                    break;
                }
            }
            candidate
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(name: &str, dir: bool, level: IsoLevel) -> String {
        iso9660_names(&[(name, dir)], level).remove(0)
    }

    #[test]
    fn iso_names_levels() {
        assert_eq!(one("readme.txt", false, IsoLevel::L1), "README.TXT");
        assert_eq!(
            one("arquivo_muito_longo.markdown", false, IsoLevel::L1),
            "ARQUIVO_.MAR"
        );
        assert_eq!(
            one("arquivo_muito_longo.markdown", false, IsoLevel::L3),
            "ARQUIVO_MUITO_LONGO.MARKDOWN"
        );
        assert_eq!(one("LICENSE", false, IsoLevel::L3), "LICENSE.");
        assert_eq!(one(".gitignore", false, IsoLevel::L3), "_GITIGNORE.");
        assert_eq!(one("ação ü.txt", false, IsoLevel::L3), "ACAO_U.TXT");
        assert_eq!(one("sub.dir", true, IsoLevel::L3), "SUB_DIR");
        assert_eq!(one("a-b c", true, IsoLevel::L1), "A_B_C");
    }

    #[test]
    fn iso_names_stay_within_limits() {
        let long = "x".repeat(200);
        assert_eq!(one(&long, true, IsoLevel::L3).len(), 31);
        let n = one(&format!("{long}.{long}"), false, IsoLevel::L3);
        assert!(n.len() <= 31, "{n}");
    }

    #[test]
    fn iso_collisions_are_made_unique() {
        let names = iso9660_names(
            &[("a b.txt", false), ("a_b.txt", false), ("A-B.TXT", false)],
            IsoLevel::L3,
        );
        let set: HashSet<_> = names.iter().collect();
        assert_eq!(set.len(), 3, "{names:?}");
        let long: Vec<String> = (0..30)
            .map(|i| format!("arquivo_com_nome_gigante_numero_{i}.dat"))
            .collect();
        let refs: Vec<(&str, bool)> = long.iter().map(|s| (s.as_str(), false)).collect();
        let names = iso9660_names(&refs, IsoLevel::L1);
        assert_eq!(names.iter().collect::<HashSet<_>>().len(), 30, "{names:?}");
        assert!(
            names
                .iter()
                .all(|n| n.split('.').next().is_some_and(|s| s.len() <= 8))
        );
    }

    #[test]
    fn joliet_naming() {
        let n = joliet_names(&[("Olá: mundo?.txt", false), ("ok.", false), ("ok", true)]);
        assert_eq!(n[0], "Olá_ mundo_.txt");
        assert_eq!(n[1], "ok");
        assert_ne!(n[2].to_lowercase(), n[1].to_lowercase());
        let long = "y".repeat(100);
        let n = joliet_names(&[(&format!("{long}.iso"), false)]);
        assert_eq!(n[0].encode_utf16().count(), 64);
        assert!(n[0].ends_with(".iso"));
    }
}
