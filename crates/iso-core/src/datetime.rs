// SPDX-License-Identifier: GPL-3.0-or-later
use std::fmt;

/// Data/hora de uma ISO9660, sem dependências externas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// Deslocamento do UTC em minutos.
    pub tz_offset_minutes: i16,
}

impl DateTime {
    /// Registro de diretório: 7 bytes (ano-1900, mês, dia, h, m, s, fuso em 15 min).
    pub(crate) fn from_record(b: &[u8]) -> Option<Self> {
        let b: &[u8; 7] = b.get(..7)?.try_into().ok()?;
        if b.iter().all(|&x| x == 0) {
            return None;
        }
        let dt = DateTime {
            year: 1900 + u16::from(b[0]),
            month: b[1],
            day: b[2],
            hour: b[3],
            minute: b[4],
            second: b[5],
            tz_offset_minutes: i16::from(b[6] as i8) * 15,
        };
        dt.is_plausible().then_some(dt)
    }

    /// Descritor de volume: 17 bytes ("AAAAMMDDHHMMSScc" + fuso em 15 min).
    pub(crate) fn from_volume(b: &[u8]) -> Option<Self> {
        let b: &[u8; 17] = b.get(..17)?.try_into().ok()?;
        let digits = |range: std::ops::Range<usize>| -> Option<u32> {
            let mut n = 0u32;
            for &c in &b[range] {
                if !c.is_ascii_digit() {
                    return None;
                }
                n = n * 10 + u32::from(c - b'0');
            }
            Some(n)
        };
        let year = digits(0..4)?;
        if year == 0 {
            return None;
        }
        let dt = DateTime {
            year: u16::try_from(year).ok()?,
            month: u8::try_from(digits(4..6)?).ok()?,
            day: u8::try_from(digits(6..8)?).ok()?,
            hour: u8::try_from(digits(8..10)?).ok()?,
            minute: u8::try_from(digits(10..12)?).ok()?,
            second: u8::try_from(digits(12..14)?).ok()?,
            tz_offset_minutes: i16::from(b[16] as i8) * 15,
        };
        dt.is_plausible().then_some(dt)
    }

    /// Timestamp UDF (12 bytes): tipo+fuso (u16), ano (i16), mês, dia, h, m, s, centésimos...
    pub(crate) fn from_udf(b: &[u8]) -> Option<Self> {
        let b = b.get(..12)?;
        let type_tz = u16::from_le_bytes([b[0], b[1]]);
        if type_tz >> 12 > 1 {
            return None; // tipo 0 = UTC, 1 = local; o resto é reservado
        }
        let mut tz = (type_tz & 0x0fff) as i16;
        if tz & 0x0800 != 0 {
            tz -= 0x1000; // extensão de sinal de 12 bits
        }
        if tz == -2047 {
            tz = 0; // "fuso não especificado"
        }
        let year = i16::from_le_bytes([b[2], b[3]]);
        if year <= 0 {
            return None;
        }
        let dt = DateTime {
            year: year as u16,
            month: b[4],
            day: b[5],
            hour: b[6],
            minute: b[7],
            second: b[8],
            tz_offset_minutes: tz,
        };
        dt.is_plausible().then_some(dt)
    }

    fn is_plausible(&self) -> bool {
        (1..=12).contains(&self.month)
            && (1..=31).contains(&self.day)
            && self.hour < 24
            && self.minute < 60
            && self.second < 61
    }
}

impl fmt::Display for DateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )?;
        let tz = self.tz_offset_minutes;
        write!(
            f,
            " {}{:02}:{:02}",
            if tz < 0 { '-' } else { '+' },
            tz.abs() / 60,
            tz.abs() % 60
        )
    }
}
