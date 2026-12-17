//! Piezas visuales reutilizables.

use std::sync::atomic::{AtomicU8, Ordering};

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};

use super::theme::{self, *};
use crate::config::SpinnerStyle;
use crate::util;

// ---------------------------------------------------------------- logo

/// Fuente de 6 px de alto que se pinta en 3 filas con medios bloques.
const GLYPHS: &[(char, [&str; 6])] = &[
    // La marca: el cheurón `❯` (5 columnas, como el asterisco al que sustituye).
    ('>', ["##...", ".##..", "..##.", "..##.", ".##..", "##..."]),
    ('c', ["....", "....", ".###", "#...", "#...", ".###"]),
    ('l', ["#.", "#.", "#.", "#.", "#.", ".#"]),
    ('a', [".....", ".....", ".####", "#...#", "#...#", ".####"]),
    ('u', ["....", "....", "#..#", "#..#", "#..#", ".###"]),
    ('n', ["....", "....", "###.", "#..#", "#..#", "#..#"]),
    ('h', ["#...", "#...", "###.", "#..#", "#..#", "#..#"]),
];

pub const LOGO_WIDTH: u16 = 40;

/// Logo `❯ claunch` con degradado y un brillo que recorre las letras
/// mientras `shimmer` está en (0, 1).
pub fn logo(buf: &mut Buffer, area: Rect, shimmer: Option<f32>) {
    let word = ">claunch";
    let mut columns: Vec<(bool, [bool; 6])> = Vec::new();
    for (i, ch) in word.chars().enumerate() {
        let Some((_, g)) = GLYPHS.iter().find(|(c, _)| *c == ch) else {
            continue;
        };
        let w = g[0].len();
        for x in 0..w {
            let mut col = [false; 6];
            for (y, row) in g.iter().enumerate() {
                col[y] = row.as_bytes()[x] == b'#';
            }
            columns.push((i == 0, col));
        }
        columns.push((i == 0, [false; 6]));
        if i == 0 {
            columns.push((true, [false; 6]));
        }
    }
    let total = columns.len() as f32;
    for (x, (is_mark, col)) in columns.iter().enumerate() {
        let cx = area.x + x as u16;
        if cx >= area.right() {
            break;
        }
        let t = x as f32 / total;
        let mut color = if *is_mark {
            ACCENT
        } else {
            theme::lerp(ACCENT_SOFT, ACCENT_DEEP, t)
        };
        if let Some(s) = shimmer {
            // Banda brillante que avanza de izquierda a derecha.
            let pos = -0.2 + s * 1.4;
            let d = (t - pos).abs();
            if d < 0.12 {
                color = theme::lerp(color, HIGHLIGHT, 1.0 - d / 0.12);
            }
        }
        for row in 0..3u16 {
            let cy = area.y + row;
            if cy >= area.bottom() {
                break;
            }
            let (top, bot) = (col[row as usize * 2], col[row as usize * 2 + 1]);
            let sym = match (top, bot) {
                (true, true) => "█",
                (true, false) => "▀",
                (false, true) => "▄",
                (false, false) => continue,
            };
            if let Some(cell) = buf.cell_mut((cx, cy)) {
                cell.set_symbol(sym).set_fg(color);
            }
        }
    }
}

// ---------------------------------------------------------------- textos

/// Duración de cada fotograma del spinner, igual en todos los estilos.
const SPINNER_FRAME_MS: u128 = 110;

/// Fotogramas de cada estilo de `[general] spinner`.
fn spinner_frames(style: SpinnerStyle) -> &'static [&'static str] {
    match style {
        SpinnerStyle::Cuadrante => &["▖", "▘", "▝", "▗"],
        SpinnerStyle::Braille => &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"],
        SpinnerStyle::Pulso => &["·", "∙", "•", "●", "•", "∙"],
        SpinnerStyle::Clasico => &["·", "✢", "✳", "✶", "✻", "✽"],
    }
}

