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

    /// Converte segundos desde 1970 (UTC).
    pub fn from_unix(secs: i64) -> Self {
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        // Dias -> data civil (algoritmo de H. Hinnant).
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
        let year = yoe + era * 400 + i64::from(month <= 2);
        DateTime {
            year: year.clamp(1900, 2155) as u16,
            month,
            day,
            hour: (rem / 3600) as u8,
            minute: (rem % 3600 / 60) as u8,
            second: (rem % 60) as u8,
            tz_offset_minutes: 0,
        }
    }

    /// Hora atual (UTC).
    pub fn now() -> Self {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
        Self::from_unix(secs)
    }

    pub fn from_system_time(t: std::time::SystemTime) -> Self {
        let secs = match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_secs()).unwrap_or(0),
            Err(e) => -i64::try_from(e.duration().as_secs()).unwrap_or(0),
        };
        Self::from_unix(secs)
    }

    /// Registro de diretório (7 bytes), sempre em UTC.
    pub(crate) fn to_record(self) -> [u8; 7] {
        let year = self.year.clamp(1900, 2155);
        [
            (year - 1900) as u8,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
            0,
        ]
    }

    /// Descritor de volume (17 bytes), sempre em UTC.
    pub(crate) fn to_volume(self) -> [u8; 17] {
        let s = format!(
            "{:04}{:02}{:02}{:02}{:02}{:02}00",
            self.year.min(9999),
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second
        );
        let mut out = [0u8; 17];
        out[..16].copy_from_slice(s.as_bytes());
        out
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_conversion() {
        let d = DateTime::from_unix(0);
        assert_eq!((d.year, d.month, d.day, d.hour), (1970, 1, 1, 0));
        // 2024-02-29 12:34:56 UTC
        let d = DateTime::from_unix(1_709_210_096);
        assert_eq!(
            (d.year, d.month, d.day, d.hour, d.minute, d.second),
            (2024, 2, 29, 12, 34, 56)
        );
        // 2000-03-01 00:00:00 UTC
        let d = DateTime::from_unix(951_868_800);
        assert_eq!((d.year, d.month, d.day), (2000, 3, 1));
        // Antes de 1970 e fora do alcance são limitados, nunca entram em pânico.
        assert_eq!(DateTime::from_unix(-1).year, 1969);
        assert_eq!(DateTime::from_unix(i64::MAX / 4).year, 2155);
    }

    #[test]
    fn encodings_round_trip_through_readers() {
        let d = DateTime::from_unix(1_709_210_096);
        assert_eq!(DateTime::from_record(&d.to_record()), Some(d));
        assert_eq!(DateTime::from_volume(&d.to_volume()), Some(d));
    }
}
