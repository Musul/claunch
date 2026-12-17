//! Formato de cifras, horas y antigüedades de los límites (en español: coma
//! decimal, horas locales).

const MIN: i64 = 60_000;
const DAYS: [&str; 7] = ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"];
const MONTHS: [&str; 12] = [
    "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic",
];

/// Tokens compactos para la fila: `950`, `48k`, `0,7M`, `7,3M`, `74M`. Los miles
/// sin decimales solo hasta 100k: a partir de ahí se pasa a millones con un
/// decimal, para que el consumo de un día normal se lea siempre en la misma unidad.
/// (La tabla 7.2 del diseño decía «< 1 000 000 → 48k», pero sus propios ejemplos
/// piden `0,7M` para 700 000: queda para que lo confirme el coordinador.)
pub fn tokens(n: u64) -> String {
    if n < 1_000 {
        return n.to_string();
    }
    let k = (n as f64 / 1_000.0).round();
    if k < 100.0 {
        return format!("{k:.0}k");
    }
    let m = n as f64 / 1_000_000.0;
    if (m * 10.0).round() < 100.0 {
        format!("{m:.1}M").replace('.', ",")
    } else {
        format!("{m:.0}M")
    }
}

/// Coste: `$0,42`; desde 10 $, sin decimales (`$12`).
pub fn cost(usd: f64) -> String {
    let cents = (usd * 100.0).round() / 100.0;
    if cents >= 10.0 {
        format!("${usd:.0}")
    } else {
        format!("${cents:.2}").replace('.', ",")
    }
}

fn local(ms: i64) -> Option<jiff::Zoned> {
    jiff::Timestamp::from_millisecond(ms)
        .ok()
        .map(|t| t.to_zoned(jiff::tz::TimeZone::system()))
}

/// Inicio del día local de `now_ms` («hoy» empieza a las 00:00 locales).
pub fn local_midnight(now_ms: i64) -> i64 {
    local(now_ms)
        .and_then(|z| z.start_of_day().ok())
        .map(|z| z.timestamp().as_millisecond())
        .unwrap_or(now_ms - now_ms.rem_euclid(86_400_000))
}

/// «03:44» en hora local.
pub fn clock(ms: i64) -> String {
    local(ms)
        .map(|z| format!("{:02}:{:02}", z.hour(), z.minute()))
        .unwrap_or_else(|| "--:--".into())
}

/// «16 jul 21:00» en hora local.
pub fn day_clock(ms: i64) -> String {
    local(ms)
        .map(|z| {
            format!(
                "{} {} {:02}:{:02}",
                z.day(),
                MONTHS[(z.month() - 1) as usize],
                z.hour(),
                z.minute()
            )
        })
        .unwrap_or_else(|| "—".into())
}

/// Hora de un reinicio: «jue 17:10» si es dentro de una semana; si no, «26 nov 18:53».
pub fn reset(ms: i64, now: i64) -> String {
    match local(ms) {
        Some(z) if ms - now < 6 * 24 * 60 * MIN => format!(
            "{} {:02}:{:02}",
            DAYS[z.weekday().to_monday_zero_offset() as usize],
            z.hour(),
            z.minute()
        ),
        Some(_) => day_clock(ms),
        None => "—".into(),
    }
}

/// «vuelve a las 03:44»; si falta más de un día, con el día delante («vuelve el jue 26 a las 03:44»).
pub fn back_at(ms: i64, now: i64) -> String {
    match local(ms) {
        Some(z) if ms - now >= 24 * 60 * MIN => {
            format!(
                "vuelve el {} {} a las {:02}:{:02}",
                DAYS[z.weekday().to_monday_zero_offset() as usize],
                z.day(),
                z.hour(),
                z.minute()
            )
        }
        _ => format!("vuelve a las {}", clock(ms)),
    }
}

/// «2 h 10 min», «45 min», «3 d 4 h» hasta `ms`.
pub fn until(ms: i64, now: i64) -> String {
    let mins = ((ms - now).max(0) + 59_999) / MIN;
    match mins {
        0..=59 => format!("{mins} min"),
        60..=1439 => {
            let (h, m) = (mins / 60, mins % 60);
            if m == 0 {
                format!("{h} h")
            } else {
                format!("{h} h {m} min")
            }
        }
        _ => {
            let (d, h) = (mins / 1440, (mins % 1440) / 60);
            if h == 0 {
                format!("{d} d")
            } else {
                format!("{d} d {h} h")
            }
        }
    }
}

/// Antigüedad de un dato: «ahora», «hace 5 min», «hace 3 h», «hace 2 d», «hace 4 meses».
pub fn ago(ms: i64, now: i64) -> String {
    let mins = (now - ms).max(0) / MIN;
    match mins {
        0 => "ahora".into(),
        1..=59 => format!("hace {mins} min"),
        60..=2879 => format!("hace {} h", mins / 60),
        2880..=86_399 => format!("hace {} d", mins / 1440),
        _ => {
            let months = mins / (30 * 1440);
            if months == 1 {
                "hace 1 mes".into()
            } else {
                format!("hace {months} meses")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_and_cost_figures() {
        for (n, s) in [
            (0, "0"),
            (950, "950"),
            (48_000, "48k"),
            (99_400, "99k"),
            (99_600, "0,1M"),
            (700_000, "0,7M"),
            (7_300_000, "7,3M"),
            (9_960_000, "10M"),
            (74_000_000, "74M"),
        ] {
            assert_eq!(tokens(n), s, "{n}");
        }
        assert_eq!(cost(0.42), "$0,42");
        assert_eq!(cost(0.0), "$0,00");
        assert_eq!(cost(9.999), "$10");
        assert_eq!(cost(12.4), "$12");
    }

    #[test]
    fn durations_and_ages() {
        let now = 1_795_000_000_000;
        assert_eq!(until(now + 130 * MIN, now), "2 h 10 min");
        assert_eq!(until(now + 28 * 60 * MIN, now), "1 d 4 h");
        assert_eq!(until(now - 5, now), "0 min");
        assert_eq!(ago(now - 10_000, now), "ahora");
        assert_eq!(ago(now - 3 * MIN, now), "hace 3 min");
        assert_eq!(ago(now - 2 * 60 * MIN, now), "hace 2 h");
        assert_eq!(ago(now - 4 * 30 * 1440 * MIN, now), "hace 4 meses");
        assert!(back_at(now + 30 * MIN, now).starts_with("vuelve a las "));
        assert!(back_at(now + 3 * 1440 * MIN, now).starts_with("vuelve el "));
        // El inicio del día local queda en las últimas 24 h (25 con cambio de hora).
        let m = local_midnight(now);
        assert!(m <= now && now - m < 86_400_000 + 3_600_000);
        assert_eq!(local_midnight(m + 1), m);
    }
}