/// Estilo elegido en la config. Es un global porque `spinner(ms)` se llama desde
/// muchos sitios que no tienen la config a mano; lo fija `App::new`.
static SPINNER_STYLE: AtomicU8 = AtomicU8::new(0);

const SPINNER_STYLES: [SpinnerStyle; 4] = [
    SpinnerStyle::Cuadrante,
    SpinnerStyle::Braille,
    SpinnerStyle::Pulso,
    SpinnerStyle::Clasico,
];

pub fn set_spinner(style: SpinnerStyle) {
    let i = SPINNER_STYLES.iter().position(|s| *s == style).unwrap_or(0);
    SPINNER_STYLE.store(i as u8, Ordering::Relaxed);
}

fn spinner_style() -> SpinnerStyle {
    SPINNER_STYLES
        .get(SPINNER_STYLE.load(Ordering::Relaxed) as usize)
        .copied()
        .unwrap_or_default()
}

/// Fotograma del estilo `style` a los `ms` milisegundos. Función pura: las
/// pruebas la usan a ella y no el global, que comparten los tests en paralelo.
pub fn spinner_at(style: SpinnerStyle, ms: u128) -> &'static str {
    let frames = spinner_frames(style);
    let n = frames.len() as u128;
    let i = ms / SPINNER_FRAME_MS;
    let i = match style {
        // El clásico va y vuelve (como en Claude Code), sin repetir los extremos.
        SpinnerStyle::Clasico => {
            let i = i % (2 * n - 2);
            if i < n { i } else { 2 * n - 2 - i }
        }
        _ => i % n,
    };
    frames[i as usize]
}

/// Spinner animado del estilo elegido en la config.
pub fn spinner(ms: u128) -> &'static str {
    spinner_at(spinner_style(), ms)
}

/// Fotograma fijo para los «trabajando» que no se animan (conteos de la
/// cabecera, leyenda del mapa): el tercero, el mismo que fija `snapshot`.
pub fn spinner_icon() -> &'static str {
    spinner_icon_at(spinner_style())
}

fn spinner_icon_at(style: SpinnerStyle) -> &'static str {
    spinner_frames(style)[2]
}

/// Barra de progreso fina: `▰▰▰▱▱`.
pub fn progress(done: usize, total: usize, width: usize) -> Vec<Span<'static>> {
    let filled = if total == 0 {
        0
    } else {
        (done * width).div_ceil(total).min(width)
    };
    vec![
        Span::styled("▰".repeat(filled), accent()),
        Span::styled("▱".repeat(width - filled), Style::new().fg(BORDER)),
    ]
}

/// Atajos de teclado del pie: tecla resaltada + descripción tenue. Los que no
/// caben enteros no salen (nunca uno cortado a mitad).
pub fn key_hints(hints: &[(&str, &str)], width: u16) -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    let mut used = 1;
    for (k, label) in hints {
        // « k » + « label  »; los dos espacios del final pueden quedar fuera.
        let w = util::width(k) + util::width(label) + 5;
        if used + w - 2 > width as usize {
            break;
        }
        spans.push(Span::styled(
            format!(" {k} "),
            Style::new().fg(TEXT).bg(SURFACE_HI),
        ));
        spans.push(Span::styled(format!(" {label}  "), faint()));
        used += w;
    }
    Line::from(spans)
}

/// Línea con texto a la izquierda y a la derecha, rellenando entre medias.
pub fn split_line(
    left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    width: usize,
) -> Line<'static> {
    let lw: usize = left.iter().map(|s| s.width()).sum();
    let rw: usize = right.iter().map(|s| s.width()).sum();
    let mut spans = left;
    if lw + rw < width {
        spans.push(Span::raw(" ".repeat(width - lw - rw)));
        spans.extend(right);
    }
    Line::from(spans)
}

/// Recorta una lista de spans a `max` columnas.
pub fn clip(spans: Vec<Span<'static>>, max: usize) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut used = 0;
    for s in spans {
        let w = s.width();
        if used + w <= max {
            used += w;
            out.push(s);
        } else {
            let rest = max.saturating_sub(used);
            if rest > 0 {
                out.push(Span::styled(util::truncate(&s.content, rest), s.style));
            }
            break;
        }
    }
    out
}

// ---------------------------------------------------------------- paneles

pub fn panel(title: &str, count: Option<usize>, focused: bool) -> Block<'static> {
    let border = if focused { ACCENT } else { BORDER };
    let mut t = vec![Span::styled(
        format!(" {title} "),
        if focused {
            bold(ACCENT)
        } else {
            bold(TEXT_DIM)
        },
    )];
    if let Some(n) = count {
        t.push(Span::styled(format!("{n} "), faint()));
    }
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border))
        .style(Style::new().bg(SURFACE))
        .title(Line::from(t))
}

/// Estado de una lista con selección estable por clave.
#[derive(Debug, Default, Clone)]
pub struct ListState {
    pub idx: usize,
    pub offset: usize,
    pub key: Option<String>,
}

impl ListState {
    /// Reubica la selección en el elemento con la misma clave tras un refresco.
    pub fn sync(&mut self, keys: &[String]) {
        if keys.is_empty() {
            self.idx = 0;
            self.key = None;
            return;
        }
        if let Some(k) = &self.key
            && let Some(i) = keys.iter().position(|x| x == k)
        {
            self.idx = i;
        }
        self.idx = self.idx.min(keys.len() - 1);
        self.key = Some(keys[self.idx].clone());
    }

    pub fn select(&mut self, idx: usize, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        self.idx = idx.min(keys.len() - 1);
        self.key = Some(keys[self.idx].clone());
    }

    pub fn step(&mut self, delta: isize, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        let n = keys.len() as isize;
        let i = (self.idx as isize + delta).clamp(0, n - 1);
        self.select(i as usize, keys);
    }
}

/// Dibuja una lista de elementos de `item_h` filas; devuelve el área interior
/// y el offset usado (para el ratón).
pub fn draw_list(
    f: &mut Frame,
    area: Rect,
    state: &mut ListState,
    count: usize,
    item_h: u16,
    mut render: impl FnMut(usize, bool, u16) -> Vec<Line<'static>>,
) -> (Rect, usize) {
    let inner = area.inner(Margin::new(1, 1));
    if inner.height == 0 || inner.width < 4 {
        return (inner, 0);
    }
    let visible = (inner.height / item_h).max(1) as usize;
    if state.idx < state.offset {
        state.offset = state.idx;
    } else if state.idx >= state.offset + visible {
        state.offset = state.idx + 1 - visible;
    }
    state.offset = state.offset.min(count.saturating_sub(visible));
    let row_w = inner.width.saturating_sub(1);
    for (slot, i) in (state.offset..count.min(state.offset + visible)).enumerate() {
        let selected = i == state.idx;
        let y = inner.y + slot as u16 * item_h;
        let rect = Rect::new(inner.x, y, row_w, item_h.min(inner.bottom() - y));
        let bg = if selected { SURFACE_HI } else { SURFACE };
        f.buffer_mut().set_style(rect, Style::new().bg(bg));
        let gutter = if selected {
            Span::styled("▌", accent())
        } else {
            Span::raw(" ")
        };
        let lines = render(i, selected, row_w.saturating_sub(3));
        for (r, line) in lines.into_iter().take(item_h as usize).enumerate() {
            let mut spans = vec![
                if r == 0 || selected {
                    gutter.clone()
                } else {
                    Span::raw(" ")
                },
                Span::raw(" "),
            ];
            spans.extend(line.spans);
            f.render_widget(
                Paragraph::new(Line::from(spans)),
                Rect::new(rect.x, rect.y + r as u16, rect.width, 1),
            );
        }
    }
    if count > visible {
        let mut sb = ScrollbarState::new(count.saturating_sub(visible)).position(state.offset);
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(Some("│"))
                .track_style(Style::new().fg(BORDER))
                .thumb_symbol("┃")
                .thumb_style(Style::new().fg(TEXT_FAINT)),
            area.inner(Margin::new(0, 1)),
            &mut sb,
        );
    }
    (inner, state.offset)
}

// ---------------------------------------------------------------- input

#[derive(Debug, Clone, Default)]
pub struct TextInput {
    pub value: String,
    /// Posición del cursor en caracteres.
    pub cursor: usize,
}

impl TextInput {
    pub fn new(value: &str) -> Self {
        TextInput {
            value: value.to_string(),
            cursor: value.chars().count(),
        }
    }

    fn byte(&self, ch: usize) -> usize {
        self.value
            .char_indices()
            .nth(ch)
            .map(|(b, _)| b)
            .unwrap_or(self.value.len())
    }

    /// Procesa una tecla; `true` si la consumió.
    pub fn handle(&mut self, key: &ratatui::crossterm::event::KeyEvent) -> bool {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let len = self.value.chars().count();
        match key.code {
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.value.clear();
                self.cursor = 0;
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let before: String = self.value.chars().take(self.cursor).collect();
                let trimmed = before.trim_end();
                let cut = trimmed.rfind(' ').map(|i| i + 1).unwrap_or(0);
                let keep = trimmed[..cut].chars().count();
                let start = self.byte(keep);
                let end = self.byte(self.cursor);
                self.value.replace_range(start..end, "");
                self.cursor = keep;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                let b = self.byte(self.cursor);
                self.value.insert(b, c);
                self.cursor += 1;
            }
            KeyCode::Backspace if self.cursor > 0 => {
                let b = self.byte(self.cursor - 1);
                self.value.remove(b);
                self.cursor -= 1;
            }
            KeyCode::Delete if self.cursor < len => {
                let b = self.byte(self.cursor);
                self.value.remove(b);
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(len),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = len,
            KeyCode::Backspace | KeyCode::Delete => {}
            _ => return false,
        }
        true
    }

    /// Spans con cursor de bloque si `focused`; `placeholder` si está vacío.
    pub fn spans(&self, focused: bool, placeholder: &str, width: usize) -> Vec<Span<'static>> {
        if self.value.is_empty() {
            let mut v = Vec::new();
            if focused {
                v.push(Span::styled(" ", Style::new().bg(ACCENT)));
            }
            v.push(Span::styled(
                util::truncate(placeholder, width.saturating_sub(1)),
                faint(),
            ));
            return v;
        }
        let chars: Vec<char> = self.value.chars().collect();
        // Desplaza la ventana para que el cursor quede visible.
        let start = self.cursor.saturating_sub(width.saturating_sub(2));
        let before: String = chars[start..self.cursor].iter().collect();
        let at: String = chars
            .get(self.cursor)
            .map(|c| c.to_string())
            .unwrap_or_else(|| " ".into());
        let after: String = chars
            .get(self.cursor + 1..)
            .map(|s| s.iter().collect())
            .unwrap_or_default();
        if !focused {
            return vec![Span::styled(util::truncate(&self.value, width), text())];
        }
        let room = width.saturating_sub(util::width(&before) + 1);
        vec![
            Span::styled(before, text()),
            Span::styled(at, Style::new().fg(BG).bg(ACCENT)),
            Span::styled(util::truncate(&after, room), text()),
        ]
    }
}

// ---------------------------------------------------------------- modal

/// Oscurece todo lo ya dibujado (fondo de modal).
pub fn scrim(buf: &mut Buffer, area: Rect) {
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                let fg = theme::lerp(cell.fg, BG, 0.65);
                let bg = theme::lerp(cell.bg, Color::Black, 0.35);
                cell.set_fg(fg).set_bg(bg);
                cell.modifier.remove(Modifier::BOLD);
            }
        }
    }
}

/// Rectángulo centrado de `w`×`h` dentro de `area`.
pub fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width.saturating_sub(2));
    let h = h.min(area.height.saturating_sub(2));
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

pub fn modal_frame(f: &mut Frame, rect: Rect, title: Line<'static>, color: Color) -> Rect {
    f.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .style(Style::new().bg(SURFACE).fg(TEXT))
        .title(title);
    let inner = block.inner(rect).inner(Margin::new(2, 1));
    f.render_widget(block, rect);
    inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::testutil::{render, row_text};

    /// Fotogramas a 0, 110, 220… ms.
    fn frames(style: SpinnerStyle, n: u128) -> Vec<&'static str> {
        (0..n)
            .map(|k| spinner_at(style, k * SPINNER_FRAME_MS))
            .collect()
    }

    #[test]
    fn spinners_follow_their_sequence() {
        assert_eq!(
            frames(SpinnerStyle::Cuadrante, 6),
            ["▖", "▘", "▝", "▗", "▖", "▘"]
        );
        assert_eq!(
            frames(SpinnerStyle::Braille, 12),
            ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "⠋", "⠙"]
        );
        assert_eq!(
            frames(SpinnerStyle::Pulso, 8),
            ["·", "∙", "•", "●", "•", "∙", "·", "∙"]
        );
        // El clásico va y vuelve sin repetir los extremos.
        assert_eq!(
            frames(SpinnerStyle::Clasico, 12),
            ["·", "✢", "✳", "✶", "✻", "✽", "✻", "✶", "✳", "✢", "·", "✢"]
        );
        // Dentro de un fotograma no cambia.
        assert_eq!(spinner_at(SpinnerStyle::Cuadrante, 109), "▖");
        assert_eq!(SpinnerStyle::default(), SpinnerStyle::Cuadrante);
    }

    #[test]
    fn spinner_frames_are_one_column_and_the_static_icon_is_the_snapshot_frame() {
        for style in SPINNER_STYLES {
            for f in spinner_frames(style) {
                assert_eq!(
                    unicode_width::UnicodeWidthStr::width(*f),
                    1,
                    "{style:?} {f}"
                );
            }
            // `snapshot` fija 250 ms: el icono estático es ese mismo fotograma.
            assert_eq!(spinner_icon_at(style), spinner_at(style, 250), "{style:?}");
        }
        let icons: Vec<&str> = SPINNER_STYLES.iter().map(|s| spinner_icon_at(*s)).collect();
        assert_eq!(icons, ["▝", "⠹", "•", "✳"]);
        assert_eq!(unicode_width::UnicodeWidthStr::width("❯"), 1);
    }

    #[test]
    fn the_chevron_logo_fits_its_width() {
        // Sin recortar: la última columna con tinta cae dentro de `LOGO_WIDTH`.
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 3));
        logo(&mut buf, Rect::new(2, 0, 58, 3), None);
        let inked = |x: u16| (0..3).any(|y| buf[(x, y)].symbol() != " ");
        let last = (0..60).rev().find(|&x| inked(x)).unwrap();
        assert!(last < 2 + LOGO_WIDTH, "la «h» acaba en x = {last}");
        // El cheurón: `▀█▄` / `  ██` / `▄█▀`, en el color de la marca.
        let row = |y: u16| (2..7).map(|x| buf[(x, y)].symbol()).collect::<String>();
        assert_eq!([row(0), row(1), row(2)], ["▀█▄  ", "  ██ ", "▄█▀  "]);
        assert_eq!(buf[(3, 0)].fg, ACCENT);
    }

    #[test]
    fn header_and_minimum_screen_carry_the_chevron() {
        let mut app = crate::ui::demo::app();
        // Sin el brillo del logo, que dura 1,4 s desde `App::new`.
        app.fx = super::super::fx::Fx::new(false);
        let buf = render(&mut app, 140, 40);
        let mut marks = 0;
        for y in 0..3 {
            for x in 2..7 {
                if buf[(x, y)].symbol() != " " {
                    assert_eq!(buf[(x, y)].fg, ACCENT, "({x}, {y})");
                    marks += 1;
                }
            }
        }
        assert_eq!(marks, 8);
        // Por debajo de 64×18 solo queda la marca en texto.
        let buf = render(&mut app, 63, 18);
        assert!((0..18).any(|y| row_text(&buf, y).contains("❯ claunch")));
    }
}
